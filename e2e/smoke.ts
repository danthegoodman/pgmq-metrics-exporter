#!/usr/bin/env node
// Smoke test: builds the exporter's container image and runs it next to
// Postgres+pgmq and Prometheus, as plain Docker containers on a private
// network, then checks the endpoints, Prometheus scraping, scrape-time polling,
// and recovery from a database restart. Runs once per way of installing pgmq:
// as an extension, and from its SQL script (no extension).
//
//   node e2e/smoke.ts                      # both installs, one after the other
//   PGMQ_INSTALL=sql node e2e/smoke.ts     # just one (extension or sql)
//
// The script owns everything it starts (networks, containers) and removes it
// at the end; set KEEP=1 to leave it running (the URLs are printed). Needs
// Docker. Exits non-zero if any check fails.

import { sumFamily } from "./lib/http.ts";
import { check, eventually, failures, note, scenario, summary } from "./lib/reporting.ts";
import { buildExporterImage, RunnerExporterContainer } from "./lib/runner-exporter.ts";
import { RunnerNetwork } from "./lib/runner-network.ts";
import { PGMQ_VERSION, type PgmqInstall, RunnerPostgres } from "./lib/runner-postgres.ts";
import { RunnerPrometheus } from "./lib/runner-prometheus.ts";

const IMAGE = "pgmq-metrics-exporter:smoke";
const INSTALLS: PgmqInstall[] = ["extension", "sql"];

const only = process.env["PGMQ_INSTALL"];
if (only !== undefined && !INSTALLS.includes(only as PgmqInstall)) {
  throw new Error(`PGMQ_INSTALL must be one of ${INSTALLS.join(", ")}, got ${only}`);
}

