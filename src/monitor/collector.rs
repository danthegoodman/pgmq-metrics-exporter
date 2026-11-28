//! Polling pgmq, and a `prometheus-client` collector exposing the latest poll.

use std::{sync::Arc, time::Duration};

use prometheus_client::{
    collector::Collector,
    encoding::{DescriptorEncoder, EncodeMetric},
    metrics::{MetricType, counter::ConstCounter, gauge::ConstGauge},
    registry::Unit,
};
use sqlx::{PgConnection, Row, postgres::PgRow};

use super::LatestPoll;
use crate::db::{Db, DbError};

/// Per-queue statistics as reported by `pgmq.metrics_all()`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct QueueStats {
    queue_name: String,
    queue_length: i64,
    /// Only reported by pgmq >= 1.5.
    queue_visible_length: Option<i64>,
    newest_msg_age_sec: Option<i64>,
    oldest_msg_age_sec: Option<i64>,
    total_messages: i64,
    /// Only reported by pgmq >= 1.13, and only for partitioned queues.
    default_partition_length: Option<i64>,
}

// Reading through to_jsonb() keeps this working across pgmq versions whose
// metrics_all() returns different columns (and column types).
const ALL_QUEUES_SQL: &str = "
SELECT
    m.queue_name::text                          AS queue_name,
    COALESCE((j->>'queue_length')::bigint, 0)   AS queue_length,
    (j->>'queue_visible_length')::bigint        AS queue_visible_length,
    (j->>'newest_msg_age_sec')::bigint          AS newest_msg_age_sec,
    (j->>'oldest_msg_age_sec')::bigint          AS oldest_msg_age_sec,
    COALESCE((j->>'total_messages')::bigint, 0) AS total_messages,
    (j->>'default_partition_length')::bigint    AS default_partition_length
FROM pgmq.metrics_all() AS m
CROSS JOIN LATERAL to_jsonb(m) AS j
ORDER BY m.queue_name
";

fn queue_stats(row: PgRow) -> Result<QueueStats, sqlx::Error> {
    Ok(QueueStats {
        queue_name: row.try_get("queue_name")?,
        queue_length: row.try_get("queue_length")?,
        queue_visible_length: row.try_get("queue_visible_length")?,
        newest_msg_age_sec: row.try_get("newest_msg_age_sec")?,
        oldest_msg_age_sec: row.try_get("oldest_msg_age_sec")?,
        total_messages: row.try_get("total_messages")?,
        default_partition_length: row.try_get("default_partition_length")?,
    })
}

/// Whether pgmq is installed, and its version when it's installed as an
/// extension. pgmq can also be installed by running its SQL script directly
/// (no `CREATE EXTENSION`); that creates the same `pgmq` schema and functions
/// but records no version anywhere (reported as `unknown`).
const INSTALLED_SQL: &str = "
SELECT
    EXISTS (
        SELECT 1
        FROM pg_catalog.pg_proc p
        JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
        WHERE n.nspname = 'pgmq' AND p.proname = 'metrics_all'
    ) AS installed,
    (SELECT extversion::text FROM pg_catalog.pg_extension WHERE extname = 'pgmq') AS version
";

/// What one poll of pgmq returns.
#[derive(Debug)]
pub(super) struct Polled {
    /// `None` when pgmq is installed without the extension.
    pgmq_version: Option<String>,
    /// Ordered by queue name.
    queues: Vec<QueueStats>,
}

/// Reads the pgmq version (if installed as an extension) and every queue's
/// statistics, in one borrow of the connection. `Ok(None)` if pgmq isn't
/// installed, either as an extension or from its SQL script.
pub(super) async fn poll(db: &Db, timeout: Duration) -> Result<Option<Polled>, DbError> {
    db.run(timeout, |conn: &mut PgConnection| {
        Box::pin(async move {
            let (installed, pgmq_version): (bool, Option<String>) =
                sqlx::query_as(INSTALLED_SQL).fetch_one(&mut *conn).await?;
            if !installed {
                return Ok(None);
            }
            let queues = sqlx::query(ALL_QUEUES_SQL)
                .fetch_all(&mut *conn)
                .await?
                .into_iter()
                .map(queue_stats)
                .collect::<Result<_, _>>()?;
            Ok(Some(Polled {
                pgmq_version,
                queues,
            }))
        })
    })
    .await
}

/// Exposes the latest poll: `pgmq_metrics_up`, `pgmq_info`, `pgmq_queues`
/// and the per-queue metrics. Encoded on every scrape; a collector rather than
/// individual metrics because the set of queues changes from poll to poll.
#[derive(Debug)]
pub(super) struct PgmqCollector {
    latest: Arc<LatestPoll>,
}

