//! Opening connections: connection options from the libpq environment, AWS
//! RDS IAM auth tokens, and retrying with exponential backoff.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use aws_config::{BehaviorVersion, SdkConfig};
use aws_sdk_rds::auth_token::{AuthTokenGenerator, Config as AuthTokenConfig};
use prometheus_client::{
    metrics::{counter::Counter, family::Family},
    registry::Registry,
};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio::{
    sync::OnceCell,
    time::{sleep, timeout},
};

use super::connection::Session;
use crate::config::Config;

/// First reconnect delay; doubles on each consecutive failure.
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Opens connections and tracks connection errors.
pub struct Connector {
    options: PgConnectOptions,
    iam: Option<IamAuth>,
    connect_timeout: Duration,
    max_retry_delay: Duration,
    /// `pgmq_db_connection_errors_total`, by reason.
    connection_errors: ConnectionErrors,
}

/// AWS RDS IAM authentication.
///
/// There's no automated test for this beyond the `PGSSLMODE` unit test below:
/// generating the token is a single SDK call, and emulating RDS IAM end to end
/// wasn't worth its complexity. Check changes by hand against a real RDS
/// instance (see CONTRIBUTING.md).
struct IamAuth {
    generator: AuthTokenGenerator,
    /// Loaded on the first connection attempt rather than at startup:
    /// resolving the region can mean network calls (EC2 instance metadata)
    /// that shouldn't delay the HTTP server.
    sdk_config: OnceCell<SdkConfig>,
}

impl IamAuth {
    /// Prepares token generation for the port and user in `options`, and for
    /// `host` (the RDS endpoint the token is signed for).
    fn new(options: &PgConnectOptions, host: &str) -> Result<Self> {
        let generator = AuthTokenGenerator::new(
            AuthTokenConfig::builder()
                .hostname(host)
                .port(u64::from(options.get_port()))
                .username(options.get_username())
                .build()
                .map_err(|e| anyhow::anyhow!("invalid RDS auth token config: {e}"))?,
        );
        tracing::debug!(
            host,
            user = options.get_username(),
            "using AWS RDS IAM authentication"
        );
        Ok(Self {
            generator,
            sdk_config: OnceCell::new(),
        })
    }

    async fn sdk_config(&self) -> &SdkConfig {
        self.sdk_config
            .get_or_init(|| async {
                let sdk_config = aws_config::defaults(BehaviorVersion::latest()).load().await;
                tracing::info!(region = ?sdk_config.region(), "loaded AWS configuration");
                sdk_config
            })
            .await
    }
}

impl Connector {
    /// Builds the connector from the libpq environment and `config`, and
    /// registers its metrics in `registry`.
    pub fn from_config(config: &Config, registry: &mut Registry) -> Result<Arc<Self>> {
        // Connection settings come from the standard libpq environment
        // variables (PGHOST, PGPORT, PGUSER, PGPASSWORD, PGDATABASE, PGSSLMODE,
        // PGSSLROOTCERT, ...) and ~/.pgpass / PGPASSFILE, overridden by
        // DATABASE_URL where it sets them.
        let url = std::env::var("DATABASE_URL").ok().filter(|v| !v.is_empty());
        let base = match &url {
            Some(url) => url
                .parse::<PgConnectOptions>()
                .context("invalid DATABASE_URL")?,
            None => PgConnectOptions::new(),
        };
        let options = apply_defaults(base, config, |key| {
            std::env::var_os(key).filter(|v| !v.is_empty()).is_some()
                || url.as_deref().is_some_and(|url| url_sets(url, key))
        });
        let iam = config
            .aws_iam_auth
            .then(|| IamAuth::new(&options, token_host(&options, config)))
            .transpose()?;

        Ok(Arc::new(Self {
            options,
            iam,
            connect_timeout: config.connect_timeout,
            max_retry_delay: config.max_retry_delay,
            connection_errors: ConnectionErrors::register(registry),
        }))
    }

