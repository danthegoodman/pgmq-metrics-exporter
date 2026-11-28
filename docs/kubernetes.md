# Kubernetes example

A complete example: a Secret with the database password, a Deployment, a Service, and a
Prometheus Operator `ServiceMonitor`. Replace `OWNER`, the database settings, and the namespace
to suit.

Run a **single replica**: each replica polls the database and holds its own connection, and
Prometheus would scrape duplicate series. The exporter starts in about a second, so a brief gap
during rollouts or rescheduling is usually fine.

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: pgmq-metrics-exporter
  namespace: monitoring
type: Opaque
stringData:
  password: change-me
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: pgmq-metrics-exporter
  namespace: monitoring
  labels:
    app.kubernetes.io/name: pgmq-metrics-exporter
spec:
  replicas: 1
  selector:
    matchLabels:
      app.kubernetes.io/name: pgmq-metrics-exporter
  template:
    metadata:
      labels:
        app.kubernetes.io/name: pgmq-metrics-exporter
    spec:
      securityContext:
        runAsNonRoot: true
        seccompProfile:
          type: RuntimeDefault
      containers:
        - name: pgmq-metrics-exporter
          image: ghcr.io/danthegoodman/pgmq-metrics-exporter:1
          ports:
            - name: metrics
              containerPort: 9090
          env:
            - name: PGHOST
              value: postgres.database.svc.cluster.local
            - name: PGDATABASE
              value: app
            - name: PGUSER
              value: pgmq_metrics
            - name: PGPASSWORD
              valueFrom:
                secretKeyRef:
                  name: pgmq-metrics-exporter
                  key: password
            - name: PGSSLMODE
              value: require
          livenessProbe:
            httpGet:
              path: /healthz
              port: metrics
            periodSeconds: 10
          resources:
            requests:
              cpu: 10m
              memory: 16Mi
            limits:
              memory: 64Mi
          securityContext:
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities:
              drop: ["ALL"]
---
apiVersion: v1
kind: Service
metadata:
  name: pgmq-metrics-exporter
  namespace: monitoring
  labels:
    app.kubernetes.io/name: pgmq-metrics-exporter
spec:
  selector:
    app.kubernetes.io/name: pgmq-metrics-exporter
  ports:
    - name: metrics
      port: 9090
      targetPort: metrics
---
# Requires the Prometheus Operator. Without it, scrape the Service directly
# from your Prometheus configuration instead. Your prometheus configuration 
# may also support the older style service annotations. 
apiVersion: monitoring.coreos.com/v1
kind: ServiceMonitor
metadata:
  name: pgmq-metrics-exporter
  namespace: monitoring
spec:
  selector:
    matchLabels:
      app.kubernetes.io/name: pgmq-metrics-exporter
  endpoints:
    - port: metrics
      interval: 60s
```

## Probes

The example uses only a **liveness probe on `/healthz`**, which checks that the process is serving
HTTP. A database outage never restarts the pod or takes it out of the Service: the exporter
reconnects on its own, and Prometheus keeps scraping it throughout, so you can see the outage in
`pgmq_metrics_up` (`0`) and `pgmq_db_connection_errors_total` (rising) and alert on them.

There's deliberately **no readiness probe**.

### Using `/db-livez`

`/db-livez` returns `503` while the database connection is down. It's available if you'd rather
Kubernetes react to a lost connection than leave it to the exporter:

- As a **liveness probe**, Kubernetes restarts the container after the probe keeps failing,
  for those who prefer a restart on connection failure.
- As a **readiness probe**, Kubernetes takes the pod out of the Service while the connection is
  down, without restarting it.

Either way, you lose sight of the outage from the metrics. With a readiness probe, a
ServiceMonitor stops scraping the pod, so `pgmq_metrics_up 0` and the rising
`pgmq_db_connection_errors_total` never reach Prometheus (the target just disappears). With a
liveness probe, each restart also resets `pgmq_db_connection_errors_total`. Restarting rarely
helps either: the exporter already reconnects with backoff.

```yaml
          # Only if you want a restart on database connection failure; see above.
          livenessProbe:
            httpGet:
              path: /db-livez
              port: metrics
            periodSeconds: 10
            failureThreshold: 6  # about a minute of failures before a restart
```

## AWS RDS IAM authentication

To use [IAM authentication](aws-iam.md) on EKS, run the pod under a service account bound to an
IAM role, drop the password, and configure a pod identity association

In the Deployment, set `serviceAccountName: pgmq-metrics-exporter`, remove `PGPASSWORD` (and the Secret),
and add:

```yaml
            - name: DB_USE_AWS_IAM_AUTH
              value: "true"
            - name: AWS_REGION
              value: us-east-1
            - name: PGSSLMODE
              value: verify-full
            - name: PGSSLROOTCERT
              value: /certs/global-bundle.pem
```

Mount the [RDS CA bundle](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/UsingWithRDS.SSL.html) at `/certs/global-bundle.pem` from a ConfigMap.
