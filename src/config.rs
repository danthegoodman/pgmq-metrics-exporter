//! Exporter configuration, read exclusively from environment variables.
//! Database connection settings are not part of this; they come from the
//! standard libpq environment variables and `DATABASE_URL` (see `db::Connector`).

use std::{net::IpAddr, time::Duration};

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone)]
pub struct Config {
    /// `SERVER_ADDR`: IP address the HTTP server binds to. When unset, the
    /// server listens on all interfaces, IPv6 and IPv4 (see `server::bind`).
    pub server_addr: Option<IpAddr>,
    /// `SERVER_PORT`: HTTP port.
    pub port: u16,

    /// `DB_USE_AWS_IAM_AUTH`: authenticate with an AWS RDS IAM auth token
    /// instead of a static password. Credentials and region come from the
    /// default AWS provider chain.
    pub aws_iam_auth: bool,
    /// `DB_AWS_RDS_HOST`: the RDS endpoint the IAM auth token is signed for,
    /// when it differs from the host connected to (`PGHOST`), e.g. through a
    /// tunnel or proxy. Only used with `DB_USE_AWS_IAM_AUTH`.
    pub aws_rds_host: Option<String>,
    /// `DB_CONNECT_TIMEOUT`: maximum seconds to wait for a database
    /// connection, and for each health check ping.
    pub connect_timeout: Duration,
    /// `DB_MAX_RETRY_DELAY`: upper bound, in seconds, on the exponential
    /// backoff between reconnect attempts.
    pub max_retry_delay: Duration,
    /// `DB_HEALTH_CHECK_INTERVAL`: seconds between pings of the idle database
    /// connection, to notice drops between scrapes.
    pub health_check_interval: Duration,

    /// `METRICS_REUSE_WINDOW`: seconds for which a poll's result is reused by
    /// later scrapes instead of querying again. `0` disables reuse (scrapes
    /// that overlap a poll in flight still share it).
    pub reuse_window: Duration,
    /// `METRICS_SCRAPE_MAX_TIMEOUT`: seconds a scrape may take. Caps the
    /// timeout Prometheus sends (`X-Prometheus-Scrape-Timeout-Seconds`), and
    /// applies to scrapes that don't send one.
    pub scrape_max_timeout: Duration,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Builds the config from an arbitrary key lookup. Empty values are
    /// treated as unset.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let get = |key: &str| lookup(key).filter(|v| !v.trim().is_empty());

        Ok(Self {
            server_addr: get("SERVER_ADDR")
                .map(|v| parse_ip(v.trim()).with_context(|| format!("invalid SERVER_ADDR={v:?}")))
                .transpose()?,
            port: parse(&get, "SERVER_PORT", "9090", |s| {
                s.parse::<u16>().context("expected a port number (0-65535)")
            })?,
            aws_iam_auth: parse(&get, "DB_USE_AWS_IAM_AUTH", "false", parse_bool)?,
            aws_rds_host: get("DB_AWS_RDS_HOST").map(|v| v.trim().to_owned()),
            connect_timeout: parse(&get, "DB_CONNECT_TIMEOUT", "5", parse_positive_secs)?,
            max_retry_delay: parse(&get, "DB_MAX_RETRY_DELAY", "30", parse_positive_secs)?,
            health_check_interval: parse(
                &get,
                "DB_HEALTH_CHECK_INTERVAL",
                "10",
                parse_positive_secs,
            )?,
            reuse_window: parse(&get, "METRICS_REUSE_WINDOW", "10", parse_secs)?,
            scrape_max_timeout: parse(
                &get,
                "METRICS_SCRAPE_MAX_TIMEOUT",
                "30",
                parse_positive_secs,
            )?,
        })
    }
}

fn parse<T>(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: &str,
    f: impl Fn(&str) -> Result<T>,
) -> Result<T> {
    let value = get(key);
    let raw = value.as_deref().unwrap_or(default).trim();
    f(raw).with_context(|| format!("invalid {key}={raw:?}"))
}

/// Parses an IP address, accepting IPv6 with or without brackets. `localhost`
/// means the IPv4 loopback address.
fn parse_ip(s: &str) -> Result<IpAddr> {
    if s.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    }
    let s = s
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(s);
    s.parse::<IpAddr>()
        .context("expected `localhost` or an IP address such as 0.0.0.0, 127.0.0.1 or ::")
}

fn parse_bool(s: &str) -> Result<bool> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => bail!("expected `true`, `false`, `1` or `0`"),
    }
}

fn parse_secs(s: &str) -> Result<Duration> {
    let secs = s
        .parse::<u64>()
        .context("expected a whole number of seconds")?;
    Ok(Duration::from_secs(secs))
}

