// Running external commands, and finding free ports.

import { execFile, type ExecFileOptions } from "node:child_process";
import { createServer } from "node:net";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

/** Runs a command to completion and returns its stdout and stderr. Throws on a non-zero exit. */
export async function runOutput(
  command: string,
  args: readonly string[],
  options: ExecFileOptions = {},
): Promise<{ stdout: string; stderr: string }> {
  return await execFileAsync(command, args, {
    maxBuffer: 64 * 1024 * 1024,
    ...options,
    encoding: "utf8",
  });
}

/** Runs a command to completion and returns its stdout. Throws on a non-zero exit. */
export async function run(command: string, args: readonly string[], options: ExecFileOptions = {}): Promise<string> {
  return (await runOutput(command, args, options)).stdout;
}

/** A TCP port that's free right now (nothing listening). */
export function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      if (address === null || typeof address === "string") {
        server.close(() => reject(new Error(`unexpected server address: ${String(address)}`)));
        return;
      }
      server.close(() => resolve(address.port));
    });
  });
}
