import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent, AgentTalkHistory } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { APP_FIRST_LINE, SyntheticSource, TALK_FRAME_MS } from "./data/synthetic-source";
import { navigate } from "./router";

// lina-app#286: stop ends the running turn through the core, a message sent during one steers it, and 이 다음에 waits.

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };

async function open(hash: string, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const store = new Store(source);
  const view = render(<App store={store} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return Object.assign(view, { store });
}

function fieldOf(box: ReturnType<typeof within>) {
  return {
    field: box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement,
    send: box.getByRole("button", { name: "보내기" }) as HTMLButtonElement,
  };
}

function type(field: HTMLTextAreaElement, text: string) {
  field.value = text;
  fireEvent.input(field);
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function live(box: ReturnType<typeof within>) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 4);
  });
  expect(box.getByTestId("talk-live")).toBeTruthy();
}

test("a stop ends the running turn, and the next message starts a new one", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const stop = vi.spyOn(source, "stopAgentTalk");
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "멈춰 주세요");
  fireEvent.click(send);
  await live(box);
  fireEvent.click(box.getByRole("button", { name: "중단" }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(TALK_FRAME_MS);
  });
  expect(stop).toHaveBeenCalledWith(source.scene.agents.agents[0].id);
  expect(box.getByTestId("talk-stopped-turn").textContent).toBe("중단됨");
  expect(box.queryByTestId("write-error")).toBeNull();
  expect(box.queryByTestId("talk-live")).toBeNull();
  type(field, "다시");
  fireEvent.click(send);
  await live(box);
  expect(box.getAllByTestId("talk-mine").map((line) => line.querySelector(".talk-bubble")?.textContent)).toEqual(["어디까지 왔어요?", "멈춰 주세요", "다시"]);
});

test("a message sent while a turn runs is shown and steers it", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const talk = vi.spyOn(source, "agentTalk");
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "먼저");
  fireEvent.click(send);
  await live(box);
  type(field, "이어서");
  expect(box.getByTestId("after-this").getAttribute("aria-pressed")).toBe("false");
  fireEvent.click(send);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "먼저", "이어서"]);
  expect(box.queryByTestId("write-error")).toBeNull();
  expect(box.getByTestId("talk-live")).toBeTruthy();
  expect(talk.mock.calls.at(-1)?.[1]).toMatchObject({ message: "이어서", after_this: false });
});

test("이 다음에 queues the message until the running turn ends", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const talk = vi.spyOn(source, "agentTalk");
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "먼저");
  fireEvent.click(send);
  await live(box);
  type(field, "나중");
  fireEvent.click(box.getByTestId("after-this"));
  fireEvent.click(send);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["어디까지 왔어요?", "먼저", "나중"]);
  expect(box.queryByTestId("write-error")).toBeNull();
  const replies = box.getAllByTestId("talk-reply").length;
  expect(replies).toBeGreaterThan(0);
  expect(talk.mock.calls.at(-1)?.[1]).toMatchObject({ message: "나중", after_this: true });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 30);
  });
  expect(box.getAllByTestId("talk-reply")).toHaveLength(replies + 1);
});

test("a goal's 대화 stops the turn through the core and accepts a message during it", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const stop = vi.spyOn(source, "stopAgentTalk");
  const talk = vi.spyOn(source, "talk");
  const view = await open("#/goals/G4", source);
  const box = within(view.getByTestId("talk"));
  const { field, send } = fieldOf(box);
  type(field, "멈춰 주세요");
  fireEvent.click(send);
  await live(box);
  type(field, "이어서");
  fireEvent.click(send);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(box.getAllByTestId("talk-mine").map((line) => line.textContent)).toEqual(["멈춰 주세요", "이어서"]);
  expect(box.queryByTestId("write-error")).toBeNull();
  expect(talk.mock.calls.at(-1)?.[1]).toMatchObject({ message: "이어서", after_this: false });
  fireEvent.click(box.getByRole("button", { name: "중단" }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(TALK_FRAME_MS);
  });
  expect(stop).toHaveBeenCalledWith(source.scene.agents.agents[0].id);
  expect(box.getAllByTestId("talk-stopped-turn").length).toBeGreaterThan(0);
  expect(box.queryByTestId("write-error")).toBeNull();
});

