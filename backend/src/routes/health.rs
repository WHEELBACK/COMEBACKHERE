use axum::{
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use std::collections::BTreeMap;

use crate::{
    AppState,
    types::{DependencyHealth, HealthStatus, RpcHealthResponse},
};

#[utoipa::path(
    get,
    path = "/health/rpc",
    responses(
        (status = 200, description = "All dependencies healthy", body = inline(RpcHealthResponse)),
        (status = 503, description = "One or more dependencies degraded", body = inline(RpcHealthResponse))
    ),
    tag = "health"
)]
pub async fn get_rpc_health(
    State(state): State<AppState>,
) -> impl IntoResponse {
    let soroban_rpc = state.client.check_rpc_health().await;
    let horizon = state.client.check_horizon_health().await;

    let soroban_health = match soroban_rpc {
        Ok(()) => DependencyHealth {
            status: HealthStatus::Healthy,
            detail: Some("Soroban RPC responded to getLatestLedger".to_string()),
        },
        Err(err) => DependencyHealth {
            status: HealthStatus::Degraded,
            detail: Some(err.to_string()),
        },
    };

    let horizon_health = match horizon {
        Ok(()) => DependencyHealth {
            status: HealthStatus::Healthy,
            detail: Some("Horizon health endpoint responded".to_string()),
        },
        Err(err) => DependencyHealth {
            status: HealthStatus::Degraded,
            detail: Some(err.to_string()),
        },
    };

    let mut dependencies = BTreeMap::new();
    dependencies.insert("soroban_rpc".to_string(), soroban_health);
    dependencies.insert("horizon".to_string(), horizon_health);

    let overall_status = if dependencies.values().all(|dep| dep.status == HealthStatus::Healthy) {
        HealthStatus::Healthy
    } else {
        HealthStatus::Degraded
    };

    let status_code = match overall_status {
        HealthStatus::Healthy => StatusCode::OK,
        HealthStatus::Degraded => StatusCode::SERVICE_UNAVAILABLE,
    };

    let response = RpcHealthResponse {
        status: overall_status,
        dependencies,
    };

    (status_code, Json(response)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::soroban::SorobanClient;
    use axum::{
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
        Router,
    };
    use serde_json::json;
    use std::{net::SocketAddr, sync::Arc};
    use tokio::net::TcpListener;

    async fn spawn_mock_dependencies(rpc_healthy: bool, horizon_healthy: bool) -> SocketAddr {
        let app = Router::new()
            .route(
                "/soroban/rpc",
                post(move || async move {
                    if rpc_healthy {
                        (
                            StatusCode::OK,
                            axum::Json(json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "result": { "sequence": 42 }
                            })),
                        )
                            .into_response()
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR.into_response()
                    }
                }),
            )
            .route(
                "/health",
                get(move || async move {
                    if horizon_healthy {
                        StatusCode::OK.into_response()
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE.into_response()
                    }
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service()).await.unwrap();
        });

        addr
    }

    /// Start the backend's health route against mock dependencies and return
    /// the backend's bound address.
    async fn spawn_health_server(client: Arc<SorobanClient>) -> SocketAddr {
        let mut state = crate::AppState::new(
            "http://127.0.0.1:19999/soroban/rpc".to_string(),
            "CONTRACT_ID".to_string(),
            "https://horizon.stellar.org".to_string(),
        );
        state.client = client;
        let app = Router::new()
            .route("/health/rpc", get(get_rpc_health))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service()).await.unwrap();
        });

        addr
    }

    async fn client_for(mock_addr: SocketAddr) -> Arc<SorobanClient> {
        Arc::new(SorobanClient::new(
            format!("http://{mock_addr}/soroban/rpc"),
            "contract".to_string(),
            format!("http://{mock_addr}"),
        ))
    }

    #[tokio::test]
    async fn returns_200_when_all_dependencies_are_healthy() {
        let mock_addr = spawn_mock_dependencies(true, true).await;
        let client = client_for(mock_addr).await;
        let health_addr = spawn_health_server(client).await;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn returns_503_when_any_dependency_is_degraded() {
        let mock_addr = spawn_mock_dependencies(false, false).await;
        let client = client_for(mock_addr).await;
        let health_addr = spawn_health_server(client).await;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// Partial degradation: Soroban RPC is down but Horizon is healthy.
    ///
    /// Asserts:
    /// - HTTP 503 is returned (overall status is Degraded).
    /// - Response body identifies `soroban_rpc` as `Degraded`.
    /// - Response body identifies `horizon` as `Healthy`.
    #[tokio::test]
    async fn returns_503_with_soroban_rpc_degraded_when_only_rpc_is_unhealthy() {
        // rpc_healthy=false, horizon_healthy=true  →  partial degradation
        let mock_addr = spawn_mock_dependencies(false, true).await;
        let client = client_for(mock_addr).await;
        let health_addr = spawn_health_server(client).await;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc"))
            .await
            .unwrap();

        // Overall status must be 503 because at least one dependency is degraded.
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let body: serde_json::Value = response.json().await.unwrap();

        // The overall status field should be "degraded" (snake_case).
        assert_eq!(
            body["status"].as_str().unwrap(),
            "degraded",
            "expected overall status to be degraded, got: {body}"
        );

        // soroban_rpc dependency must be reported as degraded.
        assert_eq!(
            body["dependencies"]["soroban_rpc"]["status"].as_str().unwrap(),
            "degraded",
            "expected soroban_rpc to be degraded, got: {body}"
        );

        // horizon dependency must still be reported as healthy.
        assert_eq!(
            body["dependencies"]["horizon"]["status"].as_str().unwrap(),
            "healthy",
            "expected horizon to be healthy, got: {body}"
        );
    }

    /// Failover: primary Soroban RPC is unreachable but a fallback endpoint is
    /// healthy. The health check must report `soroban_rpc` as healthy because
    /// the client transparently fails over to the fallback under the documented
    /// condition (primary unreachable).
    #[tokio::test]
    async fn reports_soroban_rpc_healthy_when_failover_endpoint_is_available() {
        // Primary RPC is truly unreachable (connection refused); fallback is up.
        let primary_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let primary_addr = primary_listener.local_addr().unwrap();
        drop(primary_listener);

        let fallback_addr = spawn_mock_dependencies(true, true).await;

        let client = Arc::new(SorobanClient::with_fallbacks(
            format!("http://{primary_addr}/soroban/rpc"),
            vec![format!("http://{fallback_addr}/soroban/rpc")],
            "contract".to_string(),
            format!("http://{fallback_addr}"),
        ));
        let health_addr = spawn_health_server(client).await;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc"))
            .await
            .unwrap();

        // Horizon is healthy and Soroban RPC fails over to the fallback, so the
        // overall status must be 200.
        assert_eq!(response.status(), StatusCode::OK);

        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(
            body["dependencies"]["soroban_rpc"]["status"].as_str().unwrap(),
            "healthy",
            "expected soroban_rpc to be healthy via failover, got: {body}"
        );
    }
}
