import { type ChildProcess, spawn } from "node:child_process";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { get, type HttpResponse, parseMetrics, type Samples } from "./http.ts";
import { freePort, run, runOutput } from "./processes.ts";
import { networkArgs, type NetworkOptions } from "./runner-network.ts";
import { sleep } from "./sleep.ts";
import { waitUntil } from "./wait.ts";

/** The repository root (the exporter's Cargo project and Dockerfile). */
const ROOT = fileURLToPath(new URL("../..", import.meta.url));

/**
 * An exporter under test, with helpers for its HTTP endpoints. Subclasses run
 * it as a local process (`RunnerExporterProcess`) or as a container
 * (`RunnerExporterContainer`).
 */
export abstract class RunnerExporter {
  /** The host port the exporter listens on. Set by `start()`. */
  protected hostPort: number | undefined;

  /** Starts the exporter and waits until `/healthz` answers. */
  abstract start(): Promise<void>;

  /** The exporter's log lines so far. */
  abstract fetchLogs(): Promise<string[]>;

  /** The exporter's base URL, e.g. `http://127.0.0.1:12345`. Set by `start()`. */
  get base(): string {
    if (this.hostPort === undefined) throw new Error("exporter not started");
    return `http://127.0.0.1:${this.hostPort}`;
  }

  get(path: string, headers: Record<string, string> = {}): Promise<HttpResponse> {
    return get(this.base, path, headers);
  }

  /** The HTTP status of a GET of `path`. */
  async fetchStatus(path: string): Promise<number> {
    return (await this.get(path)).status;
  }

  /** A scrape of `/metrics` (Prometheus text), parsed. */
  async fetchAllMetrics(): Promise<Samples> {
    return parseMetrics((await this.get("/metrics")).body);
  }

  /**
   * One sample from a fresh scrape, by its name and labels exactly as printed,
   * e.g. `pgmq_queue_length{queue="orders"}`. `undefined` if it's not there.
   */
  async fetchMetric(sampleKey: string): Promise<number | undefined> {
    return (await this.fetchAllMetrics()).get(sampleKey);
  }

  /**
   * The database connection state, as an operator sees it: whether
   * `/db-livez` is 200, and `pgmq_db_connection_errors_total` by reason. Reads
   * the metrics first, so `connected` is never older than the counts. The
   * scrape runs a poll.
   */
  async fetchConnection(): Promise<ConnectionState> {
    const samples = await this.fetchAllMetrics();
    const errors = (reason: string): number => {
      const value = samples.get(`pgmq_db_connection_errors_total{reason="${reason}"}`);
      if (value === undefined) throw new Error(`no pgmq_db_connection_errors_total{reason="${reason}"} sample`);
      return value;
    };
    const dropped = errors("dropped");
    const connectFailed = errors("connect_failed");
    const connected = (await this.fetchStatus("/db-livez")) === 200;
    return { connected, dropped, connectFailed };
  }

  async printLogs(lines = 30): Promise<void> {
    console.log(`  --- last ${lines} exporter log lines ---`);
    try {
      for (const line of (await this.fetchLogs()).slice(-lines)) console.log(`  ${line}`);
    } catch (error) {
      console.log(`  (no logs: ${error instanceof Error ? error.message : String(error)})`);
    }
  }

  /** Waits until `/healthz` answers; on timeout, throws with the logs. */
  protected async waitHealthy(timeoutMs = 15_000): Promise<void> {
    try {
      await waitUntil("exporter /healthz", async () => (await fetch(`${this.base}/healthz`)).ok, {
        timeoutMs,
        intervalMs: 50,
      });
    } catch (error) {
      throw new Error(`exporter did not start:\n${(await this.fetchLogs().catch(() => [])).join("\n")}`, {
        cause: error,
      });
    }
  }
}

/** The database connection state, from `/db-livez` and the metrics. */
export interface ConnectionState {
  /** `/db-livez` is 200. */
  connected: boolean;
  /** `pgmq_db_connection_errors_total{reason="dropped"}`: established connections discarded. */
  dropped: number;
  /** `pgmq_db_connection_errors_total{reason="connect_failed"}`: failed connection attempts. */
  connectFailed: number;
}

export interface ExitStatus {
  code: number | null;
  signal: NodeJS.Signals | null;
}

/** The exporter binary, run as a local process. */
export class RunnerExporterProcess extends RunnerExporter {
  readonly binary: string;
  readonly env: Record<string, string>;
  #logs: string[] = [];
  #process: ChildProcess | undefined;
  #exited: Promise<ExitStatus> | undefined;

