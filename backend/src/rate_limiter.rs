//! Per-IP sliding-window rate limiter implemented as a `tower::Layer`.
//!
//! Mirrors the behaviour of the TypeScript `middleware/rateLimiter.ts`:
//! - Configurable via `RATE_LIMIT_POINTS` (max requests) and
//!   `RATE_LIMIT_DURATION` (window in seconds), defaulting to 60/60.
//! - Returns **429 Too Many Requests** with a `Retry-After` header and a
//!   JSON body `{ "error": "…", "retryAfter": <seconds> }` when the limit
//!   is exceeded.
//! - Uses the `X-Forwarded-For` header (first IP in the list) when present,
//!   falling back to the peer socket address.

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, Response, StatusCode},
    response::IntoResponse,
    Json,
};
use serde_json::json;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::TrustedProxies;

// ─── Configuration ──────────────────────────────────────────────────────────

/// Default number of requests allowed per window.
const DEFAULT_MAX_REQUESTS: u64 = 60;
/// Default window length in seconds.
const DEFAULT_WINDOW_SECS: u64 = 60;

/// Typed configuration errors for rate-limit environment variables.
///
/// Invalid external input is reported as a deterministic domain error instead
/// of being silently coerced or triggering a panic.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RateLimitConfigError {
    /// The environment variable is present but cannot be parsed as `u64`.
    #[error("invalid {name}: '{value}' is not a non-negative integer")]
    InvalidValue { name: &'static str, value: String },
    /// A zero value would disable all requests or create a zero-length window.
    #[error("{name} must be greater than zero")]
    ZeroValue { name: &'static str },
}

#[derive(Debug, Clone, Copy)]
pub struct RateLimitConfig {
    /// Maximum number of requests allowed per `window`.
    pub max_requests: u64,
    /// Rolling window duration.
    pub window: Duration,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_requests: DEFAULT_MAX_REQUESTS,
            window: Duration::from_secs(DEFAULT_WINDOW_SECS),
        }
    }
}

impl RateLimitConfig {
    /// Parse one positive `u64` environment variable.
    ///
    /// A missing variable uses `default`; a present-but-malformed or zero
    /// value maps to a descriptive [`RateLimitConfigError`] via `ok_or`.
    fn parse_env_u64(
        name: &'static str,
        default: u64,
    ) -> std::result::Result<u64, RateLimitConfigError> {
        let raw = match std::env::var(name) {
            Ok(raw) => raw,
            Err(std::env::VarError::NotPresent) => return Ok(default),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(RateLimitConfigError::InvalidValue {
                    name,
                    value: String::from("<non-unicode>"),
                })
            }
        };

        let value = raw
            .trim()
            .parse::<u64>()
            .map_err(|_| RateLimitConfigError::InvalidValue { name, value: raw })?;

        if value == 0 {
            return Err(RateLimitConfigError::ZeroValue { name });
        }
        Ok(value)
    }

    /// Read configuration from the `RATE_LIMIT_POINTS` / `RATE_LIMIT_DURATION`
    /// environment variables, returning a typed error on invalid input.
    pub fn try_from_env() -> std::result::Result<Self, RateLimitConfigError> {
        let max_requests = Self::parse_env_u64("RATE_LIMIT_POINTS", DEFAULT_MAX_REQUESTS)?;
        let secs = Self::parse_env_u64("RATE_LIMIT_DURATION", DEFAULT_WINDOW_SECS)?;
        Ok(Self {
            max_requests,
            window: Duration::from_secs(secs),
        })
    }

    /// Read configuration from the environment, falling back to 60 req / 60 s.
    ///
    /// This preserves the legacy deployment behaviour (each invalid variable
    /// falls back independently). Callers that need to distinguish malformed
    /// configuration should use [`Self::try_from_env`].
    pub fn from_env() -> Self {
        let max_requests = Self::parse_env_u64("RATE_LIMIT_POINTS", DEFAULT_MAX_REQUESTS)
            .unwrap_or(DEFAULT_MAX_REQUESTS);
        let secs = Self::parse_env_u64("RATE_LIMIT_DURATION", DEFAULT_WINDOW_SECS)
            .unwrap_or(DEFAULT_WINDOW_SECS);
        Self {
            max_requests,
            window: Duration::from_secs(secs),
        }
    }
}

// ─── Per-IP bucket ──────────────────────────────────────────────────────────

#[derive(Debug)]
struct Bucket {
    /// Timestamps of requests that fall inside the current window.
    timestamps: Vec<Instant>,
}

