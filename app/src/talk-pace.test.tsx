import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent, AgentTalkHistory } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { APP_FIRST_LINE, SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";

// lina-app#464: a live turn's bubbles arrive one at a time, each once its text is complete, with the typing dots between.

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };
const TICK_MS = 100;

const session = { session_id: "app-ag-1", run_id: "run-pace", seq: 1, ts: 1 };
const ONE = "하나.";
const TWO = "둘, 조금 더 긴 줄이에요.";
const THREE = "셋, 이 줄은 세 줄 중에서 가장 길게 쓴 줄이에요. 끝까지 읽어 주세요.";

function frame(event: string, data: Record<string, unknown> = {}): AgentTalkEvent {
  return { event, data } as AgentTalkEvent;
}

function bubble(id: string, text: string): AgentTalkEvent[] {
  return [frame("message.started", { ...session, message: { id, role: "assistant" } }), frame("assistant.delta", { ...session, message_id: id, delta: text }), frame("assistant.completed", { ...session, message_id: id, content: text })];
}

function gate() {
  let open!: () => void;
  const promise = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { promise, open };
}

/** A turn whose three bubbles are all complete as soon as it starts. */
function threeAtOnce(): AsyncGenerator<AgentTalkEvent> {
  return (async function* () {
    yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-pace" });
    yield frame("run.started", session);
    yield* [...bubble("a-1", ONE), ...bubble("a-2", TWO), ...bubble("a-3", THREE)];
    yield frame("run.completed", { ...session, message_id: "a-3" });
    yield frame("done", session);
  })();
}

/** A turn that never answers. */
function silent(): AsyncGenerator<AgentTalkEvent> {
  return (async function* () {
    yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-later" });
    await new Promise(() => {});
  })();
}

async function open(source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  const box = within(view.getByTestId("agent-talk"));
  const send = (message: string) => {
    const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
    field.value = message;
    fireEvent.input(field);
    fireEvent.click(box.getByRole("button", { name: "보내기" }));
  };
  return Object.assign(view, { box, send });
}

/** What the window shows after the owner's `message`, in order: each bubble's words, a card as `card`, the dots as `…`. */
function after(root: HTMLElement, message: string): string[] {
  const rows = [...root.querySelectorAll("[data-testid=talk-mine], [data-testid=talk-reply], .talk-card")];
  const from = rows.findIndex((row) => row.textContent === message);
  return rows.slice(from + 1).map((row) => (row.matches(".talk-card") ? "card" : row.querySelector("[data-testid=talk-live]") ? "…" : (row.textContent ?? "")));
}

/** Steps the fake clock one tick at a time, so each timer's redraw lands in its own render, and keeps what each tick showed. */
async function watch(root: HTMLElement, message: string, ms: number): Promise<{ at: number; shown: string[] }[]> {
  const seen: { at: number; shown: string[] }[] = [];
  for (let at = 0; at <= ms; at += TICK_MS) {
    const shown = after(root, message);
    if (shown.length && JSON.stringify(shown) !== JSON.stringify(seen.at(-1)?.shown)) seen.push({ at, shown });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(TICK_MS);
    });
  }
  return seen;
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test("three bubbles arrive one at a time, the dots between them, each gap longer for a longer bubble", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({ ok: true as const, events: threeAtOnce() }));
  const view = await open(source);
  view.send("세 줄로 답해 주세요");
  const seen = await watch(view.getByTestId("agent-talk"), "세 줄로 답해 주세요", 6_000);
  expect(seen.map((step) => step.shown)).toEqual([["…"], [ONE, "…"], [ONE, TWO, "…"], [ONE, TWO, THREE]]);
  const gaps = seen.slice(1).map((step, index) => step.at - seen[index].at);
  for (const gap of gaps) {
    expect(gap).toBeGreaterThanOrEqual(500);
    expect(gap).toBeLessThanOrEqual(1_800 + TICK_MS);
  }
  expect(gaps[2]).toBeGreaterThan(gaps[0]);
});