// lina-app#317. The core's two steer shapes, scripted as frames: a reply that is already final opens the next turn, and a steer during a tool call is taken before that turn's answer.

function gate() {
  let open!: () => void;
  const promise = new Promise<void>((resolve) => {
    open = resolve;
  });
  return { promise, open };
}

function frame(event: string, data: Record<string, unknown> = {}): AgentTalkEvent {
  return { event, data } as AgentTalkEvent;
}

const session = { session_id: "app-ag-1", run_id: "run-test", seq: 1, ts: 1 };

function started(id: string, delivery?: "steered"): AgentTalkEvent {
  return frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: id, ...(delivery ? { delivery } : {}) });
}

async function flush() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
}

function bubbleText(root: ParentNode): string[] {
  return [...root.querySelectorAll("[data-testid=talk-mine] .talk-bubble, [data-testid=talk-reply] .talk-bubble, [data-testid=talk-answered]")].map((node) => node.textContent ?? "");
}

test("a steer of a reply that is already final shows stop, and pressing it ends that turn", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const firstHold = gate();
  const secondHold = gate();
  const stop = vi.spyOn(source, "stopAgentTalk").mockImplementation(() => {
    secondHold.open();
    return Promise.resolve({ ok: true, data: null });
  });
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => {
    call += 1;
    if (call === 1) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-first");
          yield frame("run.started", session);
          yield frame("message.started", { ...session, message: { id: "a-first", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-first", delta: "첫째 " });
          await firstHold.promise;
          yield frame("assistant.completed", { ...session, message_id: "a-first", content: "첫째 답." });
          yield frame("run.completed", { ...session, message_id: "a-first" });
          yield frame("done", session);
        })(),
      };
    }
    return {
      ok: true as const,
      events: (async function* () {
        yield started("u-second", "steered");
        yield frame("run.started", session);
        yield frame("message.started", { ...session, message: { id: "a-second", role: "assistant" } });
        yield frame("assistant.delta", { ...session, message_id: "a-second", delta: "둘째 " });
        await secondHold.promise;
        yield frame("run.cancelled", { ...session, message_id: "a-second" });
        yield frame("done", session);
      })(),
    };
  });
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "먼저");
  fireEvent.click(send);
  await flush();
  expect(box.getByTestId("talk-live")).toBeTruthy();
  type(field, "이어서");
  fireEvent.click(send);
  await flush();
  firstHold.open();
  await flush();
  expect(box.getByRole("button", { name: "중단" })).toBeTruthy();
  expect(box.queryByTestId("talk-live")).toBeTruthy();
  type(field, "더");
  expect(box.getByTestId("after-this").textContent).toBe("이 다음에");
  fireEvent.click(box.getByRole("button", { name: "중단" }));
  await flush();
  expect(stop).toHaveBeenCalledWith("ag-1");
  expect(box.getByTestId("talk-stopped-turn").textContent).toBe("중단됨");
  expect(box.queryByTestId("talk-live")).toBeNull();
  expect(box.queryByTestId("write-error")).toBeNull();
});

