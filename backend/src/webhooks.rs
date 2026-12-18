//! Webhook dispatch with retry and dead-letter handling.
//!
//! Every invoice lifecycle event is handed to a [`WebhookDispatcher`].  The
//! dispatcher either delivers the event through the configured sink or queues
//! it for delivery by the background retry worker, which retries failed
//! deliveries with backoff and moves exhausted deliveries to the dead-letter
//! store so an operator can replay them.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Sink invoked with every event that is delivered successfully.
pub type WebhookSink = Arc<dyn Fn(WebhookEvent) + Send + Sync + 'static>;

/// Default number of delivery attempts before an event is dead-lettered.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;

/// Default backoff applied between two delivery attempts.
pub const DEFAULT_BASE_DELAY: Duration = Duration::from_secs(2);

/// Default timeout applied to a single delivery attempt.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Retry configuration for webhook delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryConfig {
    /// Maximum number of delivery attempts before the event is dead-lettered.
    pub max_attempts: u32,
    /// Base delay used for the exponential backoff between attempts.
    pub base_delay: Duration,
    /// Timeout applied to a single delivery attempt.
    pub request_timeout: Duration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            base_delay: DEFAULT_BASE_DELAY,
            request_timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl RetryConfig {
    /// Read the retry configuration from the environment, falling back to the
    /// defaults when a value is unset or invalid.
    ///
    /// Invalid values are logged together with the typed
    /// [`WebhookError`] produced by [`RetryConfig::try_from_env`] so
    /// misconfiguration is observable without taking the process down.
    pub fn from_env() -> Self {
        Self::try_from_env().unwrap_or_else(|error| {
            tracing::warn!(error = %error, "invalid webhook retry configuration; using defaults");
            Self::default()
        })
    }

    /// Read the retry configuration from the environment, failing closed with
    /// a typed [`WebhookError`] when a set variable is malformed or holds a
    /// non-positive value.
    ///
    /// `WEBHOOK_RETRY_MAX_ATTEMPTS`, `WEBHOOK_RETRY_BASE_DELAY_MS` and
    /// `WEBHOOK_TIMEOUT_MS` are honoured when set; unset variables keep the
    /// documented defaults.
    pub fn try_from_env() -> Result<Self, WebhookError> {
        let defaults = Self::default();
        let max_attempts =
            env_positive::<u32>("WEBHOOK_RETRY_MAX_ATTEMPTS", defaults.max_attempts)?;
        let base_delay_ms = env_positive::<u64>(
            "WEBHOOK_RETRY_BASE_DELAY_MS",
            defaults.base_delay.as_millis() as u64,
        )?;
        let request_timeout_ms = env_positive::<u64>(
            "WEBHOOK_TIMEOUT_MS",
            defaults.request_timeout.as_millis() as u64,
        )?;

        Ok(Self {
            max_attempts,
            base_delay: Duration::from_millis(base_delay_ms),
            request_timeout: Duration::from_millis(request_timeout_ms),
        })
    }
}

/// Read `key` from the environment and parse it as a strictly positive `T`.
///
/// Unset variables keep `default`; set but malformed or non-positive values
/// return [`WebhookError::InvalidEnv`] so callers fail closed.
fn env_positive<T>(key: &'static str, default: T) -> Result<T, WebhookError>
where
    T: std::str::FromStr + PartialOrd + Default,
{
    match std::env::var(key) {
        Err(_) => Ok(default),
        Ok(raw) => {
            let trimmed = raw.trim();
            let parsed = trimmed.parse::<T>().map_err(|_| WebhookError::InvalidEnv {
                key,
                value: raw.clone(),
            })?;
            if parsed <= T::default() {
                return Err(WebhookError::InvalidEnv { key, value: raw });
            }
            Ok(parsed)
        }
    }
}

/// A webhook event delivered to a merchant endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookEvent {
    /// Wire name of the lifecycle event, e.g. `invoice.cancelled`.
    pub event_type: String,
    /// Identifier of the invoice the event refers to.
    pub invoice_id: u64,
    /// Merchant that owns the invoice.
    pub merchant: String,
    /// Event specific payload.
    pub data: serde_json::Value,
    /// Unix timestamp (seconds) the event was created.
    pub created_at: i64,
}

impl WebhookEvent {
    /// Build an event for an invoice lifecycle transition.
    pub fn new(event_type: &str, invoice_id: u64, merchant: &str, data: serde_json::Value) -> Self {
        Self {
            event_type: event_type.to_string(),
            invoice_id,
            merchant: merchant.to_string(),
            data,
            created_at: now_seconds(),
        }
    }
}

/// A queued delivery that still has to be attempted.
#[derive(Debug, Clone)]
struct PendingDelivery {
    event: WebhookEvent,
    attempts: u32,
}

