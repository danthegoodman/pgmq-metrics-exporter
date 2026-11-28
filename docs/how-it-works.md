# How it works

## Polling

The exporter queries pgmq when Prometheus scrapes `/metrics`, so every scrape reports current
values. One query reads the pgmq version and every queue's statistics (`pgmq.metrics_all()`), on
the exporter's single database connection.

pgmq counts as installed when the database has a `pgmq.metrics_all()` function, so both ways of
installing it work: as an extension (`CREATE EXTENSION pgmq`), or by running its SQL script
directly. Only the extension records a version, so a SQL install reports
`pgmq_info{version="unknown"}`.

- **Shared queries.** Scrapes that arrive while a query is running wait for it and use its
  result. A result younger than `METRICS_REUSE_WINDOW` (10s by default) is reused instead of
  querying again. Several scrapers, such as an HA Prometheus pair, don't multiply the load.
- **Time limit.** A scrape may take Prometheus's scrape timeout (from its
  `X-Prometheus-Scrape-Timeout-Seconds` header), capped at `METRICS_SCRAPE_MAX_TIMEOUT` (30s by
  default); without the header, `METRICS_SCRAPE_MAX_TIMEOUT`. Before each query, the exporter sets
  the session's `statement_timeout` to that timeout minus 0.5s, or to the session's own
  `statement_timeout` (from the role, database or `PGOPTIONS`) if that's lower. So Postgres
  cancels a slow query, the exporter answers with `pgmq_metrics_up 0` in time, and the connection
  stays open. If the server doesn't answer at all, the exporter gives up at the scrape timeout,
  answers with `pgmq_metrics_up 0`, and reconnects.
- **Failures.** If the query fails, or pgmq isn't installed, `/metrics` still answers `200`, with
  `pgmq_metrics_up 0`, and no `pgmq_info`, `pgmq_queues` or per-queue series. Nothing stale or
  guessed is served.

`pgmq.metrics_all()` counts the rows of every queue table, so with many or very large queues it
is the expensive part. Roughly: 5ms for 100 empty queues, 50ms for 1,000, and 0.2–0.5s for 10,000,
plus about 20ms per million queued messages (measured with all data cached in memory). Scrape less
often, or raise `METRICS_REUSE_WINDOW`, if it shows up in your database load.

## The database connection

The exporter holds a **single** database connection. Polls are serialized on it, and its state
drives `/db-livez`.

The connection is supervised:

- When the connection fails or is dropped (a network error, a timed-out query, a server shutdown,
  `pg_terminate_backend`), it is discarded and reopened with exponential backoff: 1s, 2s, 4s, …
  capped at `DB_MAX_RETRY_DELAY`. Each opening attempt is bounded by `DB_CONNECT_TIMEOUT`.
- An idle connection is pinged every `DB_HEALTH_CHECK_INTERVAL` (10s by default) to notice drops
  between scrapes.
- Ordinary SQL errors (for example a statement cancelled by `statement_timeout`) leave the
  connection in place.
- Every failed attempt increments `pgmq_db_connection_errors_total{reason="connect_failed"}`, and
  every discarded connection `{reason="dropped"}`.
- With IAM auth, a fresh token is generated for every opening attempt.

While the connection is down, `/db-livez` returns `503`, and scrapes answer immediately with
`pgmq_metrics_up 0` and no pgmq data.

## Health endpoints

- `/healthz` returns `200` whenever the process is serving HTTP. Use it for liveness.
- `/db-livez` returns `200` while the main connection is up, otherwise `503`. It reads the
  connection state the exporter keeps in memory and doesn't query the database, so it answers
  instantly. A dropped connection is noticed by the next scrape or by the health check, whichever
  comes first. Using it as a Kubernetes probe hides database outages from the metrics;
  see [Probes](kubernetes.md#probes).

## Database permissions

The exporter only reads. Its role needs to read the pgmq schema, including queue tables created
after the grant. On Postgres 14+ the simplest option is:

```sql
CREATE ROLE pgmq_metrics LOGIN;
GRANT pg_read_all_data TO pgmq_metrics;
```

Or, more narrowly (run the `ALTER DEFAULT PRIVILEGES` statements as the role that creates
queues):

```sql
GRANT USAGE ON SCHEMA pgmq TO pgmq_metrics;
GRANT SELECT ON ALL TABLES IN SCHEMA pgmq TO pgmq_metrics;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA pgmq TO pgmq_metrics;
ALTER DEFAULT PRIVILEGES IN SCHEMA pgmq GRANT SELECT ON TABLES TO pgmq_metrics;
ALTER DEFAULT PRIVILEGES IN SCHEMA pgmq GRANT SELECT ON SEQUENCES TO pgmq_metrics;
```


## Shutdown

On `SIGTERM` or `SIGINT` the HTTP server stops accepting connections, finishes in-flight
requests, closes the main database connection, and exits. Only Unix targets are supported, since shutdown
relies on these signals.