test("a bubble that took longer to come than its gap shows as soon as the next one starts", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const next = gate();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-slow" });
      yield frame("run.started", session);
      yield* bubble("a-1", ONE);
      yield frame("message.started", { ...session, message: { id: "a-2", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-2", delta: "둘, " });
      await next.promise;
      yield frame("message.started", { ...session, message: { id: "a-3", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-3", delta: THREE });
      await new Promise(() => {});
    })(),
  }));
  const view = await open(source);
  view.send("천천히요");
  const root = view.getByTestId("agent-talk");
  await watch(root, "천천히요", 3_000);
  // The second bubble is still open: its words so far are not shown.
  expect(after(root, "천천히요")).toEqual([ONE, "…"]);
  next.open();
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(after(root, "천천히요")).toEqual([ONE, "둘, ", "…"]);
});

test("a card in the turn takes its place between the bubbles", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const item = source.scene.rows.find((row) => row.kind === "todo")!.id;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-card" });
      yield frame("run.started", session);
      yield* bubble("a-1", ONE);
      yield frame("message.started", { ...session, message: { id: "a-card", role: "assistant", ref: { kind: "item", id: item } } });
      yield frame("assistant.completed", { ...session, message_id: "a-card", content: "" });
      yield* bubble("a-2", TWO);
      yield frame("run.completed", { ...session, message_id: "a-2" });
      yield frame("done", session);
    })(),
  }));
  const view = await open(source);
  view.send("할 일로 남겨 주세요");
  const seen = await watch(view.getByTestId("agent-talk"), "할 일로 남겨 주세요", 6_000);
  expect(seen.map((step) => step.shown)).toEqual([["…"], [ONE, "…"], [ONE, "card", "…"], [ONE, "card", TWO]]);
});

test("a message sent in the middle shows every complete bubble at once", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({ ok: true as const, events: ++call === 1 ? threeAtOnce() : silent() }));
  const view = await open(source);
  view.send("세 줄로 답해 주세요");
  const root = view.getByTestId("agent-talk");
  const seen = await watch(root, "세 줄로 답해 주세요", 1_000);
  expect(seen.at(-1)?.shown).toEqual([ONE, "…"]);
  view.send("잠깐만요");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(after(root, "세 줄로 답해 주세요").slice(0, 4)).toEqual([ONE, TWO, THREE, "잠깐만요"]);
});

test("a reload or a window opened again in the middle draws the turn at once", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({ ok: true as const, events: threeAtOnce() }));
  const first = await open(source);
  first.send("세 줄로 답해 주세요");
  const seen = await watch(first.getByTestId("agent-talk"), "세 줄로 답해 주세요", 1_000);
  expect(seen.at(-1)?.shown).toEqual([ONE, "…"]);
  first.unmount();

  // The same page opens the chat again: the turn is still this page's, and what is complete shows at once.
  const again = await open(source);
  expect(after(again.getByTestId("agent-talk"), "세 줄로 답해 주세요")).toEqual([ONE, TWO, THREE]);
  again.unmount();

  // A reload: the page has no turn of its own, and the history draws the turn at once.
  const reloaded = new SyntheticSource();
  const now = Date.now() / 1000;
  const history: AgentTalkHistory = {
    agent: "ag-1",
    session_id: session.session_id,
    messages: [
      { id: "u-pace", role: "user", content: `${APP_FIRST_LINE}\n세 줄로 답해 주세요`, timestamp: now },
      { id: "a-1", role: "assistant", content: ONE, timestamp: now },
      { id: "a-2", role: "assistant", content: TWO, timestamp: now },
      { id: "a-3", role: "assistant", content: THREE, timestamp: now },
    ],
  };
  vi.spyOn(reloaded, "agentTalkHistory").mockResolvedValue({ kind: "data", data: history, at: now });
  const view = await open(reloaded);
  expect(after(view.getByTestId("agent-talk"), "세 줄로 답해 주세요")).toEqual([ONE, TWO, THREE]);
});

test("a bubble shows once the next message starts, before the turn ends", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      // The core's order (lina#1470's mock): each message's `assistant.completed` comes only when the turn ends.
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-late" });
      yield frame("run.started", session);
      yield frame("message.started", { ...session, message: { id: "a-1", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-1", delta: ONE });
      yield frame("message.started", { ...session, message: { id: "a-2", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-2", delta: TWO });
      await new Promise((resolve) => setTimeout(resolve, 10_000));
      yield frame("assistant.completed", { ...session, message_id: "a-1", content: ONE });
      yield frame("assistant.completed", { ...session, message_id: "a-2", content: TWO });
      yield frame("run.completed", { ...session, message_id: "a-2" });
      yield frame("done", session);
    })(),
  }));
  const view = await open(source);
  view.send("늦게 끝나요");
  const seen = await watch(view.getByTestId("agent-talk"), "늦게 끝나요", 9_000);
  expect(seen.at(-1)?.shown).toEqual([ONE, "…"]);
});

