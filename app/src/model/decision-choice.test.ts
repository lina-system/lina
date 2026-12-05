import { expect, test } from "vitest";
import type { GoalItem, Item, TodoItem } from "../api/client";
import { cardOf } from "./card";
import { itemDetail } from "./items";
import { story } from "./story";

// lina-app#508: at a goal's end the core opens a to-do for each decision the agent made on the person's ground
// (lina#1836); it reads with `todo.decision` and its choices are the codes `keep` and `change`. The app draws them in
// its words, and draws no choice code it does not know as it is, on any to-do.

const goal: GoalItem = {
  id: "g1",
  kind: "goal",
  title: "가계부 자동 정리",
  state: "done",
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
  goal: { area: null, purpose: null, direction: "", decided: [], decisions: [], tasks_verified: 3, tasks_planned: 3, waits: [] },
};

const todo = (fields: { title: string; options: string[]; decision?: number; recommend?: string; answer?: string }): TodoItem => ({
  id: `t-${fields.title}`,
  kind: "todo",
  title: fields.title,
  state: fields.answer === undefined ? "waiting" : "done",
  detail: [],
  since: 0,
  line: "",
  agent: "ag",
  doer: null,
  on_person: fields.answer === undefined,
  goal_id: goal.id,
  task_id: null,
  conversation_id: null,
  due: null,
  todo: {
    answer: fields.answer ?? null,
    answered_by: fields.answer === undefined ? null : "person",
    answer_source: null,
    note: null,
    opened_by: "agent",
    endable: false,
    judgement: true,
    material: "",
    options: fields.options,
    reason: "카드사 두 곳만 연결했어요.",
    recommend: fields.recommend ?? "",
    ...(fields.decision === undefined ? {} : { decision: fields.decision }),
  },
});

const decided = (fields: { options?: string[]; answer?: string } = {}) => todo({ title: "카드사 두 곳만 연결함", options: fields.options ?? ["keep", "change"], decision: 7, recommend: "keep", answer: fields.answer });
const context = (rows: readonly Item[]) => ({ rows, names: new Map([["ag", "리나"]]), today: "2026-12-05", ticked: false });
const labels = (item: TodoItem) => cardOf(item, context([goal, item])).options.map((option) => option.label);

test("a decision's keep and change read the app's words on its card and its detail, and a tap sends the code", () => {
  const open = decided();
  const card = cardOf(open, context([goal, open]));
  expect(card.options.map((option) => [option.value, option.label])).toEqual([
    ["keep", "그대로 두기"],
    ["change", "바꾸기"],
  ]);
  expect(itemDetail(open, goal.title).decision?.choices).toEqual(["keep", "change"]);
});

test("an answered decision folds and tells its history with the answer's word", () => {
  for (const [answer, word] of [["keep", "그대로 두기"], ["change", "바꾸기"]]) {
    const done = decided({ answer });
    expect(cardOf(done, context([goal, done])).status).toBe(word);
    expect(itemDetail(done, goal.title).comments.map((comment) => comment.text)).toEqual([word]);
    expect(story(done, [goal, done]).history.map((line) => line.text)).toContain(`카드사 두 곳만 연결함 · ${word}`);
  }
});

test("a choice code the app does not know is not drawn: no button, and an answer with it reads 답함", () => {
  const goalAsk = todo({ title: "stuck", options: ["change", "pause"] });
  const open = decided({ options: ["keep", "change", "undo"] });
  expect(labels(goalAsk)).toEqual(["방향 바꾸기"]);
  expect(labels(open)).toEqual(["그대로 두기", "바꾸기"]);
  expect(itemDetail(open, goal.title).decision?.choices).toEqual(["keep", "change"]);
  const done = decided({ options: ["keep", "change", "undo"], answer: "undo" });
  expect(cardOf(done, context([goal, done])).status).toBe("답함");
  expect(itemDetail(done, goal.title).comments.map((comment) => comment.text)).toEqual(["답함"]);
  expect(story(done, [goal, done]).history.map((line) => line.text)).toContain("카드사 두 곳만 연결함 · 답함");
});

test("the person's own words and an agent's own options still read as they are", () => {
  const words = decided({ answer: "세 곳 다 연결해 줘" });
  expect(cardOf(words, context([goal, words])).status).toBe("세 곳 다 연결해 줘");
  const own = todo({ title: "어느 카드로 할까요?", options: ["신한", "keep"] });
  expect(labels(own)).toEqual(["신한", "keep"]);
});
