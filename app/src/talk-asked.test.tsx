import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent, AgentTalkHistory } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { APP_FIRST_LINE, SyntheticSource } from "./data/synthetic-source";

// lina-app#335. An answered question stays in the chat, folded to one line with its answer, live and after a reload.

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };
const AT = Math.floor(Date.now() / 1000) - 600;
const session = { session_id: "app-ag-1", run_id: "run-1", seq: 1, ts: AT };

type Message = AgentTalkHistory["messages"][number];

function said(id: string, role: "user" | "assistant", text: string): Message {
  return { id, role, content: role === "user" ? `${APP_FIRST_LINE}\n${text}` : text, timestamp: AT };
}

function asked(id: string, role: "clarify" | "approval", content: string, options: string[], recommend: string | null, answer: string | null): Message {
  const answered = answer !== null;
  return { id, role, content, timestamp: AT, question: { options, recommend, state: answered ? "answered" : "open", answer, answered_by: answered ? "person" : null, answered_at: answered ? AT : null } };
}

/** The core's history of the agent `ag-1`, as `messages` returns it at each read. */
function history(source: SyntheticSource, messages: () => Message[]) {
  const read = source.agentTalkHistory.bind(source);
  return vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => (agent === "ag-1" ? { kind: "data", data: { agent, session_id: "app-ag-1", messages: structuredClone(messages()) }, at: AT } : read(agent)));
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

async function open(source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  await flush();
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return { view, box: within(view.getByTestId("agent-talk")) };
}

/** The conversation as drawn, in DOM order. */
function conversation(view: Awaited<ReturnType<typeof open>>["view"]): string[] {
  const lines = view.getByTestId("agent-talk").querySelectorAll("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=talk-answered], [data-testid=talk-question]");
  return [...lines].map((line) => `${line.getAttribute("data-testid")}: ${line.textContent}`);
}

function send(box: Awaited<ReturnType<typeof open>>["box"], text: string) {
  const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  field.value = text;
  fireEvent.input(field);
  fireEvent.click(box.getByRole("button", { name: "보내기" }));
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

test("answered questions of the history are folded to one line in their places, the same after a reload", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const messages = [
    said("u-1", "user", "표지를 골라 주세요"),
    said("a-1", "assistant", "볼게요."),
    asked("call-1", "clarify", "어느 쪽으로 할까요?", ["그림", "제목"], "제목", "그림"),
    said("a-2", "assistant", "그림으로 갈게요."),
    asked("call-2", "approval", "recursive delete", ["approve", "reject"], null, "reject"),
    asked("call-3", "clarify", "제목은 뭐로 할까요?", [], null, "봄 소식으로 해 주세요"),
  ];
  history(source, () => messages);
  const first = await open(source);
  const drawn = [
    "talk-mine: 표지를 골라 주세요",
    "talk-reply: 볼게요.",
    "talk-answered: 어느 쪽으로 할까요? · 그림",
    "talk-reply: 그림으로 갈게요.",
    "talk-answered: 승인 · 거절",
    "talk-answered: 제목은 뭐로 할까요? · 봄 소식으로 해 주세요",
  ];
  expect(conversation(first.view)).toEqual(drawn);
  for (const folded of first.box.getAllByTestId("talk-answered")) {
    expect(folded.classList.contains("item-card")).toBe(true);
    expect(folded.classList.contains("is-folded")).toBe(true);
    expect(folded.querySelector(".talk-bubble")).toBeNull();
    expect(within(folded).queryAllByRole("button")).toEqual([]);
  }
  const before = conversation(first.view);
  first.view.unmount();
  const reloaded = await open(source);
  expect(conversation(reloaded.view)).toEqual(before);
});

// lina-app#399: each folded line is named in the accessibility tree by what it shows, before and after a reload.
test("each folded question and approval line is found by its role and the words it shows, before and after a reload", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  history(source, () => [
    said("u-1", "user", "표지를 골라 주세요"),
    asked("call-1", "clarify", "어느 쪽으로 할까요?", ["그림", "제목"], "제목", "그림"),
    asked("call-2", "approval", "recursive delete", ["approve", "reject"], null, "reject"),
    asked("call-3", "clarify", "제목은 뭐로 할까요?", [], null, "봄 소식으로 해 주세요"),
  ]);
  const names = ["어느 쪽으로 할까요? · 그림", "승인 · 거절", "제목은 뭐로 할까요? · 봄 소식으로 해 주세요"];
  const first = await open(source);
  for (const name of names) expect(first.box.getByRole("group", { name }).getAttribute("data-testid")).toBe("talk-answered");
  first.view.unmount();
  const reloaded = await open(source);
  for (const name of names) expect(reloaded.box.getByRole("group", { name }).getAttribute("data-testid")).toBe("talk-answered");
});

