import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource, TALK_FRAME_MS } from "./data/synthetic-source";

// lina-app#286: stop ends the running turn through the core, a message sent during one steers it, and 이 다음에 waits.

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };

async function open(hash: string, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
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

test("a to-do's 대화 stops the turn through the core and accepts a message during it", async () => {
  vi.useFakeTimers(TIMERS);
  const source = new SyntheticSource();
  const stop = vi.spyOn(source, "stopAgentTalk");
  const talk = vi.spyOn(source, "talk");
  const view = await open("#/items/T3", source);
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