/** Runs every scenario against a fresh environment with pgmq installed as `install`. */
async function smoke(install: PgmqInstall): Promise<void> {
  const id = `pgmq-metrics-exporter-smoke-${process.pid}-${install}`;
  console.log(`\n## pgmq installed as: ${install}`);
  const network = new RunnerNetwork(id);
  const pg = new RunnerPostgres(`${id}-postgres`, { network: network.name, alias: "postgres", pgmq: install });
  const exporter = new RunnerExporterContainer(
    `${id}-exporter`,
    IMAGE,
    {
      PGHOST: "postgres",
      PGUSER: "postgres",
      PGPASSWORD: "postgres",
      PGDATABASE: "postgres",
      PGSSLMODE: "disable",
      // Short reuse window, health check and retry delay, so the checks below don't wait out the defaults.
      METRICS_REUSE_WINDOW: "1",
      DB_HEALTH_CHECK_INTERVAL: "2",
      DB_MAX_RETRY_DELAY: "2",
      RUST_LOG: "info",
    },
    { network: network.name, alias: "exporter" },
  );
  const prometheus = new RunnerPrometheus(
    `${id}-prometheus`,
    { job: "pgmq-metrics-exporter", targets: ["exporter:9090"], interval: "2s" },
    { network: network.name },
  );

  async function teardown(): Promise<void> {
    await prometheus.remove();
    await exporter.remove();
    await pg.remove();
    await network.remove();
  }

  const failuresBefore = failures();
  let succeeded = false;
  try {
    await teardown();
    console.log("Starting Postgres, the exporter and Prometheus...");
    await network.create();
    await pg.start();
    await pg.sql(`
      SELECT pgmq.create('smoke_orders');
      SELECT pgmq.send('smoke_orders', jsonb_build_object('n', n)) FROM generate_series(1, 3) AS n;
      SELECT pgmq.create('smoke_events');
      SELECT pgmq.create_unlogged('smoke_empty');
    `);
    await exporter.start();
    await prometheus.start();
    note(`exporter ${exporter.base}, Prometheus ${prometheus.base}`);

    await scenario(`${install}: endpoints`, async () => {
      check((await exporter.fetchStatus("/healthz")) === 200, "/healthz returns 200");
      await eventually("/db-livez returns 200", async () => (await exporter.fetchStatus("/db-livez")) === 200);
      await eventually("pgmq_metrics_up is 1", async () => (await exporter.fetchMetric("pgmq_metrics_up")) === 1);
      await eventually(
        "seeded queue length is reported",
        async () => (await exporter.fetchMetric(`pgmq_queue_length{queue="smoke_orders"}`)) === 3,
      );
      const samples = await exporter.fetchAllMetrics();
      check(samples.get("pgmq_queues") === 3, "pgmq_queues is 3");
      // Only the extension records a version.
      const version = install === "extension" ? PGMQ_VERSION : "unknown";
      check(samples.get(`pgmq_info{version="${version}"}`) === 1, `pgmq_info reports version ${version}`);

      const plain = await exporter.get("/metrics");
      check(
        plain.headers.get("content-type") === "text/plain; version=0.0.4; charset=utf-8",
        "Prometheus text by default",
        plain.headers.get("content-type"),
      );
      const om = await exporter.get("/metrics", { Accept: "application/openmetrics-text; version=1.0.0" });
      check(om.body.endsWith("# EOF\n"), "OpenMetrics when requested");
    });

    await scenario(`${install}: scrape-time polling`, async () => {
      // Each scrape polls (the exporter runs with METRICS_REUSE_WINDOW=1).
      await pg.sql("SELECT pgmq.send('smoke_events', '{}'::jsonb)");
      await eventually(
        "a new message is picked up by the next scrape",
        async () => (await exporter.fetchMetric(`pgmq_queue_length{queue="smoke_events"}`)) === 1,
      );
    });

    await scenario(`${install}: Prometheus scraping`, async () => {
      // Prometheus scrapes every 2s, starting up to one interval after it starts.
      await eventually(
        "Prometheus sees the exporter target up",
        () => prometheus.has('up{job="pgmq-metrics-exporter"} == 1'),
        {
          timeoutMs: 15_000,
        },
      );
      await eventually(
        "Prometheus has pgmq_queue_length series",
        () => prometheus.has('pgmq_queue_length{queue="smoke_orders"}'),
        { timeoutMs: 15_000 },
      );
    });

    await scenario(`${install}: database restart`, async () => {
      const errorsBefore = sumFamily(await exporter.fetchAllMetrics(), "pgmq_db_connection_errors_total");
      await pg.stop();
      note("stopped Postgres");
      // The health check (every 2s here) notices the lost connection.
      await eventually(
        "/db-livez returns 503 while the database is down",
        async () => (await exporter.fetchStatus("/db-livez")) === 503,
      );
      await eventually("pgmq_metrics_up drops to 0", async () => (await exporter.fetchMetric("pgmq_metrics_up")) === 0);
      check(
        (await exporter.fetchMetric(`pgmq_queue_length{queue="smoke_orders"}`)) === undefined,
        "queue series disappear while the database is down",
      );
      await pg.restart();
      note("started Postgres");
      // Reconnect attempts back off up to DB_MAX_RETRY_DELAY (2s here).
      await eventually("/db-livez recovers", async () => (await exporter.fetchStatus("/db-livez")) === 200, {
        timeoutMs: 15_000,
      });
      await eventually("pgmq_metrics_up recovers", async () => (await exporter.fetchMetric("pgmq_metrics_up")) === 1);
      const errorsAfter = sumFamily(await exporter.fetchAllMetrics(), "pgmq_db_connection_errors_total");
      check(
        errorsAfter > errorsBefore,
        "pgmq_db_connection_errors_total increased",
        `${errorsBefore} -> ${errorsAfter}`,
      );
    });

    succeeded = true;
  } finally {
    if (!succeeded || failures() > failuresBefore) await exporter.printLogs(50);
    if (process.env.KEEP === "1") {
      console.log(`KEEP=1: left running on network ${network.name}`);
    } else {
      await teardown();
    }
  }
}

try {
  await buildExporterImage(IMAGE);
  for (const install of INSTALLS) {
    if (only === undefined || only === install) await smoke(install);
  }
} finally {
  process.exitCode = summary();
}
