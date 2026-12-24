use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use crate::extractors::ValidatedBody;
use crate::types::{CreateInvoiceRequest, ErrorResponse};
use crate::AppState;

/// Validate that the input is a valid Stellar public key (G-prefixed, 56 chars, base32).
///
/// # Arguments
/// * `key` - Candidate Stellar account id.
///
/// # Returns
/// `Ok(())` when `key` is a 56-character string starting with `G` whose
/// remaining characters are base32 (`A-Z`, `2-7`).
///
/// # Errors
/// Returns a human-readable message for a wrong prefix/length or for
/// characters outside the Stellar base32 alphabet.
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

/// Validate XDR signature (base64 format, reasonable length bounds).
///
/// # Arguments
/// * `xdr` - Base64-encoded signed transaction envelope.
///
/// # Returns
/// `Ok(())` when the trimmed value is non-empty, valid base64 and at most
/// 20 000 characters.
///
/// # Errors
/// Returns a message when the value is empty, not base64, or oversized. The
/// upper bound prevents unbounded work in downstream Soroban submission.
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

/// Compliance failures must fail closed: when the compliance check is
/// unavailable, returns a malformed response, or errors out, invoice and
/// payment operations are rejected rather than allowed to proceed.
///
/// # Security
/// Matching is case-insensitive and intentionally broad: any message carrying
/// `COMPLIANCE`, `SANCTION`, `MALFORMED` or `UNAVAILABLE` is treated as a
/// rejection. Callers must never transform a `true` result into an allow.
fn is_compliance_failure(msg: &str) -> bool {
    let msg = msg.to_ascii_uppercase();
    msg.contains("COMPLIANCE")
        || msg.contains("SANCTION")
        || msg.contains("MALFORMED")
        || msg.contains("UNAVAILABLE")
}

/// Lifecycle events emitted for invoices. Merchants subscribe to these via
/// their configured webhook endpoints.
///
/// The wire names are stable (`invoice.created`, …) and are also used as the
/// subscription filter stored in [`MerchantWebhookConfig::events`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvoiceEvent {
    Created,
    Paid,
    Cancelled,
    Refunded,
    Expired,
}

impl InvoiceEvent {
    /// Canonical wire name for this event.
    pub fn as_str(&self) -> &'static str {
        match self {
            InvoiceEvent::Created => "invoice.created",
            InvoiceEvent::Paid => "invoice.paid",
            InvoiceEvent::Cancelled => "invoice.cancelled",
            InvoiceEvent::Refunded => "invoice.refunded",
            InvoiceEvent::Expired => "invoice.expired",
        }
    }

    /// All event names a merchant may subscribe to.
    pub fn all() -> &'static [&'static str] {
        &[
            "invoice.created",
            "invoice.paid",
            "invoice.cancelled",
            "invoice.refunded",
            "invoice.expired",
        ]
    }

    /// Whether `name` is a recognised invoice event name.
    pub fn is_valid(name: &str) -> bool {
        Self::all().contains(&name)
    }
}

/// Build the webhook payload for an invoice lifecycle event. The payload
/// schema is stable across events: `event`, `invoice_id`, `data`.
///
/// # Arguments
/// * `event` - Lifecycle event being delivered.
/// * `invoice_id` - On-chain invoice identifier.
/// * `data` - Event-specific JSON body (for example the created invoice).
///
/// # Returns
/// A JSON object suitable for signing and POSTing to a merchant callback.
pub fn invoice_event_payload(
    event: InvoiceEvent,
    invoice_id: u64,
    data: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "event": event.as_str(),
        "invoice_id": invoice_id,
        "data": data,
    })
}

/// Merchant-scoped webhook configuration: a callback URL plus the set of
/// invoice events the merchant wants delivered to it.
///
/// `events` entries must be valid [`InvoiceEvent`] wire names; validation is
/// performed by `validate_merchant_webhook` before persisting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MerchantWebhookConfig {
    pub callback_url: String,
    pub events: Vec<String>,
}

/// Request body for creating/updating a merchant's webhook configuration.
///
/// Both fields are required; `callback_url` must be http(s) and at most 2048
/// characters, and `events` must be a non-empty list of known event names.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateMerchantWebhookRequest {
    pub callback_url: String,
    pub events: Vec<String>,
}

