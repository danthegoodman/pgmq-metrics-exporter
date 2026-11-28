// Polling until something is ready.

import { sleep } from "./sleep.ts";

export type Falsy = false | 0 | 0n | "" | null | undefined;

export interface WaitOptions {
  timeoutMs?: number;
  intervalMs?: number;
}

/** Thrown by `waitUntil` when it runs out of time. */
export class WaitTimeout extends Error {
  /** The last error `fn` threw, if any. */
  readonly lastError: unknown;

  constructor(message: string, lastError: unknown) {
    super(lastError instanceof Error ? `${message}: ${lastError.message}` : message);
    this.lastError = lastError;
  }
}

/**
 * Polls `fn` until it returns a truthy value, and returns that value. A throw
 * counts as "not yet". Throws `WaitTimeout` after `timeoutMs` (default 60s).
 */
export async function waitUntil<T>(
  what: string,
  fn: () => T | Promise<T>,
  { timeoutMs = 60_000, intervalMs = 250 }: WaitOptions = {},
): Promise<Exclude<T, Falsy>> {
  const deadline = Date.now() + timeoutMs;
  let lastError: unknown;
  for (;;) {
    try {
      const value = await fn();
      if (value) return value as Exclude<T, Falsy>;
    } catch (error) {
      lastError = error;
    }
    if (Date.now() > deadline) throw new WaitTimeout(`${what}: timed out after ${timeoutMs}ms`, lastError);
    await sleep(intervalMs);
  }
}
