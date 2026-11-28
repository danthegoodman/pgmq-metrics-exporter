// Reporting for the e2e scripts: ok/FAIL lines, checks, scenarios and the summary.

import { type Falsy, WaitTimeout, type WaitOptions, waitUntil } from "./wait.ts";

let passed = 0;
let failed = 0;

export function ok(message: string): void {
  passed++;
  console.log(`ok   - ${message}`);
}

/** An informational line: something the script did, not a check. */
export function note(message: string): void {
  console.log(`     - ${message}`);
}

export function fail(message: string): void {
  failed++;
  console.log(`FAIL - ${message}`);
}

export class CheckFailed extends Error {}

/** Records a check. Throws on failure, so a scenario stops at its first failed check. */
export function check(condition: unknown, message: string, details?: unknown): asserts condition {
  if (condition) {
    ok(message);
    return;
  }
  fail(details === undefined ? message : `${message}\n       ${String(details)}`);
  throw new CheckFailed(message);
}

/**
 * Polls `fn` until it returns a truthy value (default: for up to 5s), records
 * `message` as passed, and returns that value. Records a failure and throws
 * `CheckFailed` on timeout.
 */
export async function eventually<T>(
  message: string,
  fn: () => T | Promise<T>,
  { timeoutMs = 5_000, intervalMs = 100 }: WaitOptions = {},
): Promise<Exclude<T, Falsy>> {
  try {
    const value = await waitUntil(message, fn, { timeoutMs, intervalMs });
    ok(message);
    return value;
  } catch (error) {
    if (!(error instanceof WaitTimeout)) throw error;
    const { lastError } = error;
    fail(
      `${message} (timed out after ${timeoutMs}ms)` +
        (lastError instanceof Error ? `\n       ${lastError.message}` : ""),
    );
    throw new CheckFailed(message);
  }
}

/** Runs one scenario: prints a header, runs `body`, and keeps going after a failure. */
export async function scenario(name: string, body: () => Promise<void>): Promise<void> {
  console.log(`\n# ${name}`);
  try {
    await body();
  } catch (error) {
    if (!(error instanceof CheckFailed)) {
      fail(`${name}: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
    }
  }
}

/** Failed checks so far. */
export function failures(): number {
  return failed;
}

/** Prints the totals and returns the process exit code. */
export function summary(): number {
  console.log(`\n${passed} passed, ${failed} failed`);
  return failed === 0 ? 0 : 1;
}