impl Bucket {
    fn new() -> Self {
        Self {
            timestamps: Vec::new(),
        }
    }

    /// Purges stale entries, records this request, and returns:
    /// - `allowed`: whether the request is permitted
    /// - `remaining`: requests left in the current window (0 when blocked)
    /// - `retry_after`: how long to wait before retrying (zero when allowed)
    ///
    /// The caller uses `retry_after` for the `Retry-After` header and
    /// `remaining` for `X-RateLimit-Remaining`.
    fn check_and_record(
        &mut self,
        now: Instant,
        window: Duration,
        max: u64,
    ) -> (bool, u64, Duration) {
        self.timestamps.retain(|&t| now.duration_since(t) < window);

        // Use `u64::try_from` to guard against narrowing on platforms where
        // `usize` is wider than `u64` (hypothetical) or equals it; fail closed
        // by treating a conversion overflow as a full bucket.
        let count = u64::try_from(self.timestamps.len()).unwrap_or(u64::MAX);

        if count >= max {
            let retry_after = self.timestamps[0]
                .checked_add(window)
                .map(|expiry| expiry.saturating_duration_since(now))
                .unwrap_or(window);
            (false, 0, retry_after)
        } else {
            self.timestamps.push(now);
            let new_count = u64::try_from(self.timestamps.len()).unwrap_or(u64::MAX);
            let remaining = max.saturating_sub(new_count);
            (true, remaining, Duration::ZERO)
        }
    }
}

// ─── Shared state ───────────────────────────────────────────────────────────

/// Error returned when the rate limiter's internal mutex has been poisoned by a
/// panicked thread while holding the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitLockError;

impl std::fmt::Display for RateLimitLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("rate limiter lock poisoned")
    }
}

impl std::error::Error for RateLimitLockError {}

/// Opaque handle to the shared per-IP bucket store.
#[derive(Debug, Clone)]
pub struct RateLimiterStore(Arc<Mutex<HashMap<String, Bucket>>>);

impl RateLimiterStore {
    /// Acquires the internal bucket-map lock, purges expired entries for `ip`,
    /// and records the current request timestamp.
    ///
    /// # Preconditions & Errors
    /// Requires the backing `Mutex` to be unpoisoned. Returns
    /// `Err(RateLimitLockError)` instead of panicking if a prior thread
    /// panicked while holding the lock.
    pub fn try_check_and_record(
        &self,
        ip: String,
        now: Instant,
        window: Duration,
        max_requests: u64,
    ) -> Result<(bool, u64, u64), RateLimitLockError> {
        let mut store = self.0.lock().map_err(|_| RateLimitLockError)?;
        let bucket = store.entry(ip).or_insert_with(Bucket::new);
        let (ok, rem, retry) = bucket.check_and_record(now, window, max_requests);
        Ok((ok, rem, retry.as_secs().max(1)))
    }
}

pub fn new_store() -> RateLimiterStore {
    RateLimiterStore(Arc::new(Mutex::new(HashMap::new())))
}

// ─── Layer ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct RateLimiterLayer {
    store: RateLimiterStore,
    config: RateLimitConfig,
    trusted_proxies: TrustedProxies,
}

impl RateLimiterLayer {
    pub fn new(store: RateLimiterStore, config: RateLimitConfig) -> Self {
        Self {
            store,
            config,
            trusted_proxies: TrustedProxies::default(),
        }
    }

    /// Set the trusted proxy list used to decide whether `X-Forwarded-For`
    /// should be honoured.  Only connections from a trusted peer will have
    /// their forwarded header accepted; all other callers are keyed by their
    /// direct socket address.
    pub fn with_trusted_proxies(mut self, trusted_proxies: TrustedProxies) -> Self {
        self.trusted_proxies = trusted_proxies;
        self
    }
}

impl<S> tower::Layer<S> for RateLimiterLayer {
    type Service = RateLimiterMiddleware<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RateLimiterMiddleware {
            inner,
            store: self.store.clone(),
            config: self.config,
            trusted_proxies: self.trusted_proxies.clone(),
        }
    }
}

// ─── Service ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct RateLimiterMiddleware<S> {
    inner: S,
    store: RateLimiterStore,
    config: RateLimitConfig,
    trusted_proxies: TrustedProxies,
}

