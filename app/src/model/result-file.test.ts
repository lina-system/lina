import { expect, test } from "vitest";
import type { GoalItem, Run, TaskItem } from "../api/client";
import { resultFile } from "./card";

// lina#389: a done card attaches a file only from the last run of its task, the run its summary comes from.

const NOW = 1_796_353_000;

const run = (attempt: number, state: Run["state"], artifacts: string[]): Run => ({
  run: `r${attempt}`,
  attempt,
  state,
  no_machine: false,
  artifacts,
  machine: null,
  silent_since: null,
  at: NOW + attempt,
  pull_request: null,
  line: null,
});

const goal = { id: "g1", kind: "goal" } as GoalItem;
const task = (runs: Run[]) => ({ id: "t1", kind: "task", goal_id: "g1", task: { runs } }) as unknown as TaskItem;

test("a task whose first run failed with an artifact and whose last run succeeded with none attaches no file", () => {
  const done = task([run(1, "rejected", ["RESULT.md"]), run(2, "proven", [])]);
  expect(resultFile(done, [done])).toBeNull();
  expect(resultFile(goal, [goal, done])).toBeNull();
});

test("the last run's own artifact is attached", () => {
  const done = task([run(1, "rejected", ["RESULT.md"]), run(2, "proven", ["notes.md"])]);
  expect(resultFile(done, [done])).toEqual({ run: "r2", name: "notes.md" });
});
