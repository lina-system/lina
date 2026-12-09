import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkHistory } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { APP_FIRST_LINE, SyntheticSource } from "./data/synthetic-source";

// lina-app#335. An answered question stays in the chat, folded to one line with its answer, before and after a reload.

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };
const AT = Math.floor(Date.now() / 1000) - 600;

type Message = AgentTalkHistory["messages"][number];

function said(id: string, role: "user" | "assistant", text: string): Message {
  return { id, role, content: role === "user" ? `${APP_FIRST_LINE}\n${text}` : text, timestamp: AT };
}

function asked(id: string, role: "clarify" | "approval", content: string, options: string[], recommend: string | null, answer: string | null): Message {
  const answered = answer !== null;
  return { id, role, content, timestamp: AT, question: { options, recommend, state: answered ? "answered" : "unanswered", answer, answered_by: answered ? "person" : null, answered_at: answered ? AT : null } };
}

/** The core's history of the agent `ag-1`, as `messages` returns it at each read. */
function history(source: SyntheticSource, messages: () => Message[]) {
  const read = source.agentTalkHistory.bind(source);
  return vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => (agent === "ag-1" ? { kind: "data", data: { agent, session_id: "app-ag-1", messages: structuredClone(messages()) }, at: AT } : read(agent)));
}

/** One step per second, so each bubble can arrive in its own render (lina-app#464). */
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
  const lines = view.getByTestId("agent-talk").querySelectorAll("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=talk-answered]");
  return [...lines].map((line) => `${line.getAttribute("data-testid")}: ${line.textContent}`);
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
