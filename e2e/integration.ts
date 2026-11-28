#!/usr/bin/env node
// Integration tests: runs the exporter binary against a Postgres+pgmq container
// that this script owns, scenario by scenario, and prints the results.
//
//   node e2e/integration.ts
//
// Builds the binary with `cargo build` unless PGMQ_METRICS_BIN points at one.
// Needs Docker. Exits non-zero if any check fails.

import { hasFamily, parseMetrics, type Samples } from "./lib/http.ts";
import { freePort } from "./lib/processes.ts";
import { check, eventually, note, scenario, summary } from "./lib/reporting.ts";
import { sleep } from "./lib/sleep.ts";
import { PgmqFaults } from "./lib/pgmq-faults.ts";
import { RunnerPostgres } from "./lib/runner-postgres.ts";
import {
  type ConnectionState,
  exporterBinary,
  type RunnerExporter,
  RunnerExporterProcess,
  withExporter as withExporterBinary,
} from "./lib/runner-exporter.ts";

const binary = await exporterBinary();

const pg = new RunnerPostgres(`pgmq-metrics-exporter-it-${process.pid}`);
console.log(`Starting Postgres (${pg.name})...`);
await pg.start();
// A second database whose pgmq.metrics_all() counts calls and can be made slow or fail.
const faults = new PgmqFaults(pg, "pgmq_faults");
await faults.install();

/** Environment for an exporter connected to the test database. */
function dbEnv(appName: string, extra: Record<string, string> = {}): Record<string, string> {
  return {
    PGHOST: "127.0.0.1",
    PGPORT: String(pg.port),
    PGUSER: "postgres",
    PGPASSWORD: "postgres",
    PGDATABASE: "postgres",
    PGSSLMODE: "disable",
    PGAPPNAME: appName,
    DB_MAX_RETRY_DELAY: "1",
    // Polls only happen on scrapes, so a dropped connection is otherwise only
    // noticed by the health check (default 10s).
    DB_HEALTH_CHECK_INTERVAL: "1",
    // Every scrape polls, unless a scenario tests reuse.
    METRICS_REUSE_WINDOW: "0",
    ...extra,
  };
}

/** Environment for an exporter connected to the fault-injection database. */
const faultsEnv = (appName: string, extra: Record<string, string> = {}): Record<string, string> =>
  dbEnv(appName, { PGDATABASE: faults.database, ...extra });

/** Runs `body` with an exporter started from `env`, always stopping it. */
const withExporter = (
  env: Record<string, string>,
  body: (exporter: RunnerExporterProcess) => Promise<void>,
): Promise<void> => withExporterBinary(binary, env, body);

const errors = (samples: Samples, reason: "connect_failed" | "dropped"): number | undefined =>
  samples.get(`pgmq_db_connection_errors_total{reason="${reason}"}`);

const connected = (exporter: RunnerExporter): Promise<ConnectionState> =>
  eventually("connected", async () => {
    const c = await exporter.fetchConnection();
    return c.connected && c;
  });

/** Waits until the connection was dropped since `before` and is up again. */
const reconnected = (
  exporter: RunnerExporter,
  before: ConnectionState,
  options?: { timeoutMs: number },
): Promise<ConnectionState> =>
  eventually(
    "reconnected",
    async () => {
      const c = await exporter.fetchConnection();
      return c.connected && c.dropped > before.dropped && c;
    },
    options,
  );

/** Connection errors of either reason. */
const totalErrors = (c: ConnectionState): number => c.dropped + c.connectFailed;

/** Whether the exporter logged a line containing `text`. */
const logged = async (exporter: RunnerExporter, text: string): Promise<boolean> =>
  (await exporter.fetchLogs()).some((line) => line.includes(text));

