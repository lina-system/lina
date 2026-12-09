import { expect, test } from "vitest";
import type { AgentTalkHistory, Item, TodoItem } from "../api/client";
import { keptLines, lapsedInPlace, threadOf } from "../screens/talk";
import { cardOf } from "./card";
import { buildRecordLists, todoList } from "./items";

// lina-app#429: who wrote a to-do decides its mark and its section. Only the person's own to-do has the checkbox and
// stands under 나중 with no due day; one an agent opened is a question, with or without choices. A question whose wait
// ran out is one card in the chat.

const todo = (id: string, title: string, fields: Partial<TodoItem["todo"]> = {}): TodoItem => ({
  id,
  kind: "todo",
  title,
  state: "waiting",
  detail: [],
  since: 0,
  line: "",
  agent: "ag",
  doer: null,
  on_person: true,
  goal_id: null,
  task_id: null,
  conversation_id: null,
  due: null,
  todo: { answer: null, answered_by: null, answer_source: null, judgement: false, material: "", note: null, opened_by: "agent", options: [], reason: "", endable: false, ...fields },
});

/** As `POST /work/items` writes it. */
const own = todo("own", "우유 사기", { opened_by: "person", endable: true });
/** As the agent's todo_open writes it: a reason and a recommendation, no choices. */
const agents = todo("agent", "서명한 신청서 보내기", { reason: "은행이 기다립니다", recommend: "오늘 보내기", endable: true });
/** As a clarify left unanswered past its limit becomes: the question's words and choices, no reason. */
const lapsed = todo("lapsed", "어느 색으로 할까요?", { options: ["빨강", "초록"] });
/** The same to-do after the person answered it: no longer their move. */
const answeredTodo: TodoItem = { ...lapsed, id: "answered", state: "done", on_person: false, todo: { ...lapsed.todo, answer: "빨강", answered_by: "person" } };
/** As a question with no choices becomes when it lapsed with no recommendation (lina-app#444): the core says it needs an answer. */
const bare = todo("bare", "서류 확인");

const context = (rows: readonly Item[]) => ({ rows, names: new Map([["ag", "리나"]]), today: "2026-12-04", ticked: false });

test("the checkbox follows the core's endable alone; a to-do it does not say is endable has the question's mark", () => {
  const rows = [own, agents, lapsed, bare];
  expect(cardOf(own, context(rows)).mark).toEqual({ kind: "checkbox", ticked: false });
  expect(cardOf(agents, context(rows)).mark).toEqual({ kind: "checkbox", ticked: false });
  expect(cardOf(lapsed, context(rows)).mark).toEqual({ kind: "question" });
  expect(cardOf(bare, context(rows)).mark).toEqual({ kind: "question" });
});

test("with no due day, an agent's to-do sits under 오늘 and only the person's own under 나중", () => {
  const lists = buildRecordLists([own, agents, lapsed, bare], []);
  const list = todoList(lists.todos, lists.goalTitles, lists.agentGoals, lists.finished, "2026-12-04", false);
  const groups = Object.fromEntries(list.groups.map((group) => [group.id, group.rows.map((row) => [row.id, row.kind])]));
  expect(groups).toEqual({
    today: [
      ["agent", "question"],
      ["lapsed", "question"],
      ["bare", "question"],
    ],
    later: [["own", "todo"]],
  });
});

type Message = AgentTalkHistory["messages"][number];

test("a question that became a to-do is one card, where it was asked", () => {
  const question = { options: ["빨강", "초록"], recommend: null, state: "unanswered", answer: null, answered_by: null, answered_at: null };
  const messages = [
    { role: "user", content: "색 정해줘", timestamp: 100, id: "m_u1", state: "complete" },
    { role: "clarify", content: lapsed.title, timestamp: 101, id: "call_1", question },
    { role: "assistant", content: "다른 것도 볼게요.", timestamp: 102, id: "m_a1" },
    { role: "assistant", content: "", timestamp: 103, id: "m_c1", ref: { kind: "item", id: lapsed.id } },
  ] as Message[];
  const lines = lapsedInPlace(keptLines({ agent: "ag", messages } as unknown as AgentTalkHistory), (id) => [lapsed].find((item) => item.id === id));
  const parts = threadOf([...lines], 200).flatMap((part) => (part.kind === "card" ? [`card:${part.line.ref.id}`] : part.kind === "asked" ? ["asked"] : part.kind === "group" ? part.lines.map((line) => line.text) : []));
  expect(parts).toEqual(["색 정해줘", `card:${lapsed.id}`, "다른 것도 볼게요."]);
});

