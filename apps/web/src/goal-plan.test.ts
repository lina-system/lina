import { expect, test } from "vitest";
import type { Run, TaskItem } from "../../client/src/api/client";
import { buildModel, goalState, itemLine } from "../../client/src/model";
import { goalSteps } from "../../client/src/model/goal-plan";
import { makeGoal, makeRun, makeTask, makeTodo } from "./test/helpers";

const goal = makeGoal();
const task = (n: number, state: TaskItem["state"], after: number[] = [], runs: Run[] = []) =>
  makeTask({ id: `k${n}`, state, task: { n, after, runs } });

test("plan order respects prerequisites, keeps parallel tasks level and ignores unrelated records", () => {
  const items = [task(4, "not_started", [1, 2]), task(2, "waiting", [3]), task(1, "done", [3]), task(3, "done"),
    makeTask({ goal_id: "other" }), task(5, "dropped"), task(6, "dropped", [9], [makeRun({ state: "cancelled" })])];
  expect(goalSteps(goal, items).map(({ item, depth, state }) => [item.id, depth, state])).toEqual([
    ["k3", 0, "done"], ["k1", 1, "done"], ["k2", 1, "waiting"], ["k4", 2, "planned"], ["k6", 0, "stopped"],
  ]);
  expect(goalSteps(makeGoal({ goal: { tasks_planned: 10, tasks_verified: 2 } }), [])).toEqual([]);
});

test("the latest attempt affects only its own step even when titles are identical", () => {
  const running = makeRun({ state: "running" });
  const items = [task(1, "running", [], [makeRun({ state: "cancelled", attempt: 2 }), running]), task(2, "running", [], [running]),
    task(3, "waiting"), task(4, "running", [], [makeRun({ state: "queued" })]), task(5, "running", [], [makeRun({ state: "checking" })])];
  expect(goalSteps(goal, items).map(({ state, reason }) => [state, reason])).toEqual([
    ["stopped", "cancelled"], ["in_progress", null], ["waiting", null], ["planned", "queued"], ["in_progress", "verifying"],
  ]);
});

test("a step whose run waits at a usage limit carries the time it resumes, and no other step does", () => {
  const items = [task(1, "running", [], [makeRun({ state: "queued", limit_until: 1_800_000_000 })]),
    task(2, "running", [], [makeRun({ state: "queued", limit_until: null })]),
    task(3, "running", [], [makeRun({ state: "unverified", limit_until: 1_800_000_000 })])];
  expect(goalSteps(goal, items).map(({ until }) => until)).toEqual([1_800_000_000, null, null]);
  expect(goalSteps(goal, items).slice(0, 2).map(({ state, reason }) => [state, reason])).toEqual([["planned", "queued"], ["planned", "queued"]]);
});

test.each(["cancelled", "rejected"] as const)("a %s attempt stops only the step without an open request", (state) => {
  const runs = [makeRun({ state, attempt: 2 }), makeRun({ state: "accepted" })];
  const items = [task(1, "waiting", [], runs), { ...task(2, "waiting", [], runs), detail: ["Choose a format"] },
    task(3, "waiting", [], runs), makeTodo({ goal_id: goal.id, task_id: "k3" }),
    task(4, "waiting", [], [makeRun({ state: "accepted" })]), task(5, "done", [], runs)];
  expect(goalSteps(goal, items).map((step) => [step.state, step.reason])).toEqual([
    ["stopped", state], ["waiting", null], ["waiting", null], ["waiting", null], ["done", null],
  ]);
});

test("a stopped task does not stop a live sibling, and a live task cannot reopen a closed goal", () => {
  const active = task(1, "running", [], [makeRun({ state: "running" })]);
  const stopped = task(2, "stopped", [], [makeRun({ state: "cancelled" })]);
  for (const state of ["running", "stopped", "done"] as const) {
    const item = makeGoal({ state, since: 20 });
    const model = buildModel({ items: [item, active, ...(state === "running" ? [stopped] : [])], failed: [] }, 30);
    const expected = state === "running" ? "in_progress" : state;
    expect(goalState(model, item).state).toBe(expected);
    expect(itemLine(model, item).state).toBe(expected);
    expect(itemLine(model, active).state).toBe("in_progress");
  }
  const past = task(1, "running", [], [makeRun({ state: "running" }), makeRun({ attempt: 2, state: "cancelled" })]);
  const model = buildModel({ items: [goal, past, stopped], failed: [] }, 30);
  expect(itemLine(model, goal).state).toBe("stopped");
});