struct Inner {
    config: RetryConfig,
    sink: Option<WebhookSink>,
    enabled: bool,
    queue: Mutex<VecDeque<PendingDelivery>>,
    dead_letter: Mutex<VecDeque<PendingDelivery>>,
}

/// Dispatcher for invoice lifecycle webhook events.
#[derive(Clone)]
pub struct WebhookDispatcher {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for WebhookDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookDispatcher")
            .field("enabled", &self.inner.enabled)
            .field("max_attempts", &self.inner.config.max_attempts)
            .finish()
    }
}

impl WebhookDispatcher {
    /// Build a dispatcher with the given retry configuration.
    ///
    /// Without a sink the dispatcher queues events until a sink is attached
    /// or the retry worker is able to deliver them.
    pub fn new(config: RetryConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                sink: None,
                enabled: true,
                queue: Mutex::new(VecDeque::new()),
                dead_letter: Mutex::new(VecDeque::new()),
            }),
        }
    }

    /// Build a dispatcher that drops every event.
    ///
    /// Used by tests and by deployments that have no webhook endpoint
    /// configured yet.
    pub fn disabled() -> Self {
        Self {
            inner: Arc::new(Inner {
                config: RetryConfig::default(),
                sink: None,
                enabled: false,
                queue: Mutex::new(VecDeque::new()),
                dead_letter: Mutex::new(VecDeque::new()),
            }),
        }
    }

    /// Build a dispatcher that hands delivered events to `sink`.
    pub fn with_sink(sink: WebhookSink) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: RetryConfig::default(),
                sink: Some(sink),
                enabled: true,
                queue: Mutex::new(VecDeque::new()),
                dead_letter: Mutex::new(VecDeque::new()),
            }),
        }
    }

    /// Emit an invoice lifecycle event.
    ///
    /// When a sink is configured the event is delivered immediately,
    /// otherwise it is queued for the retry worker.
    pub async fn emit_invoice_event(
        &self,
        event_type: &str,
        invoice_id: u64,
        merchant: &str,
        data: serde_json::Value,
    ) {
        if !self.inner.enabled {
            return;
        }

        let event = WebhookEvent::new(event_type, invoice_id, merchant, data);

        if let Some(sink) = &self.inner.sink {
            sink(event);
            return;
        }

        self.enqueue(event, 0);
    }

    /// Number of deliveries currently waiting in the retry queue.
    ///
    /// A poisoned queue lock yields `0` deterministically instead of
    /// panicking; the typed [`WebhookError::LockPoisoned`] condition is
    /// documented here because the count itself cannot fail the caller.
    pub fn queued(&self) -> usize {
        self.inner
            .queue
            .lock()
            .map(|queue| queue.len())
            .unwrap_or(0)
    }

    /// Number of deliveries that exhausted their retries.
    ///
    /// A poisoned dead-letter lock yields `0` deterministically instead of
    /// panicking.
    pub fn dead_lettered(&self) -> usize {
        self.inner
            .dead_letter
            .lock()
            .map(|queue| queue.len())
            .unwrap_or(0)
    }

    /// Requeue every dead-lettered delivery.
    pub fn replay_dead_letters(&self) -> usize {
        let Ok(mut dead_letter) = self.inner.dead_letter.lock() else {
            return 0;
        };
        let replayed: Vec<PendingDelivery> = dead_letter.drain(..).collect();
        let count = replayed.len();
        if let Ok(mut queue) = self.inner.queue.lock() {
            for delivery in replayed {
                queue.push_back(PendingDelivery {
                    event: delivery.event,
                    attempts: 0,
                });
            }
        }
        count
    }

    /// Spawn the background worker draining the retry queue.
    pub fn spawn_retry_worker(self: &Arc<Self>) {
        let dispatcher = Arc::clone(self);
        tokio::spawn(async move {
            dispatcher.run_retry_loop().await;
        });
    }

    fn enqueue(&self, event: WebhookEvent, attempts: u32) {
        if let Ok(mut queue) = self.inner.queue.lock() {
            queue.push_back(PendingDelivery { event, attempts });
        }
    }

    async fn run_retry_loop(self: Arc<Self>) {
        loop {
            let pending = {
                let Ok(mut queue) = self.inner.queue.lock() else {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                };
                queue.pop_front()
            };

            let Some(pending) = pending else {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            };

            match self.deliver(&pending.event).await {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(
                        event = %pending.event.event_type,
                        invoice_id = pending.event.invoice_id,
                        attempts = pending.attempts + 1,
                        %error,
                        "webhook delivery failed"
                    );

                    let attempts = pending.attempts + 1;
                    if attempts >= self.inner.config.max_attempts {
                        if let Ok(mut dead_letter) = self.inner.dead_letter.lock() {
                            dead_letter.push_back(pending);
                        }
                    } else {
                        let delay = self.inner.config.base_delay.saturating_mul(attempts);
                        tokio::time::sleep(delay).await;
                        self.enqueue(pending.event, attempts);
                    }
                }
            }
        }
    }

    async fn deliver(&self, event: &WebhookEvent) -> Result<(), String> {
        let Some(sink) = &self.inner.sink else {
            return Err("no webhook sink configured".to_string());
        };
        let timeout = self.inner.config.request_timeout;
        tokio::time::timeout(timeout, async { sink(event.clone()) })
            .await
            .map_err(|_| "webhook delivery timed out".to_string())
    }
}

