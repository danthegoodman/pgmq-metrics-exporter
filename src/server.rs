//! The HTTP server: binding the listener and routing requests. Each route's
//! handler is in its own module.

mod db_livez;
mod healthz;
mod metrics;

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{Router, routing::get};
use prometheus_client::registry::Registry;
use tokio::net::TcpListener;

use crate::{db::Db, monitor::Monitor};

/// What the route handlers share.
#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    /// Every component's metrics.
    pub registry: Arc<Registry>,
    /// Polls pgmq for each scrape.
    pub monitor: Arc<Monitor>,
    /// `METRICS_SCRAPE_MAX_TIMEOUT`: caps a scrape's timeout, and is the
    /// timeout of scrapes that don't send one.
    pub scrape_max_timeout: Duration,
}

/// The HTTP routes.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz::handler))
        .route("/db-livez", get(db_livez::handler))
        .route("/metrics", get(metrics::handler))
        .with_state(state)
}

/// Binds the HTTP listener.
///
/// With an explicit `addr`, binds exactly that address. Without one, binds the
/// IPv6 wildcard `[::]`, which on Linux also accepts IPv4 connections (as
/// IPv4-mapped addresses) unless the host sets `net.ipv6.bindv6only=1`. If
/// IPv6 is unavailable (e.g. a kernel booted with `ipv6.disable=1`), falls back
/// to `0.0.0.0`.
pub async fn bind(addr: Option<IpAddr>, port: u16) -> Result<TcpListener> {
    let bind = |ip: IpAddr| async move {
        let addr = SocketAddr::new(ip, port);
        TcpListener::bind(addr)
            .await
            .with_context(|| format!("failed to bind {addr}"))
    };
    match addr {
        Some(ip) => bind(ip).await,
        None => match bind(Ipv6Addr::UNSPECIFIED.into()).await {
            Ok(listener) => Ok(listener),
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), "IPv6 bind failed; falling back to IPv4");
                bind(Ipv4Addr::UNSPECIFIED.into()).await
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn default_bind_accepts_ipv4() {
        let listener = bind(None, 0).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn explicit_ipv4_bind() {
        let listener = bind(Some(Ipv4Addr::LOCALHOST.into()), 0).await.unwrap();
        assert_eq!(listener.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
    }
}
