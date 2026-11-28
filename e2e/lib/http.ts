export interface HttpResponse {
  status: number;
  headers: Headers;
  body: string;
}

export async function get(base: string, path: string, headers: Record<string, string> = {}): Promise<HttpResponse> {
  const response = await fetch(base + path, { headers });
  return { status: response.status, headers: response.headers, body: await response.text() };
}

/** Prometheus samples, keyed by name and labels exactly as printed. */
export type Samples = Map<string, number>;

/**
 * Parses Prometheus text into `Map<sampleLine, value>`, keyed by the sample's
 * name and labels exactly as printed, e.g. `pgmq_queue_length{queue="orders"}`.
 */
export function parseMetrics(text: string): Samples {
  const samples: Samples = new Map();
  for (const line of text.split("\n")) {
    if (!line || line.startsWith("#")) continue;
    const space = line.lastIndexOf(" ");
    samples.set(line.slice(0, space), Number(line.slice(space + 1)));
  }
  return samples;
}

/** Whether any sample's name starts with `prefix`, e.g. `pgmq_queue_`. */
export function hasFamily(samples: Samples, prefix: string): boolean {
  return [...samples.keys()].some((key) => key.startsWith(prefix));
}

/** The sum of a family's samples over all its labels, e.g. `pgmq_db_connection_errors_total`. */
export function sumFamily(samples: Samples, name: string): number {
  let sum = 0;
  for (const [key, value] of samples) if (key === name || key.startsWith(`${name}{`)) sum += value;
  return sum;
}
