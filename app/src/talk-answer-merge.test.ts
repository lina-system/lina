import { expect, test } from "vitest";
import type { AgentTalkHistory } from "./api/client";
import { keptLines, lapsedInPlace, threadOf, withTurns, type Sent } from "./screens/talk";

// lina-app#380: the answer to an agent's to-do keeps its place in the thread merge.

type Message = AgentTalkHistory["messages"][number];
const history = (messages: readonly Message[]): AgentTalkHistory => ({ agent: "dev", messages } as unknown as AgentTalkHistory);

test("a stopped turn left in the outbox keeps the agent's reply to the answer after it", () => {
  const stopped: Sent = { key: "t1", message: "배포 순서 정리해줘", bubbles: [{ id: "m_a1", text: "정리하는 중", open: false }], state: "stopped", id: "m_u1", after: null, prior: null, base: 0, from: 1, at: 100, replyAt: 101, told: true };
  const turn: Message[] = [
    { role: "user", content: "배포 순서 정리해줘", timestamp: 100, id: "m_u1", state: "interrupted" },
    { role: "assistant", content: "정리하는 중", timestamp: 101, id: "m_a1" },
  ] as Message[];
  const card = { role: "assistant", content: "", timestamp: 102, id: "m_c1", ref: { kind: "item", id: "todo-1" } } as Message;
  const answer: Message[] = [
    { role: "user", content: "Answer to todo-1: 금요일", timestamp: 103, id: "m_u2", answers: "todo-1", state: "complete" },
    { role: "assistant", content: "금요일에 배포할게요.", timestamp: 104, id: "m_a2" },
  ] as Message[];
  // The answer drawn as its folded card, and not drawn because its card is already in the chat.
  for (const messages of [[...turn, ...answer], [...turn, card, ...answer]]) {
    const { lines } = withTurns(keptLines(history(messages)), 1, [stopped]);
    expect(lines.filter((line) => line.text === "금요일에 배포할게요.")).toHaveLength(1);
  }
});

test("a person's text message about an item does not stand for its card: the answer is drawn as its fold", () => {
  const messages = [
    { role: "user", content: "이 할 일 봐줘", timestamp: 100, id: "m_u1", ref: { kind: "item", id: "todo-1" }, state: "complete" },
    { role: "assistant", content: "확인했어요.", timestamp: 101, id: "m_a1" },
    { role: "user", content: "Answer to todo-1: 금요일", timestamp: 102, id: "m_u2", answers: "todo-1", state: "complete" },
    { role: "assistant", content: "금요일에 배포할게요.", timestamp: 103, id: "m_a2" },
  ] as Message[];
  const { lines } = withTurns(keptLines(history(messages)), 1, []);
  const cards = threadOf(lines, 200).flatMap((part) => (part.kind === "card" ? [part.line.ref.id] : []));
  expect(cards).toEqual(["todo-1"]);
  expect(lines.find((line) => line.id === "m_u1")?.text).toBe("이 할 일 봐줘");
});

test("a reload during a turn whose reply has no text yet still draws the answering line", () => {
  const messages = [
    { role: "user", content: "정리해줘", timestamp: 100, id: "m_u1", state: "running" },
  ] as Message[];
  const lines = keptLines({ ...history(messages), reply: [] } as unknown as AgentTalkHistory);
  expect(lines.map((line) => [line.mine, line.state])).toEqual([[true, "kept"], [false, "streaming"]]);
  expect(lines[1].text).toBe("");
});

test("a read taken before the first text, returned after the local reply finished, keeps the finished answer in the outbox", () => {
  const messages = [{ role: "user", content: "정리해줘", timestamp: 100, id: "m_u1", state: "running" }] as Message[];
  const stale = keptLines({ ...history(messages), reply: [] } as unknown as AgentTalkHistory);
  const done: Sent = { key: "t1", message: "정리해줘", bubbles: [{ id: null, text: "정리했어요.", open: false }], state: "done", id: "m_u1", after: null, prior: null, base: 0, from: 1, at: 100, replyAt: 101, told: true };
  const shown = withTurns(stale, 1, [done]);
  expect(shown.confirmed).toEqual([]);
  expect(shown.lines.map((line) => [line.mine, line.text])).toEqual([[true, "정리해줘"], [false, "정리했어요."]]);
});

test("QA #3: an answered question whose to-do is missing from lists or has whitespace differences draws once", () => {
  const question = { options: ["네", "아니오"], recommend: null, state: "answered", answer: "네", answered_by: "person", answered_at: 102 };
  const messages = [
    { role: "clarify", content: "계속  진행할까요?", timestamp: 101, id: "call_1", question },
    { role: "user", content: "Answer to todo-1: 네", timestamp: 103, id: "m_u2", answers: "todo-1", state: "complete" },
  ] as Message[];
  const lines = lapsedInPlace(keptLines(history(messages)), () => undefined);
  const parts = threadOf([...lines], 200).map((part) => part.kind).filter((kind) => kind !== "day");
  expect(parts).toEqual(["asked"]);
});

test("QA #9c: reload mid-turn after a stored assistant bubble shows typing dots while still running", () => {
  const messages = [
    { role: "user", content: "정리해줘", timestamp: 100, id: "m_u1", state: "running" },
    { role: "assistant", content: "먼저 파일을 봤어요.", timestamp: 101, id: "m_a1" },
  ] as Message[];
  const lines = keptLines({ ...history(messages), reply: [{ id: "m_a1", content: "먼저 파일을 봤어요." }] });
  expect(lines.map((line) => [line.mine, line.text, line.state])).toEqual([
    [true, "정리해줘", "kept"],
    [false, "먼저 파일을 봤어요.", "kept"],
    [false, "", "streaming"],
  ]);
});

test("QA #9e: an answered card breaks the prior bubble group before the next message", () => {
  const messages = [
    { role: "user", content: "첫 질문", timestamp: 100, id: "m_u1", state: "complete" },
    { role: "assistant", content: "", timestamp: 101, id: "m_c1", ref: { kind: "item", id: "todo-1" } },
    { role: "user", content: "Answer to todo-1: 예", timestamp: 102, id: "m_u2", answers: "todo-1", state: "complete" },
    { role: "user", content: "다음 질문", timestamp: 103, id: "m_u3", state: "complete" },
  ] as Message[];
  const groups = threadOf(keptLines(history(messages)), 200).filter((part) => part.kind === "group");
  expect(groups).toHaveLength(2);
  expect(groups.map((group) => group.lines.map((line) => line.text))).toEqual([["첫 질문"], ["다음 질문"]]);
});
