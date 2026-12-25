import { cleanup, waitFor } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import type { GoalItem } from "../../client/src/api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(cleanup);

const check = { kind: "checks", task: "통계: 월별 합계 만들기" } as const, start = { kind: "to_start", task: "통계: 표 나누기" } as const;
test.each<[GoalItem["state"], GoalItem["goal"]["waits"], number, string]>([
  ["waiting", [check], 2, "검증 남음"],
  ["running", [check], 2, "검증 남음"],
  ["running", [check, start], 2, "진행 중 · 2/3"],
  // The two later tasks wait for the first, so the record does not list them.
  ["waiting", [check], 0, "대기 · 0/3"],
  ["stopped", [check], 2, "중단됨 · 2/3"],
])("a %s goal names the check only when nothing else is left (%#)", async (state, waits, done, label) => {
  const source = new SyntheticSource(), goal = source.scene.rows.find((row) => row.id === "G10");
  if (goal?.kind !== "goal") throw new Error("G10 is a goal");
  goal.state = state;
  Object.assign(goal.goal, { waits, tasks_planned: 3, tasks_verified: done });
  await openApp("#/talk/ag-3", { source });
  await waitFor(() => expect(document.querySelector('.goal-row[data-goal="G10"] .state-pill')?.textContent).toBe(label));
});
