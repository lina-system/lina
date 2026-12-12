import { cleanup, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { AgentTalkHistory, TodoItem } from "./api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { approvalOf } from "./fixtures/approvals";
import { cardOf } from "./model/card";
import { openApp } from "./test/helpers";
import { SEP, W } from "./words";

afterEach(cleanup);

// A question nobody answered went ahead on its recommendation (lina#112); its card says so and stays answerable, and
// another option is the person's correction (lina#709).
const question = (fields: Omit<Partial<TodoItem>, "todo"> & { todo?: Partial<TodoItem["todo"]> } = {}): TodoItem => {
  const { todo, ...rest } = fields;
  return {
    id: "q-1", kind: "todo", title: "회의는 무슨 요일에 할까요?", state: "waiting", detail: [], since: 0, line: "", agent: "ag-1", doer: null, on_person: true,
    goal_id: null, task_id: null, conversation_id: null, due: null, ...rest,
    todo: { options: ["월요일", "금요일"], recommend: "금요일", reason: "", material: "", answer: null, note: null, answered_by: null, answer_source: null, opened_by: "agent", judgement: false, went_ahead: false, endable: false, ...todo },
  };
};
// Ended by the core in a conversation: done, with the recommendation as its answer.
const endedByDefault = (fields: Omit<Partial<TodoItem>, "todo"> = {}) => question({ state: "done", on_person: false, ...fields, todo: { answer: "금요일", answered_by: "core", went_ahead: true } });
const context = { rows: [], names: new Map([["ag-1", "리나"]]), today: "2026-12-12", ticked: false };
const tiles = (card: ReturnType<typeof cardOf>) => card.options.map((option) => option.label);

describe("a card that went ahead on its recommendation", () => {
  test("ended by the core in a conversation, it shows what was taken by default and keeps its options", () => {
    const card = cardOf(endedByDefault(), context);
    expect([card.folded, card.status, tiles(card), card.mark.kind]).toEqual([false, `${W.byDefault}${SEP}금요일`, ["금요일", "월요일"], "question"]);
  });

  test("gone ahead in its goal's session, still open, it says the same", () => {
    const card = cardOf(question({ goal_id: "g-1", todo: { went_ahead: true } }), context);
    expect([card.folded, card.status, tiles(card)]).toEqual([false, `${W.byDefault}${SEP}금요일`, ["금요일", "월요일"]]);
  });

  test("gone ahead in its goal's session with another question of that goal, it still answers the rest as recommended", () => {
    const first = question({ goal_id: "g-1", todo: { went_ahead: true } }), second = question({ id: "q-2", goal_id: "g-1", todo: { went_ahead: true } });
    expect(cardOf(first, { ...context, rows: [first, second] }).rest).toBe(true);
    expect(cardOf(endedByDefault({ goal_id: "g-1" }), { ...context, rows: [first, second] }).rest).toBe(false);
  });

  test("answered by the person, or never gone ahead, it does not", () => {
    expect(cardOf(question({ state: "done", on_person: false, todo: { answer: "월요일", answered_by: "person" } }), context)).toMatchObject({ folded: true, status: "월요일" });
    expect(cardOf(question(), context).status).not.toContain(W.byDefault);
  });

  test("an approval card never shows it, whatever the read says", () => {
    const approval = question({ title: "secret_share", todo: { options: ["approve", "reject"], recommend: "", approval: approvalOf("secret-share"), went_ahead: true } });
    const card = cardOf(approval, context);
    expect(card.approval).not.toBeNull();
    expect(card.status).not.toContain(W.byDefault);
    expect(cardOf({ ...approval, state: "done", on_person: false, todo: { ...approval.todo, answer: "approve", answered_by: "core" } }, context).folded).toBe(true);
  });

  test("in the chat it is drawn as its card, another option sends the correction, and the card then shows the person's choice", async () => {
    const src = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const row = endedByDefault();
    src.scene.rows.push(row);
    const asked = { options: ["월요일", "금요일"], recommend: "금요일", state: "answered" as const, answer: "금요일", answered_by: null, answered_at: 2 };
    const history: AgentTalkHistory = { agent: "ag-1", session_id: "s", messages: [
      { id: "c1", role: "clarify", content: row.title, timestamp: 1, question: asked },
      { id: "m1", role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: row.id } },
    ] };
    vi.spyOn(src, "agentTalkHistory").mockResolvedValue({ kind: "data", data: history, at: 1 });
    const answer = vi.spyOn(src, "answer");
    const v = await openApp("#/talk/ag-1", { source: src });
    const card = await waitFor(() => within(v.getByTestId("agent-talk")).getByTestId("item-card"));
    expect(card.classList.contains("is-folded")).toBe(false);
    expect(card.querySelector(".item-card-status .one-line")?.textContent).toBe(`${W.byDefault}${SEP}금요일`);
    const monday = within(card).getByRole("button", { name: "월요일" }) as HTMLButtonElement;
    expect(monday.disabled).toBe(false);
    monday.click();
    await waitFor(() => expect(answer).toHaveBeenCalledWith(row.id, { option: "월요일" }));
    const folded = await waitFor(() => {
      const each = within(v.getByTestId("agent-talk")).getByTestId("item-card");
      expect(each.classList.contains("is-folded")).toBe(true);
      return each;
    });
    expect(folded.getAttribute("aria-label")).toBe(`${row.title}${SEP}월요일`);
  }, 20_000);
});
