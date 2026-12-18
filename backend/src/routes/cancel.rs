//! Invoice cancellation HTTP route handler (`POST /invoices/{id}/cancel`).
//!
//! # Authorization & Preconditions
//! - Callers must submit a valid 56-character Stellar public key (`G...` base32)
//!   identifying the invoice merchant and a non-empty base64-encoded signed XDR
//!   envelope (`<= 20,000` bytes).
//! - An optional `Idempotency-Key` header deduplicates retries for the same
//!   `(route, invoice_id, key)` tuple; reusing a key with a different payload
//!   returns `422 Unprocessable Entity`.
//!
//! # State Invariants & Error Semantics
//! - `200 OK`: Invoice cancelled on-chain and cached for idempotent replay.
//! - `403 Forbidden`: Authenticated merchant does not own the invoice.
//! - `404 Not Found`: Invoice ID does not exist.
//! - `422 Unprocessable Entity`: Invalid merchant key, malformed XDR, or
//!   idempotency key payload mismatch.
//! - `500 Internal Server Error`: Upstream Soroban RPC or persistence error.
//!
//! # Sequence Overview
//! 1. Validate `merchant` key format and `signed_xdr` base64/size bounds.
//! 2. Check `Idempotency-Key` cache and verify payload hash equality.
//! 3. Submit cancellation via `AppState::client` and record audit/webhook events.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use crate::extractors::ValidatedBody;
use crate::idempotency::IdempotencyStore;
use crate::types::{CancelRequest, ErrorResponse};
use crate::AppState;

/// Validate that `key` is a Stellar StrKey public key (`G`-prefixed, 56 chars,
/// uppercase RFC 4648 base32 alphabet `A-Z`, `2-7`).
///
/// # Errors
/// Returns `Err(String)` when the prefix, length, or character set is invalid.
fn validate_stellar_pubkey(key: &str) -> Result<(), String> {
    if !key.starts_with('G') || key.len() != 56 {
        return Err("Invalid Stellar public key format".to_string());
    }

    // Check if it contains only valid base32 characters
    if !key
        .chars()
        .skip(1)
        .all(|c| matches!(c, 'A'..='Z' | '2'..='7'))
    {
        return Err("Invalid Stellar public key characters".to_string());
    }

    Ok(())
}

/// Validate a base64-encoded signed Stellar transaction XDR envelope.
///
/// # Preconditions & Errors
/// - Must not be empty after trimming whitespace.
/// - Must decode cleanly as standard base64.
/// - Must not exceed `20_000` characters to guard against oversized payloads.
fn validate_signed_xdr(xdr: &str) -> Result<(), String> {
    let trimmed = xdr.trim();
    if trimmed.is_empty() {
        return Err("Signed XDR must not be empty".to_string());
    }

    // Reject oversized payloads before decoding so the size bound is the
    // first, fail-closed check an attacker-controlled input hits.
    if trimmed.len() > 20_000 {
        return Err("Signed XDR exceeds maximum size".to_string());
    }

    // XDR is base64 encoded; validate it decodes cleanly.
    if BASE64.decode(trimmed).is_err() {
        return Err("Signed XDR must be valid base64".to_string());
    }

    Ok(())
}

