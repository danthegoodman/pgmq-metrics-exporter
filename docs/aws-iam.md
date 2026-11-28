# AWS RDS IAM authentication

With `DB_USE_AWS_IAM_AUTH=true`, the exporter authenticates to RDS or Aurora PostgreSQL with an
[IAM auth token](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/UsingWithRDS.IAMDBAuth.html)
instead of a password.

## How it works

- The token is signed locally for the database's endpoint (`DB_AWS_RDS_HOST`, or `PGHOST` when
  that's unset), port (`PGPORT`) and user (`PGUSER`), using AWS credentials and region from the SDK's default provider chain:
  environment variables, shared config/credentials files, web identity (EKS IRSA), the container
  credentials endpoint (ECS task roles, EKS Pod Identity), or the EC2 instance profile. See
  [Configuration](configuration.md#aws-read-by-the-aws-sdk-only-with-db_use_aws_iam_authtrue)
  for the variables involved.
- Tokens are valid for 15 minutes but are only checked when a connection is opened, so the
  exporter generates a fresh token for every connection attempt. A long-lived connection is
  unaffected by token expiry.
- The AWS configuration (including the region) is loaded on the first connection attempt, not
  at startup, so a slow region lookup (EC2 instance metadata, when no region is configured)
  never delays the HTTP server.
- If a token can't be generated (for example, no credentials are available), the attempt counts
  as a failed connection: the exporter logs it, increments `pgmq_db_connection_errors_total`,
  and retries with backoff. `/db-livez` reports `503` meanwhile.
- `PGPASSWORD` and `PGPASSFILE` are ignored.
- The token must be signed for the instance's endpoint name. If you reach the database through
  a different host (a tunnel, a proxy, or a local port forward), set `PGHOST` to the host you
  connect to and `DB_AWS_RDS_HOST` to the endpoint name. (Alternatively, keep `PGHOST` as the
  endpoint name and put the IP address you connect to in `PGHOSTADDR`; that also keeps
  `PGSSLMODE=verify-full` working, since the server's certificate names the endpoint.)

## TLS

RDS only accepts IAM tokens over TLS, so when `PGSSLMODE` is unset (or empty) it defaults to
`require` in this mode. That encrypts the connection but does not verify the server. To verify
it, set `PGSSLMODE=verify-full` and point `PGSSLROOTCERT` at the
[RDS CA bundle](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/UsingWithRDS.SSL.html).
The RDS CA isn't in the container image's system trust store, so it has to be given here (or
through `SSL_CERT_FILE`; see [Server certificates](configuration.md#server-certificates)).

## Setup

1. Enable IAM database authentication on the RDS instance or Aurora cluster.
2. Create the database user and allow it to log in with IAM. It also needs read access to pgmq
   (see [database permissions](how-it-works.md#database-permissions)).
   ```sql
   CREATE ROLE pgmq_metrics LOGIN;
   GRANT rds_iam TO pgmq_metrics;
   GRANT pg_read_all_data TO pgmq_metrics;
   ```
3. Allow the exporter's IAM principal to connect as that user:
   ```json
   {
     "Effect": "Allow",
     "Action": "rds-db:connect",
     "Resource": "arn:aws:rds-db:REGION:ACCOUNT:dbuser:DB_RESOURCE_ID/pgmq_metrics"
   }
   ```
4. Run the exporter without a password:
   ```sh
   PGHOST=mydb.xxxx.us-east-1.rds.amazonaws.com \
   PGDATABASE=app \
   PGUSER=pgmq_metrics \
   PGSSLMODE=verify-full \
   PGSSLROOTCERT=/certs/global-bundle.pem \
   AWS_REGION=us-east-1 \
   DB_USE_AWS_IAM_AUTH=true \
   pgmq-metrics-exporter
   ```

On EKS, give the pod's service account an IAM role (IRSA or Pod Identity); the SDK picks up the
injected credentials automatically. See the [Kubernetes example](kubernetes.md).
