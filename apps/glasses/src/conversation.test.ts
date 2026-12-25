import { describe, expect, test } from "vitest";
import type { AgentTalkHistory } from "../../client/src/api/client";
import { approvalOf } from "../../web/src/fixtures/approvals";
import { makeGoal, makeTodo } from "../../web/src/test/helpers";
import { conversationOf } from "./conversation";
import { pageOf } from "./lens";

test("the lens shows each kind label above its reply or card and leaves plain answers alone", () => {
  const goal = makeGoal({ title: "사진 백업" });
  const approval = approvalOf("family-mail");
  const mail = makeTodo({ todo: { approval, options: ["approve", "reject"] } });
  const history: AgentTalkHistory = { agent: goal.agent, session_id: "s", messages: [
    { id: "a", role: "assistant", timestamp: 1, content: "로그를 확인할게요.", kind_label: "원인 찾기" },
    { id: "b", role: "assistant", timestamp: 2, content: "공간이 부족해요." },
    { id: "c", role: "assistant", timestamp: 3, content: "", ref: { kind: "item", id: goal.id }, kind_label: "Proceed with operations" },
    { id: "d", role: "assistant", timestamp: 4, content: "", ref: { kind: "item", id: mail.id }, kind_label: "처리하기" },
  ] };
  const view = { conversation: conversationOf(history, [goal, mail]), status: null, end: null };
  const request = `처리하기\n${approval.words.text}`;
  expect(pageOf({ ...view, options: false, end: 2 }, "나").text).toBe("결정 필요\n\n원인 찾기\n로그를 확인할게요.\n\n공간이 부족해요.\n\nProceed with operations\n사진 백업");
  // The sign that a question waits takes two rows, so the oldest message has no room beside the newest.
  expect(pageOf({ ...view, options: false }, "나").text).toBe(`결정 필요\n\n공간이 부족해요.\n\nProceed with operations\n사진 백업\n\n${request}`);
  expect(pageOf({ ...view, options: true }, "나")).toEqual({ text: request, options: ["거절", "승인"] });
});

describe("a to-do a call asked (lina#1683)", () => {
  type Message = AgentTalkHistory["messages"][number];
  const RULE = "world/other-writable permissions";
  const NOTE = "The to-do is done. Say nothing about the to-do itself; act on the answer.";
  const approval = approvalOf("family-mail");
  const said = (id: string, role: "user" | "assistant", content: string): Message => ({ id, role, content, timestamp: 1 });
  const cardOf = (id: string): Message => ({ ...said(`card-${id}`, "assistant", ""), ref: { kind: "item", id } });
  const entry = (id: string, role: "clarify" | "approval", content: string, options: string[], answer: string | null): Message => ({
    ...said(id, "assistant", content), role, ...(role === "approval" ? { words: approval.words } : {}),
    question: { options, recommend: null, state: answer === null ? "open" : "answered", answer, answered_by: answer === null ? null : "person", answered_at: answer === null ? null : 1 },
  });
  const answered = (id: string, title: string, answer: string): Message => ({ ...said(`answer-${id}`, "user", `My answer to "${title}": ${answer}\n${NOTE}`), answers: id });
  const ended = (answer: string | null) => answer === null ? { state: "waiting" as const, on_person: true } : { state: "done" as const, on_person: false };
  const allow = (answer: string | null) => makeTodo({ id: "allow", title: RULE, ...ended(answer), todo: { approval, options: ["approve", "reject"], answer } });
  const day = (answer: string | null) => makeTodo({ id: "day", title: "Which day?", ...ended(answer), todo: { options: ["Monday", "Friday"], answer } });
  // The order a real core keeps: an approval's card and then its call's entry, a question's entry and then its card.
  const asksToAllow = (answer: string | null) => [said("u1", "user", "Clean up the folder."), cardOf("allow"), entry("c1", "approval", RULE, ["approve", "reject"], answer), said("a1", "assistant", "I asked.")];
  const asksTheDay = (answer: string | null) => [said("u2", "user", "Book the meeting."), entry("c2", "clarify", "Which day?", ["Monday", "Friday"], answer), cardOf("day"), said("a3", "assistant", "I asked which day.")];
  const shown = (messages: Message[], items: Parameters<typeof conversationOf>[1]) => {
    const { lines, question } = conversationOf({ agent: "ag", session_id: "s", messages }, items);
    return { lines: lines.map((line) => `${line.mine ? "me" : "agent"}: ${line.text}`), question: question?.id };
  };

  test("is read and not asked where the core takes no answer from the glasses (lina#1770)", () => {
    const refused = allow(null);
    refused.todo.accepts = { options: [], reason: "not_owner_device" };
    const { lines, question } = shown([...asksTheDay(null), ...asksToAllow(null)], [day(null), refused]);
    expect(lines).toContain(`agent: ${approval.words.text}`);
    expect(question).toBe("day");
  });

  test("is one line while it waits, an approval in the core's words", () => {
    expect(shown(asksToAllow(null), [allow(null)])).toEqual({ lines: ["me: Clean up the folder.", `agent: ${approval.words.text}`, "agent: I asked."], question: "allow" });
    expect(shown(asksTheDay(null), [day(null)])).toEqual({ lines: ["me: Book the meeting.", "agent: Which day?", "agent: I asked which day."], question: "day" });
  });

  test("is one line with its answer afterwards, and the answer turn is not the person's line", () => {
    const history = [...asksToAllow("approve"), answered("allow", RULE, "approve"), said("a2", "assistant", "Done."), ...asksTheDay("Monday"), answered("day", "Which day?", "Monday"), said("a4", "assistant", "Monday it is.")];
    const lines = [
      "me: Clean up the folder.", `agent: ${approval.words.text}\n승인`, "agent: I asked.", "agent: Done.",
      "me: Book the meeting.", "agent: Which day?\nMonday", "agent: I asked which day.", "agent: Monday it is.",
    ];
    expect(shown(history, [allow("approve"), day("Monday")])).toEqual({ lines, question: undefined });
    // The item list keeps no ended item forever; the history alone says the same.
    expect(shown(history, [])).toEqual({ lines, question: undefined });
  });

  test("adds no line for the person's picture that points at an item", () => {
    const picture: Message = { ...said("u1", "user", ""), text: "", ref: { kind: "item", id: "day" }, parts: [{ type: "image" }] };
    expect(shown([cardOf("day"), picture], [day(null)]).lines).toEqual(["agent: Which day?"]);
  });

  test("adds no line for a reply still being written or a message to a goal that holds only a picture", () => {
    const goal = makeGoal({ id: "g1", title: "사진 백업" });
    const sent: Message = { ...said("u2", "user", ""), text: "", to_goal: true, ref: { kind: "item", id: "g1" }, parts: [{ type: "image" }] };
    const messages = [said("a1", "assistant", "one"), sent, said("a2", "assistant", "two"), { ...said("u3", "user", "hello"), state: "running" as const }];
    const { lines } = conversationOf({ agent: "ag", session_id: "s", messages, reply: [{ id: "r1", content: "Let me che" }] }, [goal]);
    expect(lines).toEqual([{ mine: false, text: "one" }, { mine: false, text: "two" }, { mine: true, text: "hello" }]);
  });
});
