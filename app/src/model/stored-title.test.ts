import { expect, test } from "vitest";
import type { GoalItem, ItemSummary, Person, TaskItem } from "../api/client";
import { cardOf } from "./card";
import { buildModel, cardNow, cardTitle, foldTitle, itemContext, plainLine, workTitle } from "./index";
import { recordView } from "./items";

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
  goal: { direction: "음원 정보를 한곳에 둠", decided: [], decisions: [], tasks_verified: 0, tasks_planned: 1, waits: [] },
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
  task: { n: 1, done_when: "ISRC와 UPC가 적힘", after: [], runs: [] },
};

const agent: Person = { id: "ag", name: "리나" };

test("a task title with Latin letters is shown as the core stored it", () => {
  const record = recordView([goal, task], [agent], NOW);
  const model = buildModel({ record, cardsAt: NOW, cardDetails: {}, failed: [] }, NOW);
  const row = model.cards.get("t1");
  const shown = [row?.name, row?.sub, row?.title, row?.own].filter(Boolean);
  expect(shown).toContain(TITLE);
  expect(row?.now).toBe(LINE);

  const card = cardOf(task, { rows: [goal, task], names: new Map([["ag", "리나"]]), today: "2026-12-03", ticked: false });
  expect(card.title).toBe(TITLE);
  expect(card.status).toBe(LINE);

  expect(foldTitle(TITLE)).toBe(TITLE);
  expect(cardTitle(TITLE, TITLE)).toBe(TITLE);
  expect(workTitle(TITLE)).toBe(TITLE);
  expect(plainLine(LINE)).toBe(LINE);
  expect(cardNow({ state: "in_progress", plain: { title: TITLE, now: LINE, result: null }, reason: null })).toEqual({ text: LINE, from: "plain" });

  const items = new Map<string, ItemSummary>([
    ["g1", { kind: "goal", title: GOAL, parent: null } as ItemSummary],
    ["t1", { kind: "todo", title: TITLE, parent: "g1" } as ItemSummary],
  ]);
  expect(itemContext(items, { title: TITLE, parent: "g1" })).toContain(TITLE);
  expect(itemContext(items, { title: TITLE, parent: "g1" })).not.toBe(GOAL);
});
