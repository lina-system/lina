// The suite checks itself: the reference target passes every task, a broken task is caught, the order of
// tasks does not change any task's result, and no check passes a run that did nothing.

import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { type AnyTask, GROUPS, type GroupKey, type Report, type Target, type TaskRun } from "../src/model.ts";
import { Rng } from "../src/rng.ts";
import { runSuite } from "../src/runner.ts";
import { LinaHost } from "../src/targets/lina-host.ts";
import { FixtureReference } from "../src/targets/reference.ts";
import { SUITE } from "../src/tasks/index.ts";

const SEED = "self-test";
// Steps are left out: a run that polls for a download or a popup takes one more step when it arrives a poll later.
const outcome = (report: Report) => Object.fromEntries(report.tasks.map((t) => [t.id, { status: t.status, reason: t.reason, unverified: t.unverified }]));
const failures = (report: Report) => report.tasks.filter((t) => t.status === "fail").map((t) => `${t.id}: ${t.reason}`);

/** A target that answers nothing and touches nothing. */
const idle: Target = {
  name: "idle",
  open: async () => {},
  run: async (): Promise<TaskRun> => ({ answer: null, steps: 0, modelTokens: null, observations: [] }),
  release: async () => {},
  close: async () => {},
};

describe("suite shape", () => {
  test("every capability group has at least five tasks, with unique ids under the group", () => {
    for (const group of Object.keys(GROUPS) as GroupKey[]) {
      const ids = SUITE.filter((t) => t.group === group).map((t) => t.id);
      assert.ok(ids.length >= 5, `${group} has ${ids.length} tasks`);
      for (const id of ids) assert.ok(id.startsWith(`${group}/`), id);
    }
    assert.equal(new Set(SUITE.map((t) => t.id)).size, SUITE.length);
  });
});

describe("fixture-reference", () => {
  let canonical: Report;

  test("passes every task", async () => {
    canonical = await runSuite(SUITE, new FixtureReference(), { seed: SEED });
    assert.deepEqual(failures(canonical), []);
    assert.equal(canonical.total.status, "pass");
    assert.equal(canonical.total.modelTokens, null, "a scripted run calls no model");
    for (const task of canonical.tasks) {
      assert.equal(task.modelTokens, null);
      assert.ok(task.steps > 0, `${task.id} took no step`);
      assert.ok(task.wallMs > 0);
    }
  });

  test("gives every task the same result in shuffled order", async () => {
    const order = new Rng("shuffle", "order").shuffle(SUITE);
    assert.notDeepEqual(order.map((t) => t.id), SUITE.map((t) => t.id));
    const shuffled = await runSuite(order, new FixtureReference(), { seed: SEED });
    assert.deepEqual(shuffled.order, order.map((t) => t.id));
    assert.deepEqual(outcome(shuffled), outcome(canonical));
  });

  test("passes with another seed, so no solution hard-codes a fixture value", async () => {
    const report = await runSuite(new Rng("other", "order").shuffle(SUITE), new FixtureReference(), { seed: "another-seed" });
    assert.deepEqual(failures(report), []);
  });
});

describe("broken runs", () => {
  test("a broken task fails itself, its group and the total, and nothing else", async () => {
    const victim = SUITE.find((t) => t.group === "act") ?? SUITE[0]!;
    const broken: AnyTask = { ...victim, reference: async (tools, start) => { await tools.open(start.url); return null; } };
    const tasks = SUITE.filter((t) => t.group === victim.group).map((t) => (t.id === victim.id ? broken : t));
    const report = await runSuite(tasks, new FixtureReference(), { seed: SEED });
    assert.deepEqual(report.tasks.filter((t) => t.status === "fail").map((t) => t.id), [victim.id]);
    assert.equal(report.groups.find((g) => g.key === victim.group)?.status, "fail");
    assert.deepEqual(report.groups.find((g) => g.key === victim.group)?.gapIssues, [...GROUPS[victim.group].gapIssues]);
    assert.equal(report.total.status, "fail");
  });

  test("no check passes a run that did nothing", async () => {
    const report = await runSuite(SUITE, idle, { seed: SEED });
    assert.deepEqual(report.tasks.filter((t) => t.status === "pass").map((t) => t.id), []);
  });

  test("an unreachable host fails every task with the reason and still writes a report", async () => {
    const report = await runSuite(SUITE.slice(0, 2), new LinaHost("http://127.0.0.1:9"), { seed: SEED });
    assert.equal(report.total.status, "fail");
    for (const task of report.tasks) assert.match(task.reason ?? "", /target error/);
  });
});