test("a to-do's question answered in the chat folds to a line found by its role and the words it shows", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(new SyntheticSource({ cards: true, now: Math.floor(Date.now() / 1000) }))} />);
  const tiles = await view.findByRole("group", { name: "앨범 표지는 어느 사진으로 할까요?" });
  fireEvent.click(within(tiles).getByRole("button", { name: "바다" }));
  const folded = await view.findByRole("group", { name: "앨범 표지는 어느 사진으로 할까요? · 바다" });
  expect(folded.classList.contains("is-folded")).toBe(true);
  expect(within(folded).getByRole("button", { name: "앨범 표지는 어느 사진으로 할까요?" })).toBeTruthy();
});

test("a declined approval folds with a closed mark of its own, neither the dashed ring nor the green tick, before and after a reload", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  history(source, () => [said("u-1", "user", "올려 주세요"), asked("call-1", "clarify", "어느 쪽으로 할까요?", ["그림", "제목"], "제목", "그림"), asked("call-2", "approval", "git force push", ["approve", "reject"], null, "reject")]);
  const mark = (box: Awaited<ReturnType<typeof open>>["box"], text: string) => box.getAllByTestId("talk-answered").find((folded) => folded.textContent === text)?.querySelector(".item-card-mark");
  const first = await open(source);
  expect(mark(first.box, "승인 · 거절")?.className).toBe("item-card-mark is-declined");
  expect(mark(first.box, "어느 쪽으로 할까요? · 그림")?.className).toContain("is-done");
  first.view.unmount();
  const reloaded = await open(source);
  expect(mark(reloaded.box, "승인 · 거절")?.className).toBe("item-card-mark is-declined");
});

test("an open question of the history is a card, and a tapped option is sent and folds into it", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  history(source, () => [said("u-1", "user", "표지를 골라 주세요"), said("a-1", "assistant", "볼게요."), asked("call-1", "clarify", "어느 쪽으로 할까요?", ["그림", "제목"], "제목", null)]);
  const talk = vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield { event: "talk.started", data: { agent: "ag-1", session_id: "app-ag-1", delivery: "answered" } } as AgentTalkEvent;
      yield { event: "done", data: session } as AgentTalkEvent;
    })(),
  }));
  const { view, box } = await open(source);
  const card = box.getByTestId("talk-question");
  expect(card.classList.contains("item-card")).toBe(true);
  expect(card.classList.contains("is-question")).toBe(true);
  expect(card.textContent).toContain("어느 쪽으로 할까요?");
  const options = within(card).getAllByRole("button");
  expect(options.map((option) => option.textContent)).toEqual(["제목", "그림"]);
  expect(options.map((option) => option.classList.contains("is-recommended"))).toEqual([true, false]);
  fireEvent.click(options[1]);
  await flush();
  expect(talk).toHaveBeenCalledTimes(1);
  expect(talk.mock.calls[0][0]).toBe("ag-1");
  expect(talk.mock.calls[0][1].message).toBe("그림");
  expect(box.queryByTestId("talk-question")).toBeNull();
  expect(conversation(view)).toEqual(["talk-mine: 표지를 골라 주세요", "talk-reply: 볼게요.", "talk-answered: 어느 쪽으로 할까요? · 그림"]);
});