    /// Connection options for a new connection attempt. With IAM auth, a
    /// token is only checked when the connection is opened, so a fresh one is
    /// minted for every attempt.
    async fn options(&self) -> Result<PgConnectOptions> {
        Ok(match &self.iam {
            Some(iam) => {
                let token = iam
                    .generator
                    .auth_token(iam.sdk_config().await)
                    .await
                    .map_err(|e| anyhow::anyhow!("failed to generate RDS IAM auth token: {e}"))?;
                self.options.clone().password(token.as_str())
            }
            None => self.options.clone(),
        })
    }

    async fn connect_once(&self) -> Result<Session> {
        let options = self.options().await?;
        let session = timeout(self.connect_timeout, Session::open(&options))
            .await
            .map_err(|_| anyhow::anyhow!("timed out after {:?}", self.connect_timeout))??;
        Ok(session)
    }

    /// Opens a connection, retrying with exponential backoff until it
    /// succeeds. Each failed attempt counts as a connection error.
    pub(super) async fn connect(&self) -> Session {
        let mut delays = Backoff::new(self.max_retry_delay);
        loop {
            match self.connect_once().await {
                Ok(session) => return session,
                Err(error) => {
                    self.connection_errors.connect_failed.inc();
                    let delay = delays.next_delay();
                    tracing::warn!(%error, retry_in = ?delay, "failed to connect to database");
                    sleep(delay).await;
                }
            }
        }
    }

    /// Counts an established connection that was discarded (a connection-level
    /// error, a timed-out operation, or a failed health check).
    pub(super) fn record_dropped(&self) {
        self.connection_errors.dropped.inc();
    }

    pub fn host(&self) -> &str {
        self.options.get_host()
    }
}

/// Delays between connection attempts: starting at 1s and doubling each time,
/// up to a cap.
struct Backoff {
    next: Duration,
    max: Duration,
}

impl Backoff {
    fn new(max: Duration) -> Self {
        Self {
            next: INITIAL_RETRY_DELAY.min(max),
            max,
        }
    }

    fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (delay * 2).min(self.max);
        delay
    }
}

type ReasonLabel = [(&'static str, &'static str); 1];

/// The `pgmq_db_connection_errors_total` counters, one per `reason`. Both
/// series exist (at 0) from the start, so they're there before the first error.
struct ConnectionErrors {
    /// `reason="connect_failed"`: a connection attempt that failed.
    connect_failed: Counter,
    /// `reason="dropped"`: an established connection that was discarded.
    dropped: Counter,
}

impl ConnectionErrors {
    fn register(registry: &mut Registry) -> Self {
        let family = Family::<ReasonLabel, Counter>::default();
        registry.register(
            "pgmq_db_connection_errors",
            "Database connection errors: failed connection attempts (reason=\"connect_failed\") and established connections that were dropped (reason=\"dropped\")",
            family.clone(),
        );
        // One statement each: `get_or_create` returns a guard holding the
        // family's lock until the end of the statement, and creating the
        // second entry needs that lock exclusively.
        let connect_failed = family
            .get_or_create(&[("reason", "connect_failed")])
            .clone();
        let dropped = family.get_or_create(&[("reason", "dropped")]).clone();
        Self {
            connect_failed,
            dropped,
        }
    }
}

/// The host an IAM auth token is signed for: `DB_AWS_RDS_HOST` if set,
/// otherwise the host connected to.
fn token_host<'a>(options: &'a PgConnectOptions, config: &'a Config) -> &'a str {
    config
        .aws_rds_host
        .as_deref()
        .unwrap_or_else(|| options.get_host())
}

/// Whether a `DATABASE_URL` sets what the libpq variable `key` would: the
/// query parameters sqlx reads for `PGAPPNAME` and `PGSSLMODE`.
fn url_sets(url: &str, key: &str) -> bool {
    let params: &[&str] = match key {
        "PGAPPNAME" => &["application_name"],
        "PGSSLMODE" => &["sslmode", "ssl-mode"],
        _ => return false,
    };
    let query = url.split_once('?').map_or("", |(_, query)| query);
    query
        .split('&')
        .filter_map(|pair| pair.split('=').next())
        .any(|name| params.contains(&name))
}

