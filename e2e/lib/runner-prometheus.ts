import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { freePort, run } from "./processes.ts";
import { networkArgs, type NetworkOptions } from "./runner-network.ts";
import { waitUntil } from "./wait.ts";

// Pinned so a new Prometheus release can't change test results on its own.
const PROMETHEUS_IMAGE = "prom/prometheus:v3.5.0";

/** Where the generated config file is copied in the container (the image's default config). */
const CONFIG_PATH = "/etc/prometheus/prometheus.yml";

/** What Prometheus scrapes. */
export interface ScrapeConfig {
  /** The job name (Prometheus's `job` label). */
  job: string;
  /** `host:port` targets, e.g. container hostnames on the Docker network. */
  targets: string[];
  /** Scrape and rule-evaluation interval, as a Prometheus duration (default `15s`). */
  interval?: string;
}

export type RunnerPrometheusOptions = NetworkOptions;

/** The parts of a Prometheus instant-query response this runner reads. */
export interface PrometheusQueryResponse {
  status: "success" | "error";
  data?: { result: unknown[] };
  error?: string;
}

/** A `prometheus.yml` for `scrape`. Strings are JSON-quoted, which is valid YAML. */
export function prometheusConfig({ job, targets, interval = "15s" }: ScrapeConfig): string {
  const q = (value: string): string => JSON.stringify(value);
  return [
    "global:",
    `  scrape_interval: ${q(interval)}`,
    `  evaluation_interval: ${q(interval)}`,
    "scrape_configs:",
    `  - job_name: ${q(job)}`,
    "    static_configs:",
    `      - targets: [${targets.map(q).join(", ")}]`,
    "",
  ].join("\n");
}

export class RunnerPrometheus {
  readonly name: string;
  readonly scrape: ScrapeConfig;
  readonly network: string | undefined;
  readonly alias: string | undefined;
  #port: number | undefined;

  /** `scrape` is what Prometheus scrapes; the runner generates its config from it. */
  constructor(name: string, scrape: ScrapeConfig, { network, alias }: RunnerPrometheusOptions = {}) {
    this.name = name;
    this.scrape = scrape;
    this.network = network;
    this.alias = alias;
  }

  /** The host port Prometheus is published on. Set by `start()`. */
  get port(): number {
    if (this.#port === undefined) throw new Error(`prometheus container ${this.name} not started`);
    return this.#port;
  }

  /** Prometheus's base URL, e.g. `http://127.0.0.1:12345`. Set by `start()`. */
  get base(): string {
    return `http://127.0.0.1:${this.port}`;
  }

  /**
   * Starts a fresh container with a config generated from `scrape`, and waits
   * until Prometheus is ready. The config is copied in with `docker cp` between
   * creating and starting the container, so nothing is mounted from the host.
   */
  async start(): Promise<void> {
    await this.remove();
    this.#port = await freePort();
    await run("docker", [
      "create",
      "--name",
      this.name,
      ...networkArgs(this),
      "-p",
      `127.0.0.1:${this.#port}:9090`,
      PROMETHEUS_IMAGE,
      `--config.file=${CONFIG_PATH}`,
    ]);
    const dir = mkdtempSync(join(tmpdir(), "pgmq-metrics-exporter-prometheus-"));
    try {
      const file = join(dir, "prometheus.yml");
      writeFileSync(file, prometheusConfig(this.scrape), { mode: 0o644 });
      await run("docker", ["cp", file, `${this.name}:${CONFIG_PATH}`]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
    await run("docker", ["start", this.name]);
    await this.waitReady();
  }

  /** Waits until `/-/ready` answers. */
  async waitReady(timeoutMs = 60_000): Promise<void> {
    await waitUntil(`prometheus container ${this.name} ready`, async () => (await fetch(`${this.base}/-/ready`)).ok, {
      timeoutMs,
    });
  }

  /** Runs a PromQL instant query. */
  async query(promql: string): Promise<PrometheusQueryResponse> {
    const response = await fetch(`${this.base}/api/v1/query?query=${encodeURIComponent(promql)}`);
    return (await response.json()) as PrometheusQueryResponse;
  }

  /** Whether a PromQL instant query returns any series. */
  async has(promql: string): Promise<boolean> {
    const body = await this.query(promql);
    return body.status === "success" && (body.data?.result.length ?? 0) > 0;
  }

  async remove(): Promise<void> {
    await run("docker", ["rm", "-f", this.name]).catch(() => {});
  }
}
