import type { GoalItem, Item, TaskItem } from "../api/client";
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
