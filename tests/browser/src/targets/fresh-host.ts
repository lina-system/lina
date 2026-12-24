import { type ChildProcess, spawn } from "node:child_process";
import { once } from "node:events";
import { type Gate, startGate } from "../gate.ts";
import type { AnyTask, Start, Target, TaskRun } from "../model.ts";

/** Starts the browser host anew for every task, behind a gate that lets it reach the two fixture origins of that
 * task's world only, and runs the task on it through another target. */
export class FreshHost implements Target {
  readonly name: string;
  readonly #command: string[];
  readonly #through: (url: string) => Target;
  #gate: Gate | null = null;
  #host: ChildProcess | null = null;
  #target: Target | null = null;

  constructor(name: string, command: string[], through: (url: string) => Target) {
    this.name = name;
    this.#command = command;
    this.#through = through;
  }

  async open(): Promise<void> {}

  async run(task: AnyTask, start: Start, signal: AbortSignal): Promise<TaskRun> {
    this.#gate = await startGate([start.origins.a, start.origins.b]);
    const [program, ...args] = this.#command;
    this.#host = spawn(program!, [...args, "--port", "0"], { stdio: ["ignore", "pipe", "inherit"], env: { ...process.env, HTTP_PROXY: this.#gate.url } });
    this.#target = this.#through(await listening(this.#host));
    return this.#target.run(task, start, signal);
  }

  async release(): Promise<void> {
    const [gate, host, target] = [this.#gate, this.#host, this.#target];
    this.#gate = this.#host = this.#target = null;
    try {
      await target?.release();
    } finally {
      if (host && host.exitCode === null && host.signalCode === null) {
        const exited = once(host, "exit");
        host.kill("SIGTERM");
        await exited;
      }
      await gate?.stop();
    }
  }

  async close(): Promise<void> {}
}

/** The URL a host prints once it accepts requests. */
export async function listening(host: ChildProcess): Promise<string> {
  let seen = "";
  for await (const chunk of host.stdout!.iterator({ destroyOnReturn: false })) {
    seen += chunk;
    const url = /listening on (http:\/\/\S+)/.exec(seen)?.[1];
    if (url) {
      host.stdout!.resume();
      return url;
    }
  }
  throw new Error("the browser host exited before it listened");
}
