import type { GoalItem } from "../api/client";

/** A goal's tasks that passed verification and its planned tasks; null before a plan exists (lina-system/lina#1400). */
export type GoalCounts = { tasks_verified: number | null; tasks_planned: number | null };

/** The ring's two counts. The app's copy of the contract does not carry them yet; a later copy changes only this. */
export function goalCounts(goal: GoalItem): GoalCounts {
  const part = goal.goal as Partial<GoalCounts>;
  return { tasks_verified: part.tasks_verified ?? null, tasks_planned: part.tasks_planned ?? null };
}