/// Applies the exporter's defaults on top of the libpq-derived options.
/// `is_set` reports whether an environment variable is set to a non-empty
/// value; an empty value counts as unset, as it does for libpq.
fn apply_defaults(
    mut options: PgConnectOptions,
    config: &Config,
    is_set: impl Fn(&str) -> bool,
) -> PgConnectOptions {
    if !is_set("PGAPPNAME") {
        options = options.application_name("pgmq-metrics-exporter");
    }

    // RDS only accepts IAM tokens over TLS, so we upgrade the default for convenience.
    if config.aws_iam_auth && !is_set("PGSSLMODE") {
        options = options.ssl_mode(PgSslMode::Require);
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(iam: bool) -> Config {
        Config::from_lookup(|k| match k {
            "DB_USE_AWS_IAM_AUTH" => Some(iam.to_string()),
            _ => None,
        })
        .unwrap()
    }

    fn options(iam: bool, set: &[&str]) -> PgConnectOptions {
        let base = PgConnectOptions::new_without_pgpass()
            .application_name("from-env")
            .ssl_mode(PgSslMode::Disable);
        apply_defaults(base, &config(iam), |k| set.contains(&k))
    }

    #[test]
    fn default_application_name_only_when_pgappname_unset() {
        assert_eq!(
            options(false, &[]).get_application_name(),
            Some("pgmq-metrics-exporter")
        );
        assert_eq!(
            options(false, &["PGAPPNAME"]).get_application_name(),
            Some("from-env")
        );
    }

    #[test]
    fn iam_requires_tls_only_when_pgsslmode_unset() {
        assert!(matches!(
            options(true, &[]).get_ssl_mode(),
            PgSslMode::Require
        ));
        assert!(matches!(
            options(true, &["PGSSLMODE"]).get_ssl_mode(),
            PgSslMode::Disable
        ));
        assert!(matches!(
            options(false, &[]).get_ssl_mode(),
            PgSslMode::Disable
        ));
    }

    #[test]
    fn token_host_prefers_db_aws_rds_host() {
        let options = PgConnectOptions::new_without_pgpass().host("localhost");
        let mut config = config(true);
        assert_eq!(token_host(&options, &config), "localhost");
        config.aws_rds_host = Some("mydb.xxxx.us-east-1.rds.amazonaws.com".into());
        assert_eq!(
            token_host(&options, &config),
            "mydb.xxxx.us-east-1.rds.amazonaws.com"
        );
    }

    #[test]
    fn url_sets_only_from_its_query_parameters() {
        let url = "postgres://user:pw@db/app?application_name=a&ssl-mode=disable";
        assert!(url_sets(url, "PGAPPNAME"));
        assert!(url_sets(url, "PGSSLMODE"));
        assert!(url_sets("postgres://db/app?sslmode=require", "PGSSLMODE"));
        assert!(!url_sets("postgres://db/app?sslmode=require", "PGAPPNAME"));
        assert!(!url_sets("postgres://db/app", "PGSSLMODE"));
        assert!(!url_sets("postgres://db/app?options=sslmode", "PGSSLMODE"));
        assert!(!url_sets("postgres://db/app?sslmode=require", "PGHOST"));
    }

    #[test]
    fn a_url_sslmode_is_kept_with_iam() {
        let url = "postgres://user@db/app?sslmode=disable";
        let base: PgConnectOptions = url.parse().unwrap();
        let options = apply_defaults(base, &config(true), |key| url_sets(url, key));
        assert!(matches!(options.get_ssl_mode(), PgSslMode::Disable));
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let mut backoff = Backoff::new(Duration::from_secs(5));
        let secs: Vec<u64> = (0..6).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 5, 5, 5]);
    }

    #[test]
    fn backoff_starts_at_the_cap_when_it_is_below_1s() {
        let mut backoff = Backoff::new(Duration::from_millis(300));
        assert_eq!(backoff.next_delay(), Duration::from_millis(300));
        assert_eq!(backoff.next_delay(), Duration::from_millis(300));
    }
}
