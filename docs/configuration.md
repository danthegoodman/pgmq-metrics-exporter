# Configuration

The exporter is configured only through environment variables; it takes no command-line
arguments. This page lists every variable that affects it: the exporter's own, and those read by
the libraries it is built on (sqlx, the AWS SDK, tokio, tracing).

## Database connection

The connection is configured with the standard
[libpq environment variables](https://www.postgresql.org/docs/current/libpq-envars.html), a
connection URL in `DATABASE_URL`, or both. The variables below are the ones the exporter's
Postgres driver (sqlx 0.9) reads; other libpq variables are ignored.

`DATABASE_URL` takes the form `postgres://user:password@host:port/database?sslmode=require`.
Whatever the URL sets overrides the matching variable below; anything it leaves out still comes
from those variables. Supported query parameters include `sslmode`, `sslrootcert`, `sslcert`,
`sslkey`, `application_name` and `options`. libpq's `key=value` connection strings are not
supported.

| Variable        | Default | Description |
|-----------------|---------|-------------|
| `PGHOST`        | `localhost` | Database host, or a Unix socket directory. |
| `PGHOSTADDR`    |         | Numeric IP address to connect to, skipping DNS lookup of `PGHOST`. |
| `PGPORT`        | `5432`  | Database port. |
| `PGUSER`        | the OS user (`nonroot` in the container image) | Database user. |
| `PGPASSWORD`    |         | Password. Ignored when `DB_USE_AWS_IAM_AUTH` is on. |
| `PGPASSFILE`    | `~/.pgpass` | Password file, used when `PGPASSWORD` is unset. |
| `PGDATABASE`    | the user name | Database name. |
| `PGSSLMODE`     | `prefer`; `require` when `DB_USE_AWS_IAM_AUTH` is on | `disable`, `allow`, `prefer`, `require`, `verify-ca` or `verify-full`. An empty value counts as unset. |
| `PGSSLROOTCERT` |         | Extra CA certificate(s) trusted when verifying the server (`verify-ca`/`verify-full`) |
| `PGSSLCERT`     |         | Client certificate file. |
| `PGSSLKEY`      |         | Client private key file. |
| `PGAPPNAME`     | `pgmq-metrics-exporter` | `application_name` reported to Postgres. An empty value counts as unset. |
| `PGOPTIONS`     |         | Extra server options, e.g. `-c search_path=app`. |

### Statement timeout

A `statement_timeout` set in PGOPTIONS (or on the role or database) is applied as the default timeout for the database connection. When performing a metrics scrape, the statement timeout may be decreased to either METRICS_SCRAPE_MAX_TIMEOUT or the Prometheus header-specified timeout value.

### Server certificates

With `PGSSLMODE=verify-ca` or `verify-full`, the server's certificate is checked against the
system trust store plus any `PGSSLROOTCERT`. In the container image the system store is Debian's
CA bundle (the public CAs). To trust a private CA, either point `PGSSLROOTCERT` at it, or replace
the system store with `SSL_CERT_FILE` (a PEM bundle) or `SSL_CERT_DIR`. Those two also apply to
the AWS SDK's HTTPS calls, so one bundle can cover both.

## Exporter

Empty values are treated as unset. Durations are whole seconds, greater than zero unless noted. Booleans are
`true`/`false`/`1`/`0`, case-insensitive. An invalid value stops startup with an error naming the
variable.

| Variable                       | Default        | Description |
|--------------------------------|----------------|-------------|
| `SERVER_ADDR`                  | all interfaces | IP address the HTTP server binds to. Default is `[::]` which permits both ipv6 & ipv4 connections (under most default system configs). Accepts either an ip address or `localhost`.|
| `SERVER_PORT`                  | `9090`         | HTTP port. |
| `DB_USE_AWS_IAM_AUTH`          | `false`        | Authenticate with an AWS RDS IAM auth token instead of a password. See [AWS RDS IAM authentication](aws-iam.md). |
| `DB_AWS_RDS_HOST`              |                | With `DB_USE_AWS_IAM_AUTH`: the RDS endpoint the auth token is signed for, when it differs from `PGHOST`. Defaults to `PGHOST`. |
| `DB_CONNECT_TIMEOUT`           | `5`            | Seconds allowed for opening a connection. Also bounds the connection health check. |
| `DB_MAX_RETRY_DELAY`           | `30`           | Cap on the exponential backoff between reconnect attempts (1s, 2s, 4s, … up to this). |
| `DB_HEALTH_CHECK_INTERVAL`     | `10`           | Seconds between pings of the idle database connection, to notice a dropped connection between scrapes. |
| `METRICS_REUSE_WINDOW`         | `10`           | Seconds for which one scrape's query result is reused by later scrapes instead of querying again. `0` disables reuse; scrapes that arrive while a query is running always share it. |
| `METRICS_SCRAPE_MAX_TIMEOUT`   | `30`           | Seconds a scrape may take. Prometheus sends a header that may limit an individual scrape to a smaller timeout. |

## Runtime

| Variable               | Default          | Description |
|------------------------|------------------|-------------|
| `RUST_LOG`             | `info`           | Log filter, in [`tracing-subscriber` `EnvFilter` syntax](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html), e.g. `debug` or `info,pgmq_metrics_exporter=debug`. Logs are always JSON, one object per line, on stdout. |
| `TOKIO_WORKER_THREADS` | `2`              | Async runtime worker threads. The exporter needs very little, so the default is 2 rather than tokio's usual one per CPU. An empty value counts as unset. |

## AWS (read by the AWS SDK, only with `DB_USE_AWS_IAM_AUTH=true`)

The RDS auth token is signed locally; the SDK only makes network calls to obtain credentials
(STS, SSO, the container credentials endpoint, or EC2 instance metadata). These variables are read
by the AWS SDK for Rust's default provider chain (aws-config 1.13).

**Region** (the database's region, used to sign the token):

| Variable             | Description |
|----------------------|-------------|
| `AWS_REGION`         | Region, e.g. `us-east-1`. |
| `AWS_DEFAULT_REGION` | Fallback when `AWS_REGION` is unset. |

If neither is set, the region comes from the active profile, then from EC2 instance metadata.

**Credentials**, tried in this order:

| Source | Variables |
|--------|-----------|
| Environment | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` (temporary credentials), `AWS_ACCOUNT_ID` |
| Shared config / credentials files | `AWS_PROFILE` (default `default`), `AWS_CONFIG_FILE` (default `~/.aws/config`), `AWS_SHARED_CREDENTIALS_FILE` (default `~/.aws/credentials`), `AWS_LOGIN_CACHE_DIRECTORY` |
| Web identity (EKS IRSA) | `AWS_ROLE_ARN`, `AWS_WEB_IDENTITY_TOKEN_FILE`, `AWS_ROLE_SESSION_NAME` |
| Container (ECS task role, EKS Pod Identity) | `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`, `AWS_CONTAINER_CREDENTIALS_FULL_URI`, `AWS_CONTAINER_AUTHORIZATION_TOKEN`, `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` |
| EC2 instance profile | `AWS_EC2_METADATA_DISABLED`, `AWS_EC2_METADATA_SERVICE_ENDPOINT`, `AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE` (`IPv4`/`IPv6`) |

On EKS and ECS these are normally injected for you.

**Endpoints and retries** for those credential calls:

| Variable | Description |
|----------|-------------|
| `AWS_ENDPOINT_URL` | Override the endpoint for all AWS services (e.g. for an emulator or a VPC endpoint). |
| `AWS_IGNORE_CONFIGURED_ENDPOINT_URLS` | Ignore endpoint overrides from the environment and config files. |
| `AWS_USE_FIPS_ENDPOINT`, `AWS_USE_DUALSTACK_ENDPOINT` | Use FIPS / dual-stack endpoints. |
| `AWS_MAX_ATTEMPTS`, `AWS_RETRY_MODE` | Retry behavior (`standard` or `adaptive`). |
| `AWS_DISABLE_CLOCK_SKEW_CORRECTION`, `AWS_SDK_UA_APP_ID` | Clock-skew correction; app ID added to the User-Agent. |

**Networking** for those credential calls:

| Variable | Description |
|----------|-------------|
| `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY` | Proxy settings. |
| `SSL_CERT_FILE`, `SSL_CERT_DIR` | Override the system trust store. This applies to the Postgres connection too (see [Server certificates](#server-certificates)). |