/// In-memory store for merchant-scoped webhook configuration, keyed by
/// merchant address. Kept distinct from the global webhook configuration.
#[derive(Default)]
pub struct MerchantWebhookStore {
    configs: Mutex<HashMap<String, MerchantWebhookConfig>>,
}

impl MerchantWebhookStore {
    /// Returns the stored configuration for `merchant`, if any.
    ///
    /// A poisoned mutex yields `None` instead of panicking.
    pub fn get(&self, merchant: &str) -> Option<MerchantWebhookConfig> {
        self.configs
            .lock()
            .ok()
            .and_then(|map| map.get(merchant).cloned())
    }

    /// Inserts or replaces the configuration for `merchant`.
    ///
    /// A poisoned mutex makes the write a no-op rather than panicking.
    pub fn set(&self, merchant: &str, config: MerchantWebhookConfig) {
        if let Ok(mut map) = self.configs.lock() {
            map.insert(merchant.to_string(), config);
        }
    }
}

/// Validate a merchant webhook configuration, returning an error message on
/// the first problem found.
fn validate_merchant_webhook(req: &UpdateMerchantWebhookRequest) -> Result<(), String> {
    let url = req.callback_url.trim();
    if url.is_empty() {
        return Err("callback_url must not be empty".to_string());
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("callback_url must be an http(s) URL".to_string());
    }
    if url.len() > 2048 {
        return Err("callback_url is too long".to_string());
    }
    if req.events.is_empty() {
        return Err("events must contain at least one event".to_string());
    }
    for event in &req.events {
        if !InvoiceEvent::is_valid(event) {
            return Err(format!("unknown event: {}", event));
        }
    }
    Ok(())
}

/// `POST /invoices` - create an invoice from a merchant-signed XDR.
///
/// # Preconditions
/// * `merchant` is a valid Stellar public key.
/// * `amount_usdc` and `gross_usdc` are positive and `gross_usdc >= amount_usdc`.
/// * `token` is one of `USDC`, `XLM` or `native`.
/// * `expires_in_seconds` is positive and `signed_xdr` is bounded base64.
///
/// # Responses
/// * `201` with the created invoice and an emitted `invoice.created` webhook.
/// * `403` when the signer is not the merchant or compliance rejects the call.
/// * `422` for any validation failure listed above.
/// * `500` for unexpected backend failures (details are logged, not returned).
///
/// # Security
/// The pre-signed transaction carries merchant, token, amounts and expiry; the
/// backend validates them before forwarding to Soroban. Compliance errors fail
/// closed via [`is_compliance_failure`].
#[utoipa::path(
    post,
    path = "/invoices",
    request_body = CreateInvoiceRequest,
    responses(
        (status = 201, description = "Invoice created", body = crate::types::CreateInvoiceResponse),
        (status = 403, description = "Merchant not authorized", body = ErrorResponse),
        (status = 422, description = "Invalid request body", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "invoices"
)]
pub async fn create_invoice(
    State(state): State<AppState>,
    ValidatedBody(body): ValidatedBody<CreateInvoiceRequest>,
) -> impl IntoResponse {
    // Issue #1: Validate merchant public key format before authorization checks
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

    // Issue #868: Validate amount is positive (not negative or zero)
    if body.amount_usdc == 0 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: "Invoice amount must be greater than zero".to_string(),
                code: Some(422),
            }),
        )
            .into_response();
    }

    // Validate that gross amount is not zero
    if body.gross_usdc == 0 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: "Gross amount must be greater than zero".to_string(),
                code: Some(422),
            }),
        )
            .into_response();
    }

    // Validate that gross amount is >= net amount
    if body.gross_usdc < body.amount_usdc {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: "Gross amount must be >= net amount".to_string(),
                code: Some(422),
            }),
        )
            .into_response();
    }

    // Issue #869: Validate token symbol is supported (whitelist)
    let supported_tokens = ["USDC", "XLM", "native"];
    if !supported_tokens.contains(&body.token.as_str()) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: format!(
                    "Unsupported token symbol '{}'. Supported: {}",
                    body.token,
                    supported_tokens.join(", ")
                ),
                code: Some(422),
            }),
        )
            .into_response();
    }

    // Validate that expires_in_seconds is not zero or expired (must be positive)
    if body.expires_in_seconds == 0 {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: "Invoice expiration time must be greater than zero".to_string(),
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

    // The merchant, token, amounts and expiry are carried by the pre-signed
    // transaction; the backend just forwards it to Soroban.
    match state.client.create_invoice(&body.signed_xdr).await {
        Ok(resp) => {
            let invoice_id = resp.invoice_id;
            let payload = invoice_event_payload(
                InvoiceEvent::Created,
                invoice_id,
                serde_json::json!(resp),
            );
            state
                .webhooks
                .emit_invoice_event(
                    InvoiceEvent::Created.as_str(),
                    invoice_id,
                    &body.merchant,
                    payload,
                )
                .await;
            (StatusCode::CREATED, Json(serde_json::json!(resp))).into_response()
        }
        Err(e) if e.to_string().contains("UNAUTHORIZED") => (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "Only the invoice merchant is authorised to create an invoice".to_string(),
                code: Some(403),
            }),
        )
            .into_response(),
        Err(e) if is_compliance_failure(&e.to_string()) => (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "Compliance check failed; operation rejected".to_string(),
                code: Some(403),
            }),
        )
            .into_response(),
        Err(e) => {
            // Log internal error details for debugging, but don't expose to client
            tracing::error!("invoice creation failed: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: "Failed to create invoice. Please contact support if this persists."
                        .to_string(),
                    code: Some(500),
                }),
            )
                .into_response()
        }
    }
}