test("a steer during a tool call draws the answer below the steering message", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const toolFinished = gate();
  const steerClosed = gate();
  const extra: AgentTalkHistory["messages"] = [];
  const original = SyntheticSource.prototype.agentTalkHistory;
  vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent: string) => {
    const result = await original.call(source, agent);
    if (result.kind !== "data") return result;
    return { ...result, data: { ...result.data, messages: [...result.data.messages, ...extra] } };
  });
  const user = (id: string, text: string): AgentTalkHistory["messages"][number] => ({ id, role: "user", content: `${APP_FIRST_LINE}\n${text}`, timestamp: 1 });
  const assistant = (id: string, text: string): AgentTalkHistory["messages"][number] => ({ id, role: "assistant", content: text, timestamp: 2 });
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async (_agent: string, body: { message: string }) => {
    call += 1;
    if (call === 1) {
      extra.push(user("u-start", body.message));
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-start");
          yield frame("run.started", session);
          yield frame("tool.started", { ...session, call_id: "call-1", tool_name: "terminal", preview: "" });
          await toolFinished.promise;
          yield frame("tool.completed", { ...session, call_id: "call-1", tool_name: "terminal", preview: "" });
          await steerClosed.promise;
          yield frame("message.started", { ...session, message: { id: "a-answer", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-answer", delta: "바꿨어요." });
          yield frame("assistant.completed", { ...session, message_id: "a-answer", content: "바꿨어요." });
          extra.push(assistant("a-answer", "바꿨어요."));
          yield frame("run.completed", { ...session, message_id: "a-answer" });
          yield frame("done", session);
        })(),
      };
    }
    if (call === 2) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-steer", "steered");
          await toolFinished.promise;
          yield frame("done", session);
          extra.push(user("u-steer", body.message));
          steerClosed.open();
        })(),
      };
    }
    const id = `u-next-${call}`;
    const answerId = `a-next-${call}`;
    extra.push(user(id, body.message), assistant(answerId, "이어서 답."));
    return {
      ok: true as const,
      events: (async function* () {
        yield started(id);
        yield frame("run.started", session);
        yield frame("message.started", { ...session, message: { id: answerId, role: "assistant" } });
        yield frame("assistant.delta", { ...session, message_id: answerId, delta: "이어서 답." });
        yield frame("assistant.completed", { ...session, message_id: answerId, content: "이어서 답." });
        yield frame("run.completed", { ...session, message_id: answerId });
        yield frame("done", session);
      })(),
    };
  });
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "도구 돌려 주세요");
  fireEvent.click(send);
  await flush();
  type(field, "방향 바꿔 주세요");
  fireEvent.click(send);
  await flush();
  toolFinished.open();
  await flush();
  const expected = ["어디까지 왔어요?", "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", "도구 돌려 주세요", "방향 바꿔 주세요", "바꿨어요."];
  const thread = () => view.getByTestId("agent-talk");
  expect(bubbleText(thread())).toEqual(expected);
  type(field, "그다음");
  fireEvent.click(send);
  await flush();
  expect(bubbleText(thread())).toEqual([...expected, "그다음", "이어서 답."]);
  await act(async () => {
    navigate({ name: "todos" });
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(view.queryByTestId("agent-talk")).toBeNull();
  await act(async () => {
    navigate({ name: "talk", id: "ag-1" });
    await vi.advanceTimersByTimeAsync(0);
  });
  let shown: string[] = [];
  for (let i = 0; i < 5; i += 1) {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    shown = bubbleText(view.getByTestId("agent-talk"));
    if (shown[0] === "어디까지 왔어요?") break;
  }
  expect(shown).toEqual([...expected, "그다음", "이어서 답."]);
});

// lina-app#319. A live question is drawn from clarify.request. A tap answers it. A typed answer sits above the reply it caused.
// lina-app#335. An answered question folds to one line, the question and the answer, where it was asked.

const QUESTION = { ...session, request_id: "req-1", question: "어느 쪽으로 할까요?", choices: ["그림", "제목"], recommend: "제목" };

test("a live question shows its text and choices, and a tap answers it", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const release = gate();
  const answer = vi.spyOn(source, "answerClarify").mockResolvedValue({ ok: true, data: { request_id: "req-1", resolved: 1 } });
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield started("u-ask");
      yield frame("run.started", session);
      yield frame("message.started", { ...session, message: { id: "a-ask", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-ask", delta: "볼게요. " });
      yield frame("clarify.request", QUESTION);
      await release.promise;
      yield frame("message.started", { ...session, message: { id: "a-after", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-after", delta: "그림으로 갈게요." });
      yield frame("assistant.completed", { ...session, message_id: "a-after", content: "그림으로 갈게요." });
      yield frame("run.completed", { ...session, message_id: "a-after" });
      yield frame("done", session);
    })(),
  }));
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "골라 주세요");
  fireEvent.click(send);
  await flush();
  const ask = box.getByTestId("talk-question");
  expect(ask.textContent).toContain("어느 쪽으로 할까요?");
  const choices = within(ask).getAllByRole("button");
  expect(choices.map((choice) => choice.textContent)).toEqual(["제목", "그림"]);
  expect(choices[0].className).toContain("is-recommended");
  fireEvent.click(choices[1]);
  await flush();
  expect(answer).toHaveBeenCalledWith("req-1", "그림");
  expect(box.queryByTestId("talk-question")).toBeNull();
  expect(box.getByTestId("talk-answered").textContent).toBe("어느 쪽으로 할까요? · 그림");
  release.open();
  await flush();
  const texts = bubbleText(view.getByTestId("agent-talk"));
  expect(texts.indexOf("어느 쪽으로 할까요? · 그림")).toBeGreaterThan(texts.indexOf("볼게요."));
  expect(texts.indexOf("그림으로 갈게요.")).toBeGreaterThan(texts.indexOf("어느 쪽으로 할까요? · 그림"));
});