impl<S> tower::Service<Request<Body>> for RateLimiterMiddleware<S>
where
    S: tower::Service<Request<Body>, Response = Response<Body>> + Send + Clone + 'static,
    S::Future: Send + 'static,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        let ip = extract_ip(&req, &self.trusted_proxies);

        let now = Instant::now();
        let config = self.config;
        let (allowed, remaining, retry_after_secs) =
            match self
                .store
                .try_check_and_record(ip, now, config.window, config.max_requests)
            {
                Ok(outcome) => outcome,
                Err(_) => {
                    return Box::pin(async move { Ok(build_rate_limit_unavailable_response()) });
                }
            };

        // Compute the Unix timestamp when the current window resets.
        // We use wall-clock time so the header value is a real Unix timestamp.
        let reset_timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + config.window.as_secs();

        if allowed {
            let max = config.max_requests;
            let fut = self.inner.call(req);
            Box::pin(async move {
                let mut response = fut.await?;
                inject_rate_limit_headers(response.headers_mut(), max, remaining, reset_timestamp);
                Ok(response)
            })
        } else {
            Box::pin(async move {
                Ok(build_rate_limit_response(
                    retry_after_secs,
                    config.max_requests,
                    reset_timestamp,
                ))
            })
        }
    }
}

// ─── Helpers ────────────────────────────────────────────────────────────────

fn extract_ip<B>(req: &Request<B>, trusted_proxies: &TrustedProxies) -> String {
    let peer_ip: Option<IpAddr> = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());

    // Only honour X-Forwarded-For when the direct connection peer is a
    // configured trusted proxy; otherwise an attacker could spoof the header
    // to bypass per-IP rate limiting.
    let peer_is_trusted = peer_ip
        .map(|ip| trusted_proxies.is_trusted(ip))
        .unwrap_or(false);

    if peer_is_trusted {
        if let Some(forwarded) = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
        {
            if let Some(first) = forwarded.split(',').next() {
                let trimmed = first.trim().to_string();
                if !trimmed.is_empty() {
                    return trimmed;
                }
            }
        }
    }

    peer_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Inserts `X-RateLimit-Limit`, `X-RateLimit-Remaining`, and
/// `X-RateLimit-Reset` into an existing header map.
fn inject_rate_limit_headers(
    headers: &mut axum::http::HeaderMap,
    limit: u64,
    remaining: u64,
    reset: u64,
) {
    use axum::http::HeaderValue;
    if let Ok(v) = HeaderValue::from_str(&limit.to_string()) {
        headers.insert("x-ratelimit-limit", v);
    }
    if let Ok(v) = HeaderValue::from_str(&remaining.to_string()) {
        headers.insert("x-ratelimit-remaining", v);
    }
    if let Ok(v) = HeaderValue::from_str(&reset.to_string()) {
        headers.insert("x-ratelimit-reset", v);
    }
}

fn build_rate_limit_response(retry_after_secs: u64, limit: u64, reset: u64) -> Response<Body> {
    let body = json!({
        "error": "Too many requests. Please retry after the indicated number of seconds.",
        "retryAfter": retry_after_secs,
    });
    // Retry-After header must be a non-negative integer (seconds) per RFC 7231
    let retry_after_value = retry_after_secs.max(1).to_string();
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        [("retry-after", retry_after_value)],
        Json(body),
    )
        .into_response();
    inject_rate_limit_headers(response.headers_mut(), limit, 0, reset);
    response
}