  /**
   * `env` is the complete environment for the server: nothing is inherited
   * from this process except `PATH`, so local `PG*`/`AWS_*` settings can't
   * leak in.
   */
  constructor(binary: string, env: Record<string, string>) {
    super();
    this.binary = binary;
    this.env = env;
  }

  async start(): Promise<void> {
    this.hostPort = await freePort();
    const child = spawn(this.binary, [], {
      env: {
        PATH: process.env["PATH"],
        PGPASSFILE: "/dev/null",
        SERVER_ADDR: "127.0.0.1",
        SERVER_PORT: String(this.hostPort),
        ...this.env,
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    this.#process = child;
    this.#exited = new Promise((resolve) => {
      child.once("exit", (code, signal) => resolve({ code, signal }));
    });
    for (const stream of [child.stdout, child.stderr]) {
      stream.setEncoding("utf8");
      stream.on("data", (chunk: string) => this.#logs.push(...chunk.split("\n").filter(Boolean)));
    }
    await this.waitHealthy();
  }

  async fetchLogs(): Promise<string[]> {
    return [...this.#logs];
  }

  /** Sends SIGTERM and waits for the process to exit. `undefined` if it was never started. */
  async stop(): Promise<ExitStatus | undefined> {
    const child = this.#process;
    const exited = this.#exited;
    if (!child || !exited) return undefined;
    if (child.exitCode !== null) return exited;
    child.kill("SIGTERM");
    const result = await Promise.race([exited, sleep(10_000).then(() => undefined)]);
    if (result) return result;
    child.kill("SIGKILL");
    return exited;
  }
}

/**
 * The exporter binary to test: `PGMQ_METRICS_BIN` if set, otherwise a fresh
 * `cargo build` of the repository.
 */
export async function exporterBinary(): Promise<string> {
  const binary = process.env["PGMQ_METRICS_BIN"];
  if (binary) return binary;
  console.log("Building the exporter (cargo build)...");
  await run("cargo", ["build", "--locked", "--quiet"], { cwd: ROOT });
  return join(ROOT, "target/debug/pgmq-metrics-exporter");
}

/**
 * Runs `body` with an exporter process started from `env`, printing its logs
 * if `body` throws, and always stopping it.
 */
export async function withExporter(
  binary: string,
  env: Record<string, string>,
  body: (exporter: RunnerExporterProcess) => Promise<void>,
): Promise<void> {
  const exporter = new RunnerExporterProcess(binary, env);
  await exporter.start();
  try {
    await body(exporter);
  } catch (error) {
    await exporter.printLogs();
    throw error;
  } finally {
    await exporter.stop();
  }
}

/** Builds the exporter's container image from the repository's Dockerfile, tagged `image`. */
export async function buildExporterImage(image: string): Promise<void> {
  console.log("Building the exporter image...");
  await run("docker", ["build", "--quiet", "-t", image, ROOT]);
}

/** The exporter's container image, run as a container. It listens on port 9090 (the image's default). */
export class RunnerExporterContainer extends RunnerExporter {
  readonly name: string;
  readonly image: string;
  readonly env: Record<string, string>;
  readonly network: string | undefined;
  readonly alias: string | undefined;

  /** `env` is the container's environment (on top of the image's). */
  constructor(name: string, image: string, env: Record<string, string>, { network, alias }: NetworkOptions = {}) {
    super();
    this.name = name;
    this.image = image;
    this.env = env;
    this.network = network;
    this.alias = alias;
  }

  /** Starts a fresh container, publishes a free host port, and waits until `/healthz` answers. */
  async start(): Promise<void> {
    await this.remove();
    this.hostPort = await freePort();
    await run("docker", [
      "run",
      "-d",
      "--name",
      this.name,
      ...networkArgs(this),
      "-p",
      `127.0.0.1:${this.hostPort}:9090`,
      ...Object.entries(this.env).flatMap(([key, value]) => ["-e", `${key}=${value}`]),
      this.image,
    ]);
    await this.waitHealthy();
  }

  /** The container's stdout, then its stderr (`docker logs` keeps them apart). */
  async fetchLogs(): Promise<string[]> {
    const { stdout, stderr } = await runOutput("docker", ["logs", this.name]);
    return `${stdout}\n${stderr}`.split("\n").filter(Boolean);
  }

  async remove(): Promise<void> {
    await run("docker", ["rm", "-f", this.name]).catch(() => {});
  }
}