test("a typed answer is drawn above the reply it caused", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const release = gate();
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => {
    call += 1;
    if (call === 1) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-ask");
          yield frame("run.started", session);
          yield frame("message.started", { ...session, message: { id: "a-ask", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-ask", delta: "볼게요. " });
          yield frame("clarify.request", QUESTION);
          await release.promise;
          yield frame("message.started", { ...session, message: { id: "a-after", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-after", delta: "제목으로 갈게요." });
          yield frame("assistant.completed", { ...session, message_id: "a-after", content: "제목으로 갈게요." });
          yield frame("run.completed", { ...session, message_id: "a-after" });
          yield frame("done", session);
        })(),
      };
    }
    return {
      ok: true as const,
      events: (async function* () {
        yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, delivery: "answered" });
        yield frame("done", session);
      })(),
    };
  });
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "골라 주세요");
  fireEvent.click(send);
  await flush();
  expect(box.getByTestId("talk-question").textContent).toContain("어느 쪽으로 할까요?");
  type(field, "제목으로");
  fireEvent.click(send);
  await flush();
  release.open();
  await flush();
  const texts = bubbleText(view.getByTestId("agent-talk"));
  const at = (part: string) => texts.findIndex((text) => text.includes(part));
  expect(box.getByTestId("talk-answered").textContent).toBe("어느 쪽으로 할까요? · 제목으로");
  expect(at("할까요? · 제목으로")).toBeGreaterThan(at("볼게요"));
  expect(at("제목으로 갈게요.")).toBeGreaterThan(at("할까요? · 제목으로"));
});

// lina-app#323. A reply that moved to a steered message ends with that message's own stream.

test("a stream that fails after the answer moved to a steered message ends that message and shows the error", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const toolFinished = gate();
  const steered = gate();
  const broken = gate();
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => {
    call += 1;
    if (call === 1) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-start");
          yield frame("run.started", session);
          yield frame("tool.started", { ...session, call_id: "call-1", tool_name: "terminal", preview: "" });
          await toolFinished.promise;
          yield frame("tool.completed", { ...session, call_id: "call-1", tool_name: "terminal", preview: "" });
          await steered.promise;
          yield frame("message.started", { ...session, message: { id: "a-answer", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-answer", delta: "앞부분" });
          await broken.promise;
          yield frame("error", { ...session, message: "연결이 끊겼어요" });
        })(),
      };
    }
    return {
      ok: true as const,
      events: (async function* () {
        yield started("u-steer", "steered");
        yield frame("done", session);
        steered.open();
      })(),
    };
  });
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "먼저");
  fireEvent.click(send);
  await flush();
  type(field, "방향");
  fireEvent.click(send);
  await flush();
  toolFinished.open();
  await flush();
  expect(bubbleText(view.getByTestId("agent-talk"))).toContain("앞부분");
  expect(box.getByRole("button", { name: "중단" })).toBeTruthy();
  broken.open();
  await flush();
  expect(box.getByTestId("write-error").textContent).toBe("연결이 끊겼어요");
  expect(box.queryByTestId("talk-live")).toBeNull();
  expect(box.queryByRole("button", { name: "중단" })).toBeNull();
  expect(bubbleText(view.getByTestId("agent-talk"))).toContain("앞부분");
});