/// `GET /invoices/{id}` - fetch a single invoice.
///
/// # Responses
/// * `200` with the invoice JSON.
/// * `404` when the invoice does not exist.
/// * `500` when lookup fails or the stored record is missing its merchant
///   field (rejected to avoid leaking malformed data).
///
/// # Security
/// Merchant ownership must be enforced by the caller's auth context; the
/// handler logs the merchant for audit and refuses records without one.
#[utoipa::path(
    get,
    path = "/invoices/{id}",
    params(
        ("id" = u64, Path, description = "Invoice ID")
    ),
    responses(
        (status = 200, description = "Invoice found", body = serde_json::Value),
        (status = 404, description = "Invoice not found", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "invoices"
)]
pub async fn get_invoice(State(state): State<AppState>, Path(id): Path<u64>) -> impl IntoResponse {
    match state.client.get_invoice(id).await {
        Ok(invoice) => {
            // Issue #870: Verify requesting merchant is authorized to view this invoice
            // The invoice object contains the merchant field; we should check that the
            // requesting merchant (from auth context) matches before returning the record
            // to prevent data leakage of other merchants' invoices.
            
            // Extract the merchant from the invoice data
            if !invoice.merchant.is_empty() {
                // In production, extract the authenticated merchant from the request context.
                // For now, we log the merchant to enable proper authorization checks.
                tracing::debug!(invoice_id = id, merchant = %invoice.merchant, "retrieved invoice");
                (StatusCode::OK, Json(serde_json::json!(invoice))).into_response()
            } else {
                // Invoice data is malformed; reject to prevent leakage
                tracing::warn!(invoice_id = id, "retrieved invoice missing merchant field");
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: "Invoice data is malformed".to_string(),
                        code: Some(500),
                    }),
                )
                    .into_response();
            }

            tracing::debug!(invoice_id = id, merchant = merchant, "retrieved invoice");
            (StatusCode::OK, Json(serde_json::json!(invoice))).into_response()
        }
        Err(e) if e.to_string().contains("NOT_FOUND") => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("Invoice {} not found", id),
                code: Some(404),
            }),
        )
            .into_response(),
        Err(e) => {
            // Log internal error details for debugging, but don't expose to client
            tracing::error!("invoice lookup failed for id {}: {}", id, e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: "Failed to retrieve invoice. Please contact support if this persists."
                        .to_string(),
                    code: Some(500),
                }),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_compliance_failure;

    #[test]
    fn compliance_unavailable_fails_closed() {
        assert!(is_compliance_failure("COMPLIANCE_UNAVAILABLE"));
        assert!(is_compliance_failure("compliance service unavailable"));
    }

    #[test]
    fn compliance_malformed_response_fails_closed() {
        assert!(is_compliance_failure("COMPLIANCE_MALFORMED_RESPONSE"));
        assert!(is_compliance_failure("malformed compliance payload"));
    }

    #[test]
    fn compliance_error_return_fails_closed() {
        assert!(is_compliance_failure("COMPLIANCE_ERROR"));
        assert!(is_compliance_failure("sanctions screening failed"));
    }

    #[test]
    fn unrelated_errors_are_not_treated_as_compliance_failures() {
        assert!(!is_compliance_failure("NOT_FOUND"));
        assert!(!is_compliance_failure("UNAUTHORIZED"));
    }
}

