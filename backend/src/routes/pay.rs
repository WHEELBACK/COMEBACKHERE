use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use crate::extractors::ValidatedBody;
use crate::idempotency::IdempotencyStore;
use crate::types::{ErrorResponse, PayRequest};
use crate::AppState;
use base64::{engine::general_purpose::STANDARD, Engine};

/// Typed validation errors for the pay endpoint.
///
/// Keeping these as a domain enum (instead of free-form strings) lets callers
/// match on a deterministic failure variant while the HTTP layer still renders
/// the same human-readable 422 messages.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PayValidationError {
    #[error("Invalid Stellar public key format")]
    InvalidPublicKeyFormat,
    #[error("Invalid Stellar public key characters")]
    InvalidPublicKeyCharacters,
    #[error("Signed XDR must not be empty")]
    EmptySignedXdr,
    #[error("Signed XDR must be valid base64")]
    InvalidSignedXdrBase64,
    #[error("Signed XDR exceeds maximum size")]
    SignedXdrTooLarge,
}

/// Validate that the input is a valid Stellar public key (G-prefixed, 56 chars, base32).
fn validate_stellar_pubkey(key: &str) -> Result<(), PayValidationError> {
    let encoded = key
        .strip_prefix('G')
        .filter(|rest| rest.len() == 55)
        .ok_or(PayValidationError::InvalidPublicKeyFormat)?;

    // Stellar public keys use RFC 4648 base32: A-Z and 2-7 only.
    encoded
        .chars()
        .all(|c| matches!(c, 'A'..='Z' | '2'..='7'))
        .then_some(())
        .ok_or(PayValidationError::InvalidPublicKeyCharacters)
}

/// Validate XDR signature (base64 format, reasonable length bounds).
fn validate_signed_xdr(xdr: &str) -> Result<(), PayValidationError> {
    let trimmed = xdr.trim();
    if trimmed.is_empty() {
        return Err(PayValidationError::EmptySignedXdr);
    }

    // XDR should be base64 encoded; validate it can be decoded.
    STANDARD
        .decode(trimmed)
        .map(|_| ())
        .map_err(|_| PayValidationError::InvalidSignedXdrBase64)?;

    // Check reasonable size bounds (XDR envelopes are typically < 10KB).
    (trimmed.len() <= 20_000)
        .then_some(())
        .ok_or(PayValidationError::SignedXdrTooLarge)
}