test("a second steer during a handed-off answer leaves that answer in its bubble and starts the next in the new one", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const toolFinished = gate();
  const steered = gate();
  const secondSteer = gate();
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => {
    call += 1;
    if (call === 1) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-start");
          yield frame("run.started", session);
          yield frame("tool.started", { ...session, call_id: "call-1", tool_name: "terminal", preview: "" });
          await toolFinished.promise;
          yield frame("tool.completed", { ...session, call_id: "call-1", tool_name: "terminal", preview: "" });
          await steered.promise;
          yield frame("message.started", { ...session, message: { id: "a-answer", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-answer", delta: "앞부분 " });
          await secondSteer.promise;
          yield frame("assistant.delta", { ...session, message_id: "a-answer", delta: "뒷부분" });
          yield frame("assistant.completed", { ...session, message_id: "a-answer", content: "앞부분 뒷부분" });
          yield frame("message.started", { ...session, message: { id: "a-next", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-next", delta: "다음 답" });
          yield frame("assistant.completed", { ...session, message_id: "a-next", content: "다음 답" });
          yield frame("run.completed", { ...session, message_id: "a-next" });
          yield frame("done", session);
        })(),
      };
    }
    if (call === 2) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-steer", "steered");
          yield frame("done", session);
          steered.open();
        })(),
      };
    }
    return {
      ok: true as const,
      events: (async function* () {
        yield started("u-again", "steered");
        yield frame("done", session);
        secondSteer.open();
      })(),
    };
  });
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "먼저");
  fireEvent.click(send);
  await flush();
  type(field, "방향");
  fireEvent.click(send);
  await flush();
  toolFinished.open();
  await flush();
  expect(bubbleText(view.getByTestId("agent-talk"))).toContain("앞부분 ");
  type(field, "다시");
  fireEvent.click(send);
  await flush();
  const texts = bubbleText(view.getByTestId("agent-talk"));
  const first = texts.indexOf("앞부분 뒷부분");
  const next = texts.indexOf("다음 답");
  expect(first).toBeGreaterThan(texts.indexOf("방향"));
  expect(texts.indexOf("다시")).toBeGreaterThan(first);
  expect(next).toBeGreaterThan(texts.indexOf("다시"));
  expect(box.queryByTestId("talk-live")).toBeNull();
});

test("a second question in the same turn keeps the first answer, tapped or typed", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const first = gate();
  const second = gate();
  vi.spyOn(source, "answerClarify").mockImplementation(async (id) => ({ ok: true, data: { request_id: id, resolved: 1 as const } }));
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => {
    call += 1;
    if (call === 1) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-ask");
          yield frame("run.started", session);
          yield frame("message.started", { ...session, message: { id: "a-1", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-1", delta: "볼게요. " });
          yield frame("clarify.request", QUESTION);
          await first.promise;
          yield frame("message.started", { ...session, message: { id: "a-2", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-2", delta: "다음은요. " });
          yield frame("clarify.request", { ...session, request_id: "req-2", question: "크기는요?", choices: ["크게", "작게"], recommend: "작게" });
          await second.promise;
          yield frame("message.started", { ...session, message: { id: "a-3", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-3", delta: "작게 갈게요." });
          yield frame("assistant.completed", { ...session, message_id: "a-3", content: "작게 갈게요." });
          yield frame("done", session);
        })(),
      };
    }
    return {
      ok: true as const,
      events: (async function* () {
        yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, delivery: "answered" });
        yield frame("done", session);
      })(),
    };
  });
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "골라 주세요");
  fireEvent.click(send);
  await flush();
  fireEvent.click(within(box.getByTestId("talk-question")).getAllByRole("button")[1]);
  await flush();
  first.open();
  await flush();
  const ask = box.getByTestId("talk-question");
  expect(ask.textContent).toContain("크기는요?");
  const picture = box.getAllByTestId("talk-answered").find((folded) => folded.textContent === "어느 쪽으로 할까요? · 그림");
  expect(picture).toBeTruthy();
  expect(picture!.compareDocumentPosition(ask) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  type(field, "작게 부탁");
  fireEvent.click(send);
  await flush();
  second.open();
  await flush();
  const texts = bubbleText(view.getByTestId("agent-talk"));
  const at = (part: string) => texts.findIndex((text) => text.includes(part));
  expect(at("할까요? · 그림")).toBeGreaterThan(at("볼게요"));
  expect(at("다음은요")).toBeGreaterThan(at("할까요? · 그림"));
  expect(at("크기는요? · 작게 부탁")).toBeGreaterThan(at("다음은요"));
  expect(at("작게 갈게요.")).toBeGreaterThan(at("크기는요? · 작게 부탁"));
});

test("a live question after an assistant bubble keeps the reader at the bottom", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const shown = gate();
  const release = gate();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield started("u-ask");
      yield frame("run.started", session);
      yield frame("message.started", { ...session, message: { id: "a-ask", role: "assistant" } });
      yield frame("assistant.delta", { ...session, message_id: "a-ask", delta: "볼게요. " });
      await shown.promise;
      yield frame("clarify.request", QUESTION);
      await release.promise;
      yield frame("done", session);
    })(),
  }));
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "골라 주세요");
  fireEvent.click(send);
  await flush();
  expect(bubbleText(view.getByTestId("agent-talk")).some((text) => text.includes("볼게요"))).toBe(true);
  const turns = view.getByTestId("agent-talk").querySelector(".agent-talk-turns") as HTMLElement;
  let top = 0;
  const height = () => (document.querySelector("[data-testid=talk-question]") ? 2400 : 2000);
  const viewHeight = 500;
  turns.style.overflowY = "auto";
  Object.defineProperty(turns, "scrollHeight", { configurable: true, get: height });
  Object.defineProperty(turns, "clientHeight", { configurable: true, get: () => viewHeight });
  Object.defineProperty(turns, "scrollTop", {
    configurable: true,
    get: () => top,
    set: (value: number) => {
      top = Math.max(0, Math.min(value, height() - viewHeight));
    },
  });
  turns.scrollTop = height() - viewHeight;
  fireEvent.scroll(turns);
  shown.open();
  await flush();
  expect(box.getByTestId("talk-question").textContent).toContain("어느 쪽으로 할까요?");
  expect(top).toBe(height() - viewHeight);
});

