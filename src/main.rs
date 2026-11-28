use anyhow::{Context, Result};
use std::sync::Arc;

use pgmq_metrics_exporter::{
    config::Config,
    db::{Connector, Db, HealthCheck},
    monitor::Monitor,
    server::{self, AppState},
};
use prometheus_client::registry::Registry;
use tracing_subscriber::{EnvFilter, fmt};

/// Async runtime worker threads when `TOKIO_WORKER_THREADS` isn't set. The
/// exporter does very little work, so it doesn't need one per CPU.
const DEFAULT_WORKER_THREADS: usize = 2;

fn main() -> Result<()> {
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    // tokio reads TOKIO_WORKER_THREADS itself, unless a count is set here.
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none_or(|v| v.is_empty()) {
        runtime.worker_threads(DEFAULT_WORKER_THREADS);
    }
    runtime
        .enable_all()
        .build()
        .context("failed to start the async runtime")?
        .block_on(run())
}

async fn run() -> Result<()> {
    let config = Config::from_env()?;
    init_tracing();

    // Every component registers its metrics here; it's read-only once serving.
    let mut registry = Registry::default();

    // Do everything that can fail at startup before opening a database
    // connection so failures don't put strain on the db.
    let listener = server::bind(config.server_addr, config.port).await?;
    let addr = listener.local_addr()?;
    let shutdown = shutdown_signal()?;
    let connector = Connector::from_config(&config, &mut registry)?;

    let db = Db::start(
        connector,
        HealthCheck {
            interval: config.health_check_interval,
            timeout: config.connect_timeout,
        },
    );
    let monitor = Monitor::new(db.clone(), &mut registry, config.reuse_window);

    let app = server::router(AppState {
        db: db.clone(),
        registry: Arc::new(registry),
        monitor,
        scrape_max_timeout: config.scrape_max_timeout,
    });

    tracing::info!(%addr, version = env!("CARGO_PKG_VERSION"), "pgmq-metrics-exporter listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .context("HTTP server error")?;

    db.close().await;
    tracing::info!("shut down");
    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    fmt()
        .with_env_filter(filter)
        .json()
        .flatten_event(true)
        .init();
}

/// Installs SIGTERM and SIGINT handlers. Installed before serving so a
/// failure stops startup instead of leaving shutdown signals unhandled.
fn shutdown_signal() -> Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate =
        signal(SignalKind::terminate()).context("failed to install SIGTERM handler")?;
    let mut interrupt =
        signal(SignalKind::interrupt()).context("failed to install SIGINT handler")?;

    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {},
            _ = interrupt.recv() => {},
        }
        tracing::info!("shutdown signal received");
    })
}

// Graceful shutdown is driven by SIGTERM (e.g. `docker stop`, Kubernetes pod
// termination), which only exists on Unix.
#[cfg(not(unix))]
compile_error!(
    "pgmq-metrics-exporter only supports Unix targets: it relies on SIGTERM for graceful shutdown"
);
