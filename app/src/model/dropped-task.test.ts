import { expect, test } from "vitest";
import type { GoalItem, Item, TaskItem } from "../api/client";
import { HttpSource } from "../data/http-source";
import { Store } from "../data/store";
import { storedCopy } from "../data/stored";
import { SyntheticSource } from "../data/synthetic-source";
import { buildModel, goalCards, goalState } from "./index";
import { itemDetail, recordView } from "./items";

// lina-app#440: a goal's detail never lists a dropped task as 완료. A dropped task that had a run stays with its state
// word, one that never ran is not listed; a kept copy whose goal has no `waits` reads without an error.

const NOW = 1_796_353_000;

const goal: GoalItem = {
  id: "g1",
  kind: "goal",
  title: "싱글 발매 준비",
  state: "running",
  detail: [],
  since: NOW - 3600,
  line: "",
  agent: "ag",
  doer: null,
  on_person: false,
  goal_id: null,
  task_id: null,
  conversation_id: "c1",
  due: null,
  goal: { area: null, purpose: null, direction: "금요일에 싱글을 낸다", decided: [], decisions: [], tasks_verified: 1, tasks_planned: 2, waits: [] },
};

function task(id: string, n: number, title: string, state: TaskItem["state"], runs: TaskItem["task"]["runs"]): TaskItem {
  return { ...goal, id, kind: "task", title, state, since: NOW - 600, goal_id: "g1", task: { n, purpose: null, done_when: "끝남", after: [], runs } };
}

const run = (state: TaskItem["task"]["runs"][number]["state"]): TaskItem["task"]["runs"][number] => ({ run: `r-${state}`, attempt: 1, state, no_machine: false, artifacts: [], machine: null, silent_since: null, at: NOW - 600, pull_request: null, line: null });

const rows: Item[] = [
  goal,
  task("t4", 4, "유통사에 올리기", "not_started", []),
  task("t1", 1, "발매 일정 확정", "done", [run("proven")]),
  task("t2", 2, "표지 고르기", "dropped", [run("cancelled")]),
  task("t3", 3, "소개 글", "dropped", []),
];

function detailRows() {
  const record = recordView(rows, [{ id: "ag", name: "리나", avatar: false } as never], NOW);
  const model = buildModel({ record, cardsAt: NOW, cardDetails: {}, failed: [] }, NOW);
  const detail = { ...itemDetail(goal), workCards: record.goals.goals[0]!.workCards.map((card) => card.id) };
  return { model, detail, record };
}

test("a goal with a done task and a dropped one: the done task reads 완료, the dropped one that ran reads 중단됨, the one that never ran is not listed", () => {
  const { model, detail } = detailRows();
  const cards = goalCards(model, detail, undefined).cards.rows;
  expect(cards.map((card) => [card.id, card.state])).toEqual([
    ["t4", "planned"],
    ["t1", "done"],
    ["t2", "stopped"],
  ]);
});

test("a dropped task stays out of the work lists and does not stop its goal", () => {
  const { model, detail, record } = detailRows();
  expect(model.unlisted.has("t2")).toBe(true);
  expect(goalState(model, detail, record.goals).state).toBe("in_progress");
  expect(record.items.items[0]!.todos).toEqual({ done: 1, total: 2 });
});

test("a kept copy whose goal has no waits reads without an error", () => {
  const items = new Map<string, string>();
  const storage = { getItem: (key: string) => items.get(key) ?? null, setItem: (key: string, value: string) => void items.set(key, value), removeItem: (key: string) => void items.delete(key) };
  const options = { storage: () => storage, origin: "https://hub.test", app: "test-1" };
  const kept = storedCopy(new HttpSource({ fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" }), options);
  const { waits: _, ...old } = goal.goal;
  kept?.save({ cursor: "1", owner: null, routes: { items: { data: { items: [{ ...goal, state: "waiting", goal: old }] }, receivedAt: NOW } } });

  const store = new Store(new SyntheticSource({ now: NOW }), { stored: kept });
  expect(store.record()?.goals.goals[0]).toMatchObject({ id: "g1", state: "waiting", reason: null });
});