test("a send the core takes as an ordinary turn stays visible with its reply", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const release = gate();
  let call = 0;
  vi.spyOn(source, "agentTalk").mockImplementation(async () => {
    call += 1;
    if (call === 1) {
      return {
        ok: true as const,
        events: (async function* () {
          yield started("u-ask");
          yield frame("run.started", session);
          yield frame("message.started", { ...session, message: { id: "a-ask", role: "assistant" } });
          yield frame("assistant.delta", { ...session, message_id: "a-ask", delta: "볼게요. " });
          yield frame("clarify.request", QUESTION);
          await release.promise;
          yield frame("done", session);
        })(),
      };
    }
    return {
      ok: true as const,
      events: (async function* () {
        yield started("u-next");
        yield frame("run.started", session);
        yield frame("message.started", { ...session, message: { id: "a-next", role: "assistant" } });
        yield frame("assistant.delta", { ...session, message_id: "a-next", delta: "이어서 해요." });
        yield frame("assistant.completed", { ...session, message_id: "a-next", content: "이어서 해요." });
        yield frame("done", session);
      })(),
    };
  });
  const view = await open("#/talk/ag-1", source);
  const box = within(view.getByTestId("agent-talk"));
  const { field, send } = fieldOf(box);
  type(field, "골라 주세요");
  fireEvent.click(send);
  await flush();
  expect(box.getByTestId("talk-question")).toBeTruthy();
  type(field, "다른 이야기");
  fireEvent.click(send);
  await flush();
  const texts = bubbleText(view.getByTestId("agent-talk"));
  expect(texts.filter((text) => text.includes("다른 이야기"))).toHaveLength(1);
  expect(texts.some((text) => text.includes("이어서 해요."))).toBe(true);
});

// lina-app#353. A reload has only the history. The stopped turn's lines are the owner's message, 중단됨 under it, and the partial reply.

/** The stopped turn as the window draws it, from the owner's message through the reply under it. Empty when the mark is missing. */
function stoppedTurnLines(root: HTMLElement): string[] {
  const rows = [...root.querySelectorAll<HTMLElement>("[data-testid=talk-mine], [data-testid=talk-reply]")];
  const start = rows.findIndex((row) => row.getAttribute("data-testid") === "talk-mine" && row.querySelector("[data-testid=talk-stopped-turn]"));
  if (start < 0) return [];
  return rows.slice(start).map((row) => {
    const bubble = row.querySelector(".talk-bubble")?.textContent ?? "";
    if (row.getAttribute("data-testid") !== "talk-mine") return bubble;
    return `${bubble}\n${row.querySelector("[data-testid=talk-stopped-turn]")?.textContent ?? ""}`;
  });
}

