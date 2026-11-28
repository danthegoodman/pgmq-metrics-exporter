import { freePort, run } from "./processes.ts";
import { networkArgs, type NetworkOptions } from "./runner-network.ts";
import { waitUntil } from "./wait.ts";

// Pinned so a new pgmq or Postgres release can't change test results on its
// own. Used by every e2e script.
/** The pgmq version in the pinned image. */
export const PGMQ_VERSION = "1.13.2";
const PG_MAJOR = "18";
const PGMQ_IMAGE = `ghcr.io/pgmq/pg${PG_MAJOR}-pgmq:v${PGMQ_VERSION}-pg${PG_MAJOR}.7`;
/** pgmq's install script in the image: what `CREATE EXTENSION` runs, and also runnable directly. */
const PGMQ_SQL = `/usr/share/postgresql/${PG_MAJOR}/extension/pgmq--${PGMQ_VERSION}.sql`;

/**
 * How pgmq is installed: as an extension (`CREATE EXTENSION pgmq`), or by
 * running its SQL script directly, without the extension.
 */
export type PgmqInstall = "extension" | "sql";

export interface RunnerPostgresOptions extends NetworkOptions {
  /** How `start()` installs pgmq in the `postgres` database (default `extension`). */
  pgmq?: PgmqInstall;
}

export class RunnerPostgres {
  readonly name: string;
  readonly network: string | undefined;
  readonly alias: string | undefined;
  readonly pgmq: PgmqInstall;
  #port: number | undefined;

  constructor(name: string, { network, alias, pgmq = "extension" }: RunnerPostgresOptions = {}) {
    this.name = name;
    this.network = network;
    this.alias = alias;
    this.pgmq = pgmq;
  }

  /** The host port the container's Postgres is published on. Set by `start()`. */
  get port(): number {
    if (this.#port === undefined) throw new Error(`postgres container ${this.name} not started`);
    return this.#port;
  }

  /** Starts a fresh container and waits until pgmq is installed. */
  async start(): Promise<void> {
    await this.remove();
    // A fixed host port: Docker picks a new ephemeral port when a killed
    // container is restarted, which would strand the exporter.
    this.#port = await freePort();
    await run("docker", [
      "run",
      "-d",
      "--name",
      this.name,
      ...networkArgs(this),
      "-e",
      "POSTGRES_PASSWORD=postgres",
      "-p",
      `127.0.0.1:${this.#port}:5432`,
      PGMQ_IMAGE,
    ]);
    await this.waitReady();
    await this.installPgmq(this.pgmq);
  }

  /** Installs pgmq in `database`, as an extension or from its SQL script. */
  async installPgmq(install: PgmqInstall, database = "postgres"): Promise<void> {
    if (install === "extension") {
      await this.sql("CREATE EXTENSION IF NOT EXISTS pgmq", database);
    } else {
      await this.psql(database, "-q", "-f", PGMQ_SQL);
    }
  }

  /** Waits until a query succeeds. */
  async waitReady(timeoutMs = 60_000): Promise<void> {
    // pg_isready can succeed during the image's init phase, before the final
    // restart; require a successful query instead.
    await waitUntil(`postgres container ${this.name} ready`, async () => (await this.sql("SELECT 1")) === "1", {
      timeoutMs,
    });
  }

  /** Runs SQL with psql inside the container; returns unaligned, tuples-only output. */
  async sql(statement: string, database = "postgres"): Promise<string> {
    return (await this.psql(database, "-qtAc", statement)).trim();
  }

  /** Runs psql inside the container, connected to `database`, stopping at the first error. */
  async psql(database: string, ...args: string[]): Promise<string> {
    return await run("docker", [
      "exec",
      this.name,
      "psql",
      "-U",
      "postgres",
      "-h",
      "127.0.0.1",
      "-d",
      database,
      "-v",
      "ON_ERROR_STOP=1",
      ...args,
    ]);
  }

  /** Stops the database gracefully (SIGTERM, like a normal shutdown). */
  async stop(): Promise<void> {
    await run("docker", ["stop", this.name]);
  }

  /** Abruptly stops the database (SIGKILL). */
  async kill(): Promise<void> {
    await run("docker", ["kill", this.name]);
  }

  /** Freezes the container's processes: connections stay open but nothing answers. */
  async pause(): Promise<void> {
    await run("docker", ["pause", this.name]);
  }

  async unpause(): Promise<void> {
    await run("docker", ["unpause", this.name]);
  }

  /** Starts the stopped or killed container again (same data) and waits until it's ready. */
  async restart(): Promise<void> {
    await run("docker", ["start", this.name]);
    await this.waitReady();
  }

  async remove(): Promise<void> {
    await run("docker", ["rm", "-f", this.name]).catch(() => {});
  }
}
