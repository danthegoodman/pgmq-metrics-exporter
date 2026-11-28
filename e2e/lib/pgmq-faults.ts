// Fault injection for pgmq: a database with pgmq installed from its SQL script
// (no extension), whose pgmq.metrics_all() is wrapped so a test can count the
// exporter's polls and make them slow or fail. Wrapping needs the SQL install:
// an extension's functions belong to the extension and shouldn't be replaced.

import type { RunnerPostgres } from "./runner-postgres.ts";

/**
 * Renames pgmq's metrics_all() and puts a wrapper in its place that counts
 * calls (a sequence, so the count is visible at once and survives errors and
 * cancellations), then applies the fault in `pgmq_faults.fault`, then returns
 * the real result.
 */
const WRAP_METRICS_ALL = `
CREATE SCHEMA pgmq_faults;
CREATE SEQUENCE pgmq_faults.metrics_all_calls;
CREATE TABLE pgmq_faults.fault (
    only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    sleep_seconds double precision NOT NULL DEFAULT 0,
    error_message text
);
INSERT INTO pgmq_faults.fault DEFAULT VALUES;

ALTER FUNCTION pgmq.metrics_all() RENAME TO metrics_all_unfaulted;
CREATE FUNCTION pgmq.metrics_all() RETURNS SETOF pgmq.metrics_result LANGUAGE plpgsql AS $$
DECLARE
    f pgmq_faults.fault;
BEGIN
    PERFORM nextval('pgmq_faults.metrics_all_calls');
    SELECT * INTO f FROM pgmq_faults.fault;
    IF f.sleep_seconds > 0 THEN
        PERFORM pg_sleep(f.sleep_seconds);
    END IF;
    IF f.error_message IS NOT NULL THEN
        RAISE EXCEPTION '%', f.error_message;
    END IF;
    RETURN QUERY SELECT * FROM pgmq.metrics_all_unfaulted();
END
$$;
`;

/** What the next polls do before returning the real result. */
export interface Fault {
  /** Sleep this long first (default 0). */
  sleepSeconds?: number;
  /** Then fail with this message (an ordinary SQL error, SQLSTATE P0001). */
  errorMessage?: string;
}

export class PgmqFaults {
  readonly pg: RunnerPostgres;
  /** The database the faults apply in; point the exporter's PGDATABASE at it. */
  readonly database: string;

  constructor(pg: RunnerPostgres, database: string) {
    this.pg = pg;
    this.database = database;
  }

  /** (Re)creates the database, installs pgmq from its SQL script, and wraps metrics_all(). */
  async install(): Promise<void> {
    await this.pg.sql(`DROP DATABASE IF EXISTS ${this.database}`);
    await this.pg.sql(`CREATE DATABASE ${this.database}`);
    await this.pg.installPgmq("sql", this.database);
    await this.sql(WRAP_METRICS_ALL);
  }

  /** Applies `fault` to every following poll, replacing any previous one. */
  async set({ sleepSeconds = 0, errorMessage }: Fault): Promise<void> {
    const message = errorMessage === undefined ? "NULL" : `'${errorMessage.replaceAll("'", "''")}'`;
    await this.sql(`UPDATE pgmq_faults.fault SET sleep_seconds = ${sleepSeconds}, error_message = ${message}`);
  }

  /** Polls behave normally again. */
  async clear(): Promise<void> {
    await this.set({});
  }

  /** How many times metrics_all() has been called (including calls that failed or were cancelled). */
  async calls(): Promise<number> {
    return Number(
      await this.sql("SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM pgmq_faults.metrics_all_calls"),
    );
  }

  /** Runs SQL in the fault database. */
  sql(statement: string): Promise<string> {
    return this.pg.sql(statement, this.database);
  }
}