test("a stopped turn's mark and partial reply are drawn from the history, the same lines the live stream drew", async () => {
  vi.useFakeTimers(TIMERS);
  const liveView = await open("#/talk/ag-1", new SyntheticSource());
  const liveBox = within(liveView.getByTestId("agent-talk"));
  const { field, send } = fieldOf(liveBox);
  type(field, "멈춰 주세요");
  fireEvent.click(send);
  await live(liveBox);
  fireEvent.click(liveBox.getByRole("button", { name: "중단" }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(TALK_FRAME_MS);
  });
  const drawn = stoppedTurnLines(liveView.getByTestId("agent-talk"));
  expect(drawn.length).toBeGreaterThan(1);
  const words = drawn[0]?.split("\n")[0] ?? "";
  const partial = drawn.at(-1) ?? "";
  liveView.unmount();

  const at = 1_700_000_000;
  class FromHistory extends SyntheticSource {
    override async agentTalkHistory(agent: string) {
      const result = await super.agentTalkHistory(agent);
      if (result.kind !== "data") return result;
      result.data.messages = [
        { id: "earlier", role: "user", content: `${APP_FIRST_LINE}\n어디까지 왔어요?`, timestamp: at, state: "complete" },
        { id: "earlier-reply", role: "assistant", content: "변경 목록을 모으는 중이에요.", timestamp: at + 1 },
        { id: "stopped", role: "user", content: `${APP_FIRST_LINE}\n${words}`, timestamp: at + 2, state: "interrupted" },
        { id: "partial", role: "assistant", content: partial, timestamp: at + 3 },
      ];
      return result;
    }
  }
  const again = await open("#/talk/ag-1", new FromHistory());
  await waitFor(() => expect(again.getAllByTestId("talk-mine").length).toBeGreaterThan(1));
  expect(stoppedTurnLines(again.getByTestId("agent-talk"))).toEqual(drawn);
  const earlier = again.getAllByTestId("talk-mine").find((row) => row.querySelector(".talk-bubble")?.textContent === "어디까지 왔어요?");
  expect(earlier?.querySelector("[data-testid=talk-stopped-turn]")).toBeNull();
});

// lina-app#353. A reload leaves the running turn in the history. A steer is `done` with no bubble, and the turn is still running.

test("a steer after a reload keeps 답하는 중 while the history's turn still runs", async () => {
  vi.useFakeTimers(TIMERS);
  class Reloaded extends SyntheticSource {
    override async agentTalkHistory(agent: string) {
      const result = await super.agentTalkHistory(agent);
      if (result.kind !== "data") return result;
      result.data.messages = [{ id: "run", role: "user", content: `${APP_FIRST_LINE}\n진행 중`, timestamp: 1, state: "running" }];
      return result;
    }

    override agentTalk(): ReturnType<SyntheticSource["agentTalk"]> {
      return Promise.resolve({
        ok: true,
        events: (async function* () {
          yield started("u-steer", "steered");
          yield frame("done", session);
        })(),
      });
    }
  }
  const view = await open("#/talk/ag-1", new Reloaded());
  const box = within(view.getByTestId("agent-talk"));
  await waitFor(() => expect(box.getByTestId("send-why").textContent).toBe("답하는 중"));
  expect(box.getByTestId("talk-stop")).toBeTruthy();
  const { field, send } = fieldOf(box);
  type(field, "방향을 바꿔");
  fireEvent.click(send);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  await waitFor(() => expect(box.getAllByTestId("talk-mine").some((row) => row.textContent?.includes("방향을 바꿔"))).toBe(true));
  expect(box.getByTestId("send-why").textContent).toBe("답하는 중");
  expect(box.getByTestId("talk-stop")).toBeTruthy();
});

