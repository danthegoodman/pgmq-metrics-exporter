# Metrics

Each scrape of `/metrics` queries pgmq, so values are current as of the scrape (or up to
`METRICS_REUSE_WINDOW` old when a recent result is reused; see [How it works](how-it-works.md)).

## Queue metrics

Labelled with `queue`, one series per pgmq queue.

| Metric | Type | Description |
|--------|------|-------------|
| `pgmq_queue_length` | gauge | Messages in the queue, including invisible (in-flight) ones. |
| `pgmq_queue_visible_length` | gauge | Messages currently visible (readable). Only reported by pgmq ≥ 1.5; absent otherwise. |
| `pgmq_queue_oldest_message_age_seconds` | gauge | Age of the oldest message. `0` when the queue is empty. |
| `pgmq_queue_newest_message_age_seconds` | gauge | Age of the newest message. `0` when the queue is empty. |
| `pgmq_queue_messages_total` | counter | Messages ever sent to the queue (from the queue's message-id sequence). |
| `pgmq_queue_default_partition_messages` | gauge | Partitioned queues only: estimated messages in the queue's and its archive's default partitions. Messages land there when pg_partman maintenance is failing, so alert on anything above `0`. An estimate from the planner's statistics (`pg_class.reltuples`), so it updates after `ANALYZE` or autovacuum. Only reported by pgmq ≥ 1.13, and only for partitioned queues; absent otherwise. |

## pgmq metrics

| Metric | Type | Labels | Description |
|--------|------|--------|-------------|
| `pgmq_queues` | gauge | | Number of queues. Absent when the query failed or pgmq isn't installed. |
| `pgmq_info` | gauge | `version` | Installed pgmq version. Always `1`. `version="unknown"` when pgmq is installed from its SQL script rather than as an extension (only the extension records a version). Absent when the query failed or pgmq isn't installed. |

## Exporter metrics

About the exporter itself. Always present.

| Metric | Type | Labels | Description |
|--------|------|--------|-------------|
| `pgmq_metrics_up` | gauge | | `1` if this scrape's query of pgmq succeeded, `0` if it failed or pgmq isn't installed. |
| `pgmq_db_connection_errors_total` | counter | `reason` | Database connection errors. `reason="connect_failed"`: a connection attempt failed (each retry counts). `reason="dropped"`: an established connection was discarded (a connection-level error, a timed-out query, or a failed health check). Both series exist from startup. |

When the query fails or pgmq isn't installed, `pgmq_metrics_up` is `0`, and `pgmq_info`,
`pgmq_queues` and the per-queue series are absent: the exporter doesn't report values it couldn't
read. `pgmq_queues 0` always means pgmq is installed and has no queues.

`/metrics` lists the exporter metrics first, then the pgmq metrics, then the queue metrics.

## Formats

`/metrics` honors the `Accept` header, including q-values:

- `application/openmetrics-text` (version `1.0.0`, `0.0.1`, or unspecified) →
  `application/openmetrics-text; version=1.0.0; charset=utf-8`
- anything else, or no `Accept` header → `text/plain; version=0.0.4; charset=utf-8`

Prometheus 2.x and 3.x prefer OpenMetrics by default. In OpenMetrics, counter families are named
without the `_total` suffix (e.g. `# TYPE pgmq_queue_messages counter`) and units are declared
with `# UNIT`.

## Example alerts

```yaml
groups:
  - name: pgmq
    rules:
      - alert: PgmqExporterDown
        expr: up{job="pgmq-metrics-exporter"} == 0
        for: 5m
      - alert: PgmqPollFailing
        expr: pgmq_metrics_up == 0
        for: 5m
      - alert: PgmqQueueBacklog
        expr: pgmq_queue_oldest_message_age_seconds > 600
        for: 10m
      - alert: PgmqCannotConnect
        expr: increase(pgmq_db_connection_errors_total{reason="connect_failed"}[15m]) > 5
      - alert: PgmqConnectionsDropping
        expr: increase(pgmq_db_connection_errors_total{reason="dropped"}[1h]) > 3
```