try {
  await scenario("no database", async () => {
    const closedPort = await freePort();
    const exporter = new RunnerExporterProcess(binary, {
      PGHOST: "127.0.0.1",
      PGPORT: String(closedPort),
      DB_MAX_RETRY_DELAY: "1",
    });
    await exporter.start();
    try {
      check((await exporter.fetchStatus("/healthz")) === 200, "/healthz is 200 without a database");
      const live = await exporter.get("/db-livez");
      check(live.status === 503, "/db-livez is 503 without a database", `got ${live.status}`);
      check(live.body.startsWith("database unavailable"), "/db-livez explains why", live.body);
      await eventually(
        "failed connection attempts are counted as connect_failed",
        async () =>
          ((await exporter.fetchMetric('pgmq_db_connection_errors_total{reason="connect_failed"}')) ?? 0) >= 2,
      );
      const samples = await exporter.fetchAllMetrics();
      check(errors(samples, "dropped") === 0, "nothing counted as dropped");
      check(samples.get("pgmq_metrics_up") === 0, "pgmq_metrics_up is 0");
      check(
        !hasFamily(samples, "pgmq_info") && !hasFamily(samples, "pgmq_queue"),
        "no pgmq_info, pgmq_queues or per-queue series",
      );
      const start = Date.now();
      const scrape = await exporter.get("/metrics");
      const elapsed = Date.now() - start;
      check(scrape.status === 200 && elapsed < 500, "scrapes answer at once while disconnected", `${elapsed}ms`);
    } finally {
      const exit = await exporter.stop();
      check(exit?.code === 0, "exits cleanly on SIGTERM", JSON.stringify(exit));
    }
  });

  await scenario("metrics format", async () => {
    await pg.sql("SELECT pgmq.create('it_format')");
    await pg.sql("SELECT pgmq.send('it_format', '{}'::jsonb)");
    await withExporter(dbEnv("it-format"), async (exporter) => {
      await connected(exporter);
      const plain = await exporter.get("/metrics");
      check(
        plain.headers.get("content-type") === "text/plain; version=0.0.4; charset=utf-8",
        "Prometheus text by default",
        plain.headers.get("content-type"),
      );
      check(plain.headers.get("vary") === "Accept", "Vary: Accept");
      const types = plain.body.split("\n").filter((l) => l.startsWith("# TYPE "));
      const expected = [
        "# TYPE pgmq_db_connection_errors_total counter",
        "# TYPE pgmq_metrics_up gauge",
        "# TYPE pgmq_info gauge",
        "# TYPE pgmq_queues gauge",
        "# TYPE pgmq_queue_length gauge",
        "# TYPE pgmq_queue_visible_length gauge",
        "# TYPE pgmq_queue_oldest_message_age_seconds gauge",
        "# TYPE pgmq_queue_newest_message_age_seconds gauge",
        "# TYPE pgmq_queue_messages_total counter",
      ];
      check(
        JSON.stringify(types) === JSON.stringify(expected),
        "all metric families, in order",
        `got:\n       ${types.join("\n       ")}`,
      );
      const samples = parseMetrics(plain.body);
      check(
        errors(samples, "connect_failed") === 0 && errors(samples, "dropped") === 0,
        "both connection error reasons exist at 0",
      );

      const prometheusDefaultAccept =
        "application/openmetrics-text;version=1.0.0;escaping=allow-utf-8;q=0.6," +
        "application/openmetrics-text;version=0.0.1;q=0.5," +
        "text/plain;version=1.0.0;escaping=allow-utf-8;q=0.4,text/plain;version=0.0.4;q=0.3,*/*;q=0.2";
      const om = await exporter.get("/metrics", { Accept: prometheusDefaultAccept });
      check(
        om.headers.get("content-type") === "application/openmetrics-text; version=1.0.0; charset=utf-8",
        "OpenMetrics for Prometheus's default Accept header",
        om.headers.get("content-type"),
      );
      check(om.body.endsWith("# EOF\n"), "OpenMetrics ends with # EOF");
      check(om.body.includes("# TYPE pgmq_queue_messages counter\n"), "OpenMetrics counter family drops _total");
      check(om.body.includes("# UNIT pgmq_queue_oldest_message_age_seconds seconds\n"), "OpenMetrics declares units");
    });
    await pg.sql("SELECT pgmq.drop_queue('it_format')");
  });

  await scenario("each scrape is fresh", async () => {
    await pg.sql("SELECT pgmq.create('it_fresh')");
    for (let i = 0; i < 3; i++) await pg.sql("SELECT pgmq.send('it_fresh', '{}'::jsonb)");
    await pg.sql("SELECT * FROM pgmq.read('it_fresh', 60, 1)"); // hide one message for 60s
    const version = await pg.sql("SELECT extversion FROM pg_extension WHERE extname = 'pgmq'");

    await withExporter(dbEnv("it-fresh"), async (exporter) => {
      await connected(exporter);
      const samples = await exporter.fetchAllMetrics();
      const q = (name: string): number | undefined => samples.get(`${name}{queue="it_fresh"}`);
      check(q("pgmq_queue_length") === 3, "queue length", q("pgmq_queue_length"));
      check(
        q("pgmq_queue_visible_length") === 2,
        "visible length excludes the read message",
        q("pgmq_queue_visible_length"),
      );
      check(q("pgmq_queue_messages_total") === 3, "total messages", q("pgmq_queue_messages_total"));
      check((q("pgmq_queue_oldest_message_age_seconds") ?? -1) >= 0, "oldest message age");
      check(samples.get(`pgmq_info{version="${version}"}`) === 1, `pgmq_info reports version ${version}`);
      check(samples.get("pgmq_metrics_up") === 1, "pgmq_metrics_up is 1");

      await pg.sql("SELECT pgmq.send('it_fresh', '{}'::jsonb)");
      check(
        (await exporter.fetchMetric('pgmq_queue_length{queue="it_fresh"}')) === 4,
        "a new message shows on the very next scrape",
      );
      await pg.sql("SELECT pgmq.drop_queue('it_fresh')");
      check(
        (await exporter.fetchMetric('pgmq_queue_length{queue="it_fresh"}')) === undefined,
        "a dropped queue disappears on the next scrape",
      );
    });
  });

  await scenario("pgmq not installed", async () => {
    await pg.sql("DROP DATABASE IF EXISTS no_pgmq");
    await pg.sql("CREATE DATABASE no_pgmq");
    await withExporter(dbEnv("it-nopgmq", { PGDATABASE: "no_pgmq" }), async (exporter) => {
      await connected(exporter);
      const response = await exporter.get("/metrics");
      check(response.status === 200, "/metrics is 200");
      const samples = parseMetrics(response.body);
      check(samples.get("pgmq_metrics_up") === 0, "pgmq_metrics_up is 0");
      check(
        !hasFamily(samples, "pgmq_info") && !hasFamily(samples, "pgmq_queue"),
        "no pgmq_info, pgmq_queues or per-queue series",
      );
      check(totalErrors(await exporter.fetchConnection()) === 0, "not a connection error");
    });
  });

  await scenario("pgmq installed without the extension", async () => {
    await pg.sql("DROP DATABASE IF EXISTS pgmq_sql");
    await pg.sql("CREATE DATABASE pgmq_sql");
    await pg.installPgmq("sql", "pgmq_sql");
    check(
      (await pg.sql("SELECT count(*) FROM pg_extension WHERE extname = 'pgmq'", "pgmq_sql")) === "0",
      "installed without the extension",
    );
    await pg.sql("SELECT pgmq.create('it_sql'); SELECT pgmq.send('it_sql', '{}'::jsonb);", "pgmq_sql");
    await withExporter(dbEnv("it-sql", { PGDATABASE: "pgmq_sql" }), async (exporter) => {
      await connected(exporter);
      const samples = await exporter.fetchAllMetrics();
      check(samples.get("pgmq_metrics_up") === 1, "pgmq_metrics_up is 1");
      check(samples.get("pgmq_queues") === 1, "pgmq_queues is 1");
      check(samples.get('pgmq_queue_length{queue="it_sql"}') === 1, "queue length");
      check(samples.get('pgmq_info{version="unknown"}') === 1, "pgmq_info reports version unknown");
    });
  });

  await scenario("DATABASE_URL", async () => {
    const url = `postgres://postgres:postgres@127.0.0.1:${pg.port}/postgres?sslmode=disable&application_name=it-url`;
    // PGDATABASE names a database that doesn't exist: connecting proves the URL wins.
    await withExporter(
      { DATABASE_URL: url, PGDATABASE: "does_not_exist", DB_MAX_RETRY_DELAY: "1" },
      async (exporter) => {
        await connected(exporter);
        check((await exporter.fetchMetric("pgmq_metrics_up")) === 1, "pgmq_metrics_up is 1");
        const sessions = await pg.sql("SELECT count(*) FROM pg_stat_activity WHERE application_name = 'it-url'");
        check(sessions === "1", "application_name from the URL", sessions);
      },
    );
  });

  await scenario("polls are shared", async () => {
    // Concurrent scrapes share the poll in flight, even with no reuse window.
    await withExporter(faultsEnv("it-shared"), async (exporter) => {
      await connected(exporter);
      // Slow polls, so all the scrapes arrive while the first one's poll runs.
      await faults.set({ sleepSeconds: 0.5 });
      try {
        const before = await faults.calls();
        await Promise.all(Array.from({ length: 20 }, () => exporter.fetchAllMetrics()));
        const calls = (await faults.calls()) - before;
        check(calls === 1, "20 concurrent scrapes run one query", `${calls} queries`);
      } finally {
        await faults.clear();
      }
    });
    // Within the reuse window, later scrapes reuse the result.
    await withExporter(faultsEnv("it-reuse", { METRICS_REUSE_WINDOW: "60" }), async (exporter) => {
      // Not `connected()`: its scrape would poll, and the scrapes below would reuse that.
      await eventually("connected", async () => (await exporter.fetchStatus("/db-livez")) === 200);
      const before = await faults.calls();
      for (let i = 0; i < 3; i++) {
        await exporter.fetchAllMetrics();
        await sleep(200); // so they don't share an in-flight poll instead
      }
      const calls = (await faults.calls()) - before;
      check(calls === 1, "3 scrapes within the reuse window run one query", `${calls} queries`);
    });
  });

  await scenario("the scrape timeout bounds the poll on the server", async () => {
    await withExporter(faultsEnv("it-scrapetimeout"), async (exporter) => {
      const before = await connected(exporter);
      await faults.set({ sleepSeconds: 3 });
      try {
        const start = Date.now();
        const response = await exporter.get("/metrics", { "X-Prometheus-Scrape-Timeout-Seconds": "1" });
        const elapsed = Date.now() - start;
        check(response.status === 200 && elapsed < 1_000, "answers within the 1s scrape timeout", `${elapsed}ms`);
        check(parseMetrics(response.body).get("pgmq_metrics_up") === 0, "pgmq_metrics_up is 0");
        check(await logged(exporter, "statement timeout"), "Postgres cancelled the poll (statement_timeout)");
        const after = await exporter.fetchConnection();
        check(
          after.connected && totalErrors(after) === totalErrors(before),
          "the connection is kept",
          JSON.stringify(after),
        );

        // statement_timeout is set again for each poll, so the 0.5s limit doesn't stick.
        await faults.set({ sleepSeconds: 1.5 });
        check((await exporter.fetchMetric("pgmq_metrics_up")) === 1, "a later scrape gets its own, longer limit");
      } finally {
        await faults.clear();
      }
    });
  });

  await scenario("METRICS_SCRAPE_MAX_TIMEOUT caps the scrape timeout", async () => {
    await withExporter(faultsEnv("it-maxtimeout", { METRICS_SCRAPE_MAX_TIMEOUT: "1" }), async (exporter) => {
      await connected(exporter);
      await faults.set({ sleepSeconds: 3 });
      try {
        for (const [header, description] of [
          [{ "X-Prometheus-Scrape-Timeout-Seconds": "10" }, "a longer scrape timeout"],
          [{}, "no scrape timeout"],
        ] as const) {
          const start = Date.now();
          const response = await exporter.get("/metrics", header);
          const elapsed = Date.now() - start;
          check(
            parseMetrics(response.body).get("pgmq_metrics_up") === 0 && elapsed < 1_000,
            `${description} is capped at 1s`,
            `${elapsed}ms`,
          );
        }
      } finally {
        await faults.clear();
      }
    });
  });

  await scenario("an unresponsive server hits the client-side backstop", async () => {
    await withExporter(dbEnv("it-backstop"), async (exporter) => {
      const before = await connected(exporter);
      await pg.pause();
      note("paused the database");
      let elapsed: number;
      let up: number | undefined;
      try {
        const start = Date.now();
        const response = await exporter.get("/metrics", { "X-Prometheus-Scrape-Timeout-Seconds": "1" });
        elapsed = Date.now() - start;
        up = parseMetrics(response.body).get("pgmq_metrics_up");
      } finally {
        await pg.unpause();
        note("unpaused the database");
      }
      check(up === 0 && elapsed < 1_500, "answers at the scrape timeout with pgmq_metrics_up 0", `${elapsed}ms`);
      const after = await reconnected(exporter, before);
      check(after.dropped === before.dropped + 1, "the stalled connection counts as dropped once");
    });
  });

  await scenario("reconnects after the backend is terminated", async () => {
    await withExporter(dbEnv("it-terminate"), async (exporter) => {
      const before = await connected(exporter);
      const terminated = await pg.sql(
        "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE application_name = 'it-terminate'",
      );
      check(terminated === "1", "terminated the exporter's backend", terminated);
      const after = await reconnected(exporter, before);
      check(after.dropped === before.dropped + 1, "counted as dropped once", `${before.dropped} -> ${after.dropped}`);
      check(after.connectFailed === before.connectFailed, "not counted as connect_failed");
      check((await exporter.fetchStatus("/db-livez")) === 200, "/db-livez is 200 again");
    });
  });

  await scenario("a failed poll keeps the connection", async () => {
    await withExporter(faultsEnv("it-pollerror"), async (exporter) => {
      const before = await connected(exporter);
      await faults.set({ errorMessage: "injected poll failure" });
      try {
        check((await exporter.fetchMetric("pgmq_metrics_up")) === 0, "pgmq_metrics_up is 0");
        check(await logged(exporter, "injected poll failure"), "the error is logged");
        await sleep(1_500); // a health check in between would notice a broken connection
        const after = await exporter.fetchConnection();
        check(after.connected, "still connected");
        check(
          totalErrors(after) === totalErrors(before),
          "no reconnect (no connection error counted)",
          JSON.stringify(after),
        );
      } finally {
        await faults.clear();
      }
      check((await exporter.fetchMetric("pgmq_metrics_up")) === 1, "pgmq_metrics_up is 1 once polls succeed");
    });
  });

  await scenario("the session's own, lower statement_timeout still applies", async () => {
    await withExporter(faultsEnv("it-stmttimeout", { PGOPTIONS: "-c statement_timeout=500" }), async (exporter) => {
      const before = await connected(exporter);
      await faults.set({ sleepSeconds: 3 });
      try {
        check((await exporter.fetchMetric("pgmq_metrics_up")) === 0, "pgmq_metrics_up is 0");
        check(await logged(exporter, "statement timeout"), "the server cancelled the poll");
        const after = await exporter.fetchConnection();
        check(after.connected, "still connected");
        check(
          totalErrors(after) === totalErrors(before),
          "no reconnect (no connection error counted)",
          JSON.stringify(after),
        );
      } finally {
        await faults.clear();
      }
    });
  });

  await scenario("database outage", async () => {
    await pg.sql("SELECT pgmq.create('it_outage')");
    await pg.sql("SELECT pgmq.send('it_outage', '{}'::jsonb)");
    await pg.sql("SELECT pgmq.send('it_outage', '{}'::jsonb)");
    await withExporter(dbEnv("it-outage"), async (exporter) => {
      const before = await connected(exporter);
      check((await exporter.fetchMetric('pgmq_queue_length{queue="it_outage"}')) === 2, "polled");

      await pg.kill();
      note("killed the database");
      await eventually(
        "/db-livez is 503 while the database is down",
        async () => (await exporter.fetchStatus("/db-livez")) === 503,
      );
      const down = await exporter.fetchAllMetrics();
      check(down.get("pgmq_metrics_up") === 0, "pgmq_metrics_up is 0");
      check(
        !hasFamily(down, "pgmq_info") && !hasFamily(down, "pgmq_queue"),
        "no pgmq_info, pgmq_queues or per-queue series while down",
      );
      await eventually(
        "failed reconnect attempts are counted",
        async () => (await exporter.fetchConnection()).connectFailed > before.connectFailed,
      );

      await pg.restart();
      note("restarted the database");
      await reconnected(exporter, before, { timeoutMs: 30_000 });
      const up = await exporter.fetchAllMetrics();
      check(up.get("pgmq_metrics_up") === 1, "pgmq_metrics_up is 1 again");
      check(up.get('pgmq_queue_length{queue="it_outage"}') === 2, "queue series are back");
    });
    await pg.sql("SELECT pgmq.drop_queue('it_outage')");
  });
} finally {
  await pg.remove();
}

process.exit(summary());