impl PgmqCollector {
    pub(super) fn new(latest: Arc<LatestPoll>) -> Self {
        Self { latest }
    }
}

/// Encodes a single unlabelled sample.
fn single(
    encoder: &mut DescriptorEncoder,
    name: &str,
    help: &str,
    metric: impl EncodeMetric,
) -> Result<(), std::fmt::Error> {
    let metric_encoder = encoder.encode_descriptor(name, help, None, metric.metric_type())?;
    metric.encode(metric_encoder)
}

/// Encodes one sample per queue, labelled `queue`. Queues for which `value`
/// returns `None` are skipped, and a family with no samples is omitted.
fn per_queue<M: EncodeMetric>(
    encoder: &mut DescriptorEncoder,
    queues: &[QueueStats],
    name: &str,
    help: &str,
    unit: Option<&Unit>,
    value: impl Fn(&QueueStats) -> Option<M>,
) -> Result<(), std::fmt::Error> {
    let samples: Vec<_> = queues
        .iter()
        .filter_map(|q| Some((q.queue_name.as_str(), value(q)?)))
        .collect();
    let Some((_, first)) = samples.first() else {
        return Ok(());
    };
    let mut family = encoder.encode_descriptor(name, help, unit, first.metric_type())?;
    for (queue, metric) in samples {
        metric.encode(family.encode_family(&[("queue", queue)])?)?;
    }
    Ok(())
}

