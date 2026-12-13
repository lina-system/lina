import { type AnyTask, type End, type Target, type TaskResult, type TaskRun, type Verdict, GROUPS, fail } from "./model.ts";
import { score } from "./scorer.ts";
import { World } from "./world.ts";
import type { Report } from "./model.ts";

const DEFAULT_TIMEOUT_MS = 30_000;
/** Time for the fixture servers to see the connections of tabs the run closed. */
const SETTLE_MS = 250;

export interface RunOptions {
  /** Derives every task's start state. The same seed gives the same pages. */
  seed: string;
  /** Overrides every task's own time limit, for a person driving a browser by hand. */
  timeoutMs?: number;
  /** Called after each task, for progress output. */
  onResult?: (result: TaskResult) => void;
}

/** Time a target gets to drop what a run left before the task fails. */
const RELEASE_MS = 15_000;

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** Rejects with `reason` when `signal` aborts, so a target that ignores the signal cannot hold the suite. */
function within<T>(work: Promise<T>, signal: AbortSignal, reason: string): Promise<T> {
  return Promise.race([work, new Promise<never>((_, reject) => signal.addEventListener("abort", () => reject(new Error(reason)), { once: true }))]);
}

/** Runs one task in a fresh world and checks its end state. Never throws: a failure in setup, in the target,
 * in the check or in cleanup is a failed result, so one broken task cannot lose the report. */
export async function runTask(task: AnyTask, target: Target, seed: string, timeoutMs = task.timeoutMs ?? DEFAULT_TIMEOUT_MS): Promise<TaskResult> {
  const started = performance.now();
  let run: TaskRun = { answer: null, steps: 0, modelTokens: null, observations: [] };
  let verdict: Verdict;
  let world: World | null = null;
  try {
    world = await World.create(task, seed);
    const signal = AbortSignal.timeout(timeoutMs);
    run = await within(target.run(task, world.start, signal), signal, `timed out after ${timeoutMs} ms`);
    await new Promise((resolve) => setTimeout(resolve, SETTLE_MS));
    if (run.error) {
      verdict = fail(`target error: ${run.error}`);
    } else {
      const end: End<unknown> = { state: world.state, answer: run.answer, run, records: await world.records(), start: world.start, seed: world.seed };
      verdict = await Promise.resolve(task.check(end)).catch((error: unknown) => fail(`check threw: ${message(error)}`));
    }
  } catch (error) {
    verdict = fail(world ? `target error: ${message(error)}` : `fixture setup failed: ${message(error)}`);
  }
  // A target that cannot confirm it dropped the run's state would leak it into the next task.
  const released = await within(target.release(), AbortSignal.timeout(RELEASE_MS), `release timed out after ${RELEASE_MS} ms`).then(
    () => null,
    (error: unknown) => message(error),
  );
  if (released !== null && verdict.pass) verdict = fail(`release failed: ${released}`);
  await world?.stop();
  return {
    id: task.id,
    group: task.group,
    title: task.title,
    status: verdict.pass ? "pass" : "fail",
    reason: verdict.pass ? null : verdict.reason,
    unverified: verdict.pass ? (verdict.unverified ?? []) : [],
    steps: run.steps,
    modelTokens: run.modelTokens,
    wallMs: Math.round(performance.now() - started),
  };
}

/** Runs `tasks` in the given order, one at a time, and scores them. */
export async function runSuite(tasks: AnyTask[], target: Target, options: RunOptions): Promise<Report> {
  const ids = new Set<string>();
  for (const task of tasks) {
    if (ids.has(task.id)) throw new Error(`duplicate task id ${task.id}`);
    if (!task.id.startsWith(`${task.group}/`) || !(task.group in GROUPS)) throw new Error(`task id ${task.id} does not start with its group`);
    ids.add(task.id);
  }
  const startedAt = new Date().toISOString();
  const started = performance.now();
  const results: TaskResult[] = [];
  await target.open();
  try {
    for (const task of tasks) {
      const result = await runTask(task, target, options.seed, options.timeoutMs ?? task.timeoutMs ?? DEFAULT_TIMEOUT_MS);
      results.push(result);
      options.onResult?.(result);
    }
  } finally {
    await target.close();
  }
  return score(results, { target: target.name, seed: options.seed, startedAt, wallMs: Math.round(performance.now() - started), order: tasks.map((t) => t.id) });
}