test("an answered question is one closed card, the to-do's card is not drawn beside it (lina#390)", () => {
  const question = { options: ["빨강", "초록"], recommend: null, state: "answered", answer: "빨강", answered_by: "person", answered_at: 102 };
  const messages = [
    { role: "user", content: "색 정해줘", timestamp: 100, id: "m_u1", state: "complete" },
    { role: "clarify", content: lapsed.title, timestamp: 101, id: "call_1", question },
    { role: "assistant", content: "", timestamp: 103, id: "m_c1", ref: { kind: "item", id: answeredTodo.id } },
  ] as Message[];
  const lines = lapsedInPlace(keptLines({ agent: "ag", messages } as unknown as AgentTalkHistory), (id) => [answeredTodo].find((item) => item.id === id));
  const parts = threadOf([...lines], 200).flatMap((part) => (part.kind === "card" ? [`card:${part.line.ref.id}`] : part.kind === "asked" ? [`asked:${part.asked.answer}`] : part.kind === "group" ? part.lines.map((line) => line.text) : []));
  expect(parts).toEqual(["색 정해줘", "asked:빨강"]);
});

test("a question asked again after it was answered keeps its answerable card (lina#390)", () => {
  const ask = (n: number, state: string) => ({ role: "clarify", content: lapsed.title, timestamp: 100 + n, id: `call_${n}`, question: { options: ["빨강", "초록"], recommend: null, state, answer: state === "answered" ? "빨강" : null, answered_by: null, answered_at: null } });
  const card = (n: number, id: string) => ({ role: "assistant", content: "", timestamp: 100 + n, id: `m_c${n}`, ref: { kind: "item", id } });
  const messages = [ask(1, "answered"), card(2, answeredTodo.id), ask(3, "answered"), ask(4, "unanswered"), card(5, lapsed.id)];
  const lines = lapsedInPlace(keptLines({ agent: "ag", messages } as unknown as AgentTalkHistory), (id) => [lapsed, answeredTodo].find((item) => item.id === id));
  const parts = threadOf([...lines], 300).flatMap((part) => (part.kind === "card" ? [`card:${part.line.ref.id}`] : part.kind === "asked" ? [`asked:${part.asked.state}`] : []));
  expect(parts).toEqual(["asked:answered", "asked:answered", `card:${lapsed.id}`]);
});

test("an answered question does not take the card of an independent to-do still waiting with the same title (lina#390)", () => {
  const question = { options: ["빨강", "초록"], recommend: null, state: "answered", answer: "빨강", answered_by: "person", answered_at: 102 };
  const messages = [
    { role: "clarify", content: lapsed.title, timestamp: 101, id: "call_1", question },
    { role: "assistant", content: "", timestamp: 103, id: "m_c1", ref: { kind: "item", id: lapsed.id } },
  ] as Message[];
  const lines = lapsedInPlace(keptLines({ agent: "ag", messages } as unknown as AgentTalkHistory), (id) => [lapsed].find((item) => item.id === id));
  const parts = threadOf([...lines], 200).flatMap((part) => (part.kind === "card" ? [`card:${part.line.ref.id}`] : part.kind === "asked" ? [`asked:${part.asked.state}`] : []));
  expect(parts).toEqual(["asked:answered", `card:${lapsed.id}`]);
});

test("two questions with the same words are each the card of their own to-do; one with no to-do of its own stays", () => {
  const question = { options: ["빨강", "초록"], recommend: null, state: "unanswered", answer: null, answered_by: null, answered_at: null };
  const second = { ...lapsed, id: "lapsed-2" };
  const asked = (n: number, at: number) => ({ role: "clarify", content: lapsed.title, timestamp: at, id: `call_${n}`, question });
  const card = (id: string, at: number) => ({ role: "assistant", content: "", timestamp: at, id: `m_${id}`, ref: { kind: "item", id } });
  const said = (text: string, at: number) => ({ role: "assistant", content: text, timestamp: at, id: `m_${at}` });
  const shown = (messages: readonly unknown[], items: readonly Item[]) => {
    const lines = lapsedInPlace(keptLines({ agent: "ag", messages } as unknown as AgentTalkHistory), (id) => items.find((item) => item.id === id));
    return threadOf([...lines], 300).flatMap((part) => (part.kind === "card" ? [`card:${part.line.ref.id}`] : part.kind === "asked" ? ["asked"] : part.kind === "group" ? part.lines.map((line) => line.text) : []));
  };
  expect(shown([asked(1, 100), card(lapsed.id, 101), said("하나", 102), asked(2, 103), said("둘", 104), card(second.id, 105)], [lapsed, second])).toEqual([`card:${lapsed.id}`, "하나", `card:${second.id}`, "둘"]);
  // The same call left unanswered twice is one to-do with one card (lina ask/todo.rs): the later question keeps its line.
  expect(shown([asked(1, 100), card(lapsed.id, 101), said("하나", 102), asked(2, 103)], [lapsed])).toEqual([`card:${lapsed.id}`, "하나", "asked"]);
});