impl Collector for PgmqCollector {
    fn encode(&self, mut encoder: DescriptorEncoder) -> Result<(), std::fmt::Error> {
        let polled = self.latest.get();
        single(
            &mut encoder,
            "pgmq_metrics_up",
            "Whether the most recent poll of pgmq queue metrics succeeded (1) or failed (0).",
            ConstGauge::new(i64::from(polled.is_some())),
        )?;
        // Without a successful poll, nothing about pgmq is known.
        let Some(polled) = polled else {
            return Ok(());
        };
        let queues = polled.queues.as_slice();
        let seconds = Some(&Unit::Seconds);

        let version = polled.pgmq_version.as_deref().unwrap_or("unknown");
        let mut family = encoder.encode_descriptor(
            "pgmq_info",
            "The installed pgmq version. Always 1. The version is unknown when pgmq is installed from its SQL script rather than as an extension.",
            None,
            MetricType::Gauge,
        )?;
        ConstGauge::new(1).encode(family.encode_family(&[("version", version)])?)?;
        single(
            &mut encoder,
            "pgmq_queues",
            "Number of pgmq queues.",
            ConstGauge::new(queues.len() as i64),
        )?;

        per_queue(
            &mut encoder,
            queues,
            "pgmq_queue_length",
            "Number of messages currently in the queue, including invisible (in-flight) messages.",
            None,
            |q| Some(ConstGauge::new(q.queue_length)),
        )?;
        per_queue(
            &mut encoder,
            queues,
            "pgmq_queue_visible_length",
            "Number of messages currently visible (readable) in the queue. Requires pgmq >= 1.5.",
            None,
            |q| q.queue_visible_length.map(ConstGauge::new),
        )?;
        per_queue(
            &mut encoder,
            queues,
            "pgmq_queue_oldest_message_age",
            "Age of the oldest message in the queue. 0 when the queue is empty.",
            seconds,
            |q| Some(ConstGauge::new(q.oldest_msg_age_sec.unwrap_or(0))),
        )?;
        per_queue(
            &mut encoder,
            queues,
            "pgmq_queue_newest_message_age",
            "Age of the newest message in the queue. 0 when the queue is empty.",
            seconds,
            |q| Some(ConstGauge::new(q.newest_msg_age_sec.unwrap_or(0))),
        )?;
        per_queue(
            &mut encoder,
            queues,
            "pgmq_queue_messages",
            "Total number of messages ever sent to the queue.",
            None,
            |q| Some(ConstCounter::new(q.total_messages.max(0) as u64)),
        )?;
        per_queue(
            &mut encoder,
            queues,
            "pgmq_queue_default_partition_messages",
            "Estimated number of messages in a partitioned queue's default partitions (queue and archive). Non-zero means pg_partman maintenance is failing for the queue. Requires pgmq >= 1.13; absent for queues that aren't partitioned.",
            None,
            |q| q.default_partition_length.map(ConstGauge::new),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prometheus_client::{encoding::prometheus_text, registry::Registry};

    fn latest(polled: Option<Polled>) -> Arc<LatestPoll> {
        let latest = Arc::new(LatestPoll::default());
        latest.set(polled);
        latest
    }

    fn populated() -> Polled {
        Polled {
            pgmq_version: Some("1.13.2".into()),
            queues: vec![QueueStats {
                queue_name: "orders".into(),
                queue_length: 5,
                queue_visible_length: Some(4),
                newest_msg_age_sec: Some(1),
                oldest_msg_age_sec: None,
                total_messages: 42,
                default_partition_length: Some(7),
            }],
        }
    }

    /// Encodes only what `PgmqCollector` emits.
    fn encode(latest: Arc<LatestPoll>) -> String {
        let mut registry = Registry::default();
        registry.register_collector(Box::new(PgmqCollector::new(latest)));
        let mut out = String::new();
        prometheus_text::encode(&mut out, &registry).unwrap();
        out
    }

    const UP_HELP: &str = "# HELP pgmq_metrics_up Whether the most recent poll of pgmq queue metrics succeeded (1) or failed (0).
# TYPE pgmq_metrics_up gauge
";

    #[test]
    fn encodes_queue_metrics() {
        let expected = UP_HELP.to_owned()
            + "\
pgmq_metrics_up 1
# HELP pgmq_info The installed pgmq version. Always 1. The version is unknown when pgmq is installed from its SQL script rather than as an extension.
# TYPE pgmq_info gauge
pgmq_info{version=\"1.13.2\"} 1
# HELP pgmq_queues Number of pgmq queues.
# TYPE pgmq_queues gauge
pgmq_queues 1
# HELP pgmq_queue_length Number of messages currently in the queue, including invisible (in-flight) messages.
# TYPE pgmq_queue_length gauge
pgmq_queue_length{queue=\"orders\"} 5
# HELP pgmq_queue_visible_length Number of messages currently visible (readable) in the queue. Requires pgmq >= 1.5.
# TYPE pgmq_queue_visible_length gauge
pgmq_queue_visible_length{queue=\"orders\"} 4
# HELP pgmq_queue_oldest_message_age_seconds Age of the oldest message in the queue. 0 when the queue is empty.
# TYPE pgmq_queue_oldest_message_age_seconds gauge
pgmq_queue_oldest_message_age_seconds{queue=\"orders\"} 0
# HELP pgmq_queue_newest_message_age_seconds Age of the newest message in the queue. 0 when the queue is empty.
# TYPE pgmq_queue_newest_message_age_seconds gauge
pgmq_queue_newest_message_age_seconds{queue=\"orders\"} 1
# HELP pgmq_queue_messages_total Total number of messages ever sent to the queue.
# TYPE pgmq_queue_messages_total counter
pgmq_queue_messages_total{queue=\"orders\"} 42
# HELP pgmq_queue_default_partition_messages Estimated number of messages in a partitioned queue's default partitions (queue and archive). Non-zero means pg_partman maintenance is failing for the queue. Requires pgmq >= 1.13; absent for queues that aren't partitioned.
# TYPE pgmq_queue_default_partition_messages gauge
pgmq_queue_default_partition_messages{queue=\"orders\"} 7
";
        assert_eq!(encode(latest(Some(populated()))), expected);
    }

    #[test]
    fn reads_the_latest_poll_at_encode_time() {
        let latest = latest(None);
        let mut registry = Registry::default();
        registry.register_collector(Box::new(PgmqCollector::new(latest.clone())));
        latest.set(Some(populated()));
        let mut out = String::new();
        prometheus_text::encode(&mut out, &registry).unwrap();
        assert!(
            out.contains("pgmq_queue_length{queue=\"orders\"} 5"),
            "{out}"
        );
    }

    #[test]
    fn a_failed_poll_reports_only_down() {
        let expected = UP_HELP.to_owned() + "pgmq_metrics_up 0\n";
        assert_eq!(encode(latest(None)), expected);
    }

    #[test]
    fn reports_an_unknown_version_for_a_sql_install() {
        let mut polled = populated();
        polled.pgmq_version = None;
        let out = encode(latest(Some(polled)));
        assert!(out.contains("pgmq_info{version=\"unknown\"} 1"), "{out}");
    }

    #[test]
    fn omits_visible_length_for_old_pgmq() {
        let mut polled = populated();
        polled.queues[0].queue_visible_length = None;
        let out = encode(latest(Some(polled)));
        assert!(!out.contains("pgmq_queue_visible_length"), "{out}");
        assert!(
            out.contains("pgmq_queue_length{queue=\"orders\"} 5"),
            "{out}"
        );
    }

    #[test]
    fn omits_default_partition_messages_for_unpartitioned_queues() {
        let mut polled = populated();
        polled.queues[0].default_partition_length = None;
        let out = encode(latest(Some(polled)));
        assert!(
            !out.contains("pgmq_queue_default_partition_messages"),
            "{out}"
        );
        assert!(
            out.contains("pgmq_queue_length{queue=\"orders\"} 5"),
            "{out}"
        );
    }
}
