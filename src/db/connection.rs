//! The main, supervised connection: kept open by a background task that
//! reconnects when it drops. Callers borrow it through [`Db::run`];
//! operations are serialized and time-limited (see [`Db::run`]).

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use sqlx::{
    ConnectOptions, Connection, PgConnection,
    postgres::{PgConnectOptions, PgDatabaseError, PgSeverity},
};
use tokio::{
    sync::{Mutex, Notify},
    task::JoinHandle,
    time::{Instant, sleep, timeout, timeout_at},
};

use super::Connector;

/// Time a [`Db::run`] operation's statements leave before its timeout:
/// Postgres cancels them by then (`statement_timeout`), so the cancel arrives
/// before the client gives up on the connection, and a scrape's response
/// still reaches Prometheus in time.
const SERVER_TIMEOUT_MARGIN: Duration = Duration::from_millis(500);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("not connected to the database")]
    NotConnected,
    #[error("database operation timed out after {0:?}")]
    Timeout(Duration),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
}

/// How the supervisor checks an idle connection.
#[derive(Debug, Clone, Copy)]
pub struct HealthCheck {
    /// Time between pings.
    pub interval: Duration,
    /// How long a ping may take before the connection counts as lost.
    pub timeout: Duration,
}

/// An open connection, and the `statement_timeout` its session started with.
pub(super) struct Session {
    conn: PgConnection,
    /// The session's own `statement_timeout` (from the server, database,
    /// role or `PGOPTIONS`). `None` when it's disabled (`0`).
    statement_timeout: Option<Duration>,
}

impl Session {
    /// Connects, and reads the session's `statement_timeout`.
    pub(super) async fn open(options: &PgConnectOptions) -> Result<Self, sqlx::Error> {
        let mut conn = options.connect().await?;
        let millis: i64 = sqlx::query_scalar(
            "SELECT setting::bigint FROM pg_catalog.pg_settings WHERE name = 'statement_timeout'",
        )
        .fetch_one(&mut conn)
        .await?;
        let statement_timeout = u64::try_from(millis)
            .ok()
            .filter(|&ms| ms > 0)
            .map(Duration::from_millis);
        Ok(Self {
            conn,
            statement_timeout,
        })
    }

    /// Sets the session's `statement_timeout` to `limit`, or to the session's
    /// own value if that's lower.
    async fn limit_statements(&mut self, limit: Duration) -> Result<(), sqlx::Error> {
        let limit = self.statement_timeout.map_or(limit, |own| own.min(limit));
        // At least 1ms: 0 would disable the timeout.
        let millis = limit.as_millis().max(1);
        sqlx::query("SELECT set_config('statement_timeout', $1, false)")
            .bind(format!("{millis}ms"))
            .execute(&mut self.conn)
            .await?;
        Ok(())
    }
}

/// How long `timeout` leaves an operation's statements (see
/// [`SERVER_TIMEOUT_MARGIN`]). Timeouts too short for the margin give half.
fn statement_limit(timeout: Duration) -> Duration {
    if timeout > SERVER_TIMEOUT_MARGIN * 2 {
        timeout - SERVER_TIMEOUT_MARGIN
    } else {
        timeout / 2
    }
}

/// The main, supervised connection.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

struct Inner {
    session: Mutex<Option<Session>>,
    connector: Arc<Connector>,
    health_check: HealthCheck,
    /// Wakes the supervisor when an operation finds the connection broken.
    broken: Notify,
    supervisor: StdMutex<Option<JoinHandle<()>>>,
    /// Whether a connection is currently held. Mirrors `session` without taking
    /// its lock, so readiness checks never wait behind a running query.
    is_connected: AtomicBool,
}

impl Db {
    /// Starts the connection supervisor and returns immediately; the first
    /// connection is opened in the background, so the HTTP server can come up
    /// (and report liveness) even while the database is unreachable.
    pub fn start(connector: Arc<Connector>, health_check: HealthCheck) -> Db {
        let inner = Arc::new(Inner {
            session: Mutex::new(None),
            connector,
            health_check,
            broken: Notify::new(),
            supervisor: StdMutex::new(None),
            is_connected: AtomicBool::new(false),
        });
        *inner.supervisor.lock().unwrap() = Some(tokio::spawn(inner.clone().supervise()));
        Db { inner }
    }

    /// Whether the connection is currently up, as far as the exporter knows.
    /// A drop is noticed by the next operation on the connection or by the
    /// periodic health check, whichever comes first.
    pub fn is_connected(&self) -> bool {
        self.inner.is_connected.load(Ordering::Relaxed)
    }

