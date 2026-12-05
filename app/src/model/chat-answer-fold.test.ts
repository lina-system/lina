import { expect, test } from "vitest";
import type { TodoItem } from "../api/client";
import { cardOf } from "./card";

// lina-app#422: a to-do the agent closed from the chat folds as its title and the person's own words, which the core
// stores as the answer (lina#1662). The agent's line, the sentence its session wrote, is not the fold.

/** As todo_open writes it (a reason and a recommendation, no choices), then todo_close in a turn that holds the
 * person's message: their words as the answer, the agent's line as the note. */
const answered = {
  id: "t1",
  kind: "todo",
  title: "점심은 어디로 할까요?",
  state: "done",
  detail: [],
  since: 0,
  line: "정원 쪽으로 정하셨어요.",
  agent: "ag",
  doer: null,
  on_person: true,
  goal_id: null,
  task_id: null,
  conversation_id: "c1",
  due: null,
  todo: { answer: "정원으로 해 주세요.", note: "정원 쪽으로 정하셨어요.", answered_by: "agent", answer_source: "this_turn", opened_by: "agent", judgement: false, endable: false, material: "", options: [], reason: "예약을 오늘 넣어야 해요", recommend: "정원" },
} as TodoItem;

test("a to-do answered in the chat folds as its title and the person's own words, not the agent's note", () => {
  const card = cardOf(answered, { rows: [answered], names: new Map([["ag", "리나"]]), today: "2026-12-04", ticked: false });
  expect(card.folded).toBe(true);
  expect(card.title).toBe("점심은 어디로 할까요?");
  expect(card.status).toBe("정원으로 해 주세요.");
});

// lina-app#438: the agent's close in a turn with no message of the person's stores no answer and its line as the note
// (lina#1689). That to-do folds as its title alone, struck; the one the person answered folds as before.
// lina-app#477: an agent's close says where the answer came from (lina#1756). One ended on the person's earlier word or on
// evidence stores no answer and folds with the agent's mark and its line; one ended with that turn's words folds as before.
const earlier = { ...answered, id: "t2", line: "지난번에 정원으로 하자고 하셨어요.", todo: { ...answered.todo, answer: null, answer_source: "earlier", note: "지난번에 정원으로 하자고 하셨어요." } } as TodoItem;

test("a to-do the agent ended on the person's earlier word folds with the agent's mark and line; one answered this turn with a tick and the person's words", () => {
  const context = { rows: [answered, earlier], names: new Map([["ag", "리나"]]), today: "2026-12-04", ticked: false };
  expect(cardOf(earlier, context)).toMatchObject({ folded: true, struck: false, mark: { kind: "agent" }, agent: "ag", title: "점심은 어디로 할까요?", status: "지난번에 정원으로 하자고 하셨어요." });
  expect(cardOf(answered, context)).toMatchObject({ folded: true, struck: false, mark: { kind: "done" }, title: "점심은 어디로 할까요?", status: "정원으로 해 주세요." });
});
