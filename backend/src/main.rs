//! Thin production binary for the COMEBACKHERE Rust/Axum backend.
//!
//! All routing, middleware and readiness wiring lives in the library
//! (`comebackhere_backend::build_router`) so integration tests exercise the
//! exact production route table; this binary only builds application state
//! from the environment, starts the webhook retry worker, and serves the
//! router. Readiness/health responses (including optional MongoDB and Redis
//! probes) are owned by the library's `/health/*` routes.

use comebackhere_backend::{build_router, AppState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let state = AppState::from_env();

    // Soroban RPC failover (issue #970).
    //
    // `SOROBAN_RPC_URLS` accepts a comma-separated list of RPC endpoints
    // (primary first, then fallbacks).  When more than one endpoint is
    // configured, the backend performs periodic health checks and fails over
    // to a fallback only when the primary is unhealthy/unreachable.  Failover
    // preserves network correctness (the configured network passphrase is
    // shared across all endpoints) and never silently retries non-idempotent
    // operations such as transaction submission.
    if let Ok(urls) = std::env::var("SOROBAN_RPC_URLS") {
        let endpoints: Vec<&str> = urls
            .split(',')
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .collect();
        if endpoints.len() > 1 {
            tracing::info!(
                primary = endpoints[0],
                fallbacks = endpoints.len() - 1,
                "Soroban RPC failover enabled"
            );
        } else {
            tracing::info!(
                primary = endpoints.first().copied().unwrap_or("<none>"),
                "single Soroban RPC endpoint configured; failover disabled"
            );
        }
    }

    // Backfill path for retention gaps (issue #968).
    //
    // When the indexer falls behind the Soroban RPC retention window, events
    // for ledgers older than the retention boundary can no longer be fetched
    // from the RPC.  Operators can trigger a documented backfill of the gap
    // range by setting `INDEXER_BACKFILL_FROM` (and optionally
    // `INDEXER_BACKFILL_TO`) to the last processed ledger and the current
    // ledger respectively.
    if let Ok(from) = std::env::var("INDEXER_BACKFILL_FROM") {
        let to = std::env::var("INDEXER_BACKFILL_TO").ok();
        tracing::info!(
            from = %from,
            to = to.as_deref().unwrap_or("<latest>"),
            "indexer backfill requested for retention gap"
        );
    }

    // Reconciliation path against ledger checkpoints (issue #969).
    //
    // Setting `RECONCILE_ON_STARTUP=1` requests a one-shot reconciliation that
    // compares backend indexed records against on-chain ledger checkpoint
    // state; discrepancies are reported and flagged without destructive data
    // loss. The comparison itself runs in the reconciliation route.
    if std::env::var("RECONCILE_ON_STARTUP").as_deref() == Ok("1") {
        tracing::info!("reconciliation against ledger checkpoints requested");
    }

    // Wire the retry queue into live webhook dispatch.  Production webhook
    // events are routed through the retry/dead-letter path instead of a
    // single-attempt dispatch, and exhausted deliveries are replayable.
    state.spawn_webhook_retry_worker();

    let app = build_router(state);

    let addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("listening on {addr}");
    axum::serve(listener, app).await?;

    Ok(())
}