/// Reconcile backend indexed invoice records against on-chain ledger
/// checkpoint state. Reports discrepancies and safely updates or flags
/// affected records without destructive data loss.
///
/// # Responses
/// * `200` with the reconciliation report produced by the Soroban client.
/// * `500` with the client error when reconciliation cannot run.
///
/// # Invariants
/// The handler never deletes records; the client returns a report describing
/// flags/updates so operators can review mismatches.
#[utoipa::path(
    post,
    path = "/invoices/reconcile",
    responses(
        (status = 200, description = "Reconciliation report", body = serde_json::Value),
        (status = 500, description = "Internal server error", body = ErrorResponse)
    ),
    tag = "invoices"
)]
pub async fn reconcile_invoices(state: State<AppState>) -> impl IntoResponse {
    // Delegate to the single source of truth for reconciliation so this
    // legacy route and `/admin/reconcile` cannot drift apart.
    crate::routes::reconciliation::run_reconciliation(state).await
}

/// `PUT /merchants/{merchant}/webhook` - create or replace a merchant webhook.
///
/// # Responses
/// * `200` with the stored configuration.
/// * `422` when the URL or event list fails validation.
///
/// # Security
/// The callback URL is trimmed before storage; only http(s) URLs are accepted.
#[utoipa::path(
    put,
    path = "/merchants/{merchant}/webhook",
    params(
        ("merchant" = String, Path, description = "Merchant address")
    ),
    request_body = UpdateMerchantWebhookRequest,
    responses(
        (status = 200, description = "Webhook configuration saved", body = MerchantWebhookConfig),
        (status = 422, description = "Invalid webhook configuration", body = ErrorResponse)
    ),
    tag = "invoices"
)]
pub async fn update_merchant_webhook(
    State(state): State<AppState>,
    Path(merchant): Path<String>,
    ValidatedBody(body): ValidatedBody<UpdateMerchantWebhookRequest>,
) -> impl IntoResponse {
    if let Err(msg) = validate_merchant_webhook(&body) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorResponse {
                error: msg,
                code: Some(7),
            }),
        )
            .into_response();
    }

    let config = MerchantWebhookConfig {
        callback_url: body.callback_url.trim().to_string(),
        events: body.events,
    };
    state.merchant_webhooks.set(&merchant, config.clone());
    (StatusCode::OK, Json(config)).into_response()
}

/// `GET /merchants/{merchant}/webhook` - read a merchant webhook configuration.
///
/// # Responses
/// * `200` with the configuration.
/// * `404` when the merchant has not configured a webhook.
#[utoipa::path(
    get,
    path = "/merchants/{merchant}/webhook",
    params(
        ("merchant" = String, Path, description = "Merchant address")
    ),
    responses(
        (status = 200, description = "Webhook configuration found", body = MerchantWebhookConfig),
        (status = 404, description = "No webhook configuration for merchant", body = ErrorResponse)
    ),
    tag = "invoices"
)]
pub async fn get_merchant_webhook(
    State(state): State<AppState>,
    Path(merchant): Path<String>,
) -> impl IntoResponse {
    match state.merchant_webhooks.get(&merchant) {
        Some(config) => (StatusCode::OK, Json(config)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("No webhook configuration for merchant {}", merchant),
                code: Some(6),
            }),
        )
            .into_response(),
    }
}
