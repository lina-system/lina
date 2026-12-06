import { expect, test } from "vitest";
import type { GoalItem } from "../api/client";
import { cardOf } from "./card";
import { workCard } from "./items";

// lina-app#383: a stuck goal's card shows the agent's line or the stuck word alone, never the core's English from
// `detail`; what a goal waits for comes from `goal.waits`.

const goal = (fields: Partial<GoalItem> & { waits?: GoalItem["goal"]["waits"] }): GoalItem => ({
  id: "g1",
  kind: "goal",
  title: "가계부 자동 정리",
  state: "stuck",
  detail: [],
  since: 0,
  line: "",
  agent: "ag",
  doer: null,
  on_person: false,
  goal_id: null,
  task_id: null,
  conversation_id: "conv-g1",
  due: null,
  ...fields,
  goal: { area: null, purpose: null, direction: "카드 내역이 매달 가계부에 들어감", decided: [], decisions: [], tasks_verified: 1, tasks_planned: 3, waits: fields.waits ?? [] },
});

const context = { rows: [], names: new Map([["ag", "리나"]]), today: "2026-12-04", ticked: false };

test("a stuck goal's card reads the agent's line after the stuck word, or the stuck word alone, never detail", () => {
  expect(cardOf(goal({ line: "은행 파일이 안 열려 다른 내보내기를 찾고 있어요." }), context).status).toBe("문제 생김 · 은행 파일이 안 열려 다른 내보내기를 찾고 있어요.");
  expect(cardOf(goal({}), context).status).toBe("문제 생김");
  expect(cardOf(goal({ detail: ["decide what is next"] }), context).status).toBe("문제 생김");
});

test("a waiting goal waits on the person by its goal.waits, not by an English line in detail", () => {
  const onPerson = goal({ state: "waiting", waits: [{ kind: "todo", todo: "두 시간 확인" }] });
  expect(workCard(onPerson, null, 0)).toMatchObject({ state: "waiting", reason: "decision" });
  const onTask = goal({ state: "waiting", detail: ["person: 두 시간 확인"], waits: [{ kind: "running", task: "t2" }] });
  expect(workCard(onTask, null, 0).reason).toBeNull();
});

// lina-app#411: a queued wait names what the goal waits for, but the person's move still reads 결정 필요.
test("a waiting goal that waits on a queued task and on the person reads 결정 필요, one that waits only on the line reads 대기열", () => {
  const both = [{ kind: "queued" as const, task: "t1" }, { kind: "todo" as const, todo: "두 시간 확인" }];
  expect(workCard(goal({ state: "waiting", waits: both }), null, 0)).toMatchObject({ state: "waiting", reason: "decision" });
  expect(workCard(goal({ state: "waiting", waits: [...both].reverse() }), null, 0)).toMatchObject({ state: "waiting", reason: "decision" });
  expect(workCard(goal({ state: "waiting", waits: [both[0]!] }), null, 0)).toMatchObject({ state: "waiting", reason: "queued" });
});
