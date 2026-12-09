import { expect, test } from "vitest";
import type { AgentCard, GoalItem, TaskItem, TodoItem } from "../api/client";
import { cardOf } from "./card";
import { buildModel, cardTitle, itemContext, storedTitle } from "./index";
import { buildRecordLists, todoList } from "./items";
import { W } from "../words";

const NOW = 1_794_600_000;
const GOAL = "앨범 정리";
const TITLE = "메타데이터·ISRC/UPC·음원";
const LINE = "ISRC 코드를 적는 중";

const goal: GoalItem = {
  id: "g1",
  kind: "goal",
  title: GOAL,
  state: "running",
  detail: [],
  since: NOW - 3600,
  line: "",
  agent: "ag",
  doer: null,
  on_person: false,
  goal_id: null,
  task_id: null,
  conversation_id: "conv-g1",
  due: null,
  goal: { area: null, purpose: null, direction: "음원 정보를 한곳에 둠", decided: [], decisions: [], tasks_verified: 0, tasks_planned: 1, waits: [] },
};

const task: TaskItem = {
  id: "t1",
  kind: "task",
  title: TITLE,
  state: "running",
  detail: [],
  since: NOW - 600,
  line: LINE,
  agent: "ag",
  doer: "ag",
  on_person: false,
  goal_id: "g1",
  task_id: null,
  conversation_id: "conv-g1",
  due: null,
  task: { n: 1, purpose: null, done_when: "ISRC와 UPC가 적힘", after: [], runs: [] },
};

const agent: AgentCard = { id: "ag", name: "리나", color: null, model: null, reasoning_effort: null, specialty: "" };

test("a task title with Latin letters is shown as the core stored it", () => {
  const model = buildModel({ items: [goal, task], agents: [agent], cardsAt: NOW, failed: [] }, NOW);
  const row = model.cards.get("t1");
  const shown = [row?.name, row?.sub, row?.title, row?.ownName].filter(Boolean);
  expect(shown).toContain(TITLE);
  expect(row?.now).toBe(LINE);

  const card = cardOf(task, { rows: [goal, task], names: new Map([["ag", "리나"]]), today: "2026-12-03", ticked: false });
  expect(card.title).toBe(TITLE);
  expect(card.status).toBe(LINE);

  expect(storedTitle(TITLE)).toBe(TITLE);
  expect(cardTitle(TITLE, TITLE)).toBe(TITLE);
  expect(itemContext(model.items, task)).toContain(TITLE);
  expect(itemContext(model.items, task)).not.toBe(GOAL);
});

test.each(["ISRC/UPC 발급 방법 조사", "API 문서 정리", "Release notes draft"])("a goal and a task titled %j are drawn as stored on the card, the 할 일 row, and the detail (lina-app#394)", (stored) => {
  const named: GoalItem = { ...goal, title: stored };
  const own: TaskItem = { ...task, title: stored };
  const todo: TodoItem = {
    ...goal,
    id: "d1",
    kind: "todo",
    title: "stuck",
    state: "waiting",
    on_person: true,
    goal_id: "g1",
    goal: undefined,
    todo: { answer: null, answered_by: null, answer_source: null, note: null, opened_by: "agent", judgement: false, endable: false, material: "", options: ["change", "stop"], reason: "no_progress", recommend: "change" },
  } as TodoItem;
  const rows = [named, own, todo];
  const context = { rows, names: new Map([["ag", "리나"]]), today: "2026-12-03", ticked: false };
  expect(cardOf(named, context).title).toBe(stored);
  expect(cardOf(own, context).title).toBe(stored);
  expect(cardOf(todo, context).title.startsWith(stored)).toBe(true);

  const lists = buildRecordLists(rows, [agent]);
  const todoRow = todoList(lists.todos, lists.goalTitles, lists.agentGoals, lists.finished, "2026-12-03", false).groups.flatMap((group) => group.rows).find((row) => row.id === "d1");
  expect(todoRow?.goal?.title).toBe(stored);
  expect(todoRow?.title.startsWith(stored)).toBe(true);

  const model = buildModel({ items: rows, agents: [agent], cardsAt: NOW, failed: [] }, NOW);
  const row = model.cards.get("t1");
  expect([row?.name, row?.sub, row?.ownName]).toContain(stored);
  expect(row?.name).not.toBe(W.untitled);
  expect(storedTitle(named.title)).toBe(stored);
  expect(itemContext(model.items, todo).startsWith(stored)).toBe(true);
});

test("제목 없음 stands only where the stored title is empty (lina-app#394)", () => {
  expect(storedTitle("  ")).toBeNull();
  expect(storedTitle(null)).toBeNull();
  expect(storedTitle(" API  문서 정리 ")).toBe("API 문서 정리");
});
