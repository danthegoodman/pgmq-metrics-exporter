import { run } from "./processes.ts";

/** Where a container joins a Docker network. */
export interface NetworkOptions {
  /** A Docker network to attach the container to. */
  network?: string | undefined;
  /** The container's hostname on that network. */
  alias?: string | undefined;
}

/** `docker run` / `docker create` flags that attach a container to `network` as `alias`. */
export function networkArgs({ network, alias }: NetworkOptions): string[] {
  if (!network) return [];
  return ["--network", network, ...(alias ? ["--network-alias", alias] : [])];
}

/** A private Docker network, so containers can reach each other by alias. */
export class RunnerNetwork {
  readonly name: string;

  constructor(name: string) {
    this.name = name;
  }

  /** Creates a fresh network (removing any left over with the same name). */
  async create(): Promise<void> {
    await this.remove();
    await run("docker", ["network", "create", this.name]);
  }

  async remove(): Promise<void> {
    await run("docker", ["network", "rm", this.name]).catch(() => {});
  }
}
