# pgmq-metrics-exporter

A Prometheus / OpenMetrics exporter for [pgmq](https://github.com/pgmq/pgmq), the Postgres message queue.

In a nutshell, it runs `select * from pgmq.metrics_all()` and ships it out as a metric series.

Features:
* Supports installation as extension or SQL script
* Reasonably sane defaults with [plenty of knobs](docs/configuration.md)
* Supports [AWS RDS IAM authentication](docs/aws-iam.md)

## Quick start

Supply a postgres connection and start reading metrics!

```sh
# Use libpq variables
docker run --rm -p 9090:9090 \
  -e PGHOST=db.example.com -e PGDATABASE=app \
  -e PGUSER=pgmq_metrics -e PGPASSWORD=secret \
  ghcr.io/danthegoodman/pgmq-metrics-exporter:latest

# Or a DATABASE_URL
docker run --rm -p 9090:9090 \
  -e DATABASE_URL=postgres://pgmq_metrics:secret@db.example.com/app \
  ghcr.io/danthegoodman/pgmq-metrics-exporter:latest

# and read the metrics!
curl localhost:9090/metrics
```

There's also an example [set of Kubernetes manifests](docs/kubernetes.md).

## Metrics

| Metric                                  | Description                                                |
|-----------------------------------------|------------------------------------------------------------|
| `pgmq_queues`                           | Number of queues.                                          |
| `pgmq_queue_length`                     | Number of messages in the queue, including in-flight ones. |
| `pgmq_queue_visible_length`             | Number of readable messages (pgmq ≥ 1.5).                  |
| `pgmq_queue_oldest_message_age_seconds` | Age of the oldest message.                                 |
| `pgmq_queue_newest_message_age_seconds` | Age of the newest message.                                 |
| `pgmq_queue_messages_total`             | Number of messages ever sent to the queue.                 |
| `pgmq_queue_default_partition_messages` | Number of messages in default partitions (pgmq ≥ 1.13).    |

Plus the pgmq version and exporter self-metrics (`pgmq_metrics_up` and connection errors). See
[Metrics](docs/metrics.md) for the full list, semantics, and example alerts.

## Documentation

- [Configuration](docs/configuration.md): every environment variable that affects the exporter
- [Metrics](docs/metrics.md): full reference and example alerts
- [How it works](docs/how-it-works.md): polling, the database connection, database permissions
- [AWS RDS IAM authentication](docs/aws-iam.md)
- [Kubernetes example](docs/kubernetes.md)
- [Contributing](CONTRIBUTING.md): building, testing, releases

## License

[MIT](LICENSE)
