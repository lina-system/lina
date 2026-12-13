import assert from "node:assert/strict";
import { test } from "node:test";
import type { TaskResult } from "../src/model.ts";
import { score } from "../src/scorer.ts";

const result = (id: string, status: "pass" | "fail", modelTokens: TaskResult["modelTokens"] = null): TaskResult => ({
  id,
  group: id.split("/")[0] as TaskResult["group"],
  title: id,
  status,
  reason: status === "fail" ? "broken" : null,
  unverified: [],
  steps: 2,
  modelTokens,
  wallMs: 5,
});
const run = { target: "t", seed: "s", startedAt: "2026-01-01T00:00:00.000Z", wallMs: 10, order: [] };

test("one failed task fails its group and the total, and names the group's gap issues", () => {
  const report = score([result("tabs/b", "fail"), result("structure/a", "pass"), result("tabs/a", "pass")], run);
  assert.deepEqual(report.tasks.map((t) => t.id), ["structure/a", "tabs/a", "tabs/b"]);
  assert.deepEqual(report.groups.map((g) => [g.key, g.status, g.passed, g.failed, g.gapIssues]), [
    ["structure", "pass", 1, 0, []],
    ["tabs", "fail", 1, 1, [1078]],
  ]);
  assert.deepEqual([report.total.status, report.total.passed, report.total.failed, report.total.steps], ["fail", 2, 1, 6]);
});

test("tokens stay null when no task called a model, and count zeros when one did", () => {
  assert.equal(score([result("tabs/a", "pass")], run).total.modelTokens, null);
  const called = score([result("tabs/a", "pass", { input: 0, output: 0 }), result("tabs/b", "pass")], run);
  assert.deepEqual(called.total.modelTokens, { input: 0, output: 0 });
});

test("an empty run does not pass", () => {
  assert.equal(score([], run).total.status, "fail");
});