test("a live question answered by a tap folds in place, and the history draws the same after the turn and after a reload", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const earlier = [said("u-0", "user", "어디까지 왔어요?"), said("a-0", "assistant", "표지만 남았어요.")];
  let messages = earlier;
  const reads = history(source, () => messages);
  const answer = vi.spyOn(source, "answerClarify");
  let release = () => {};
  const answered = new Promise<void>((resolve) => (release = resolve));
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      const frame = (event: string, data: object) => ({ event, data: { ...session, ...data } }) as unknown as AgentTalkEvent;
      yield frame("talk.started", { agent: "ag-1", message_id: "u-1" });
      yield frame("run.started", {});
      yield frame("message.started", { message: { id: "a-1", role: "assistant" } });
      yield frame("assistant.delta", { message_id: "a-1", delta: "볼게요." });
      yield frame("clarify.request", { request_id: "req-1", question: "어느 쪽으로 할까요?", choices: ["그림", "제목"], recommend: "제목" });
      await answered;
      yield frame("message.started", { message: { id: "a-2", role: "assistant" } });
      yield frame("assistant.delta", { message_id: "a-2", delta: "그림으로 갈게요." });
      yield frame("assistant.completed", { message_id: "a-2", content: "그림으로 갈게요." });
      yield frame("run.completed", { message_id: "a-2" });
      yield frame("done", {});
    })(),
  }));
  const { view, box } = await open(source);
  send(box, "골라 주세요");
  await flush();
  const upTo = ["talk-mine: 어디까지 왔어요?", "talk-reply: 표지만 남았어요.", "talk-mine: 골라 주세요", "talk-reply: 볼게요."];
  expect(conversation(view).slice(0, 4)).toEqual(upTo);
  const options = within(box.getByTestId("talk-question")).getAllByRole("button");
  expect(options.map((option) => option.textContent)).toEqual(["제목", "그림"]);
  fireEvent.click(options[1]);
  await flush();
  expect(answer).toHaveBeenCalledWith("req-1", "그림");
  expect(box.queryByTestId("talk-question")).toBeNull();
  expect(conversation(view)).toEqual([...upTo, "talk-answered: 어느 쪽으로 할까요? · 그림"]);

  messages = [...earlier, said("u-1", "user", "골라 주세요"), said("a-1", "assistant", "볼게요."), asked("call-1", "clarify", "어느 쪽으로 할까요?", ["그림", "제목"], "제목", "그림"), said("a-2", "assistant", "그림으로 갈게요.")];
  release();
  await flush();
  const whole = [...upTo, "talk-answered: 어느 쪽으로 할까요? · 그림", "talk-reply: 그림으로 갈게요."];
  expect(conversation(view)).toEqual(whole);
  // The stream says the conversation changed: the window reads the history, which now holds the turn.
  const settled = reads.mock.calls.length;
  (source as unknown as { talked: (agent: string) => void }).talked("ag-1");
  await flush(5_000);
  expect(reads.mock.calls.length).toBeGreaterThan(settled);
  expect(conversation(view)).toEqual(whole);

  view.unmount();
  // A new source: nothing the page kept of the turn is left, as after a reload, and only the history can draw it.
  const fresh = new SyntheticSource();
  history(fresh, () => messages);
  const reloaded = await open(fresh);
  expect(conversation(reloaded.view)).toEqual(whole);
});

test("a reply after a typed answer is drawn when a read already holds the turn's first message", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  let answered = false;
  history(source, () => (answered ? [said("u-ask", "user", "골라 주세요"), said("a-1", "assistant", "볼게요."), asked("call-1", "clarify", "어느 쪽으로 할까요?", [], null, "제목으로")] : []));
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => {
    call += 1;
    if (call === 1) {
      return {
        ok: true as const,
        events: (async function* () {
          yield { event: "talk.started", data: { agent: "ag-1", session_id: "app-ag-1", message_id: "u-ask" } } as AgentTalkEvent;
          yield { event: "message.started", data: { ...session, message: { id: "a-1", role: "assistant" } } } as AgentTalkEvent;
          yield { event: "assistant.completed", data: { ...session, message_id: "a-1", content: "볼게요." } } as AgentTalkEvent;
          yield { event: "clarify.request", data: { ...session, request_id: "req-1", question: "어느 쪽으로 할까요?", choices: [] } } as AgentTalkEvent;
          await gate;
          yield { event: "message.started", data: { ...session, message: { id: "a-2", role: "assistant" } } } as AgentTalkEvent;
          yield { event: "assistant.completed", data: { ...session, message_id: "a-2", content: "제목으로 갈게요." } } as AgentTalkEvent;
          yield { event: "done", data: session } as AgentTalkEvent;
        })(),
      };
    }
    answered = true;
    return {
      ok: true as const,
      events: (async function* () {
        yield { event: "talk.started", data: { agent: "ag-1", session_id: "app-ag-1", delivery: "answered" } } as AgentTalkEvent;
        yield { event: "done", data: session } as AgentTalkEvent;
      })(),
    };
  });
  const { view, box } = await open(source);
  send(box, "골라 주세요");
  await flush();
  expect(box.getByTestId("talk-question")).toBeTruthy();
  send(box, "제목으로");
  await flush();
  await flush();
  release();
  await flush();
  await flush();
  expect(conversation(view)).toEqual(["talk-mine: 골라 주세요", "talk-reply: 볼게요.", "talk-answered: 어느 쪽으로 할까요? · 제목으로", "talk-reply: 제목으로 갈게요."]);
});
