//! Polls pgmq when `/metrics` is scraped and exposes the results through the
//! metrics registry.
//!
//! Concurrent scrapes share one database query, and a result younger than the
//! reuse window (`METRICS_REUSE_WINDOW`) is reused rather than queried again,
//! so several scrapers (e.g. an HA Prometheus pair) don't multiply the
//! database load.

use std::{
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use prometheus_client::registry::Registry;
use tokio::sync::Mutex;

use crate::db::{Db, DbError};

mod collector;

use collector::{PgmqCollector, Polled};

/// The most recent poll's result. `None` before the first poll and after a
/// failed one, so stale values are never served.
#[derive(Debug, Default)]
struct LatestPoll(RwLock<Option<Arc<Polled>>>);

impl LatestPoll {
    fn get(&self) -> Option<Arc<Polled>> {
        self.0.read().unwrap().clone()
    }

    fn set(&self, polled: Option<Polled>) {
        *self.0.write().unwrap() = polled.map(Arc::new);
    }
}

/// Polls pgmq on demand (see the module docs).
pub struct Monitor {
    db: Db,
    latest: Arc<LatestPoll>,
    /// A poll result younger than this is reused instead of querying again.
    reuse_window: Duration,
    /// When the last poll finished. Held across the poll, so concurrent
    /// callers wait for the poll in flight and then reuse its result.
    last_poll: Mutex<Option<Instant>>,
}

impl Monitor {
    /// Creates the monitor and registers its metrics in `registry`.
    pub fn new(db: Db, registry: &mut Registry, reuse_window: Duration) -> Arc<Self> {
        let latest = Arc::new(LatestPoll::default());
        registry.register_collector(Box::new(PgmqCollector::new(latest.clone())));
        Arc::new(Self {
            db,
            latest,
            reuse_window,
            last_poll: Mutex::new(None),
        })
    }

    /// Makes sure the registered metrics are fresh: polls pgmq, allowing it
    /// `timeout` (see [`Db::run`]), unless a poll finished within the reuse
    /// window or one is in flight (then waits for it and reuses its result).
    pub async fn refresh(&self, timeout: Duration) {
        let requested = Instant::now();
        let mut last_poll = self.last_poll.lock().await;
        if let Some(finished) = *last_poll {
            // A poll that finished after this call began was in flight while
            // it waited for the lock: share it, whatever the reuse window.
            if finished >= requested || finished.elapsed() < self.reuse_window {
                return;
            }
        }
        self.poll(timeout).await;
        *last_poll = Some(Instant::now());
    }

    async fn poll(&self, timeout: Duration) {
        let polled = match collector::poll(&self.db, timeout).await {
            Ok(Some(polled)) => Some(polled),
            Ok(None) => {
                tracing::warn!(
                    "pgmq is not installed in this database (no pgmq.metrics_all function)"
                );
                None
            }
            // The connection supervisor already reports outages.
            Err(error @ DbError::NotConnected) => {
                tracing::debug!(%error, "skipped poll");
                None
            }
            Err(error) => {
                tracing::warn!(%error, "failed to poll pgmq");
                None
            }
        };
        self.latest.set(polled);
    }
}