// lina-app#423. The end of a steer's own stream is not the end of the turn it steered: the agent's row keeps 답하는 중.
test("a steer after a reload keeps 답하는 중 on the agent's row while the history's turn still runs", async () => {
  vi.useFakeTimers(TIMERS);
  class Reloaded extends SyntheticSource {
    override async agentTalkHistory(agent: string) {
      const result = await super.agentTalkHistory(agent);
      if (result.kind !== "data") return result;
      result.data.messages = [{ id: "run", role: "user", content: `${APP_FIRST_LINE}\n진행 중`, timestamp: 1, state: "running" }];
      return result;
    }

    override agentTalk(): ReturnType<SyntheticSource["agentTalk"]> {
      return Promise.resolve({
        ok: true,
        events: (async function* () {
          yield started("u-steer", "steered");
          yield frame("done", session);
        })(),
      });
    }
  }
  const view = await open("#/talk/ag-1", new Reloaded());
  const box = within(view.getByTestId("agent-talk"));
  const preview = () => view.getByTestId("nav-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
  await waitFor(() => expect(preview()).toBe("답하는 중"));
  const { field, send } = fieldOf(box);
  type(field, "방향을 바꿔");
  fireEvent.click(send);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  await waitFor(() => expect(box.getAllByTestId("talk-mine").some((row) => row.textContent?.includes("방향을 바꿔"))).toBe(true));
  await flushed();
  expect(preview()).toBe("답하는 중");
});

// A to-do opened while its history has a running turn. The flight drops when that turn ends, and when a stop lands.

function runningItem(phase: { state: "running" | "complete" }) {
  return class extends SyntheticSource {
    override async itemTalkHistory(id: string) {
      const result = await super.itemTalkHistory(id);
      if (result.kind !== "data" || id !== "G4") return result;
      result.data.messages =
        phase.state === "running"
          ? [{ id: "run", role: "user", content: `${APP_FIRST_LINE}\n할 일 진행`, timestamp: 1, state: "running" }]
          : [
              { id: "run", role: "user", content: `${APP_FIRST_LINE}\n할 일 진행`, timestamp: 1, state: "complete" },
              { id: "reply", role: "assistant", content: "끝났습니다", timestamp: 2 },
            ];
      return result;
    }
  };
}

async function flushed() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
}

test("an item's history turn drops 답하는 중 when that turn ends", async () => {
  vi.useFakeTimers(TIMERS);
  const phase = { state: "running" as "running" | "complete" };
  const source = new (runningItem(phase))();
  const agent = source.scene.rows.find((row) => row.id === "G4")?.agent ?? "";
  const view = await open("#/goals/G4", source);
  const box = within(view.getByTestId("talk"));
  await flushed();
  expect(box.getByTestId("send-why").textContent).toBe("답하는 중");
  phase.state = "complete";
  view.store.talkChanged([agent]);
  for (let i = 0; i < 5 && box.queryByTestId("send-why"); i++) await flushed();
  expect(box.queryByTestId("send-why")).toBeNull();
  expect(box.queryByTestId("talk-stop")).toBeNull();
  expect(box.getByText("끝났습니다")).toBeTruthy();
});

test("an item's history turn drops 답하는 중 when the stream's first tail lands after it ended", async () => {
  vi.useFakeTimers(TIMERS);
  const phase = { state: "running" as "running" | "complete" };
  const source = new (runningItem(phase))();
  const view = await open("#/goals/G4", source);
  const box = within(view.getByTestId("talk"));
  await flushed();
  expect(box.getByTestId("send-why").textContent).toBe("답하는 중");
  phase.state = "complete";
  view.store.talkTailed();
  for (let i = 0; i < 5 && box.queryByTestId("send-why"); i++) await flushed();
  expect(box.queryByTestId("send-why")).toBeNull();
  expect(box.queryByTestId("talk-stop")).toBeNull();
  expect(box.getByText("끝났습니다")).toBeTruthy();
});

test("stopping an item's history turn drops 답하는 중 while the history still says it runs", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new (runningItem({ state: "running" }))();
  const view = await open("#/goals/G4", source);
  const box = within(view.getByTestId("talk"));
  await flushed();
  expect(box.getByTestId("send-why").textContent).toBe("답하는 중");
  fireEvent.click(box.getByRole("button", { name: "중단" }));
  await flushed();
  expect(box.queryByTestId("send-why")).toBeNull();
  expect(box.queryByTestId("talk-stop")).toBeNull();
});
