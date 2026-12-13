import type { AnyTask, Start, Target, TaskRun } from "../model.ts";
import { HostTools } from "../host/tools.ts";
import { parseRun } from "./lina-host.ts";

/** Replays each task's scripted reference solution through the browser host's tool API
 * (`POST <host>/v1/runs`, `/v1/runs/<id>/call`, `/v1/runs/<id>/end`, `/v1/release`). It calls no model. It proves
 * the host's tools reach every capability of the groups the host serves, and that a host reports its steps and
 * observations. */
export class LinaHostTools implements Target {
  readonly name = "lina-host-tools";
  readonly #host: string;
  #last: string | null = null;

  constructor(host: string) {
    this.#host = host.replace(/\/+$/, "");
  }

  async open(): Promise<void> {}

  async #post(path: string, body: unknown, signal?: AbortSignal): Promise<unknown> {
    const response = await fetch(`${this.#host}${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body), signal });
    if (!response.ok) throw new Error(`host answered ${response.status} to ${path}`);
    return response.json();
  }

  async run(task: AnyTask, start: Start, signal: AbortSignal): Promise<TaskRun> {
    this.#last = task.id;
    await this.#post("/v1/runs", { id: task.id, start }, signal);
    const answer = await task.reference(new HostTools(this.#host, task.id, start), start);
    const end = (await this.#post(`/v1/runs/${encodeURIComponent(task.id)}/end`, {}, signal)) as { steps: number; observations: unknown };
    return parseRun({ answer, steps: end.steps, modelTokens: null, observations: end.observations });
  }

  async release(): Promise<void> {
    if (!this.#last) return;
    const id = this.#last;
    this.#last = null;
    await this.#post("/v1/release", { id }, AbortSignal.timeout(10_000));
  }

  async close(): Promise<void> {}
}
