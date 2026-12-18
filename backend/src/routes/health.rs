use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use std::collections::BTreeMap;

use crate::{
    types::{DependencyHealth, HealthStatus, RpcHealthResponse},
    AppState,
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
pub async fn get_rpc_health(State(state): State<AppState>) -> impl IntoResponse {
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

    let overall_status = if dependencies
        .values()
        .all(|dep| dep.status == HealthStatus::Healthy)
    {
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

    /// Typed failure surfaced when a test listener cannot be started.
    ///
    /// Every fallible step of spawning a mock dependency or the backend's own
    /// health server is propagated as one of these variants instead of an
    /// infallible `unwrap()` that would panic the test harness. Serve failures
    /// inside the spawned task are logged rather than unwrapped.
    #[derive(Debug)]
    enum TestServerError {
        /// The listener could not bind the requested address.
        Bind(std::io::Error),
        /// The bound listener's local address could not be resolved.
        LocalAddr(std::io::Error),
    }

    impl std::fmt::Display for TestServerError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                TestServerError::Bind(err) => write!(f, "failed to bind test listener: {err}"),
                TestServerError::LocalAddr(err) => {
                    write!(f, "failed to resolve test listener address: {err}")
                }
            }
        }
    }

    impl std::error::Error for TestServerError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                TestServerError::Bind(err) | TestServerError::LocalAddr(err) => Some(err),
            }
        }
    }

    /// Bind `addr`, resolve the local address, and serve `app` on a spawned
    /// task. Serve failures are logged rather than unwrapped.
    async fn spawn_server_at(addr: &str, app: Router) -> Result<SocketAddr, TestServerError> {
        let listener = TcpListener::bind(addr)
            .await
            .map_err(TestServerError::Bind)?;
        let bound = listener.local_addr().map_err(TestServerError::LocalAddr)?;
        tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, app.into_make_service()).await {
                tracing::error!(error = %err, "test server stopped serving");
            }
        });
        Ok(bound)
    }

    /// Start mock Soroban RPC and Horizon dependencies on `addr`.
    ///
    /// `rpc_healthy` / `horizon_healthy` toggle the mock responses so tests
    /// can drive healthy, degraded, and partially degraded combinations.
    async fn spawn_mock_dependencies_at(
        addr: &str,
        rpc_healthy: bool,
        horizon_healthy: bool,
    ) -> Result<SocketAddr, TestServerError> {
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

        spawn_server_at(addr, app).await
    }

    /// Start the mock dependencies on an ephemeral loopback port.
    async fn spawn_mock_dependencies(
        rpc_healthy: bool,
        horizon_healthy: bool,
    ) -> Result<SocketAddr, TestServerError> {
        spawn_mock_dependencies_at("127.0.0.1:0", rpc_healthy, horizon_healthy).await
    }

    /// Start the backend's health route on `addr` against `client`.
    async fn spawn_health_server_at(
        addr: &str,
        client: Arc<SorobanClient>,
    ) -> Result<SocketAddr, TestServerError> {
        let state = crate::AppState::with_client(client);
        let app = Router::new()
            .route("/health/rpc", get(get_rpc_health))
            .with_state(state);

        spawn_server_at(addr, app).await
    }

    /// Start the backend's health route on an ephemeral loopback port.
    async fn spawn_health_server(
        client: Arc<SorobanClient>,
    ) -> Result<SocketAddr, TestServerError> {
        spawn_health_server_at("127.0.0.1:0", client).await
    }

    async fn client_for(mock_addr: SocketAddr) -> Arc<SorobanClient> {
        Arc::new(SorobanClient::new(
            format!("http://{mock_addr}/soroban/rpc"),
            "contract".to_string(),
            format!("http://{mock_addr}"),
        ))
    }

    #[tokio::test]
    async fn returns_200_when_all_dependencies_are_healthy(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mock_addr = spawn_mock_dependencies(true, true).await?;
        let client = client_for(mock_addr).await;
        let health_addr = spawn_health_server(client).await?;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc")).await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(())
    }

    #[tokio::test]
    async fn returns_503_when_any_dependency_is_degraded() -> Result<(), Box<dyn std::error::Error>>
    {
        let mock_addr = spawn_mock_dependencies(false, false).await?;
        let client = client_for(mock_addr).await;
        let health_addr = spawn_health_server(client).await?;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc")).await?;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        Ok(())
    }

    /// Partial degradation: Soroban RPC is down but Horizon is healthy.
    ///
    /// Asserts:
    /// - HTTP 503 is returned (overall status is Degraded).
    /// - Response body identifies `soroban_rpc` as `Degraded`.
    /// - Response body identifies `horizon` as `Healthy`.
    #[tokio::test]
    async fn returns_503_with_soroban_rpc_degraded_when_only_rpc_is_unhealthy(
    ) -> Result<(), Box<dyn std::error::Error>> {
        // rpc_healthy=false, horizon_healthy=true  →  partial degradation
        let mock_addr = spawn_mock_dependencies(false, true).await?;
        let client = client_for(mock_addr).await;
        let health_addr = spawn_health_server(client).await?;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc")).await?;

        // Overall status must be 503 because at least one dependency is degraded.
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let body: serde_json::Value = response.json().await?;

        // The overall status field should be "degraded" (snake_case).
        assert_eq!(
            body["status"].as_str().ok_or("status must be a string")?,
            "degraded",
            "expected overall status to be degraded, got: {body}"
        );

        // soroban_rpc dependency must be reported as degraded.
        assert_eq!(
            body["dependencies"]["soroban_rpc"]["status"]
                .as_str()
                .ok_or("soroban_rpc status must be a string")?,
            "degraded",
            "expected soroban_rpc to be degraded, got: {body}"
        );

        // horizon dependency must still be reported as healthy.
        assert_eq!(
            body["dependencies"]["horizon"]["status"]
                .as_str()
                .ok_or("horizon status must be a string")?,
            "healthy",
            "expected horizon to be healthy, got: {body}"
        );
        Ok(())
    }

    /// Failover: primary Soroban RPC is unreachable but a fallback endpoint is
    /// healthy. The health check must report `soroban_rpc` as healthy because
    /// the client transparently fails over to the fallback under the documented
    /// condition (primary unhealthy or unreachable).
    #[tokio::test]
    async fn reports_soroban_rpc_healthy_when_failover_endpoint_is_available(
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Primary RPC answers as an unhealthy node; fallback RPC is healthy.
        let primary_addr = spawn_mock_dependencies(false, true).await?;
        let fallback_addr = spawn_mock_dependencies(true, true).await?;

        let client = Arc::new(SorobanClient::with_fallbacks(
            format!("http://{primary_addr}/soroban/rpc"),
            vec![format!("http://{fallback_addr}/soroban/rpc")],
            "contract".to_string(),
            format!("http://{primary_addr}"),
        ));
        let health_addr = spawn_health_server(client).await?;

        let response = reqwest::get(format!("http://{health_addr}/health/rpc")).await?;

        // Horizon is healthy and Soroban RPC fails over to the fallback, so the
        // overall status must be 200.
        assert_eq!(response.status(), StatusCode::OK);

        let body: serde_json::Value = response.json().await?;
        assert_eq!(
            body["dependencies"]["soroban_rpc"]["status"]
                .as_str()
                .ok_or("soroban_rpc status must be a string")?,
            "healthy",
            "expected soroban_rpc to be healthy via failover, got: {body}"
        );
        Ok(())
    }

    /// Negative branch for the previously infallible bind chain: a listener
    /// that cannot bind the requested address surfaces the typed
    /// [`TestServerError::Bind`] variant instead of panicking.
    #[tokio::test]
    async fn mock_dependency_bind_failure_returns_typed_error() {
        let result = spawn_mock_dependencies_at("256.0.0.1:0", true, true).await;
        assert!(
            matches!(result, Err(TestServerError::Bind(_))),
            "an unbindable mock address must fail closed with the typed Bind error"
        );
    }

    /// Negative branch for the backend's own listener: the same typed error is
    /// surfaced when the health server itself cannot bind.
    #[tokio::test]
    async fn health_server_bind_failure_returns_typed_error(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mock_addr = spawn_mock_dependencies(true, true).await?;
        let client = client_for(mock_addr).await;

        let result = spawn_health_server_at("256.0.0.1:0", client).await;
        assert!(
            matches!(result, Err(TestServerError::Bind(_))),
            "an unbindable backend address must fail closed with the typed Bind error"
        );
        Ok(())
    }
}
