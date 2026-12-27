import type { GoalItem, Item, Run, TaskItem } from "../api/client";
import { latestRun, readingOf } from "./items";

export interface GoalStep extends ReturnType<typeof readingOf> {
  readonly item: TaskItem;
  readonly depth: number;
  /** When the step's run, queued at a usage limit, resumes (Unix seconds). */
  readonly until: number | null;
}

function stepReading(item: TaskItem, hasRequest: boolean) {
  if (!hasRequest && !item.on_person && (item.state === "running" || (item.state === "waiting" && item.detail.length === 0))) {
    const last = latestRun(item);
    if (last?.state === "cancelled" || last?.state === "rejected") return { state: "stopped", reason: last.state } as const;
  }
  return readingOf(item);
}

function resumesAt(item: TaskItem): number | null {
  const last = latestRun(item);
  return last?.state === "queued" ? (last.limit_until ?? null) : null;
}

export function goalSteps(goal: GoalItem, items: readonly Item[]): GoalStep[] {
  const tasks = items.filter((item): item is TaskItem => item.kind === "task" && item.goal_id === goal.id && (item.state !== "dropped" || item.task.runs.length > 0));
  const requests = new Set(items.filter((item) => item.kind === "todo" && item.goal_id === goal.id && item.state === "waiting").map((item) => item.task_id));
  const pending = new Map(tasks.sort((a, b) => a.task.n - b.task.n).map((item) => [item.task.n, item]));
  const depths = new Map<number, number>(), steps: GoalStep[] = [];
  while (pending.size) {
    const remaining = [...pending.values()];
    const item = remaining.find(({ task }) => task.after.every((n) => !pending.has(n))) ?? remaining[0];
    const depth = item.task.after.reduce((max, n) => Math.max(max, (depths.get(n) ?? -1) + 1), 0);
    depths.set(item.task.n, depth);
    pending.delete(item.task.n);
    steps.push({ item, depth, until: resumesAt(item), ...stepReading(item, requests.has(item.id)) });
  }
  return steps;
}

export interface GoalOutput { readonly task: TaskItem; readonly run: Run }
const passed = ({ run }: GoalOutput) => run.state === "proven" || run.state === "accepted";
/**
 * The files a goal's runs left, newest run first. `usable` is the newest one that passed when a later one has not, so a
 * draft under review or a refused one never hides what can already be used. A run without files replaces nothing.
 */
export function goalOutputs(tasks: readonly TaskItem[]): { readonly latest?: GoalOutput; readonly usable?: GoalOutput; readonly earlier: readonly GoalOutput[] } {
  const all = tasks.flatMap((task) => task.task.runs.filter((run) => run.artifacts.length > 0).map((run): GoalOutput => ({ task, run })))
    .sort((a, b) => b.run.at - a.run.at || b.run.attempt - a.run.attempt);
  const latest = all[0], found = all.find(passed), usable = found === latest ? undefined : found;
  return { latest, usable, earlier: all.filter((each) => each !== latest && each !== usable) };
}

export interface GoalCheck { readonly step: GoalStep; /** Who found the condition met: the core by its own check, or the goal's agent. Null while nobody has, or when it cannot be told. */ readonly by: "core" | "agent" | null }
/**
 * What each step must meet to be finished. The core also leaves a proof that waits for a recheck out of its count, and
 * no item says which one waits: when the proofs and the count disagree, no step is called verified.
 */
export function goalChecks(goal: GoalItem, steps: readonly GoalStep[]): GoalCheck[] {
  const checks = steps.filter(({ item }) => item.state !== "dropped" && item.task.done_when.trim()).map((step): GoalCheck => {
    const runs = step.item.state === "done" ? step.item.task.runs : [];
    return { step, by: runs.some((run) => run.state === "proven") ? "core" : runs.some((run) => run.state === "accepted") ? "agent" : null };
  });
  const proven = steps.filter(({ item }) => item.state === "done" && item.task.runs.some((run) => run.state === "proven")).length;
  return proven === (goal.goal.tasks_verified ?? 0) ? checks : checks.map((check) => (check.by === "core" ? { ...check, by: null } : check));
}