/// Cancel an unpaid invoice on-chain (`POST /invoices/{id}/cancel`).
///
/// # Arguments
/// - `state`: Shared [`AppState`] containing the Soroban client and idempotency store.
/// - `id`: Target numeric invoice identifier from the URL path.
/// - `headers`: Request headers; honours optional `Idempotency-Key`.
/// - `body`: Validated [`CancelRequest`] containing `merchant` and `signed_xdr`.
///
/// # Authorization & Errors
/// Validates merchant key format and signed XDR before touching the Soroban
/// client. Returns `422` on validation or idempotency mismatch, `403` when the
/// merchant is unauthorized, `404` when the invoice is missing, and `500` on
/// unexpected upstream failures.
#[utoipa::path(
    post,
    path = "/invoices/{id}/cancel",
    params(
        ("id" = u64, Path, description = "Invoice ID")
    ),
    request_body = CancelRequest,
    responses(
        (status = 200, description = "Invoice cancelled", body = serde_json::Value),
        (status = 403, description = "Merchant not authorized", body = ErrorResponse),
        (status = 404, description = "Invoice not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "cancel"
)]
pub async fn cancel_invoice(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
    ValidatedBody(body): ValidatedBody<CancelRequest>,
) -> impl IntoResponse {
    // Issue #1: Validate merchant public key format
    if let Err(e) = validate_stellar_pubkey(&body.merchant) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: format!("Invalid merchant key: {}", e),
                code: Some(422),
            }),
        )
            .into_response();
    }

    // Issue #1: Validate signed XDR format (must be base64, reasonable size)
    if let Err(e) = validate_signed_xdr(&body.signed_xdr) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: format!("Invalid signed XDR: {}", e),
                code: Some(422),
            }),
        )
            .into_response();
    }

    // ── Idempotency check ────────────────────────────────────────────────────
    let idem_key = headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let body_json_obj = serde_json::json!({
        "merchant": body.merchant,
        "signed_xdr": body.signed_xdr,
    });

    if let Some(ref key) = idem_key {
        let store_key = IdempotencyStore::make_key("cancel", id, key);
        let payload_hash = IdempotencyStore::hash_payload(&body_json_obj);
        match state.idempotency.get(&store_key, &payload_hash) {
            Ok(Some(cached)) => {
                let status = StatusCode::from_u16(cached.status).unwrap_or(StatusCode::OK);
                return (status, Json(cached.body)).into_response();
            }
            Err(err) => {
                // Idempotency violation: same key used with different payload
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(ErrorResponse {
                        error: err,
                        code: Some(422),
                    }),
                )
                    .into_response();
            }
            Ok(None) => {} // Key not found or expired, proceed with processing
        }
    }

    // ── Process the cancellation ─────────────────────────────────────────────
    let result = state
        .client
        .cancel_invoice(id, &body.merchant, &body.signed_xdr)
        .await;

    let (status, response_body) = match result {
        Ok(resp) => {
            // Emit the invoice.cancelled lifecycle webhook event.
            state
                .webhooks
                .emit_invoice_event(
                    "invoice.cancelled",
                    id,
                    &body.merchant,
                    serde_json::json!(resp),
                )
                .await;
            (StatusCode::OK, serde_json::json!(resp))
        }
        Err(e) if e.to_string().contains("UNAUTHORIZED") => (
            StatusCode::FORBIDDEN,
            serde_json::json!(ErrorResponse {
                error: "Only the invoice merchant is authorised to cancel this invoice".to_string(),
                code: Some(403),
            }),
        ),
        Err(e) if e.to_string().contains("NOT_FOUND") => (
            StatusCode::NOT_FOUND,
            serde_json::json!(ErrorResponse {
                error: format!("Invoice {} not found", id),
                code: Some(404),
            }),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!(ErrorResponse {
                error: e.to_string(),
                code: Some(500),
            }),
        ),
    };

    // ── Cache the result ─────────────────────────────────────────────────────
    if let Some(ref key) = idem_key {
        let store_key = IdempotencyStore::make_key("cancel", id, key);
        let payload_hash = IdempotencyStore::hash_payload(&body_json_obj);
        state.idempotency.insert(
            store_key,
            status.as_u16(),
            response_body.clone(),
            payload_hash,
        );
    }

    (status, Json(response_body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::invoices::get_invoice;
    use crate::routes::pay::pay_invoice;
    use crate::soroban::SorobanClient;
    use axum::{
        routing::{get, post},
        Router,
    };
    use axum_test::TestServer;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    /// Typed failure surfaced when the mock Soroban RPC listener cannot start.
    ///
    /// The bind/local-address steps are propagated as typed variants instead
    /// of infallible `unwrap()` calls that would panic the test harness, and
    /// serve failures inside the spawned task are logged rather than unwrapped.
    #[derive(Debug)]
    enum RpcServerError {
        /// The mock RPC listener could not bind the requested address.
        Bind(std::io::Error),
        /// The bound listener's local address could not be resolved.
        LocalAddr(std::io::Error),
    }

    impl std::fmt::Display for RpcServerError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                RpcServerError::Bind(err) => write!(f, "failed to bind mock RPC listener: {err}"),
                RpcServerError::LocalAddr(err) => {
                    write!(f, "failed to resolve mock RPC listener address: {err}")
                }
            }
        }
    }

    impl std::error::Error for RpcServerError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                RpcServerError::Bind(err) | RpcServerError::LocalAddr(err) => Some(err),
            }
        }
    }

    fn make_app() -> Router {
        let state = AppState::with_client(Arc::new(SorobanClient::new(
            "http://127.0.0.1:19999/soroban/rpc".to_string(),
            "CONTRACT_ID".to_string(),
            "https://horizon.stellar.org".to_string(),
        )));
        Router::new()
            .route("/invoices/:id", get(get_invoice))
            .route("/invoices/:id/pay", post(pay_invoice))
            .route("/invoices/:id/cancel", post(cancel_invoice))
            .with_state(state)
    }

    const MERCHANT: &str = "GMERCHANT22222222222222222222222222222222222222222222222";
    const PAYER: &str = "GPAYER22222222222222222222222222222222222222222222222222";

    /// Mock Soroban RPC returning a single Pending invoice owned by `MERCHANT`
    /// and a success response for `sendTransaction`, bound to `addr`.
    async fn spawn_mock_rpc_at(addr: &str) -> Result<SocketAddr, RpcServerError> {
        use serde_json::json;

        let app = Router::new().route(
            "/soroban/rpc",
            post(
                |axum::Json(payload): axum::Json<serde_json::Value>| async move {
                    let method = payload
                        .get("method")
                        .and_then(|m| m.as_str())
                        .unwrap_or_default();
                    let body = match method {
                        "simulateTransaction" => json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": {
                                "map": [
                                    {"key": "id", "val": 1u64},
                                    {"key": "merchant", "val": MERCHANT},
                                    {"key": "payer", "val": PAYER},
                                    {"key": "status", "val": 0u32},
                                    {"key": "amount_usdc", "val": 100u64},
                                    {"key": "gross_usdc", "val": 100u64},
                                ]
                            }
                        }),
                        "sendTransaction" => json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "result": { "hash": "txhash123" }
                        }),
                        _ => json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "error": { "code": -32601, "message": "method not found" }
                        }),
                    };
                    axum::Json(body)
                },
            ),
        );

        let listener = TcpListener::bind(addr)
            .await
            .map_err(RpcServerError::Bind)?;
        let bound = listener.local_addr().map_err(RpcServerError::LocalAddr)?;
        tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, app).await {
                tracing::error!(error = %err, "mock RPC server stopped serving");
            }
        });
        Ok(bound)
    }

    /// Start the mock RPC on an ephemeral loopback port.
    async fn spawn_mock_rpc() -> Result<SocketAddr, RpcServerError> {
        spawn_mock_rpc_at("127.0.0.1:0").await
    }

    fn make_state(rpc_addr: &str) -> AppState {
        AppState::with_client(Arc::new(SorobanClient::new(
            rpc_addr.to_string(),
            "CONTRACT_ID".to_string(),
            rpc_addr.to_string(),
        )))
    }

    fn cancel_app(state: AppState) -> Router {
        Router::new()
            .route("/invoices/:id/cancel", post(cancel_invoice))
            .with_state(state)
    }

    // ── Validator unit coverage (happy path and guarded failure branches) ──

    #[test]
    fn validate_stellar_pubkey_accepts_well_formed_key() {
        assert_eq!(validate_stellar_pubkey(MERCHANT), Ok(()));
        assert_eq!(validate_stellar_pubkey(PAYER), Ok(()));
    }

    #[test]
    fn validate_stellar_pubkey_rejects_malformed_keys() {
        // Wrong prefix.
        assert_eq!(
            validate_stellar_pubkey(&format!("S{}", &MERCHANT[1..])),
            Err("Invalid Stellar public key format".to_string())
        );
        // Wrong length (too short and too long).
        assert_eq!(
            validate_stellar_pubkey("GSHORT"),
            Err("Invalid Stellar public key format".to_string())
        );
        let padded = format!("{MERCHANT}2");
        assert_eq!(
            validate_stellar_pubkey(&padded),
            Err("Invalid Stellar public key format".to_string())
        );
        // Correct shape but characters outside the Stellar base32 alphabet.
        let mut invalid_chars = MERCHANT.to_string();
        invalid_chars.replace_range(8..9, "1");
        assert_eq!(
            validate_stellar_pubkey(&invalid_chars),
            Err("Invalid Stellar public key characters".to_string())
        );
        let mut lowercase = MERCHANT.to_string();
        lowercase.replace_range(8..9, "a");
        assert_eq!(
            validate_stellar_pubkey(&lowercase),
            Err("Invalid Stellar public key characters".to_string())
        );
    }

    #[test]
    fn validate_signed_xdr_accepts_bounded_base64() {
        assert_eq!(validate_signed_xdr("AAAA"), Ok(()));
        assert_eq!(validate_signed_xdr("  VGhpcyBpcyBhIHRlc3Q=  "), Ok(()));
        // Boundary: exactly the 20 000-character cap is accepted (kept a
        // multiple of four so it remains valid unpadded base64).
        let boundary = "AAAA".repeat(5_000);
        assert_eq!(boundary.len(), 20_000);
        assert_eq!(validate_signed_xdr(&boundary), Ok(()));
    }

    #[test]
    fn validate_signed_xdr_rejects_empty_invalid_and_oversized_values() {
        // Empty and whitespace-only input.
        for empty in ["", "   ", "\t\n"] {
            assert_eq!(
                validate_signed_xdr(empty),
                Err("Signed XDR must not be empty".to_string())
            );
        }
        // Not base64.
        assert_eq!(
            validate_signed_xdr("!!!not-base64!!!"),
            Err("Signed XDR must be valid base64".to_string())
        );
        // Oversized payloads must be rejected before any decoding work, so the
        // bounds check fails closed even for well-formed base64.
        let oversized = "AAAA".repeat(5_001);
        assert_eq!(
            validate_signed_xdr(&oversized),
            Err("Signed XDR exceeds maximum size".to_string())
        );
    }

    // ── Route handler tests ────────────────────────────────────────────────

    #[tokio::test]
    async fn test_cancel_invoice_missing_body_returns_4xx() -> Result<(), Box<dyn std::error::Error>>
    {
        let server = TestServer::new(make_app()).map_err(|e| e.to_string())?;

        // No JSON body → 415 Unsupported Media Type (no Content-Type header)
        // or 422 Unprocessable Entity (JSON Content-Type but invalid body).
        let resp = server.post("/invoices/1/cancel").await;
        assert!(
            resp.status_code() == StatusCode::UNPROCESSABLE_ENTITY
                || resp.status_code() == StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected 415 or 422, got {}",
            resp.status_code()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_cancel_invoice_malformed_body_returns_422(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let server = TestServer::new(make_app()).map_err(|e| e.to_string())?;

        // Malformed (non-JSON) body → 422 Unprocessable Entity.
        let resp = server
            .post("/invoices/1/cancel")
            .content_type("application/json")
            .bytes(axum::body::Bytes::from_static(b"not-valid-json{{"))
            .await;
        assert_eq!(resp.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
        Ok(())
    }

    #[tokio::test]
    async fn test_cancel_invoice_rejects_invalid_merchant_key(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let rpc_addr = spawn_mock_rpc().await?;
        let server = TestServer::new(cancel_app(make_state(&format!(
            "http://{rpc_addr}/soroban/rpc"
        ))))
        .map_err(|e| e.to_string())?;

        // Malformed merchant key fails validation before any RPC call.
        let resp = server
            .post("/invoices/1/cancel")
            .json(&serde_json::json!({
                "merchant": "not-a-key",
                "signed_xdr": "AAAA"
            }))
            .await;
        assert_eq!(resp.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: serde_json::Value = resp.json();
        assert!(body["error"]
            .as_str()
            .expect("error field must be a string")
            .contains("Invalid merchant key"));
        Ok(())
    }

    #[tokio::test]
    async fn test_cancel_invoice_rejects_invalid_signed_xdr(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let rpc_addr = spawn_mock_rpc().await?;
        let server = TestServer::new(cancel_app(make_state(&format!(
            "http://{rpc_addr}/soroban/rpc"
        ))))
        .map_err(|e| e.to_string())?;

        let resp = server
            .post("/invoices/1/cancel")
            .json(&serde_json::json!({
                "merchant": MERCHANT,
                "signed_xdr": "!!!not-base64!!!"
            }))
            .await;
        assert_eq!(resp.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
        let body: serde_json::Value = resp.json();
        assert!(body["error"]
            .as_str()
            .expect("error field must be a string")
            .contains("Invalid signed XDR"));
        Ok(())
    }

    #[tokio::test]
    async fn test_cancel_invoice_unreachable_rpc_returns_error(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let server = TestServer::new(make_app()).map_err(|e| e.to_string())?;

        let resp = server
            .post("/invoices/1/cancel")
            .json(&serde_json::json!({
                "merchant": MERCHANT,
            }))
            .await;
        assert!(
            resp.status_code() == StatusCode::INTERNAL_SERVER_ERROR
                || resp.status_code() == StatusCode::UNPROCESSABLE_ENTITY,
            "expected 500 or 422, got {}",
            resp.status_code()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_cancel_invoice_unauthorized_merchant_returns_403(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let rpc_addr = spawn_mock_rpc().await?;
        let server = TestServer::new(cancel_app(make_state(&format!(
            "http://{rpc_addr}/soroban/rpc"
        ))))
        .map_err(|e| e.to_string())?;

        // A merchant different from the one recorded on the invoice is rejected.
        let resp = server
            .post("/invoices/1/cancel")
            .json(&serde_json::json!({
                "merchant": "GOTHER22222222222222222222222222222222222222222222222222",
                "signed_xdr": "AAAA"
            }))
            .await;

        assert_eq!(resp.status_code(), StatusCode::FORBIDDEN);
        let body: serde_json::Value = resp.json();
        assert!(body["error"]
            .as_str()
            .expect("error field must be a string")
            .contains("authorised"));
        Ok(())
    }

    #[tokio::test]
    async fn test_cancel_invoice_authorized_merchant_succeeds(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let rpc_addr = spawn_mock_rpc().await?;
        let server = TestServer::new(cancel_app(make_state(&format!(
            "http://{rpc_addr}/soroban/rpc"
        ))))
        .map_err(|e| e.to_string())?;

        let resp = server
            .post("/invoices/1/cancel")
            .json(&serde_json::json!({
                "merchant": MERCHANT,
                "signed_xdr": "AAAA"
            }))
            .await;

        assert_eq!(resp.status_code(), StatusCode::OK);
        let body: serde_json::Value = resp.json();
        assert_eq!(
            body["status"].as_str().expect("status must be a string"),
            "cancelled"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_cancel_invoice_emits_cancelled_webhook_event(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::webhooks::{WebhookDispatcher, WebhookEvent};
        use std::sync::Mutex;

        let rpc_addr = spawn_mock_rpc().await?;
        let captured: Arc<Mutex<Vec<WebhookEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = captured.clone();

        let state = AppState::with_client(Arc::new(SorobanClient::new(
            format!("http://{rpc_addr}/soroban/rpc"),
            "CONTRACT_ID".to_string(),
            format!("http://{rpc_addr}"),
        )))
        .with_webhooks(Arc::new(WebhookDispatcher::with_sink(Arc::new(
            move |event: WebhookEvent| {
                // The sink must never panic when the capture lock is unavailable.
                if let Ok(mut events) = sink.lock() {
                    events.push(event);
                }
            },
        ))));

        let server = TestServer::new(cancel_app(state)).map_err(|e| e.to_string())?;

        let resp = server
            .post("/invoices/1/cancel")
            .json(&serde_json::json!({
                "merchant": MERCHANT,
                "signed_xdr": "AAAA",
            }))
            .await;
        assert_eq!(resp.status_code(), StatusCode::OK);

        let events = captured.lock().expect("captured webhook events lock");
        assert_eq!(events.len(), 1, "expected exactly one webhook event");
        assert_eq!(events[0].event_type, "invoice.cancelled");
        assert_eq!(events[0].invoice_id, 1);
        assert_eq!(events[0].merchant, MERCHANT);
        Ok(())
    }

    /// Negative branch for the previously infallible bind chain: a listener
    /// that cannot bind surfaces the typed [`RpcServerError::Bind`] variant
    /// instead of panicking the test harness.
    #[tokio::test]
    async fn mock_rpc_bind_failure_returns_typed_error() {
        let result = spawn_mock_rpc_at("256.0.0.1:0").await;
        assert!(
            matches!(result, Err(RpcServerError::Bind(_))),
            "an unbindable mock RPC address must fail closed with the typed Bind error"
        );
    }
}