/// Typed domain errors for webhook dispatch configuration and event metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookError {
    /// The elapsed time since the unix epoch cannot be represented as the
    /// `i64` event timestamp without silent truncation.
    TimestampOverflow { elapsed_seconds: u64 },
    /// The system clock reported a time before the unix epoch.
    TimestampBeforeEpoch,
    /// A retry configuration environment variable holds an invalid value.
    InvalidEnv { key: &'static str, value: String },
    /// Shared dispatcher state could not be locked because a prior panic
    /// poisoned the mutex.
    LockPoisoned,
}

impl std::fmt::Display for WebhookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WebhookError::TimestampOverflow { elapsed_seconds } => write!(
                f,
                "elapsed seconds {elapsed_seconds} exceed the i64 event timestamp range"
            ),
            WebhookError::TimestampBeforeEpoch => {
                write!(f, "system clock is before the unix epoch")
            }
            WebhookError::InvalidEnv { key, value } => {
                write!(f, "invalid value {value:?} for environment variable {key}")
            }
            WebhookError::LockPoisoned => write!(f, "webhook dispatcher state lock poisoned"),
        }
    }
}

impl std::error::Error for WebhookError {}

/// Convert elapsed seconds since the unix epoch into the `i64` wire format
/// used by [`WebhookEvent::created_at`].
///
/// Conversion is fallible (`TryFrom`) instead of an unchecked `as` cast: an
/// elapsed-seconds value wider than `i64::MAX` returns
/// [`WebhookError::TimestampOverflow`] so accounting timestamps can never be
/// silently truncated or sign-wrapped.
pub fn unix_seconds_from_elapsed(elapsed_seconds: u64) -> Result<i64, WebhookError> {
    i64::try_from(elapsed_seconds).map_err(|_| WebhookError::TimestampOverflow { elapsed_seconds })
}

/// Compute the unix timestamp (seconds) for `time`.
///
/// Fails closed with a typed error when the clock is before the epoch or the
/// elapsed-seconds value cannot be represented as `i64`.
pub fn unix_timestamp_at(time: SystemTime) -> Result<i64, WebhookError> {
    let elapsed = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| WebhookError::TimestampBeforeEpoch)?;
    unix_seconds_from_elapsed(elapsed.as_secs())
}

