use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use axum::http::HeaderMap;
use serde::Serialize;

use crate::auth::{self, ChallengeResponse, ChallengeStore};

#[derive(Serialize)]
pub struct HealthResponse {
    status: String,
    service: String,
}

#[derive(Serialize)]
pub struct DeprecationWarning {
    deprecation_notice: String,
    migrate_to: String,
    data: serde_json::Value,
}

// ─── Auth (public) ───────────────────────────────────────────────────────

pub async fn get_challenge(
    State(store): State<ChallengeStore>,
) -> Json<ChallengeResponse> {
    Json(auth::generate_challenge(&store))
}

// ─── Health (public) ─────────────────────────────────────────────────────

pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        service: "comebackhere-backend".to_string(),
    })
}

// ─── Merchant routes (protected) ─────────────────────────────────────────

pub async fn merchant_dashboard() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Merchant dashboard data" }))
}

pub async fn merchant_invoices() -> impl IntoResponse {
    // Issue #866: Return response compatible with migration guidance
    // Include deprecation notice with migration path
    use axum::http::HeaderValue;

    let mut headers = HeaderMap::new();

    // Both values are ASCII string literals with no control characters, so
    // `HeaderValue::from_static` is infallible and no `.unwrap()` is needed.
    headers.insert("Deprecation", HeaderValue::from_static("true"));
    headers.insert(
        "Sunset",
        HeaderValue::from_static("Sun, 31 Dec 2025 23:59:59 GMT"),
    );
    let response = DeprecationWarning {
        deprecation_notice: "This endpoint is deprecated. Please migrate to POST /v1/invoices".to_string(),
        migrate_to: "/v1/invoices".to_string(),
        data: serde_json::json!({ "invoices": [] }),
    };

    (headers, Json(response))
}

pub async fn create_merchant_invoice() -> impl IntoResponse {
    (
        StatusCode::CREATED,
        Json(serde_json::json!({ "message": "Invoice created" })),
    )
}

// ─── Signer routes (protected) ───────────────────────────────────────────

pub async fn get_pending_settlements() -> impl IntoResponse {
    Json(serde_json::json!({ "settlements": [] }))
}

pub async fn approve_settlement() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Settlement approved" }))
}

pub async fn get_disputes() -> impl IntoResponse {
    Json(serde_json::json!({ "disputes": [] }))
}

pub async fn vote_dispute() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Vote recorded" }))
}

pub async fn get_signers() -> impl IntoResponse {
    Json(serde_json::json!({ "signers": [] }))
}

pub async fn add_signer() -> impl IntoResponse {
    (
        StatusCode::CREATED,
        Json(serde_json::json!({ "message": "Signer added" })),
    )
}

pub async fn remove_signer() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Signer removed" }))
}

pub async fn rotate_signers() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Signers rotated" }))
}

// ─── Admin routes (protected) ────────────────────────────────────────────

pub async fn admin_dashboard() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Admin dashboard" }))
}

pub async fn admin_pause_contract() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Contract paused" }))
}

pub async fn admin_unpause_contract() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Contract unpaused" }))
}

pub async fn admin_settlement_report() -> impl IntoResponse {
    Json(serde_json::json!({ "message": "Settlement report" }))
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::to_bytes,
        http::{Request, StatusCode},
        routing::get,
        Router,
    };
    use tower::ServiceExt;

    /// Normal path: `merchant_invoices` returns 200 and both deprecation headers
    /// without panicking.
    #[tokio::test]
    async fn test_merchant_invoices_includes_deprecation_headers() {
        let app = Router::new().route("/invoices", get(merchant_invoices));
        let req = Request::builder()
            .uri("/invoices")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("Deprecation").map(|v| v.as_bytes()),
            Some(b"true".as_ref()),
            "Deprecation header must be 'true'"
        );
        assert!(
            resp.headers().get("Sunset").is_some(),
            "Sunset header must be present"
        );
    }

    /// Failure-branch guard: `merchant_invoices` body must be valid JSON even
    /// without any special request state, confirming no panic can occur in the
    /// previously-unwrapped header parse path.
    #[tokio::test]
    async fn test_merchant_invoices_body_is_valid_json() {
        let app = Router::new().route("/invoices", get(merchant_invoices));
        let req = Request::builder()
            .uri("/invoices")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&bytes)
            .expect("response body must be valid JSON");
        assert!(
            parsed.get("deprecation_notice").is_some(),
            "body must contain deprecation_notice"
        );
        assert!(
            parsed.get("migrate_to").is_some(),
            "body must contain migrate_to"
        );
    }
}