test("a bubble said before a tool shows while the tool runs, the dots after it", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-tool" });
      yield frame("run.started", session);
      yield frame("message.started", { ...session, message: { id: "a-1", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-1", delta: ONE });
      yield frame("tool.started", { ...session, call_id: "call-1", tool_name: "terminal", preview: "ls" });
      await new Promise((resolve) => setTimeout(resolve, 10_000));
      yield frame("tool.completed", { ...session, call_id: "call-1", tool_name: "terminal", preview: "ls" });
      yield frame("message.started", { ...session, message: { id: "a-2", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-2", delta: TWO });
      yield frame("assistant.completed", { ...session, message_id: "a-1", content: ONE });
      yield frame("assistant.completed", { ...session, message_id: "a-2", content: TWO });
      yield frame("run.completed", { ...session, message_id: "a-2" });
      yield frame("done", session);
    })(),
  }));
  const view = await open(source);
  view.send("찾아봐 주세요");
  const root = view.getByTestId("agent-talk");
  const during = await watch(root, "찾아봐 주세요", 9_000);
  expect(during.at(-1)?.shown).toEqual([ONE, "…"]);
  const rest = await watch(root, "찾아봐 주세요", 4_000);
  expect(rest.at(-1)?.shown).toEqual([ONE, TWO]);
});

test("a relay's reply with a tool in it ends as one settled bubble", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      // A relay sends no `message.started`: its deltas name a message the window never saw open.
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-relay" });
      yield frame("run.started", session);
      yield frame("assistant.delta", { ...session, message_id: "r-1", delta: ONE });
      yield frame("tool.started", { ...session, call_id: "call-1", tool_name: "terminal", preview: "ls" });
      yield frame("tool.completed", { ...session, call_id: "call-1", tool_name: "terminal", preview: "ls" });
      yield frame("assistant.delta", { ...session, message_id: "r-1", delta: ` ${TWO}` });
      yield frame("assistant.completed", { ...session, message_id: "r-1", content: `${ONE} ${TWO}` });
      yield frame("run.completed", { ...session, message_id: "r-1" });
      yield frame("done", session);
    })(),
  }));
  const view = await open(source);
  view.send("릴레이로요");
  const root = view.getByTestId("agent-talk");
  const seen = await watch(root, "릴레이로요", 4_000);
  expect(seen.at(-1)?.shown).toEqual([`${ONE} ${TWO}`]);
  expect(document.body.textContent).not.toContain("답을 받지 못함");
});

// lina-app#485: the open chat's row reads the last message the window has shown, never a bubble still to come.
test("the open chat's row moves with the bubbles the window shows, not ahead of them", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({ ok: true as const, events: threeAtOnce() }));
  const view = await open(source);
  const row = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
  view.send("세 줄로 답해 주세요");
  const rows: string[] = [];
  for (let at = 0; at <= 6_000; at += TICK_MS) {
    const shown = after(view.getByTestId("agent-talk"), "세 줄로 답해 주세요").filter((words) => words !== "…");
    expect(row()).toBe(shown.at(-1) ?? "세 줄로 답해 주세요");
    if (rows.at(-1) !== row()) rows.push(row() ?? "");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(TICK_MS);
    });
  }
  expect(rows).toEqual(["세 줄로 답해 주세요", ONE, TWO, THREE]);
});

test("leaving the chat before its paced bubbles all show moves its row to the reply's last bubble (lina-app#485)", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({ ok: true as const, events: threeAtOnce() }));
  const view = await open(source);
  const row = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
  view.send("세 줄로 답해 주세요");
  const seen = await watch(view.getByTestId("agent-talk"), "세 줄로 답해 주세요", 1_000);
  expect(seen.at(-1)?.shown).toEqual([ONE, "…"]);
  expect(row()).toBe(ONE);
  await act(async () => {
    navigate({ name: "talk", id: "ag-2" });
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(row()).toBe(THREE);
});