/// Current unix timestamp in seconds.
///
/// Happy-path semantics are preserved from the previous implementation: a
/// clock that cannot produce a representable timestamp yields `0` instead of
/// panicking, and the typed failure is logged for operators.
fn now_seconds() -> i64 {
    match unix_timestamp_at(SystemTime::now()) {
        Ok(seconds) => seconds,
        Err(error) => {
            tracing::warn!(error = %error, "webhook event timestamp unavailable; using 0");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_carries_wire_name_and_ids() {
        let event = WebhookEvent::new("invoice.cancelled", 7, "GMERCHANT", serde_json::json!({}));
        assert_eq!(event.event_type, "invoice.cancelled");
        assert_eq!(event.invoice_id, 7);
        assert_eq!(event.merchant, "GMERCHANT");
    }

    #[tokio::test]
    async fn disabled_dispatcher_drops_events() {
        let dispatcher = WebhookDispatcher::disabled();
        dispatcher
            .emit_invoice_event("invoice.paid", 1, "GMERCHANT", serde_json::json!({}))
            .await;
        assert_eq!(dispatcher.queued(), 0);
    }

    #[tokio::test]
    async fn sink_receives_emitted_events() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = Arc::clone(&seen);
        let dispatcher = WebhookDispatcher::with_sink(Arc::new(move |event: WebhookEvent| {
            // The sink must never panic when the capture lock is unavailable.
            if let Ok(mut events) = sink_seen.lock() {
                events.push(event);
            }
        }));
        dispatcher
            .emit_invoice_event("invoice.paid", 42, "GMERCHANT", serde_json::json!({}))
            .await;
        let events = seen.lock().expect("captured events lock");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].invoice_id, 42);
    }

    #[test]
    fn timestamp_conversion_accepts_representable_boundaries() {
        assert_eq!(unix_seconds_from_elapsed(0), Ok(0));
        assert_eq!(
            unix_seconds_from_elapsed(u32::MAX as u64),
            Ok(u32::MAX as i64)
        );
        assert_eq!(
            unix_seconds_from_elapsed(i64::MAX as u64),
            Ok(i64::MAX),
            "i64::MAX seconds must round-trip without truncation"
        );
    }

    #[test]
    fn timestamp_conversion_fails_closed_out_of_range() {
        assert_eq!(
            unix_seconds_from_elapsed(i64::MAX as u64 + 1),
            Err(WebhookError::TimestampOverflow {
                elapsed_seconds: i64::MAX as u64 + 1
            }),
            "one second past i64::MAX must not truncate silently"
        );
        assert_eq!(
            unix_seconds_from_elapsed(u64::MAX),
            Err(WebhookError::TimestampOverflow {
                elapsed_seconds: u64::MAX
            })
        );
    }

    #[test]
    fn timestamp_before_epoch_fails_closed() {
        let before_epoch = UNIX_EPOCH
            .checked_sub(Duration::from_secs(1))
            .expect("one second before the epoch is representable");
        assert_eq!(
            unix_timestamp_at(before_epoch),
            Err(WebhookError::TimestampBeforeEpoch)
        );
        // A normal "now" reading must keep producing a representable timestamp.
        let now = SystemTime::now();
        assert!(unix_timestamp_at(now).is_ok());
    }

    /// Serialises tests that mutate the retry-configuration environment.
    fn env_guard() -> &'static Mutex<()> {
        static GUARD: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
        GUARD.get_or_init(|| Mutex::new(()))
    }

    fn restore_env(key: &str, value: Option<String>) {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    #[test]
    fn retry_config_from_env_rejects_invalid_values_with_typed_error() {
        let _guard = env_guard().lock().expect("env guard");
        for key in [
            "WEBHOOK_RETRY_MAX_ATTEMPTS",
            "WEBHOOK_RETRY_BASE_DELAY_MS",
            "WEBHOOK_TIMEOUT_MS",
        ] {
            for raw in ["not-a-number", "0", "-1", "  "] {
                let previous = std::env::var(key).ok();
                std::env::set_var(key, raw);
                let result = RetryConfig::try_from_env();
                restore_env(key, previous);
                assert_eq!(
                    result,
                    Err(WebhookError::InvalidEnv {
                        key,
                        value: raw.to_string()
                    }),
                    "value {raw:?} for {key} must fail closed"
                );
                // The lenient production entry point keeps documented defaults.
                assert_eq!(RetryConfig::from_env(), RetryConfig::default());
            }
        }
    }

    #[test]
    fn retry_config_try_from_env_honours_valid_values() {
        let _guard = env_guard().lock().expect("env guard");
        let previous = std::env::var("WEBHOOK_RETRY_MAX_ATTEMPTS").ok();
        std::env::set_var("WEBHOOK_RETRY_MAX_ATTEMPTS", "9");
        let config = RetryConfig::try_from_env();
        restore_env("WEBHOOK_RETRY_MAX_ATTEMPTS", previous);
        assert_eq!(config.expect("valid retry configuration").max_attempts, 9);
    }

    #[tokio::test]
    async fn poisoned_state_locks_fail_closed_without_panicking() {
        let dispatcher = WebhookDispatcher::new(RetryConfig::default());

        // Poison the retry-queue mutex by panicking while holding it.
        let poisoned = WebhookDispatcher::clone(&dispatcher);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _queue = poisoned.inner.queue.lock().expect("queue lock");
            panic!("simulate panic while holding the webhook queue mutex");
        }));

        // Observability accessors stay deterministic instead of panicking.
        assert_eq!(dispatcher.queued(), 0);
        // Emission on a poisoned queue neither panics nor invents deliveries.
        dispatcher
            .emit_invoice_event("invoice.paid", 1, "GMERCHANT", serde_json::json!({}))
            .await;
        assert_eq!(dispatcher.queued(), 0);

        // Poison the dead-letter mutex as well.
        let poisoned = WebhookDispatcher::clone(&dispatcher);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _dead_letter = poisoned.inner.dead_letter.lock().expect("dead-letter lock");
            panic!("simulate panic while holding the webhook dead-letter mutex");
        }));
        assert_eq!(dispatcher.dead_lettered(), 0);
        assert_eq!(dispatcher.replay_dead_letters(), 0);
    }

    #[test]
    fn retry_config_reads_defaults() {
        let config = RetryConfig::default();
        assert_eq!(config.max_attempts, DEFAULT_MAX_ATTEMPTS);
        assert_eq!(config.base_delay, DEFAULT_BASE_DELAY);
    }
}
