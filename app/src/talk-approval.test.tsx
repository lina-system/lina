import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent, AgentTalkHistory } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#334. An approval the core holds is a card in the chat, from the stream and from GET /approvals.

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };
const APPROVAL = { agent: "ag-1", request_id: "ap-1", target: "rm -r build", action_summary: "recursive delete", content_version: "v1", expires_at: 4_000_000_000, state: "pending" as const };
const session = { session_id: "app-ag-1", run_id: "run-1", seq: 1, ts: 1 };

async function open(source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  await flush();
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

/** One step per second, so each bubble of a live turn can arrive in its own render (lina-app#464). */
async function flush(ms = 6_000) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  for (let passed = 0; passed < ms; passed += 1_000) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(Math.min(1_000, ms - passed));
    });
  }
}

function pending(source: SyntheticSource) {
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (name: string, id?: string) => (name === "approvals" ? { kind: "data", data: { approvals: [APPROVAL], biometric: false }, at: 1 } : read(name as "items", id))) as typeof source.read);
}

function expectCard(view: Awaited<ReturnType<typeof open>>) {
  const card = within(view.getByTestId("agent-talk")).getByTestId("approval-card");
  expect(card.className).toContain("is-question");
  expect(card.querySelector(".item-card-mark.is-question")).toBeTruthy();
  expect(card.textContent).toContain("rm -r build");
  expect(card.textContent).not.toContain("recursive delete");
  const options = within(card).getAllByRole("button");
  expect(options.map((option) => option.textContent)).toEqual(["거절", "승인"]);
  expect(options.some((option) => /is-recommended|is-filled/.test(option.className))).toBe(false);
  return options;
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test("a turn that asks for an approval shows its card, decline first", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield { event: "talk.started", data: { agent: "ag-1", session_id: "app-ag-1" } } as AgentTalkEvent;
      yield { event: "approval.request", data: { ...session, ...APPROVAL } } as unknown as AgentTalkEvent;
      await new Promise(() => {});
    })(),
  }));
  const view = await open(source);
  const box = within(view.getByTestId("agent-talk"));
  const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  field.value = "지워 주세요";
  fireEvent.input(field);
  fireEvent.click(box.getByRole("button", { name: "보내기" }));
  await flush();
  expectCard(view);
});

test("a fresh page reads the pending approval and answers it", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  pending(source);
  const resolve = vi.fn(async () => ({ ok: false as const, status: 409, detail: "the pending request changed" }));
  Object.assign(source, { resolveApproval: resolve });
  const view = await open(source);
  const options = expectCard(view);
  expect(within(view.getByTestId("pinned-bar")).getByText("rm -r build")).toBeTruthy();
  fireEvent.click(options[0]);
  await flush();
  expect(resolve).toHaveBeenCalledWith("ap-1", { content_version: "v1", decision: "reject" });
  expect(within(view.getByTestId("agent-talk")).getByTestId("write-error").textContent).toBe("the pending request changed");
});

test("a typed line stays in the conversation when the core takes it as the answer", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  pending(source);
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield { event: "talk.started", data: { agent: "ag-1", session_id: "app-ag-1", delivery: "answered" } } as AgentTalkEvent;
      yield { event: "done", data: session } as AgentTalkEvent;
    })(),
  }));
  const view = await open(source);
  const box = within(view.getByTestId("agent-talk"));
  const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  field.value = "그건 두고 가요";
  fireEvent.input(field);
  fireEvent.click(box.getByRole("button", { name: "보내기" }));
  await flush();
  expect(box.getAllByTestId("talk-mine").at(-1)?.textContent).toBe("그건 두고 가요");
});

test("the pending approval stands in the to-do list and opens the chat", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  pending(source);
  const view = await open(source);
  act(() => {
    window.history.replaceState(null, "", "/app/#/todos");
    window.dispatchEvent(new HashChangeEvent("hashchange"));
  });
  await flush();
  const today = within(view.getByTestId("todo-group-today"));
  fireEvent.click(today.getByText("rm -r build"));
  await flush();
  expect(window.location.hash).toContain("card=ap-1");
});

// lina-app#409. A tap on 거절 or 승인 turns the card into its fold at once, before the turn ends.
const DECISIONS = [
  { tap: "거절", decision: "reject", mark: "is-declined" },
  { tap: "승인", decision: "approve", mark: "is-done" },
] as const;

/** The core takes the decision: the read that follows no longer holds the approval. */
function resolves(source: SyntheticSource) {
  const read = source.read.bind(source);
  const resolve = vi.fn(async () => {
    vi.spyOn(source, "read").mockImplementation((async (name: string, id?: string) => (name === "approvals" ? { kind: "data", data: { approvals: [], biometric: false }, at: 2 } : read(name as "items", id))) as typeof source.read);
    return { ok: true as const, data: { request_id: "ap-1", state: "approved" } };
  });
  Object.assign(source, { resolveApproval: resolve });
  return resolve;
}

function expectFold(view: Awaited<ReturnType<typeof open>>, answer: string, mark: string) {
  const box = within(view.getByTestId("agent-talk"));
  expect(box.queryByTestId("approval-card")).toBeNull();
  const folded = box.getByTestId("talk-answered");
  expect(folded.textContent).toBe(`rm -r build · ${answer}`);
  expect(folded.querySelector(".item-card-mark")?.className).toBe(`item-card-mark ${mark}`);
}

test.each(DECISIONS)("a turn's approval card folds at once on $tap, while the turn still runs", async ({ tap, decision, mark }) => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield { event: "talk.started", data: { agent: "ag-1", session_id: "app-ag-1" } } as AgentTalkEvent;
      yield { event: "approval.request", data: { ...session, ...APPROVAL } } as unknown as AgentTalkEvent;
      await new Promise(() => {});
    })(),
  }));
  const resolve = resolves(source);
  const view = await open(source);
  const box = within(view.getByTestId("agent-talk"));
  const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  field.value = "지워 주세요";
  fireEvent.input(field);
  fireEvent.click(box.getByRole("button", { name: "보내기" }));
  await flush();
  const options = expectCard(view);
  fireEvent.click(options.find((option) => option.textContent === tap)!);
  await flush();
  expect(resolve).toHaveBeenCalledWith("ap-1", { content_version: "v1", decision });
  expectFold(view, tap, mark);
});

test.each(DECISIONS)("a pending approval of a fresh page folds at once on $tap", async ({ tap, decision, mark }) => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  pending(source);
  const row: AgentTalkHistory["messages"][number] = { id: "call-ap-1", role: "approval", content: "recursive delete", target: "rm -r build", timestamp: 1, question: { options: ["approve", "reject"], recommend: null, state: "open", answer: null, answered_by: null, answered_at: null } };
  const read = source.agentTalkHistory.bind(source);
  vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => (agent === "ag-1" ? { kind: "data", data: { agent, session_id: "app-ag-1", messages: [structuredClone(row)] }, at: 1 } : read(agent)));
  const resolve = resolves(source);
  const view = await open(source);
  const options = expectCard(view);
  fireEvent.click(options.find((option) => option.textContent === tap)!);
  await flush();
  expect(resolve).toHaveBeenCalledWith("ap-1", { content_version: "v1", decision });
  expectFold(view, tap, mark);
});
