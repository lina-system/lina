import type { AnyTask, Observation, Start, Target, TaskRun, Tokens } from "../model.ts";

/** LINA's browser host. The host runs the task with its own agent and model and reports the run:
 *
 *   POST <host>/v1/tasks    {"id", "group", "prompt", "start"} -> TaskRun as JSON
 *   POST <host>/v1/release  {"id"}                             -> any 2xx: drop what the run left
 *
 * The suite still checks the end state itself, from the world the task ran in. */
export class LinaHost implements Target {
  readonly name = "lina-host";
  readonly #host: string;
  #last: string | null = null;

  constructor(host: string) {
    this.#host = host.replace(/\/+$/, "");
  }

  async open(): Promise<void> {}

  async run(task: AnyTask, start: Start, signal: AbortSignal): Promise<TaskRun> {
    this.#last = task.id;
    const response = await fetch(`${this.#host}/v1/tasks`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ id: task.id, group: task.group, prompt: task.prompt(start), start }),
      signal,
    });
    if (!response.ok) throw new Error(`host answered ${response.status}`);
    return parseRun(await response.json());
  }

  async release(): Promise<void> {
    if (!this.#last) return;
    const id = this.#last;
    this.#last = null;
    const response = await fetch(`${this.#host}/v1/release`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ id }),
      signal: AbortSignal.timeout(10_000),
    });
    if (!response.ok) throw new Error(`host answered ${response.status} to release`);
  }

  async close(): Promise<void> {}
}

const KINDS: ReadonlySet<unknown> = new Set(["snapshot", "diff", "result"]);
const isObservation = (value: unknown): value is Observation =>
  typeof value === "object" && value !== null && KINDS.has((value as Observation).kind) && typeof (value as Observation).text === "string";

const isCount = (value: unknown): value is number => Number.isInteger(value) && (value as number) >= 0;

/** Parses the host's report at the boundary; a malformed report fails the task with the reason. */
export function parseRun(value: unknown): TaskRun {
  const v = value as Record<string, unknown>;
  if (typeof v !== "object" || v === null) throw new Error("host report is not an object");
  if (v.answer !== null && typeof v.answer !== "string") throw new Error("host report: answer must be a string or null");
  if (!isCount(v.steps)) throw new Error("host report: steps must be a count");
  let modelTokens: Tokens | null = null;
  if (v.modelTokens !== null) {
    const t = v.modelTokens as Record<string, unknown>;
    if (typeof t !== "object" || !isCount(t?.input) || !isCount(t?.output)) throw new Error("host report: modelTokens must be null or {input, output}");
    modelTokens = { input: t.input, output: t.output };
  }
  if (v.observations !== null && (!Array.isArray(v.observations) || !v.observations.every(isObservation))) {
    throw new Error('host report: observations must be null or a list of {"kind": "snapshot" | "diff" | "result", "text"}');
  }
  return {
    answer: v.answer as string | null,
    steps: v.steps,
    modelTokens,
    observations: v.observations as Observation[] | null,
    ...(typeof v.error === "string" ? { error: v.error } : {}),
  };
}
