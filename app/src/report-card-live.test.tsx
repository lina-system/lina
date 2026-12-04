import { act, fireEvent, render, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent, AgentTalkHistory } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { APP_FIRST_LINE, SyntheticSource } from "./data/synthetic-source";

// lina-app#415: a report's card shows when the agent starts writing the report, and its line follows the writing.

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  sessionStorage.clear();
  document.body.innerHTML = "";
});

const session = { session_id: "app-ag-1", run_id: "run-report", seq: 1, ts: 1_700_000_000 };

function frame(event: string, data: Record<string, unknown> = {}): AgentTalkEvent {
  return { event, data: { ...session, ...data } } as AgentTalkEvent;
}

const card = (title: string, line: string) => frame("report.card", { call_id: "call-1", title, line });

/** A turn whose frames the test sends one at a time. */
class Writing extends SyntheticSource {
  private readonly queue: AgentTalkEvent[] = [];
  private wake: () => void = () => undefined;

  send(...frames: AgentTalkEvent[]) {
    this.queue.push(...frames);
    this.wake();
  }

  override agentTalk(): ReturnType<SyntheticSource["agentTalk"]> {
    const next = async () => {
      while (!this.queue.length) await new Promise<void>((resolve) => (this.wake = resolve));
      return this.queue.shift()!;
    };
    return Promise.resolve({
      ok: true,
      events: (async function* () {
        yield { event: "talk.started", data: { agent: "ag-1", session_id: session.session_id, message_id: "u-report" } } as AgentTalkEvent;
        for (;;) yield await next();
      })(),
    });
  }
}

async function pass(ms = 4_000) {
  for (let passed = 0; passed <= ms; passed += 500) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(500);
    });
  }
}

async function open(source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  await pass(500);
  return view;
}

async function ask(source: Writing) {
  const view = await open(source);
  const box = within(view.getByTestId("agent-talk"));
  const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  field.value = "정리해 주세요";
  fireEvent.input(field);
  fireEvent.click(box.getByRole("button", { name: "보내기" }));
  await pass(500);
  return view;
}

/** Each report card in the chat: its title, its line, and whether it opens a report. */
function cards(root: ParentNode) {
  return [...root.querySelectorAll("[data-testid=agent-talk] .report-card")].map((node) => ({
    title: node.querySelector(".item-card-title")?.textContent,
    line: node.querySelector(".item-card-status .one-line")?.textContent,
    report: node.getAttribute("data-report"),
  }));
}

test("a report's card shows when the report starts, its line follows, and the stored report takes its place", async () => {
  vi.useFakeTimers();
  const source = new Writing();
  const view = await ask(source);
  source.send(card("", ""), frame("tool.started", { call_id: "call-1", tool_name: "report", step: "other", preview: "" }));
  await pass();
  expect(cards(view.container)).toEqual([{ title: "보고서", line: "", report: null }]);
  source.send(card("배포 점검", "순서를"));
  await pass();
  expect(cards(view.container)).toEqual([{ title: "배포 점검", line: "순서를", report: null }]);
  source.send(card("배포 점검", "순서를 골라 주세요"));
  await pass();
  expect(cards(view.container)).toEqual([{ title: "배포 점검", line: "순서를 골라 주세요", report: null }]);
  source.send(frame("message.started", { call_id: "call-1", message: { id: "a-report", role: "assistant", ref: { kind: "report", id: "rep_0123456789ab" } } }), frame("assistant.completed", { message_id: "a-report", content: "순서를 골라 주세요." }));
  await pass();
  expect(cards(view.container)).toEqual([{ title: "보고서", line: "순서를 골라 주세요.", report: "rep_0123456789ab" }]);
});

test("a report call that fails drops its card", async () => {
  vi.useFakeTimers();
  const source = new Writing();
  const view = await ask(source);
  source.send(card("배포 점검", "순서를"));
  await pass();
  expect(cards(view.container)).toHaveLength(1);
  source.send(frame("tool.failed", { call_id: "call-1", tool_name: "report", step: "other", preview: "" }));
  await pass();
  expect(cards(view.container)).toEqual([]);
});

test("a reload while the report is written draws what was written so far, until the history holds the report", async () => {
  vi.useFakeTimers();
  const source = new Writing();
  const first = await ask(source);
  source.send(card("배포 점검", "순서를"));
  await pass();
  first.unmount();

  class Reloaded extends SyntheticSource {
    stored = false;

    override async agentTalkHistory(agent: string) {
      const result = await super.agentTalkHistory(agent);
      if (result.kind !== "data") return result;
      const messages: AgentTalkHistory["messages"] = [{ id: "u-report", role: "user", content: `${APP_FIRST_LINE}\n정리해 주세요`, timestamp: session.ts - 1, state: "running" }];
      if (this.stored) messages.push({ id: "a-report", role: "assistant", content: "순서를 골라 주세요.", timestamp: session.ts + 1, ref: { kind: "report", id: "rep_0123456789ab" } });
      result.data.messages = messages;
      result.data.reply = [{ id: "a-words", content: "보고서를 쓸게요." }];
      return result;
    }
  }
  const reloaded = new Reloaded();
  const view = await open(reloaded);
  await pass();
  expect(cards(view.container)).toEqual([{ title: "배포 점검", line: "순서를", report: null }]);
  const words = within(view.getByTestId("agent-talk")).getByText("보고서를 쓸게요.");
  expect(words.compareDocumentPosition(view.getByTestId("report-draft")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  reloaded.stored = true;
  await pass();
  expect(cards(view.container)).toEqual([{ title: "보고서", line: "순서를 골라 주세요.", report: "rep_0123456789ab" }]);
});