fn parse_positive_secs(s: &str) -> Result<Duration> {
    match parse_secs(s)? {
        Duration::ZERO => bail!("must be greater than zero"),
        duration => Ok(duration),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        net::{Ipv4Addr, Ipv6Addr},
    };

    fn config(vars: &[(&str, &str)]) -> Result<Config> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| vars.get(k).cloned())
    }

    #[test]
    fn defaults() {
        let c = config(&[]).unwrap();
        assert_eq!(c.server_addr, None);
        assert_eq!(c.port, 9090);
        assert!(!c.aws_iam_auth);
        assert_eq!(c.aws_rds_host, None);
        assert_eq!(c.connect_timeout, Duration::from_secs(5));
        assert_eq!(c.max_retry_delay, Duration::from_secs(30));
        assert_eq!(c.health_check_interval, Duration::from_secs(10));
        assert_eq!(c.reuse_window, Duration::from_secs(10));
        assert_eq!(c.scrape_max_timeout, Duration::from_secs(30));
    }

    #[test]
    fn overrides() {
        let c = config(&[
            ("SERVER_ADDR", "127.0.0.1"),
            ("SERVER_PORT", "1234"),
            ("DB_USE_AWS_IAM_AUTH", "True"),
            ("DB_AWS_RDS_HOST", " mydb.xxxx.us-east-1.rds.amazonaws.com "),
            ("DB_CONNECT_TIMEOUT", "2"),
            ("DB_MAX_RETRY_DELAY", "7"),
            ("DB_HEALTH_CHECK_INTERVAL", "3"),
            ("METRICS_REUSE_WINDOW", ""),
            ("METRICS_SCRAPE_MAX_TIMEOUT", "60"),
        ])
        .unwrap();
        assert_eq!(c.server_addr, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert_eq!(c.port, 1234);
        assert!(c.aws_iam_auth);
        assert_eq!(
            c.aws_rds_host.as_deref(),
            Some("mydb.xxxx.us-east-1.rds.amazonaws.com")
        );
        assert_eq!(c.connect_timeout, Duration::from_secs(2));
        assert_eq!(c.max_retry_delay, Duration::from_secs(7));
        assert_eq!(c.health_check_interval, Duration::from_secs(3));
        assert_eq!(c.scrape_max_timeout, Duration::from_secs(60));
        assert_eq!(
            c.reuse_window,
            Duration::from_secs(10),
            "empty value falls back to default"
        );
    }

    #[test]
    fn reuse_window_accepts_zero() {
        let c = config(&[("METRICS_REUSE_WINDOW", "0")]).unwrap();
        assert_eq!(c.reuse_window, Duration::ZERO);
        let c = config(&[("METRICS_REUSE_WINDOW", "30")]).unwrap();
        assert_eq!(c.reuse_window, Duration::from_secs(30));
    }

    #[test]
    fn bool_values() {
        for (value, expected) in [
            ("true", true),
            ("TRUE", true),
            ("1", true),
            ("false", false),
            ("False", false),
            ("0", false),
        ] {
            let c = config(&[("DB_USE_AWS_IAM_AUTH", value)]).unwrap();
            assert_eq!(c.aws_iam_auth, expected, "{value}");
        }
    }

    #[test]
    fn server_addr_forms() {
        for (addr, expected) in [
            ("::", IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
            ("[::]", IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
            ("[::1]", IpAddr::V6(Ipv6Addr::LOCALHOST)),
            ("0.0.0.0", IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            ("localhost", IpAddr::V4(Ipv4Addr::LOCALHOST)),
            ("LocalHost", IpAddr::V4(Ipv4Addr::LOCALHOST)),
            (" 127.0.0.1 ", IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ] {
            let c = config(&[("SERVER_ADDR", addr)]).unwrap();
            assert_eq!(c.server_addr, Some(expected), "{addr:?}");
        }
    }

    #[test]
    fn rejects_invalid_values() {
        for (key, value) in [
            ("SERVER_ADDR", "nope"),
            ("SERVER_ADDR", "example.com"),
            ("SERVER_ADDR", "127.0.0.1:9090"),
            ("SERVER_PORT", "65536"),
            ("SERVER_PORT", "http"),
            ("DB_USE_AWS_IAM_AUTH", "maybe"),
            ("DB_USE_AWS_IAM_AUTH", "yes"),
            ("DB_CONNECT_TIMEOUT", "1.5"),
            ("DB_MAX_RETRY_DELAY", "0"),
            ("DB_HEALTH_CHECK_INTERVAL", "0"),
            ("DB_HEALTH_CHECK_INTERVAL", "-1"),
            ("METRICS_REUSE_WINDOW", "-1"),
            ("METRICS_REUSE_WINDOW", "10s"),
            ("METRICS_SCRAPE_MAX_TIMEOUT", "0"),
            ("METRICS_SCRAPE_MAX_TIMEOUT", "2.5"),
        ] {
            let err = config(&[(key, value)]).unwrap_err().to_string();
            assert!(err.contains(key), "{key}={value:?}: {err}");
        }
    }
}