#[utoipa::path(
    post,
    path = "/invoices/{id}/pay",
    params(
        ("id" = u64, Path, description = "Invoice ID")
    ),
    request_body = PayRequest,
    responses(
        (status = 200, description = "Payment successful", body = serde_json::Value),
        (status = 403, description = "Payer not authorized", body = ErrorResponse),
        (status = 404, description = "Invoice not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "pay"
)]
pub async fn pay_invoice(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
    ValidatedBody(body): ValidatedBody<PayRequest>,
) -> impl IntoResponse {
    // Issue #1: Validate payer public key format
    if let Err(e) = validate_stellar_pubkey(&body.payer) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: format!("Invalid payer key: {}", e),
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
        "payer": body.payer,
        "signed_xdr": body.signed_xdr,
    });

    if let Some(ref key) = idem_key {
        let store_key = IdempotencyStore::make_key("pay", id, key);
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

    // ── Process the payment ──────────────────────────────────────────────────
    let result = state
        .client
        .pay_invoice(id, &body.payer, &body.signed_xdr)
        .await;

    let (status, response_body) = match result {
        Ok(resp) => (StatusCode::OK, serde_json::json!(resp)),
        Err(e) if e.to_string().contains("UNAUTHORIZED") => (
            StatusCode::FORBIDDEN,
            serde_json::json!(ErrorResponse {
                error: "Payer does not match the expected address for this invoice".to_string(),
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
        let store_key = IdempotencyStore::make_key("pay", id, key);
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
    use axum::{
        routing::{get, post},
        Router,
    };
    use axum_test::TestServer;

    const VALID_PAYER: &str = "GPAYERAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn make_app() -> Router {
        let state = AppState::new(
            "http://127.0.0.1:19999/soroban/rpc".to_string(),
            "CONTRACT_ID".to_string(),
            "https://horizon.stellar.org".to_string(),
        );
        Router::new()
            .route("/invoices/:id", get(get_invoice))
            .route("/invoices/:id/pay", post(pay_invoice))
            .with_state(state)
    }

    // ── Typed validation errors (#1211) ─────────────────────────────────────

    #[test]
    fn validate_pubkey_accepts_valid_stellar_address() {
        assert_eq!(validate_stellar_pubkey(VALID_PAYER), Ok(()));
    }

    #[test]
    fn validate_pubkey_rejects_bad_format_with_typed_error() {
        assert_eq!(
            validate_stellar_pubkey("GTOOSHORT"),
            Err(PayValidationError::InvalidPublicKeyFormat)
        );
        assert_eq!(
            validate_stellar_pubkey(&format!("X{}", &VALID_PAYER[1..])),
            Err(PayValidationError::InvalidPublicKeyFormat)
        );
    }

    #[test]
    fn validate_pubkey_rejects_invalid_base32_characters_with_typed_error() {
        let mut key = VALID_PAYER.to_string();
        key.replace_range(1..2, "0"); // 0 and 1 are not Stellar base32 chars
        assert_eq!(
            validate_stellar_pubkey(&key),
            Err(PayValidationError::InvalidPublicKeyCharacters)
        );
    }

    #[test]
    fn validate_xdr_accepts_valid_base64() {
        assert_eq!(validate_signed_xdr("AAAA"), Ok(()));
        assert_eq!(validate_signed_xdr("  AAAA  "), Ok(()));
    }

    #[test]
    fn validate_xdr_rejects_empty_and_malformed_input_with_typed_error() {
        assert_eq!(
            validate_signed_xdr("   "),
            Err(PayValidationError::EmptySignedXdr)
        );
        assert_eq!(
            validate_signed_xdr("not-valid-base64!!"),
            Err(PayValidationError::InvalidSignedXdrBase64)
        );
    }

    #[test]
    fn validate_xdr_rejects_oversized_payload_with_typed_error() {
        // Multiple of four so the base64 check passes and the size guard fires.
        let oversized = "A".repeat(20_004);
        assert_eq!(
            validate_signed_xdr(&oversized),
            Err(PayValidationError::SignedXdrTooLarge)
        );
    }

    #[tokio::test]
    async fn test_pay_invoice_missing_body_returns_4xx() -> anyhow::Result<()> {
        let server = TestServer::new(make_app())?;

        // No JSON body → 415 Unsupported Media Type (no Content-Type header)
        // or 422 Unprocessable Entity (JSON Content-Type but invalid body)
        let resp = server.post("/invoices/1/pay").await;
        assert!(
            resp.status_code() == StatusCode::UNPROCESSABLE_ENTITY
                || resp.status_code() == StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected 415 or 422, got {}",
            resp.status_code()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_pay_invoice_malformed_body_returns_422() -> anyhow::Result<()> {
        let server = TestServer::new(make_app())?;

        // Malformed (non-JSON) body → 422 Unprocessable Entity
        let resp = server
            .post("/invoices/1/pay")
            .content_type("application/json")
            .bytes(axum::body::Bytes::from_static(b"not-valid-json{{"))
            .await;
        assert_eq!(resp.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
        Ok(())
    }

    #[tokio::test]
    async fn test_pay_invoice_unreachable_rpc_returns_5xx_or_404() -> anyhow::Result<()> {
        let server = TestServer::new(make_app())?;
        let resp = server
            .post("/invoices/1/pay")
            .json(&serde_json::json!({
                "payer": VALID_PAYER,
                "signed_xdr": "AAAA"
            }))
            .await;
        assert!(
            resp.status_code() == StatusCode::INTERNAL_SERVER_ERROR
                || resp.status_code() == StatusCode::NOT_FOUND
                || resp.status_code() == StatusCode::FORBIDDEN
        );
        Ok(())
    }

    /// Same idempotency key on pay must return the cached response on retry.
    #[tokio::test]
    async fn test_same_idempotency_key_returns_cached_response() -> anyhow::Result<()> {
        let server = TestServer::new(make_app())?;
        let payload = serde_json::json!({
            "payer": VALID_PAYER,
            "signed_xdr": "AAAA"
        });

        let resp1 = server
            .post("/invoices/1/pay")
            .add_header("Idempotency-Key".parse()?, "pay-key-abc".parse()?)
            .json(&payload)
            .await;

        let status1 = resp1.status_code();
        let body1 = resp1.text();

        let resp2 = server
            .post("/invoices/1/pay")
            .add_header("Idempotency-Key".parse()?, "pay-key-abc".parse()?)
            .json(&payload)
            .await;

        assert_eq!(resp2.status_code(), status1);
        assert_eq!(resp2.text(), body1);
        Ok(())
    }
}