    /// Runs `f` with the connection, failing fast with
    /// [`DbError::NotConnected`] while disconnected. The operation must finish
    /// within `timeout`, including waiting for the connection.
    ///
    /// Its statements are bounded on the server: `statement_timeout` is set to
    /// `timeout` minus a margin (or the session's own `statement_timeout`, if
    /// lower), so Postgres cancels a slow statement and the connection stays
    /// usable. At `timeout` the client gives up as a backstop (e.g. for a
    /// server that doesn't answer), discards the connection, and the
    /// supervisor reconnects. A connection-level error from `f` also discards
    /// it.
    pub async fn run<T, F>(&self, timeout: Duration, f: F) -> Result<T, DbError>
    where
        F: for<'c> FnOnce(&'c mut PgConnection) -> BoxFuture<'c, Result<T, sqlx::Error>>,
    {
        let deadline = Instant::now() + timeout;
        let mut guard = timeout_at(deadline, self.inner.session.lock())
            .await
            .map_err(|_| DbError::Timeout(timeout))?;
        let session = guard.as_mut().ok_or(DbError::NotConnected)?;

        let operation = async {
            session.limit_statements(statement_limit(timeout)).await?;
            f(&mut session.conn).await
        };
        match timeout_at(deadline, operation).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => {
                if is_connection_error(&error) {
                    tracing::warn!(%error, "database connection lost");
                    self.inner.drop_connection(&mut guard);
                }
                Err(error.into())
            }
            Err(_) => {
                // The connection may be mid-query; don't reuse it.
                tracing::warn!(?timeout, "database operation timed out; reconnecting");
                self.inner.drop_connection(&mut guard);
                Err(DbError::Timeout(timeout))
            }
        }
    }

    /// Stops the supervisor and closes the connection.
    pub async fn close(&self) {
        if let Some(handle) = self.inner.supervisor.lock().unwrap().take() {
            handle.abort();
        }
        self.inner.is_connected.store(false, Ordering::Relaxed);
        if let Some(session) = self.inner.session.lock().await.take() {
            let _ = session.conn.close().await;
        }
    }
}

/// Errors after which the connection should not be trusted. SQL-level errors
/// reported by the server, and decoding errors, leave it usable, except for
/// server errors that mean the session is ending (e.g. `pg_terminate_backend`
/// or a server shutdown, which arrive as a FATAL error before the socket
/// closes).
fn is_connection_error(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Database(db) => db.try_downcast_ref::<PgDatabaseError>().is_some_and(|pg| {
            matches!(pg.severity(), PgSeverity::Fatal | PgSeverity::Panic)
                    // connection_exception
                    || pg.code().starts_with("08")
                    // admin_shutdown, crash_shutdown, cannot_connect_now, ...
                    // (but not 57014 query_canceled, e.g. statement_timeout)
                    || pg.code().starts_with("57P")
        }),
        sqlx::Error::RowNotFound
        | sqlx::Error::TypeNotFound { .. }
        | sqlx::Error::ColumnIndexOutOfBounds { .. }
        | sqlx::Error::ColumnNotFound(_)
        | sqlx::Error::ColumnDecode { .. }
        | sqlx::Error::Decode(_)
        | sqlx::Error::Encode(_) => false,
        _ => true,
    }
}

impl Inner {
    /// Discards the connection in `slot`, counts it as dropped, and wakes the
    /// supervisor to reconnect.
    fn drop_connection(&self, slot: &mut Option<Session>) {
        *slot = None;
        self.is_connected.store(false, Ordering::Relaxed);
        self.connector.record_dropped();
        self.broken.notify_one();
    }

    /// The supervisor: connects, watches the connection until it's gone, and
    /// starts over.
    async fn supervise(self: Arc<Self>) {
        loop {
            let session = self.connector.connect().await;
            *self.session.lock().await = Some(session);
            self.is_connected.store(true, Ordering::Relaxed);
            tracing::debug!(host = self.connector.host(), "connected to database");
            self.watch().await;
        }
    }

    /// Returns once the connection is gone: either an operation reported it
    /// broken, or a periodic health check failed.
    async fn watch(&self) {
        let HealthCheck {
            interval,
            timeout: limit,
        } = self.health_check;
        loop {
            tokio::select! {
                _ = self.broken.notified() => {}
                _ = sleep(interval) => {
                    let mut guard = self.session.lock().await;
                    if let Some(session) = guard.as_mut() {
                        let failure = match timeout(limit, session.conn.ping()).await {
                            Ok(Ok(())) => None,
                            Ok(Err(error)) => Some(error.to_string()),
                            Err(_) => Some(format!("timed out after {limit:?}")),
                        };
                        if let Some(error) = failure {
                            tracing::warn!(%error, "database health check failed");
                            self.drop_connection(&mut guard);
                        }
                    }
                }
            }
            // A notification may be stale (left over from a previous
            // connection, or sent by the failed health check above), so trust
            // the slot rather than the signal.
            if self.session.lock().await.is_none() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_get_the_timeout_minus_a_margin() {
        let secs = Duration::from_secs_f64;
        for (timeout, expected) in [
            (secs(30.0), secs(29.5)),
            (secs(10.0), secs(9.5)),
            (secs(2.5), secs(2.0)),
            (secs(1.0), secs(0.5)),
            (secs(0.4), secs(0.2)),
        ] {
            assert_eq!(statement_limit(timeout), expected, "{timeout:?}");
        }
    }
}