fn build_rate_limit_unavailable_response() -> Response<Body> {
    let body = json!({
        "error": "Rate limiter temporarily unavailable.",
    });
    (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
}

// ─── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};
    use axum_test::TestServer;
    use std::sync::{Mutex, OnceLock};

    /// Serialises tests that mutate the process-wide environment so they don't
    /// race with one another when run in parallel.
    fn env_guard() -> &'static Mutex<()> {
        static GUARD: OnceLock<Mutex<()>> = OnceLock::new();
        GUARD.get_or_init(|| Mutex::new(()))
    }

    fn restore_env(key: &str, value: Option<String>) {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }

    fn make_server(max_requests: u64, window_secs: u64) -> TestServer {
        let config = RateLimitConfig {
            max_requests,
            window: Duration::from_secs(window_secs),
        };
        let store = new_store();
        let layer = RateLimiterLayer::new(store, config);
        let app = Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(layer);
        TestServer::new(app).expect("test server should start")
    }

    // ── 429 on exceed ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn test_requests_within_limit_are_allowed() {
        let server = make_server(3, 60);
        for _ in 0..3 {
            let resp = server.get("/ping").await;
            assert_ne!(
                resp.status_code(),
                StatusCode::TOO_MANY_REQUESTS,
                "request within limit should not be rate-limited"
            );
        }
    }

    #[tokio::test]
    async fn test_request_beyond_limit_returns_429() {
        let server = make_server(2, 60);
        server.get("/ping").await;
        server.get("/ping").await;
        let resp = server.get("/ping").await;
        assert_eq!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn test_429_response_has_retry_after_header() {
        let server = make_server(1, 60);
        server.get("/ping").await; // consume the single allowed request
        let resp = server.get("/ping").await;
        assert_eq!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);
        let retry_after = resp
            .headers()
            .get("retry-after")
            .expect("Retry-After header must be present")
            .to_str()
            .expect("Retry-After must be valid ASCII");
        let secs: u64 = retry_after.parse().expect("Retry-After must be a number");
        assert!(secs > 0, "Retry-After must be > 0");
    }

    #[tokio::test]
    async fn test_429_response_body_contains_error_and_retry_after() {
        let server = make_server(1, 60);
        server.get("/ping").await;
        let resp = server.get("/ping").await;
        assert_eq!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);
        let body: serde_json::Value = resp.json();
        assert!(
            body["error"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("too many requests"),
            "body.error should mention 'too many requests'"
        );
        assert!(
            body["retryAfter"].as_u64().unwrap_or(0) > 0,
            "body.retryAfter must be > 0"
        );
    }

    // ── Reset after window ───────────────────────────────────────────────────

    #[tokio::test]
    async fn test_limit_resets_after_window_expires() {
        // 200 ms window so the test completes quickly.
        let config = RateLimitConfig {
            max_requests: 1,
            window: Duration::from_millis(200),
        };
        let store = new_store();
        let layer = RateLimiterLayer::new(store, config);
        let app = Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(layer);
        let server = TestServer::new(app).expect("test server should start");

        // Use the 1-request allowance.
        let resp1 = server.get("/ping").await;
        assert_ne!(resp1.status_code(), StatusCode::TOO_MANY_REQUESTS);

        // Second request in the same window is blocked.
        let resp2 = server.get("/ping").await;
        assert_eq!(resp2.status_code(), StatusCode::TOO_MANY_REQUESTS);

        // Wait for the window to expire.
        tokio::time::sleep(Duration::from_millis(250)).await;

        // After the window resets, the request should be allowed again.
        let resp3 = server.get("/ping").await;
        assert_ne!(
            resp3.status_code(),
            StatusCode::TOO_MANY_REQUESTS,
            "limit should reset after the window expires"
        );
    }

    #[tokio::test]
    async fn test_x_forwarded_for_used_for_ip_key() {
        // Without trusted proxies, XFF is ignored and all requests from the
        // test server share the same socket-address bucket.  Verify that
        // different XFF values do not create separate buckets when no trusted
        // proxy is configured.
        use axum::http::header::{HeaderName, HeaderValue};

        // ── Without trusted proxies: XFF is ignored ──────────────────────
        let config = RateLimitConfig {
            max_requests: 10, // generous limit so XFF differences won't matter
            window: Duration::from_secs(60),
        };
        let store = new_store();
        let layer = RateLimiterLayer::new(store, config);
        let app = Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(layer);
        let server = TestServer::new(app).expect("test server should start");

        let xff = HeaderName::from_static("x-forwarded-for");
        // Even with different XFF values the bucket is shared (same socket peer).
        let resp_a = server
            .get("/ping")
            .add_header(xff.clone(), HeaderValue::from_static("1.2.3.4"))
            .await;
        let resp_b = server
            .get("/ping")
            .add_header(xff.clone(), HeaderValue::from_static("5.6.7.8"))
            .await;
        assert_ne!(resp_a.status_code(), StatusCode::TOO_MANY_REQUESTS);
        assert_ne!(resp_b.status_code(), StatusCode::TOO_MANY_REQUESTS);

        // Both share the same bucket so X-RateLimit-Remaining decrements.
        let rem_a: u64 = resp_a
            .headers()
            .get("x-ratelimit-remaining")
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let rem_b: u64 = resp_b
            .headers()
            .get("x-ratelimit-remaining")
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            rem_b < rem_a,
            "without trusted proxies different XFF values share the same bucket (rem_a={rem_a}, rem_b={rem_b})"
        );
    }

    // ── extract_ip ──────────────────────────────────────────────────────────

    #[test]
    fn test_extract_ip_takes_first_trimmed_ip_from_comma_list() {
        use axum::http::header::{HeaderName, HeaderValue};
        let mut req = Request::new(Body::from(""));
        req.headers_mut().insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_static("1.2.3.4, 5.6.7.8, 9.9.9.9"),
        );
        // Peer must be trusted for XFF to be honoured.
        let peer: SocketAddr = "10.0.0.1:0".parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        let trusted = TrustedProxies::new(vec!["10.0.0.1".parse().unwrap()]);
        assert_eq!(extract_ip(&req, &trusted), "1.2.3.4");
    }

    #[test]
    fn test_extract_ip_trims_whitespace_in_first_entry() {
        use axum::http::header::{HeaderName, HeaderValue};
        let mut req = Request::new(Body::from(""));
        req.headers_mut().insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_static("  10.0.0.1  , 192.168.0.2"),
        );
        let peer: SocketAddr = "10.0.0.2:0".parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        let trusted = TrustedProxies::new(vec!["10.0.0.2".parse().unwrap()]);
        assert_eq!(extract_ip(&req, &trusted), "10.0.0.1");
    }

    #[test]
    fn test_extract_ip_falls_back_to_connect_info_without_xff() {
        let mut req = Request::new(Body::from(""));
        let addr: SocketAddr = "203.0.113.9:1234".parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(addr));
        assert_eq!(extract_ip(&req, &TrustedProxies::default()), "203.0.113.9");
    }

    #[test]
    fn test_extract_ip_skips_empty_xff_and_uses_connect_info() {
        use axum::http::header::{HeaderName, HeaderValue};
        let mut req = Request::new(Body::from(""));
        req.headers_mut().insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_static("   "),
        );
        let addr: SocketAddr = "198.51.100.7:9999".parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(addr));
        let trusted = TrustedProxies::new(vec!["198.51.100.7".parse().unwrap()]);
        assert_eq!(extract_ip(&req, &trusted), "198.51.100.7");
    }

    #[test]
    fn test_extract_ip_returns_unknown_without_xff_or_connect_info() {
        let req = Request::new(Body::from(""));
        assert_eq!(extract_ip(&req, &TrustedProxies::default()), "unknown");
    }

    #[test]
    fn test_extract_ip_ignores_xff_from_untrusted_peer() {
        use axum::http::header::{HeaderName, HeaderValue};
        let mut req = Request::new(Body::from(""));
        req.headers_mut().insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_static("1.2.3.4"),
        );
        // Peer is NOT in the trusted list, so XFF must be ignored.
        let addr: SocketAddr = "9.9.9.9:1234".parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(addr));
        assert_eq!(
            extract_ip(&req, &TrustedProxies::default()),
            "9.9.9.9",
            "XFF from an untrusted peer must be ignored"
        );
    }

    // ── Bucket rolling window ───────────────────────────────────────────────

    #[test]
    fn test_bucket_sliding_window_purges_stale_and_rolls() {
        let t0 = Instant::now();
        let window = Duration::from_millis(100);
        let mut bucket = Bucket::new();

        // Two requests inside the window are allowed (max = 2).
        assert!(bucket.check_and_record(t0, window, 2).0);
        assert!(bucket.check_and_record(t0 + Duration::from_millis(50), window, 2).0);

        // A third request still inside the window fills the bucket → blocked.
        assert!(!bucket.check_and_record(t0 + Duration::from_millis(60), window, 2).0);

        // The fourth request exceeds the limit → blocked.
        assert!(
            !bucket
                .check_and_record(t0 + Duration::from_millis(70), window, 3)
                .0
        );

        // After t0 + window, the earliest entries expire, slots free up and
        // the rolling window allows the request again.
        assert!(bucket.check_and_record(t0 + Duration::from_millis(150), window, 2).0);
    }

    #[test]
    fn test_bucket_returns_correct_remaining() {
        let t0 = Instant::now();
        let window = Duration::from_secs(60);
        let mut bucket = Bucket::new();

        // First request: 3 total, 1 consumed → 2 remaining.
        let (allowed, remaining, _) = bucket.check_and_record(t0, window, 3);
        assert!(allowed);
        assert_eq!(remaining, 2);

        // Second request: 2 consumed → 1 remaining.
        let (allowed, remaining, _) = bucket.check_and_record(t0, window, 3);
        assert!(allowed);
        assert_eq!(remaining, 1);

        // Third request: 3 consumed → 0 remaining.
        let (allowed, remaining, _) = bucket.check_and_record(t0, window, 3);
        assert!(allowed);
        assert_eq!(remaining, 0);

        // Fourth request: limit exceeded → remaining is 0.
        let (allowed, remaining, _) = bucket.check_and_record(t0, window, 3);
        assert!(!allowed);
        assert_eq!(remaining, 0);
    }

    // ── X-RateLimit-* headers ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_allowed_response_includes_x_ratelimit_limit() {
        let server = make_server(5, 60);
        let resp = server.get("/ping").await;
        assert_ne!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);
        let limit = resp
            .headers()
            .get("x-ratelimit-limit")
            .expect("X-RateLimit-Limit header must be present")
            .to_str()
            .expect("must be ASCII");
        assert_eq!(
            limit, "5",
            "X-RateLimit-Limit must equal the configured max"
        );
    }

    #[tokio::test]
    async fn test_allowed_response_includes_x_ratelimit_remaining() {
        let server = make_server(5, 60);
        let resp = server.get("/ping").await;
        assert_ne!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);
        let remaining: u64 = resp
            .headers()
            .get("x-ratelimit-remaining")
            .expect("X-RateLimit-Remaining header must be present")
            .to_str()
            .expect("must be ASCII")
            .parse()
            .expect("must be a number");
        assert_eq!(remaining, 4, "after 1 of 5 requests, 4 should remain");
    }

    #[tokio::test]
    async fn test_x_ratelimit_remaining_decrements_with_each_request() {
        let server = make_server(5, 60);

        let resp1 = server.get("/ping").await;
        let resp2 = server.get("/ping").await;

        assert_ne!(resp1.status_code(), StatusCode::TOO_MANY_REQUESTS);
        assert_ne!(resp2.status_code(), StatusCode::TOO_MANY_REQUESTS);

        let remaining1: u64 = resp1
            .headers()
            .get("x-ratelimit-remaining")
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let remaining2: u64 = resp2
            .headers()
            .get("x-ratelimit-remaining")
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            remaining2 < remaining1,
            "remaining should decrement: {} < {}",
            remaining2,
            remaining1
        );
    }

    #[tokio::test]
    async fn test_allowed_response_includes_x_ratelimit_reset() {
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let server = make_server(5, 60);
        let resp = server.get("/ping").await;
        assert_ne!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);

        let reset: u64 = resp
            .headers()
            .get("x-ratelimit-reset")
            .expect("X-RateLimit-Reset header must be present")
            .to_str()
            .expect("must be ASCII")
            .parse()
            .expect("must be a number");

        assert!(
            reset >= before,
            "X-RateLimit-Reset ({reset}) must be a future Unix timestamp (now={before})"
        );
    }

    #[tokio::test]
    async fn test_429_response_includes_x_ratelimit_headers() {
        let server = make_server(2, 60);
        server.get("/ping").await;
        server.get("/ping").await;

        let resp = server.get("/ping").await;
        assert_eq!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);

        let limit = resp
            .headers()
            .get("x-ratelimit-limit")
            .expect("X-RateLimit-Limit must be present on 429")
            .to_str()
            .unwrap();
        assert_eq!(limit, "2");

        let remaining = resp
            .headers()
            .get("x-ratelimit-remaining")
            .expect("X-RateLimit-Remaining must be present on 429")
            .to_str()
            .unwrap();
        assert_eq!(remaining, "0", "remaining must be 0 on 429");

        let reset: u64 = resp
            .headers()
            .get("x-ratelimit-reset")
            .expect("X-RateLimit-Reset must be present on 429")
            .to_str()
            .unwrap()
            .parse()
            .expect("must be a number");
        assert!(reset > 0, "X-RateLimit-Reset must be a non-zero timestamp");
    }

    // ── from_env ────────────────────────────────────────────────────────────

    #[test]
    fn test_from_env_parses_points_and_duration() {
        let _guard = env_guard().lock().unwrap();
        let old_points = std::env::var("RATE_LIMIT_POINTS").ok();
        let old_duration = std::env::var("RATE_LIMIT_DURATION").ok();
        std::env::set_var("RATE_LIMIT_POINTS", "120");
        std::env::set_var("RATE_LIMIT_DURATION", "30");
        let cfg = RateLimitConfig::from_env();
        restore_env("RATE_LIMIT_POINTS", old_points);
        restore_env("RATE_LIMIT_DURATION", old_duration);
        assert_eq!(cfg.max_requests, 120);
        assert_eq!(cfg.window, Duration::from_secs(30));
    }

    #[test]
    fn test_from_env_uses_defaults_when_unset() {
        let _guard = env_guard().lock().unwrap();
        let old_points = std::env::var("RATE_LIMIT_POINTS").ok();
        let old_duration = std::env::var("RATE_LIMIT_DURATION").ok();
        std::env::remove_var("RATE_LIMIT_POINTS");
        std::env::remove_var("RATE_LIMIT_DURATION");
        let cfg = RateLimitConfig::from_env();
        restore_env("RATE_LIMIT_POINTS", old_points);
        restore_env("RATE_LIMIT_DURATION", old_duration);
        assert_eq!(cfg.max_requests, 60);
        assert_eq!(cfg.window, Duration::from_secs(60));
    }

    #[test]
    fn test_from_env_ignores_invalid_values_and_uses_defaults() {
        let _guard = env_guard().lock().unwrap();
        let old_points = std::env::var("RATE_LIMIT_POINTS").ok();
        let old_duration = std::env::var("RATE_LIMIT_DURATION").ok();
        std::env::set_var("RATE_LIMIT_POINTS", "not-a-number");
        std::env::set_var("RATE_LIMIT_DURATION", "abc");
        let cfg = RateLimitConfig::from_env();
        restore_env("RATE_LIMIT_POINTS", old_points);
        restore_env("RATE_LIMIT_DURATION", old_duration);
        assert_eq!(cfg.max_requests, 60);
        assert_eq!(cfg.window, Duration::from_secs(60));
    }

    // ── try_from_env typed-error coverage (#1208) ────────────────────────────

    #[test]
    fn test_try_from_env_parses_valid_values() {
        let _guard = env_guard().lock().expect("env guard must not be poisoned");
        let old_points = std::env::var("RATE_LIMIT_POINTS").ok();
        let old_duration = std::env::var("RATE_LIMIT_DURATION").ok();
        std::env::set_var("RATE_LIMIT_POINTS", "120");
        std::env::set_var("RATE_LIMIT_DURATION", "30");

        let cfg = RateLimitConfig::try_from_env();

        restore_env("RATE_LIMIT_POINTS", old_points);
        restore_env("RATE_LIMIT_DURATION", old_duration);

        let cfg = cfg.expect("valid env values must produce a config");
        assert_eq!(cfg.max_requests, 120);
        assert_eq!(cfg.window, Duration::from_secs(30));
    }

    #[test]
    fn test_try_from_env_rejects_malformed_points_with_typed_error() {
        let _guard = env_guard().lock().expect("env guard must not be poisoned");
        let old_points = std::env::var("RATE_LIMIT_POINTS").ok();
        std::env::set_var("RATE_LIMIT_POINTS", "not-a-number");

        let err = RateLimitConfig::try_from_env().expect_err("malformed input must fail closed");

        restore_env("RATE_LIMIT_POINTS", old_points);
        assert_eq!(
            err,
            RateLimitConfigError::InvalidValue {
                name: "RATE_LIMIT_POINTS",
                value: "not-a-number".to_string(),
            }
        );
    }

    #[test]
    fn test_try_from_env_rejects_zero_duration_with_typed_error() {
        let _guard = env_guard().lock().expect("env guard must not be poisoned");
        let old_duration = std::env::var("RATE_LIMIT_DURATION").ok();
        std::env::set_var("RATE_LIMIT_DURATION", "0");

        let err = RateLimitConfig::try_from_env().expect_err("zero window must fail closed");

        restore_env("RATE_LIMIT_DURATION", old_duration);
        assert_eq!(
            err,
            RateLimitConfigError::ZeroValue {
                name: "RATE_LIMIT_DURATION",
            }
        );
    }

    // ── Concurrent requests ──────────────────────────────────────────────────

    #[tokio::test]
    async fn test_concurrent_requests_share_rate_limit_per_ip() {
        // All servers share one bucket store; `TestServer` itself is not
        // `Sync`, so each task owns its server while contention happens on the
        // store exactly as it does in production.
        let store = new_store();
        let config = RateLimitConfig {
            max_requests: 5,
            window: Duration::from_secs(60),
        };
        // `axum_test` request futures are not `Send`, so drive the concurrent
        // tasks on a `LocalSet` (the `#[tokio::test]` runtime is current-thread).
        tokio::task::LocalSet::new()
            .run_until(async {
                let mut handles = vec![];

                // Spawn 8 concurrent tasks from the same IP, limit is 5.
                for _ in 0..8 {
                    let layer = RateLimiterLayer::new(store.clone(), config);
                    let app = Router::new()
                        .route("/ping", get(|| async { "pong" }))
                        .layer(layer);
                    handles.push(tokio::task::spawn_local(async move {
                        TestServer::new(app)
                            .expect("test server should start")
                            .get("/ping")
                            .await
                    }));
                }

                let mut allowed_count = 0;
                let mut blocked_count = 0;

                for handle in handles {
                    let resp = handle.await.expect("task should complete");
                    if resp.status_code() == StatusCode::TOO_MANY_REQUESTS {
                        blocked_count += 1;
                    } else {
                        allowed_count += 1;
                    }
                }

                // With limit of 5, exactly 5 should pass and 3 should be blocked.
                assert_eq!(allowed_count, 5, "exactly 5 concurrent requests should be allowed");
                assert_eq!(blocked_count, 3, "exactly 3 concurrent requests should be blocked");
            })
            .await;
    }

    #[tokio::test]
    async fn test_rate_limit_resets_after_window_expires() {
        let config = RateLimitConfig {
            max_requests: 2,
            window: Duration::from_millis(100),
        };
        let store = new_store();
        let layer = RateLimiterLayer::new(store, config);
        let app = Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(layer);
        let server = TestServer::new(app).expect("test server should start");

        // Consume the limit within the window.
        server.get("/ping").await;
        server.get("/ping").await;

        // Third request should be blocked.
        let resp = server.get("/ping").await;
        assert_eq!(resp.status_code(), StatusCode::TOO_MANY_REQUESTS);

        // Wait for the window to expire.
        tokio::time::sleep(Duration::from_millis(150)).await;

        // After the window expires, requests should be allowed again.
        let resp = server.get("/ping").await;
        assert_ne!(
            resp.status_code(),
            StatusCode::TOO_MANY_REQUESTS,
            "request after window expires should be allowed"
        );
    }

    #[test]
    fn test_try_check_and_record_returns_err_when_lock_poisoned() {
        let store = new_store();
        let store_clone = store.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = store_clone.0.lock().unwrap();
            panic!("simulate panic while holding rate limiter mutex");
        }));

        let err = store
            .try_check_and_record(
                "127.0.0.1".to_string(),
                Instant::now(),
                Duration::from_secs(60),
                10,
            )
            .expect_err("poisoned lock should return typed error instead of panicking");
        assert_eq!(err, RateLimitLockError);
    }

    #[tokio::test]
    async fn test_middleware_returns_503_when_lock_poisoned() {
        let store = new_store();
        let store_clone = store.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = store_clone.0.lock().unwrap();
            panic!("simulate panic while holding rate limiter mutex");
        }));

        let layer = RateLimiterLayer::new(store, RateLimitConfig::default());
        let app = Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(layer);
        let server = TestServer::new(app).expect("test server should start");

        let resp = server.get("/ping").await;
        assert_eq!(resp.status_code(), StatusCode::SERVICE_UNAVAILABLE);
    }

    // ── Boundary tests for usize→u64 cast (#1207) ────────────────────────────

    /// A `max` of zero would block every request; with the guarded cast the
    /// bucket still behaves predictably (count 0 >= max 0 → blocked).
    #[test]
    fn test_bucket_max_zero_blocks_immediately() {
        let t0 = Instant::now();
        let (allowed, _, _) = Bucket::new().check_and_record(t0, Duration::from_secs(60), 0);
        assert!(!allowed, "max=0 must block every request");
    }

    /// A large `max` matching `u64::MAX` must not overflow; the first request
    /// should be allowed.
    #[test]
    fn test_bucket_max_u64_max_allows_first_request() {
        let t0 = Instant::now();
        let (allowed, remaining, _) =
            Bucket::new().check_and_record(t0, Duration::from_secs(60), u64::MAX);
        assert!(allowed, "first request must be allowed when max=u64::MAX");
        assert_eq!(remaining, u64::MAX - 1);
    }

    /// At the exact boundary (len == max after adding) the next request is
    /// blocked and `remaining` is 0.
    #[test]
    fn test_bucket_at_exact_boundary_blocks_next_request() {
        let t0 = Instant::now();
        let mut bucket = Bucket::new();
        for _ in 0..5 {
            bucket.check_and_record(t0, Duration::from_secs(60), 5);
        }
        let (allowed, remaining, _) =
            bucket.check_and_record(t0, Duration::from_secs(60), 5);
        assert!(!allowed, "request at len==max must be blocked");
        assert_eq!(remaining, 0);
    }
}
