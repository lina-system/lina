import { expect, test } from "vitest";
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
  expect(pageOf({ ...view, options: false }, "나").text).toBe(
    `원인 찾기\n로그를 확인할게요.\n\n공간이 부족해요.\n\nProceed with operations\n사진 백업\n\n${request}`,
  );
  expect(pageOf({ ...view, options: true }, "나")).toEqual({ text: request, options: ["거절", "승인"] });
});
