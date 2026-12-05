import { expect, test } from "vitest";
import type { GoalItem, Item, TodoItem } from "../api/client";
import { cardOf } from "./card";
import { itemDetail, recordView, todoList, workCardDetail } from "./items";
import { story } from "./story";

// lina-app#388: a to-do the core raises about a goal (lina#1510) carries the goal's state as its title and codes as its
// options; the goal's agent writes the sentence. The app draws the sentence, or the goal's title and its word for the
// state, and its own labels for the codes.

/** What the core sends for these to-dos: rule 3 (limits) and rule 7 (stuck), lina docs/core/goal.md. */
const SENT = [
  { state: "stopped", options: ["continue", "stop"], recommend: "continue", reason: "runs" },
  { state: "stuck", options: ["change", "stop"], recommend: "change", reason: "no_progress" },
] as const;

const goal: GoalItem = {
  id: "g1",
  kind: "goal",
  title: "가계부 자동 정리",
  state: "waiting",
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
  goal: { area: null, purpose: null, direction: "", decided: [], decisions: [], tasks_verified: 1, tasks_planned: 3, waits: [] },
};

const ask = (sent: (typeof SENT)[number], fields: Partial<TodoItem> = {}, answer: string | null = null): TodoItem => ({
  id: `t-${sent.state}`,
  kind: "todo",
  title: sent.state,
  state: answer === null ? "waiting" : "done",
  detail: [],
  since: 0,
  line: "",
  agent: "ag",
  doer: null,
  on_person: answer === null,
  goal_id: goal.id,
  task_id: null,
  conversation_id: null,
  due: null,
  ...fields,
  todo: { answer, answered_by: answer === null ? null : "person", answer_source: null, note: null, opened_by: "agent", judgement: false, endable: false, material: "", options: [...sent.options], reason: sent.reason, recommend: sent.recommend },
});

const context = (rows: readonly Item[]) => ({ rows, names: new Map([["ag", "리나"]]), today: "2026-12-04", ticked: false });
const codes = new Set<string>(SENT.flatMap((sent) => [sent.state, sent.reason, ...sent.options]));

test("every state and choice the core sends for a goal's to-do has the app's label", () => {
  for (const sent of SENT) {
    const card = cardOf(ask(sent), context([goal]));
    expect(card.title).not.toBe(sent.state);
    expect(card.title.startsWith(`${goal.title} · `)).toBe(true);
    for (const option of card.options) {
      expect(sent.options).toContain(option.value);
      expect(codes.has(option.label)).toBe(false);
    }
  }
});

test("the card's title is the agent's sentence once it is there, and a tap sends the code", () => {
  const sentence = "실행 횟수를 다 써서 멈췄어요. 계속할까요?";
  const card = cardOf(ask(SENT[0], { line: sentence }), context([goal]));
  expect(card.title).toBe(sentence);
  expect(card.options.map((option) => option.value)).toEqual(["continue", "stop"]);
});

test("an answered one folds to its title and the label of the answer", () => {
  for (const line of ["", "계속할까요?"]) {
    const card = cardOf(ask(SENT[0], { line }, "continue"), context([goal]));
    expect(card.folded).toBe(true);
    expect(card.title).toBe(line || cardOf(ask(SENT[0]), context([goal])).title);
    expect(card.status).not.toBe("");
    expect(codes.has(card.status)).toBe(false);
  }
});

test("its row in the 할 일 view, its detail and the record's lists show no code", () => {
  for (const sent of SENT) {
    const open = ask(sent);
    const view = recordView([goal, open], [], 0);
    const row = todoList(view, "2026-12-04", false).groups.flatMap((group) => group.rows)[0];
    expect(codes.has(row.title)).toBe(false);
    expect(row.note === null || !codes.has(row.note)).toBe(true);
    for (const question of view.inbox.questions) expect(codes.has(question.title)).toBe(false);
    const detail = itemDetail(open, goal.title);
    expect(codes.has(detail.title)).toBe(false);
    const page = workCardDetail(ask(sent, { line: "멈췄어요." }), goal.title, 0);
    expect(page.title).toBe("멈췄어요.");
    expect(page.now).toBeNull();
    expect(codes.has(workCardDetail(open, goal.title, 0).plain.title ?? "")).toBe(false);
    const done = ask(sent, {}, sent.recommend);
    expect(itemDetail(done, goal.title).comments.every((comment) => !codes.has(comment.text))).toBe(true);
    expect(recordView([goal, done], [], 0).finished.every((each) => !codes.has(each.title))).toBe(true);
  }
});

test("its history in the detail, and its goal's, shows no code", () => {
  for (const sent of SENT) {
    for (const todo of [ask(sent), ask(sent, {}, sent.recommend)]) {
      for (const told of [story(todo, [goal, todo]), story(goal, [goal, todo])]) {
        expect(told.history.length).toBeGreaterThan(0);
        for (const line of told.history) for (const part of line.text.split(" · ")) expect(codes.has(part)).toBe(false);
        expect(told.why === null || !codes.has(told.why)).toBe(true);
      }
    }
  }
});
