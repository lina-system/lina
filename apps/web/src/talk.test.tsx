import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { talkText, type AgentTalkEvent, type AgentTalkHistory, type RouteName, type Routes, type TalkRequest } from "../../client/src/api/client";
import { App, WIDE_QUERY } from "./app";
import { routesFor } from "../../client/src/data/live";
import { SEEN_KEY } from "./data/seen";
import { nowSeconds, type ReadResult } from "../../client/src/data/source";
import { LIST_ROUTES, Store } from "../../client/src/data/store";
import type { StoredCopy, StoredRoute } from "../../client/src/data/stored";
import { APP_FIRST_LINE, SyntheticSource, syntheticAgentTalkFrames } from "./data/synthetic-source";
import { approvalOf } from "./fixtures/approvals";
import { generateScene, SYNTHETIC_SEED } from "./fixtures/synthetic";
import { navigate } from "./router";
import { keptLines, lapsedInPlace, threadOf, withTurns, type Sent, type ThreadLine } from "./screens/talk";
import { FAKE_TIMERS, makeTodo, openApp, openGate, setWide, typeText } from "./test/helpers";
import { DETAIL_WORD, SEP, W } from "../../client/src/words";

test("choosing the same waiting question again returns to its card without adding history", async () => {
  const view = await openApp("#/talk/ag-1", { source: new SyntheticSource({ layout: true }) });
  const chat = within(view.getByTestId("agent-talk"));
  const card = await waitFor(() => {
    const item = chat.getAllByTestId("item-card").find((el) => el.dataset.item === "l-ask");
    if (!item) throw new Error("Waiting question has not appeared");
    return item;
  });
  const scroll = vi.fn();
  Object.defineProperty(card, "scrollIntoView", { value: scroll });
  const historyLength = window.history.length;
  const waiting = within(chat.getByTestId("talk-waiting"));
  for (const count of [1, 2]) {
    fireEvent.click(waiting.getByRole("button", { expanded: false }));
    fireEvent.click(waiting.getByRole("button", { name: "오래된 스냅숏은 얼마나 남길까요?" }));
    await waitFor(() => expect(scroll).toHaveBeenCalledTimes(count));
    expect(window.history.length).toBe(historyLength);
  }
});

test("the message field keeps the focus and its words when the history comes before the lists", async () => {
  setWide(false);
  const source = new SyntheticSource(), lists = openGate(), history = openGate(), read = source.read.bind(source), readHistory = source.agentTalkHistory.bind(source);
  vi.spyOn(source, "read").mockImplementation(async (name, id) => { if (name === "agents") await lists.promise; return read(name, id); });
  vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => { await history.promise; return readHistory(agent); });
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />), field = view.getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement;
  field.focus();
  typeText(field, "일찍 쓴 글");
  field.setSelectionRange(2, 2);
  await act(async () => { history.open(); });
  await waitFor(() => expect(view.getByTestId("agent-talk").textContent).toContain("어디까지 왔어요?"));
  expect(document.activeElement).toBe(field);
  await act(async () => { lists.open(); });
  await waitFor(() => expect(view.getByTestId("agent-talk-name").textContent).not.toBe(""));
  expect(document.activeElement).toBe(field);
  expect([field.value, field.selectionStart, field.selectionEnd]).toEqual(["일찍 쓴 글", 2, 2]);
  expect((view.getByRole("button", { name: W.send }) as HTMLButtonElement).disabled).toBe(false);
});

test.each([["at its end follows it", 1373, true, false], ["whose window the browser lowers first follows it", 1373, true, true], ["that only just overflows follows it", 505, true, true], ["read further up stays there", 1373, false, false]] as const)("a chat %s when the waiting line comes in after the history", async (_name, height, end, lowers) => {
  const resized = new Set<() => void>();
  vi.stubGlobal("ResizeObserver", class {
    constructor(private readonly resize: () => void) {}
    observe() { resized.add(this.resize); }
    disconnect() { resized.delete(this.resize); }
  });
  const source = new SyntheticSource({ layout: true }), lists = openGate(), read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation(async (name, id) => { if (name === "agents") await lists.promise; return read(name, id); });
  setWide(true);
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />), chat = within(view.getByTestId("agent-talk"));
  await waitFor(() => expect(chat.getAllByTestId("talk-mine").length).toBeGreaterThan(0));
  expect(chat.queryByTestId("talk-waiting")).toBeNull();
  const pane = view.getByTestId("agent-talk").querySelector<HTMLElement>(".agent-talk-turns")!;
  // The line shortens the thread and its window. A browser leaves the window at its old end, or lowers it in between: a
  // forced order, not one seen in a browser. Nobody scrolled.
  let top = height - 490, lowered = false;
  const drawn = () => { const line = chat.queryByTestId("talk-waiting") !== null; if (line && lowers && !lowered) { lowered = true; top = Math.min(top, Math.max(0, height - 22 - 490)); } return line; };
  pane.style.overflowY = "auto";
  Object.defineProperty(pane, "scrollHeight", { configurable: true, get: () => (drawn() ? height - 22 : height) });
  Object.defineProperty(pane, "clientHeight", { configurable: true, get: () => (drawn() ? 381 : 490) });
  Object.defineProperty(pane, "scrollTop", { configurable: true, get: () => { drawn(); return top; }, set: (to: number) => { top = Math.max(0, Math.min(to, pane.scrollHeight - pane.clientHeight)); } });
  pane.scrollTop = pane.scrollHeight;
  fireEvent.scroll(pane);
  if (!end) { pane.scrollTop = 300; fireEvent.scroll(pane); await chat.findByTestId("talk-jump"); }
  await act(async () => { lists.open(); });
  await waitFor(() => expect(chat.getByTestId("talk-waiting")).toBeTruthy());
  // The word of the new sizes comes with a later frame, on a busy machine seconds later: the place is right before it.
  expect(pane.scrollTop).toBe(end ? height - 22 - 381 : 300);
  await act(async () => { fireEvent.scroll(pane); for (const resize of [...resized]) resize(); });
  expect(pane.scrollTop).toBe(end ? height - 22 - 381 : 300);
  expect(chat.queryAllByTestId("talk-jump")).toHaveLength(end ? 0 : 1);
});

test("a chat at its end stays there at the next redraw after the room kept for the controls has grown", async () => {
  const view = await openApp("#/talk/ag-1", { source: new SyntheticSource({ layout: true }) }), chat = within(view.getByTestId("agent-talk"));
  await chat.findByTestId("talk-dock");
  const pane = view.getByTestId("agent-talk").querySelector<HTMLElement>(".agent-talk-turns")!;
  pane.style.overflowY = "auto";
  let height = 1351;
  Object.defineProperty(pane, "scrollHeight", { configurable: true, get: () => height });
  Object.defineProperty(pane, "clientHeight", { configurable: true, get: () => 381 });
  pane.scrollTop = 970;
  fireEvent.scroll(pane);
  height += 60;
  pane.style.paddingBottom = "60px";
  typeText(chat.getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement, "한 줄");
  await waitFor(() => expect(pane.scrollTop + 381).toBeGreaterThanOrEqual(height));
});

test("scrolling up from the end in small steps leaves the end", async () => {
  // Set before the chat is drawn, so that everything that listens to scrolling listens to the thread's own window.
  const style = document.head.appendChild(document.createElement("style"));
  style.textContent = ".agent-talk-turns { overflow-y: auto; }";
  try {
    const view = await openApp("#/talk/ag-1", { source: new SyntheticSource({ layout: true }) }), chat = view.getByTestId("agent-talk");
    await within(chat).findByTestId("talk-dock");
    const box = scrollBox(chat.querySelector<HTMLElement>(".agent-talk-turns")!, 1351, 381);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    await act(async () => { box.to(970); vi.advanceTimersByTime(20); });
    for (let step = 1; step <= 10; step += 1) {
      await act(async () => { box.to(box.top - 10); });
      await act(async () => { vi.advanceTimersByTime(20); });
      expect(box.top).toBe(970 - 10 * step);
    }
    expect(within(chat).queryByTestId("talk-jump")).toBeTruthy();
  } finally { vi.useRealTimers(); style.remove(); }
});

test("the open chat of an agent that was removed says that it is gone", async () => {
  const source = new (class extends SyntheticSource {
    remove(id: string) { const { agents } = this.scene.agents; agents.splice(agents.findIndex((each) => each.id === id), 1); this.changed({ source: "agents", kind: "agents", id }); }
  })();
  const view = await openApp("#/talk/ag-1", { source });
  expect(view.getByRole("textbox", { name: W.talkField })).toBeTruthy();
  await act(async () => source.remove("ag-1"));
  await waitFor(() => expect(view.getByTestId("talk-missing").textContent).toContain(W.talkMissing));
  expect(view.queryByRole("textbox", { name: W.talkField })).toBeNull();
});

test("the start page opens the agent the settings name, and keeps that chat while the person types", async () => {
  setWide(true);
  const source = new (class extends SyntheticSource {
    choose(linaAgent: string) { Object.assign(this.scene.settings, { linaAgent }); this.changed({ source: "settings", kind: "revised", id: "later" }); }
  })();
  const gate = openGate(), read = source.read.bind(source);
  source.choose("ag-2");
  vi.spyOn(source, "read").mockImplementation(async (name, id) => { if (name === "settings") await gate.promise; return read(name, id); });
  window.history.replaceState(null, "", "/app/#/talks");
  const store = new Store(source), view = render(<App store={store} />);
  await waitFor(() => expect(store.status("agents")).toBe("ok"));
  expect(view.queryByRole("textbox", { name: W.talkField })).toBeNull();
  await act(async () => { gate.open(); });
  const field = await waitFor(() => view.getByRole("textbox", { name: W.talkField })) as HTMLTextAreaElement;
  const name = view.getByTestId("agent-talk-name").textContent;
  expect(name).toBe(source.scene.agents.agents.find(({ id }) => id === "ag-2")?.name);
  field.focus();
  typeText(field, "일찍 쓴 글");
  await act(async () => source.choose("ag-3"));
  await waitFor(() => expect(store.get("settings")?.lina_agent).toBe("ag-3"));
  expect(view.getByTestId("agent-talk-name").textContent).toBe(name);
  expect(document.activeElement).toBe(field);
  expect(field.value).toBe("일찍 쓴 글");
});

test("the start page still opens a chat when the settings cannot be read", async () => {
  setWide(true);
  const source = new SyntheticSource(), read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation(async (name, id) => name === "settings" ? { kind: "failed", offline: false, at: 0 } : read(name, id));
  window.history.replaceState(null, "", "/app/#/talks");
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("agent-talk-name").textContent).toBe(source.scene.agents.agents[0].name));
  expect(view.getByRole("textbox", { name: W.talkField })).toBeTruthy();
});

test.each([["a first visit", false], ["a kept copy", true]] as const)("after a refused token is replaced, the start page waits for the settings again: %s", async (_name, copy) => {
  setWide(true);
  const source = new SyntheticSource(), gate = openGate(), read = source.read.bind(source);
  Object.assign(source.scene.settings, { linaAgent: "ag-2" });
  const routes: Record<string, StoredRoute> = {};
  if (copy) for (const [name, id] of LIST_ROUTES) {
    const result = await read(name, id);
    if (result.kind === "data") routes[id === undefined ? name : `${name}:${id}`] = { data: result.data, receivedAt: result.at };
  }
  const stored: StoredCopy | undefined = copy ? { load: () => ({ cursor: "s.1", owner: null, routes }), save() {}, loadTalks: () => ({}), saveTalks() {}, mark: () => null, clear() {} } : undefined;
  let refused = true;
  vi.spyOn(source, "read").mockImplementation(async (name, id) => {
    if (refused) return { kind: "failed", offline: false, at: 0, denied: true };
    if (name === "settings") await gate.promise;
    return read(name, id);
  });
  window.history.replaceState(null, "", "/app/#/talks");
  const store = new Store(source, { stored }), view = render(<App store={store} />);
  await waitFor(() => expect(store.status("settings")).toBe("failed"));
  if (copy) expect(store.get("agents")?.agents.length).toBeGreaterThan(0);
  refused = false;
  await act(async () => { store.replaceToken(); void store.refresh(); });
  await waitFor(() => expect(store.status("agents")).toBe("ok"));
  await act(async () => store.notify());
  expect(view.queryByRole("textbox", { name: W.talkField })).toBeNull();
  await act(async () => { gate.open(); });
  await waitFor(() => expect(view.getByTestId("agent-talk-name").textContent).toBe(source.scene.agents.agents.find(({ id }) => id === "ag-2")?.name));
});

test("an address that names only a card draws no other chat while the card is looked up", async () => {
  setWide(true);
  const source = new SyntheticSource(), gate = openGate(), read = source.read.bind(source), goal = source.scene.rows.find((row) => row.id === "G2")!;
  expect(goal.agent).not.toBe(source.scene.agents.agents[0].id);
  vi.spyOn(source, "read").mockImplementation(async (name, id) => { if (name === "items" || name === "item") await gate.promise; return read(name, id); });
  window.history.replaceState(null, "", "/app/#/talk?card=G2");
  const store = new Store(source), view = render(<App store={store} />);
  await waitFor(() => expect([store.status("agents"), store.status("settings")]).toEqual(["ok", "ok"]));
  await act(async () => store.notify());
  expect(view.queryByRole("textbox", { name: W.talkField })).toBeNull();
  await act(async () => { gate.open(); });
  await waitFor(() => expect(window.location.hash).toBe(`#/talk/${goal.agent}?card=G2`));
  expect(view.getByRole("textbox", { name: W.talkField })).toBeTruthy();
});

test("the chat lists pending work and the composer targets one of this agent's goals without losing text", async () => {
  const view = await openApp("#/talk/ag-1", { source: new SyntheticSource({ todoList: true }) });
  const chat = within(view.getByTestId("agent-talk"));
  const summary = chat.getByTestId("talk-waiting");
  fireEvent.click(within(summary).getByRole("button"));
  expect(within(summary).getAllByRole("button").length).toBeGreaterThan(1);
  const field = chat.getByRole("textbox", { name: W.talkField });
  if (!(field instanceof HTMLTextAreaElement)) throw new Error("Expected a multiline composer");
  typeText(field, "draft");
  fireEvent.click(chat.getByTestId("choose-goal"));
  fireEvent.click(within(chat.getByTestId("goal-options")).getAllByRole("button")[0]);
  expect(chat.getByTestId("talk-target").textContent).toContain(W.sendTo);
  expect(chat.getByRole("textbox")).toBe(field);
  expect(field.value).toBe("draft");
});

afterEach(async () => {
  await act(async () => cleanup());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
});

const noon = () => {
  const at = new Date();
  at.setHours(12, 0, 0, 0);
  return Math.floor(at.getTime() / 1000);
};

describe("talk merge, ordering, hold and grouping", () => {
  type Message = AgentTalkHistory["messages"][number];
  const history = (messages: readonly Message[]): AgentTalkHistory => ({ agent: "dev", messages } as unknown as AgentTalkHistory);
  const line = (key: string, mine: boolean, text: string, id?: string, at: number | null = null): ThreadLine => ({ key, mine, text, at, state: "kept", ...(id ? { id } : {}) });
  const turn = (key: string, message: string, over: Partial<Sent> & { reply?: string } = {}): Sent => {
    const { reply = "", ...rest } = over;
    return { key, message, bubbles: [{ id: null, text: reply, open: false }], state: "done", id: null, after: null, prior: null, base: null, from: null, at: 100, replyAt: 101, told: false, ...rest };
  };
  const said = (lines: readonly ThreadLine[]) => lines.map((e) => `${e.mine ? "me" : "agent"}:${e.text}`);

  test("withTurns preserves anchor ordering, hold read fence, multi-turn failures, card-before-reply and QA merges", () => {
    const earlier = [line("a", true, "어디까지 왔어요?", "m_u1"), line("b", false, "변경 목록을 모으는 중이에요.", "m_a1")];
    const broken = turn("t1", "배포는 언제예요?", { state: "failed", reply: "배포는", id: "m_u2", after: "m_a1", base: 2, from: 1 });
    const answered = turn("t2", "다시 알려 주세요", { reply: "금요일 오후예요.", id: "m_u3", after: "m_a1", base: 2, from: 2 });
    const kept = [...earlier, line("c", true, "다시 알려 주세요", "m_u3"), line("d", false, "금요일 오후예요.", "m_a3")];
    const expectedOrder = ["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:배포는 언제예요?", "agent:배포는", "me:다시 알려 주세요", "agent:금요일 오후예요."];

    const first = withTurns(kept, 3, [broken, answered]);
    expect(first.confirmed).toEqual([answered]);
    expect(said(first.lines)).toEqual(expectedOrder);
    const next = withTurns(kept, 4, [broken]);
    expect(next.confirmed).toEqual([]);
    expect(said(next.lines)).toEqual(expectedOrder);

    const held = withTurns([...earlier, line("x", true, "배포는 언제예요?", "m_u2"), ...kept.slice(2)], 3, [broken, answered]);
    expect(held.confirmed).toEqual([answered]);
    expect(said(held.lines)).toEqual(expectedOrder);
    expect(held.lines.map((e) => e.key)).toEqual(["a", "b", "t1-mine", "t1", "c", "d"]);

    const plain = kept.map(({ key, mine, text }) => line(key, mine, text));
    const oldShown = withTurns(plain, 3, [{ ...broken, id: null, after: null }, { ...answered, id: null, after: null }]);
    expect(oldShown.confirmed).toHaveLength(1);
    expect(said(oldShown.lines)).toEqual(["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:다시 알려 주세요", "agent:금요일 오후예요.", "me:배포는 언제예요?", "agent:배포는"]);

    const again = turn("t2", "배포는 언제예요?", { reply: "금요일 오후예요.", id: "m_u3", after: "m_a1", base: 2, from: 2 });
    const dupShown = withTurns([...earlier, line("c", true, "배포는 언제예요?", "m_u3"), line("d", false, "금요일 오후예요.", "m_a3")], 3, [broken, again]);
    expect(dupShown.confirmed).toEqual([again]);
    expect(dupShown.lines.map((e) => e.key)).toEqual(["a", "b", "t1-mine", "t1", "c", "d"]);

    const f2 = turn("t2", "그럼 롤백은요?", { state: "failed", reply: "롤백은", id: "m_u4", after: "m_a1", prior: "m_u3", base: 2, from: 3 });
    const f3 = turn("t3", "대답이 없네요", { state: "failed", reply: "", id: "m_u5", after: "m_a1", prior: "m_u4", base: 2, from: 4 });
    expect(said(withTurns(kept, 4, [f2]).lines)).toEqual(["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:다시 알려 주세요", "agent:금요일 오후예요.", "me:그럼 롤백은요?", "agent:롤백은"]);
    expect(said(withTurns(kept, 5, [f2, f3]).lines)).toEqual(["me:어디까지 왔어요?", "agent:변경 목록을 모으는 중이에요.", "me:다시 알려 주세요", "agent:금요일 오후예요.", "me:그럼 롤백은요?", "agent:롤백은", "me:대답이 없네요", "agent:"]);

    const ref = { kind: "item" as const, id: "item-1" };
    const bubbles = [{ id: "m_card", text: "", open: false, ref }, { id: "m_a", text: "만들었어요.", open: false }];
    const liveCard = withTurns([line("me", true, "할 일 하나 만들어 줘", "m_u"), { ...line("card", false, "", "m_card"), ref }], 1, [turn("t1", "할 일 하나 만들어 줘", { state: "streaming", id: "m_u", after: null, base: 0, from: 1, bubbles })]);
    expect(liveCard.confirmed).toEqual([]);
    expect(liveCard.lines.findIndex((e) => e.ref?.id === "item-1")).toBeLessThan(liveCard.lines.findIndex((e) => e.text === "만들었어요."));
    const settledCard = turn("t1", "할 일 하나 만들어 줘", { id: "m_u", after: null, base: 0, from: 1, bubbles });
    const doneCard = withTurns([line("me", true, "할 일 하나 만들어 줘", "m_u"), { ...line("card", false, "", "m_card"), ref }, line("reply", false, "만들었어요.", "m_a")], 1, [settledCard]);
    expect(doneCard.confirmed).toEqual([settledCard]);
    expect(doneCard.lines.map((e) => e.key)).toEqual(["me", "card", "reply"]);

    const midHist = [line("a", true, "첫 메시지", "m_u1"), line("b", false, "첫 답", "m_a1"), line("c", true, "둘째 메시지", "m_u2"), line("d", false, "둘째 답", "m_a2"), line("e", true, "다른 탭", "m_u3"), line("f", false, "다른 답", "m_a3")];
    const tSec = turn("t2", "둘째 메시지", { reply: "둘째 답", id: "m_u2", after: "m_a1", base: 2, from: 5 });
    const midShown = withTurns(midHist, 3, [tSec]);
    expect(said(midShown.lines)).toEqual(["me:첫 메시지", "agent:첫 답", "me:둘째 메시지", "agent:둘째 답", "me:다른 탭", "agent:다른 답"]);
    expect(midShown.confirmed).toEqual([tSec]);

    const remote = [line("a", true, "어디까지 왔어요?"), line("b", false, "앞 답"), line("c", true, "어디까지 왔어요?"), line("d", false, "다른 기기 답")];
    for (const base of [null, 2]) {
      const noHold = withTurns(remote, 3, [turn("t1", "어디까지 왔어요?", { reply: "배포 순서는 답을 기다려요.", base, from: 5 })]);
      expect(noHold.confirmed).toEqual([]);
      expect(noHold.lines.filter((e) => !e.mine).map((e) => e.text)).toEqual(["앞 답", "다른 기기 답", "배포 순서는 답을 기다려요."]);
      const yesHold = withTurns(remote, 5, [turn("t1", "어디까지 왔어요?", { reply: "배포 순서는 답을 기다려요.", base, from: 5 })]);
      expect(yesHold.confirmed).toHaveLength(1);
      expect(yesHold.lines.map((e) => e.key)).toEqual(["a", "b", "c", "d"]);
    }

    const stopped: Sent = turn("t1", "배포 순서 정리해줘", { bubbles: [{ id: "m_a1", text: "정리하는 중", open: false }], state: "stopped", id: "m_u1", base: 0, from: 1, told: true });
    const turnMsgs: Message[] = [{ role: "user", content: "배포 순서 정리해줘", timestamp: 100, id: "m_u1", state: "interrupted" }, { role: "assistant", content: "정리하는 중", timestamp: 101, id: "m_a1" }] as Message[];
    const cardMsg = { role: "assistant", content: "", timestamp: 102, id: "m_c1", ref: { kind: "item", id: "todo-1" } } as Message;
    const ansMsgs: Message[] = [{ role: "user", content: "Answer to todo-1: 금요일", timestamp: 103, id: "m_u2", answers: "todo-1", state: "complete" }, { role: "assistant", content: "금요일에 배포할게요.", timestamp: 104, id: "m_a2" }] as Message[];
    for (const msgs of [[...turnMsgs, ...ansMsgs], [...turnMsgs, cardMsg, ...ansMsgs]]) expect(withTurns(keptLines(history(msgs)), 1, [stopped]).lines.filter((l) => l.text === "금요일에 배포할게요.")).toHaveLength(1);

    const cardOnlyMsgs = [{ role: "user", content: "이 할 일 봐줘", timestamp: 100, id: "m_u1", ref: { kind: "item", id: "todo-1" }, state: "complete" }, { role: "assistant", content: "확인했어요.", timestamp: 101, id: "m_a1" }, ...ansMsgs] as Message[];
    const cardOnly = withTurns(keptLines(history(cardOnlyMsgs)), 1, []);
    expect(threadOf(cardOnly.lines, 200).flatMap((p) => (p.kind === "card" ? [p.line.ref.id] : []))).toEqual(["todo-1"]);
    expect(cardOnly.lines.find((l) => l.id === "m_u1")?.text).toBe("이 할 일 봐줘");

    const runEmpty = keptLines({ ...history([{ role: "user", content: "정리해줘", timestamp: 100, id: "m_u1", state: "running" } as Message]), reply: [] } as unknown as AgentTalkHistory);
    expect(runEmpty.map((l) => [l.mine, l.state])).toEqual([[true, "kept"], [false, "streaming"]]);
    expect(runEmpty[1].text).toBe("");
    const doneLocal = withTurns(runEmpty, 1, [turn("t1", "정리해줘", { bubbles: [{ id: null, text: "정리했어요.", open: false }], id: "m_u1", base: 0, from: 1, told: true })]);
    expect(doneLocal.confirmed).toEqual([]);
    expect(doneLocal.lines.map((l) => [l.mine, l.text])).toEqual([[true, "정리해줘"], [false, "정리했어요."]]);

    const qa3 = lapsedInPlace(keptLines(history([{ role: "clarify", content: "계속  진행할까요?", timestamp: 101, id: "call_1", question: { options: ["네", "아니오"], recommend: null, state: "answered", answer: "네", answered_by: "person", answered_at: 102 } }, { role: "user", content: "Answer to todo-1: 네", timestamp: 103, id: "m_u2", answers: "todo-1", state: "complete" }] as Message[])), () => undefined);
    expect(threadOf([...qa3], 200).map((p) => p.kind).filter((k) => k !== "day")).toEqual(["asked"]);

    const qa9c = keptLines({ ...history([{ role: "user", content: "정리해줘", timestamp: 100, id: "m_u1", state: "running" }, { role: "assistant", content: "먼저 파일을 봤어요.", timestamp: 101, id: "m_a1" }] as Message[]), reply: [{ id: "m_a1", content: "먼저 파일을 봤어요." }] });
    expect(qa9c.map((l) => [l.mine, l.text, l.state])).toEqual([[true, "정리해줘", "kept"], [false, "먼저 파일을 봤어요.", "kept"], [false, "", "streaming"]]);

    const qa9e = threadOf(keptLines(history([{ role: "user", content: "첫 질문", timestamp: 100, id: "m_u1", state: "complete" }, cardMsg, { role: "user", content: "Answer to todo-1: 예", timestamp: 102, id: "m_u2", answers: "todo-1", state: "complete" }, { role: "user", content: "다음 질문", timestamp: 103, id: "m_u3", state: "complete" }] as Message[])), 200).filter((p) => p.kind === "group");
    expect(qa9e.map((g) => g.lines.map((l) => l.text))).toEqual([["첫 질문"], ["다음 질문"]]);
  });

  // Fixed days: "nine days ago" is in last year from January 1 to 9 (#3369).
  test.each([
    { now: "within a year", today: [2026, 5, 15], nineDaysAgo: "6월 6일", aYearAgo: "2025년 6월 15일" },
    { now: "on New Year's Day", today: [2027, 0, 1], nineDaysAgo: "2026년 12월 23일", aYearAgo: "2026년 1월 1일" },
    { now: "on the first day with nine days ago in the same year", today: [2027, 0, 10], nineDaysAgo: "1월 1일", aYearAgo: "2026년 1월 10일" },
  ])("threadOf groups messages by sender & 5-minute gap and stamps days $now", ({ today: [year, month, day], nineDaysAgo, aYearAgo }) => {
    const at = (y: number, d: number) => new Date(y, month, d, 12).getTime() / 1000;
    const today = at(year, day), yesterday = at(year, day - 1), nine = at(year, day - 9);
    const parts = threadOf([line("a", true, "a", undefined, nine), line("b", false, "b", undefined, yesterday), line("c", true, "c", undefined, today), line("d", true, "d", undefined, today + 30), line("e", false, "e", undefined, today + 60), line("f", false, "f", undefined, today + 90), line("g", false, "g", undefined, today + 391)], today + 400);
    expect(parts.map((p) => (p.kind === "day" ? `[${p.label}]` : p.kind === "group" ? `${p.mine ? "me" : "agent"}:${p.lines.map((l) => l.key).join("")}` : p.key))).toEqual([`[${nineDaysAgo}]`, "me:a", "[어제]", "agent:b", "[오늘]", "me:cd", "agent:ef", "agent:g"]);
    expect(parts.filter((p) => p.kind === "group").map((g) => g.at)).toEqual([nine, yesterday, today + 30, today + 90, today + 391]);

    const oldParts = threadOf([line("a", false, "a", undefined, at(year - 1, day)), line("b", false, "b", undefined, null)], today);
    expect(oldParts.map((p) => (p.kind === "day" ? p.label : p.kind === "group" ? p.lines.length : p.key))).toEqual([aYearAgo, 2]);
  });
});

function scrollBox(el: HTMLElement, height: number, view: number) {
  let top = 0;
  el.style.overflowY = "auto";
  Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => height });
  Object.defineProperty(el, "clientHeight", { configurable: true, get: () => view });
  Object.defineProperty(el, "scrollTop", { configurable: true, get: () => top, set: (v: number) => (top = Math.max(0, Math.min(v, height - view))) });
  return { get top() { return top; }, to(v: number) { el.scrollTop = v; fireEvent.scroll(el); }, grow(by: number) { height += by; } };
}

describe("talk chat window, scroll, markdown and pointing bubbles", () => {
  test("phone chat follows a taller control area only while reading the latest message", async () => {
    const observers = new Map<Element, Set<() => void>>();
    vi.stubGlobal("ResizeObserver", class {
      constructor(private readonly resize: () => void) {}
      observe(el: Element) {
        if (!observers.has(el)) observers.set(el, new Set());
        observers.get(el)!.add(this.resize);
      }
      disconnect() { for (const callbacks of observers.values()) callbacks.delete(this.resize); }
    });
    const view = await openApp("#/talk/ag-1/me", { wide: false });
    const chat = view.getByTestId("agent-talk"), pane = chat.closest<HTMLElement>(".phone-main")!;
    const box = scrollBox(pane, 2000, 400);
    await within(chat).findByTestId("talk-reply");
    const grow = () => {
      box.grow(49);
      for (const resize of observers.get(chat) ?? []) resize();
    };
    box.to(1600);
    grow();
    expect(box.top).toBe(1649);
    box.to(300);
    grow();
    expect(box.top).toBe(300);
    fireEvent.click(await within(chat).findByTestId("talk-jump"));
    expect(box.top).toBe(1698);
  });

  test("groups bubbles under dates, renders markdown for agent only, and keeps pointing bubbles plain", async () => {
    const at = new Date();
    at.setHours(23, 59, 30, 0);
    vi.setSystemTime(at);
    const v1 = await openApp("#/talk/ag-1");
    const box1 = within(v1.getByTestId("agent-talk"));
    await waitFor(() => expect(box1.getAllByTestId("talk-reply")).toHaveLength(1));
    expect(box1.getAllByTestId("talk-day").map((d) => d.textContent)).toEqual(["어제"]);
    const groups = box1.getAllByTestId("talk-group");
    expect(groups).toHaveLength(2);
    expect(groups[0].querySelector(".mark")).toBeNull();
    expect(groups[1].querySelectorAll(".mark")).toHaveLength(1);
    expect(groups[1].querySelector("[data-testid=talk-name]")?.textContent).toBe(v1.getByTestId("agent-talk-name").textContent);
    // The owner's message shows no time; the reply's time sits in its name row.
    expect(groups.map((g) => g.querySelectorAll("[data-testid=talk-time]").length)).toEqual([0, 1]);
    const time = groups[1].querySelector(".talk-by > [data-testid=talk-time]");
    expect(time?.textContent).toMatch(/^\d\d:\d\d$/);
    expect(time?.nextElementSibling).toBe(within(groups[1]).getByRole("button", { name: "답장" }));
    vi.useRealTimers();
    v1.unmount();

    class Marked extends SyntheticSource {
      override async agentTalkHistory(agent: string) {
        const res = await super.agentTalkHistory(agent);
        if (res.kind === "data") res.data.messages = [{ id: "u", role: "user", content: "[LINA app]\n\n**그대로** `둠`", timestamp: noon() }, { id: "a", role: "assistant", content: "**굵게** 와 `agents`\n\n- 하나\n- 둘", timestamp: noon() + 10 }];
        return res;
      }
    }
    const v2 = await openApp("#/talk/ag-1", { source: new Marked({ now: Math.floor(Date.now() / 1000) }) });
    const box2 = within(v2.getByTestId("agent-talk"));
    await waitFor(() => expect(box2.getAllByTestId("talk-reply")).toHaveLength(1));
    expect(box2.getByTestId("talk-reply").querySelector("strong")?.textContent).toBe("굵게");
    expect(box2.getByTestId("talk-reply").querySelector("code")?.textContent).toBe("agents");
    expect([...box2.getByTestId("talk-reply").querySelectorAll("li")].map((li) => li.textContent)).toEqual(["하나", "둘"]);
    expect(box2.getByTestId("talk-mine").querySelector("strong, code")).toBeNull();
    expect(box2.getByTestId("talk-mine").textContent).toBe("**그대로** `둠`");
    v2.unmount();

    const scene = { cards: true as const, now: Math.floor(Date.now() / 1000) };
    for (const _pass of [1, 2]) {
      const v3 = await openApp("#/talk/ag-1", { source: new SyntheticSource(scene) });
      const b3 = within(v3.getByTestId("agent-talk"));
      await waitFor(() => expect(b3.getAllByTestId("talk-mine").length).toBeGreaterThan(0));
      const mine = b3.getAllByTestId("talk-mine").find((r) => r.querySelector(".talk-bubble")?.textContent === "제목을 견적 양식으로 바꿔 주세요");
      expect(mine).toBeTruthy();
      expect(mine?.querySelector("[data-testid=item-card]")).toBeNull();
      expect(v3.container.querySelectorAll("[data-testid=item-card][data-item=G6]")).toHaveLength(1);
      v3.unmount();
    }
  });

  test("a scroll to the first message shows the jump button even when the browser coalesces the initial scroll", async () => {
    const view = await openApp("#/talk/ag-1", { source: new SyntheticSource({ layout: true }) });
    const chat = view.getByTestId("agent-talk");
    await within(chat).findByTestId("talk-dock");
    const pane = chat.querySelector<HTMLElement>(".agent-talk-turns")!;
    const box = scrollBox(pane, 2200, 800);
    pane.scrollTop = 1400;
    box.to(0);
    const jump = await within(chat).findByTestId("talk-jump");
    expect(box.top).toBe(0);
    fireEvent.click(jump);
    expect(box.top).toBe(1400);
  });

  test("returning during a send restores the older message when history follows the local turn", async () => {
    const send = openGate(), history = openGate();
    let returning = false;
    class Delayed extends SyntheticSource {
      override async agentTalk(agent: string, body: TalkRequest, signal?: AbortSignal) {
        await send.promise;
        return super.agentTalk(agent, body, signal);
      }
      override async agentTalkHistory(agent: string) {
        if (returning && agent === "ag-1") await history.promise;
        return super.agentTalkHistory(agent);
      }
    }
    const view = await openApp("#/talk/ag-1", { source: new Delayed({ talk: "busy" }) });
    const chat = () => view.getByTestId("agent-talk");
    const pane = () => chat().querySelector<HTMLElement>(".agent-talk-turns")!;
    const original = (await within(chat()).findByTestId("talk-mine")).textContent!;
    const box = scrollBox(pane(), 2000, 500);
    const field = within(chat()).getByRole<HTMLTextAreaElement>("textbox", { name: "메시지" });
    typeText(field, "추가로 확인해 주세요");
    fireEvent.keyDown(field, { key: "Enter" });
    await within(chat()).findByText("추가로 확인해 주세요");
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      if (!this.matches("ol.talk > li") || !this.textContent?.includes(original)) return new DOMRect();
      return new DOMRect(0, (returning ? 320 : 180) - pane().scrollTop, 300, 80);
    });
    box.to(200);
    const offset = () => within(chat()).getByText(original).closest("li")!.getBoundingClientRect().top;
    const before = offset();
    await within(chat()).findByTestId("talk-jump");
    await act(async () => navigate("#/talk/ag-2"));
    returning = true;
    await act(async () => navigate("#/talk/ag-1"));
    await within(chat()).findByText("추가로 확인해 주세요");
    expect(within(chat()).queryByText(original)).toBeNull();
    scrollBox(pane(), 2200, 500);
    history.open();
    await within(chat()).findByText(original);
    expect(offset()).toBe(before);
    await within(chat()).findByTestId("talk-jump");
    view.unmount();
    send.open();
  });

  async function returnToLocalReply(confirmed: boolean) {
    const history = openGate(), finish = openGate(), source = new SyntheticSource();
    const saved: AgentTalkHistory["messages"] = [];
    const reply = "진행 상황을 정리하고 있어요. ".repeat(80).trim();
    vi.spyOn(source, "agentTalk").mockImplementation(async (agent, body) => ({
      ok: true,
      events: (async function* () {
        const timestamp = nowSeconds();
        for (const frame of syntheticAgentTalkFrames(agent, talkText(body), timestamp)) {
          if (frame.event === "talk.started" && frame.data.message_id) saved.push({ role: "user", id: frame.data.message_id, content: talkText(body), timestamp });
          if (frame.event === "assistant.delta") continue;
          if (frame.event === "assistant.completed") {
            yield { ...frame, data: { ...frame.data, content: reply } };
            await finish.promise;
            saved.push({ role: "assistant", id: frame.data.message_id, content: `${reply} 완료`, timestamp });
          } else yield frame;
        }
      })(),
    }));
    const view = await openApp("#/talk/ag-1", { source, wide: false });
    const chat = () => within(view.getByTestId("agent-talk"));
    const original = (await chat().findByTestId("talk-mine")).textContent!;
    const pane = () => view.getByTestId("agent-talk").closest<HTMLElement>(".phone-main")!;
    const historyHeight = 1000, replyTop = 200, replyHeight = 1800;
    const box = scrollBox(pane(), historyHeight + replyTop + replyHeight, 500);
    const field = chat().getByRole<HTMLTextAreaElement>("textbox", { name: "메시지" });
    typeText(field, "진행 상황을 알려 주세요");
    fireEvent.keyDown(field, { key: "Enter" });
    await chat().findByText(reply, {}, { timeout: 8000 });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      if (!this.matches("ol.talk > li")) return new DOMRect();
      const top = pane().scrollTop;
      if (this.textContent?.includes(original)) return new DOMRect(0, -top, 300, historyHeight);
      if (this.textContent?.includes(reply)) {
        const above = chat().queryByText(original) ? historyHeight : 0;
        return new DOMRect(0, above + replyTop - top, 300, replyHeight);
      }
      return new DOMRect();
    });
    const offset = () => chat().getByText(reply, { exact: false }).closest("li")!.getBoundingClientRect().top;
    box.to(historyHeight + replyTop + 400);
    await chat().findByTestId("talk-jump");
    const before = offset();
    await act(async () => navigate("#/talk/ag-2"));
    if (confirmed) await act(async () => finish.open());
    const read = source.agentTalkHistory.bind(source);
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => {
      const result = await read(agent);
      if (agent === "ag-1") {
        await history.promise;
        if (confirmed && result.kind === "data") result.data.messages.push(...saved);
      }
      return result;
    });
    const local = scrollBox(pane(), replyTop + replyHeight, 500);
    await act(async () => navigate("#/talk/ag-1"));
    await chat().findByText(reply);
    expect(chat().queryByText(original)).toBeNull();
    const loadHistory = async () => {
      local.grow(historyHeight);
      history.open();
      await chat().findByText(original);
      if (confirmed) await chat().findByText(`${reply} 완료`);
    };
    return { chat, pane, local, replyTop, before, offset, loadHistory, finish, source };
  }

  test.each([
    { extra: 0, confirmed: false },
    { extra: 120, confirmed: false },
    { extra: 0, confirmed: true },
  ])("phone preserves the reply after $extra px of scrolling, confirmed while away: $confirmed", async ({ extra, confirmed }) => {
    const { chat, local, replyTop, before, offset, loadHistory, finish } = await returnToLocalReply(confirmed);
    if (extra) local.to(replyTop - before + extra);
    const expected = extra ? offset() : before;
    await loadHistory();
    expect(offset()).toBe(expected);
    await chat().findByTestId("talk-jump");
    finish.open();
  });

  test("sending a follow-up before history arrives keeps the phone at the new message", async () => {
    const { chat, pane, local, loadHistory, finish, source } = await returnToLocalReply(false);
    vi.mocked(source.agentTalk).mockImplementationOnce(async (agent, body) => ({
      ok: true,
      events: (async function* () {
        await finish.promise;
        yield* syntheticAgentTalkFrames(agent, talkText(body), nowSeconds());
      })(),
    }));
    const field = chat().getByRole<HTMLTextAreaElement>("textbox", { name: "메시지" });
    const followUp = "남은 단계도 알려 주세요";
    typeText(field, followUp);
    fireEvent.keyDown(field, { key: "Enter" });
    await chat().findByText(followUp);
    expect.soft(local.top).toBe(pane().scrollHeight - pane().clientHeight);
    await loadHistory();
    expect(chat().getAllByText(followUp)).toHaveLength(1);
    expect(local.top).toBe(pane().scrollHeight - pane().clientHeight);
    expect(chat().queryByTestId("talk-jump")).toBeNull();
    finish.open();
  });

  test("scroll-up jump button counts new replies without pulling, and bottom stays pinned as lines grow", async () => {
    const g1 = openGate();
    let reads = 0;
    class Held extends SyntheticSource {
      override async agentTalk(a: string, b: TalkRequest, s?: AbortSignal) { await g1.promise; return super.agentTalk(a, b, s); }
      override async agentTalkHistory(a: string) { reads += 1; return super.agentTalkHistory(a); }
    }
    const src1 = new Held({ now: Math.floor(Date.now() / 1000) });
    const v1 = await openApp("#/talk/ag-1", { source: src1 });
    const t1 = v1.getByTestId("agent-talk");
    const b1 = within(t1);
    await waitFor(() => expect(b1.getAllByTestId("talk-reply")).toHaveLength(1));
    const sb1 = scrollBox(t1.querySelector(".agent-talk-turns") as HTMLElement, 2000, 500);
    expect(b1.queryByTestId("talk-jump")).toBeNull();
    typeText(b1.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, "하나 더");
    fireEvent.keyDown(b1.getByRole("textbox", { name: "메시지" }), { key: "Enter" });
    await waitFor(() => expect(b1.getAllByTestId("talk-mine")).toHaveLength(2));
    expect(sb1.top).toBe(1500);
    sb1.to(200);
    await waitFor(() => expect(b1.getByTestId("talk-jump").getAttribute("aria-label")).toBe("최신 글로"));
    g1.open();
    await waitFor(() => expect(b1.getAllByTestId("talk-reply")).toHaveLength(2));
    expect(sb1.top).toBe(200);
    await waitFor(() => expect(b1.getByTestId("talk-jump").getAttribute("aria-label")).toBe("최신 글로 1"));
    expect(b1.getByTestId("talk-jump").textContent).toBe("1");
    await waitFor(() => expect(b1.getAllByTestId("talk-reply")[1].getAttribute("aria-busy")).toBeNull(), { timeout: 8000 });
    const settled = reads;
    (src1 as unknown as { talked: (agent: string) => void }).talked("ag-1");
    await waitFor(() => expect(reads).toBeGreaterThan(settled), { timeout: 8000 });
    await new Promise((r) => setTimeout(r, 150));
    expect(sb1.top).toBe(200);
    fireEvent.click(b1.getByTestId("talk-jump"));
    expect(sb1.top).toBe(1500);
    await waitFor(() => expect(b1.queryByTestId("talk-jump")).toBeNull());
    v1.unmount();
  });

  test("scroll-up jump ignores earlier history inserted above the reader", async () => {
    const g2 = openGate();
    let failing = true;
    class Away extends SyntheticSource {
      override async agentTalk(a: string, b: TalkRequest, s?: AbortSignal) { await g2.promise; return super.agentTalk(a, b, s); }
      override async agentTalkHistory(a: string) { return failing ? { kind: "failed" as const, offline: true, at: Math.floor(Date.now() / 1000) } : super.agentTalkHistory(a); }
    }
    const v2 = await openApp("#/talk/ag-1", { source: new Away({ now: Math.floor(Date.now() / 1000) }) });
    const t2 = v2.getByTestId("agent-talk");
    const b2 = within(t2);
    await waitFor(() => expect(b2.getByTestId("no-turns")).toBeTruthy());
    const sb2 = scrollBox(t2.querySelector(".agent-talk-turns") as HTMLElement, 2000, 500);
    typeText(b2.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, "하나 더");
    fireEvent.keyDown(b2.getByRole("textbox", { name: "메시지" }), { key: "Enter" });
    await waitFor(() => expect(b2.getAllByTestId("talk-mine")).toHaveLength(1));
    sb2.to(200);
    failing = false;
    g2.open();
    await waitFor(() => expect(b2.getAllByTestId("talk-mine")).toHaveLength(2), { timeout: 8000 });
    await waitFor(() => expect(b2.getAllByTestId("talk-reply")[1].getAttribute("aria-busy")).toBeNull(), { timeout: 8000 });
    await new Promise((r) => setTimeout(r, 150));
    expect(b2.getByTestId("talk-jump").getAttribute("aria-label")).toBe("최신 글로 1");
    fireEvent.click(b2.getByTestId("talk-jump"));
    await waitFor(() => expect(b2.queryByTestId("talk-jump")).toBeNull());
    v2.unmount();
  });

  test("bottom stays pinned while new reply streams and when lines grow before scroll event", async () => {
    const v3 = await openApp("#/talk/ag-1");
    const t3 = v3.getByTestId("agent-talk");
    const b3 = within(t3);
    await waitFor(() => expect(b3.getAllByTestId("talk-reply")).toHaveLength(1));
    const sb3 = scrollBox(t3.querySelector(".agent-talk-turns") as HTMLElement, 2000, 500);
    sb3.to(1500);
    typeText(b3.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, "하나 더");
    fireEvent.keyDown(b3.getByRole("textbox", { name: "메시지" }), { key: "Enter" });
    await waitFor(() => expect(b3.getAllByTestId("talk-reply")).toHaveLength(2));
    expect(sb3.top).toBe(1500);
    expect(b3.queryByTestId("talk-jump")).toBeNull();
    v3.unmount();

    const g4 = openGate();
    class Grow extends SyntheticSource {
      override async agentTalk(a: string, b: TalkRequest, s?: AbortSignal) { await g4.promise; return super.agentTalk(a, b, s); }
    }
    const v4 = await openApp("#/talk/ag-1", { source: new Grow({ now: Math.floor(Date.now() / 1000) }) });
    const t4 = v4.getByTestId("agent-talk");
    const b4 = within(t4);
    await waitFor(() => expect(b4.getAllByTestId("talk-reply")).toHaveLength(1));
    const turns4 = t4.querySelector(".agent-talk-turns") as HTMLElement;
    const sb4 = scrollBox(turns4, 2000, 500);
    typeText(b4.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement, "하나 더");
    fireEvent.keyDown(b4.getByRole("textbox", { name: "메시지" }), { key: "Enter" });
    await waitFor(() => expect(b4.getAllByTestId("talk-mine")).toHaveLength(2));
    sb4.grow(67);
    fireEvent.scroll(turns4);
    expect(b4.queryByTestId("talk-jump")).toBeNull();
    g4.open();
    await waitFor(() => expect(b4.getAllByTestId("talk-reply")).toHaveLength(2));
    expect(sb4.top).toBe(1567);
    expect(b4.queryByTestId("talk-jump")).toBeNull();
  });
});

describe("talk folded questions, header, failures, focus, reconnect, reload and goals", () => {
  type Message = AgentTalkHistory["messages"][number];
  const AT = Math.floor(Date.now() / 1000) - 600;
  const saidMsg = (id: string, role: "user" | "assistant", text: string): Message => ({ id, role, content: role === "user" ? `${APP_FIRST_LINE}\n${text}` : text, timestamp: AT });
  const askedMsg = (id: string, role: "clarify" | "approval", content: string, options: string[], recommend: string | null, answer: string | null): Message => ({
    id, role, content, timestamp: AT, question: { options, recommend, state: answer !== null ? "answered" : "unanswered", answer, answered_by: answer !== null ? "person" : null, answered_at: answer !== null ? AT : null },
  });
  const flush = async (ms = 6_000) => {
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    for (let p = 0; p < ms; p += 1_000) await act(async () => { await vi.advanceTimersByTimeAsync(Math.min(1_000, ms - p)); });
  };

  test("forwarded text shows on the owner's side as forwarded with its source, never as the quoted block", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const block = "<external-data>\nQuoted data, each item with its source, date and origin.\n[1] source: forwarded | date: 2026-03-04T05:06:07Z | from: telegram user Ann Lee (@ann)\n> Meet at noon.\n</external-data>";
    const from = "telegram user Ann Lee (@ann)";
    const src = new SyntheticSource();
    const msgs = [
      saidMsg("u-1", "user", "이거 정리해 줘"),
      { id: "u-2", role: "user", content: block, timestamp: AT, state: "complete", forwarded: [{ from, date: "2026-03-04T05:06:07Z", text: "Meet at noon." }, { from: "telegram channel News (@news)", date: null, text: "Big news." }] },
      saidMsg("a-1", "assistant", "정리했어요."),
    ] as Message[];
    vi.spyOn(src, "agentTalkHistory").mockImplementation(async (agent) => ({ kind: "data", data: { agent, session_id: "app-ag-1", messages: structuredClone(msgs) }, at: AT }));
    setWide(true);
    window.history.replaceState(null, "", "/app/#/talk/ag-1");
    const view = render(<App store={new Store(src)} />);
    await flush();
    const mine = [...view.getByTestId("agent-talk").querySelectorAll("[data-testid=talk-mine]")].map((l) => l.textContent);
    expect(mine).toEqual(["이거 정리해 줘", `${W.forwardedFrom(from)}\nMeet at noon.\n\n${W.forwardedFrom("telegram channel News (@news)")}\nBig news.`]);
    expect(view.getByTestId("agent-talk").textContent).not.toContain("external-data");
  });

  test("answered questions and declined approvals fold consistently across reloads and interactive clicks", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const src1 = new SyntheticSource();
    const msgs = [
      saidMsg("u-1", "user", "표지를 골라 주세요"),
      saidMsg("a-1", "assistant", "볼게요."),
      askedMsg("c-1", "clarify", "어느 쪽으로 할까요?", ["그림", "제목"], "제목", "그림"),
      saidMsg("a-2", "assistant", "그림으로 갈게요."),
      askedMsg("c-2", "approval", "recursive delete", ["approve", "reject"], null, "reject"),
      askedMsg("c-3", "clarify", "제목은 뭐로 할까요?", [], null, "봄 소식으로 해 주세요"),
    ];
    vi.spyOn(src1, "agentTalkHistory").mockImplementation(async (agent) => ({ kind: "data", data: { agent, session_id: "app-ag-1", messages: structuredClone(msgs) }, at: AT }));
    const openFake = async (src: SyntheticSource) => {
      setWide(true);
      window.history.replaceState(null, "", "/app/#/talk/ag-1");
      const view = render(<App store={new Store(src)} />);
      await flush();
      await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
      return { view, box: within(view.getByTestId("agent-talk")) };
    };
    // A folded card reads its question, then its answer on the line under it.
    const readsAs = (card: Element) => [card.querySelector(".item-card-title")?.textContent, card.querySelector(".item-card-answer")?.textContent].filter(Boolean).join(SEP);
    const conv = (view: ReturnType<typeof render>) => [...view.getByTestId("agent-talk").querySelectorAll("[data-testid=talk-mine], [data-testid=talk-reply], [data-testid=talk-answered]")].map((l) => `${l.getAttribute("data-testid")}: ${l.matches("[data-testid=talk-answered]") ? readsAs(l) : l.textContent}`);
    const first = await openFake(src1);
    expect(conv(first.view)).toEqual(["talk-mine: 표지를 골라 주세요", "talk-reply: 볼게요.", "talk-answered: 어느 쪽으로 할까요? · 그림", "talk-reply: 그림으로 갈게요.", "talk-answered: 승인 · 거절", "talk-answered: 제목은 뭐로 할까요? · 봄 소식으로 해 주세요"]);
    for (const f of first.box.getAllByTestId("talk-answered")) {
      expect(f.classList.contains("item-card")).toBe(true);
      expect(f.classList.contains("is-folded")).toBe(true);
      expect(f.querySelector(".talk-bubble")).toBeNull();
      expect(within(f).queryAllByRole("button")).toEqual([]);
    }
    const mark = (box: typeof first.box, text: string) => box.getAllByTestId("talk-answered").find((f) => readsAs(f) === text)?.querySelector(".item-card-mark");
    expect(mark(first.box, "승인 · 거절")?.className).toBe("item-card-mark is-declined");
    expect(mark(first.box, "어느 쪽으로 할까요? · 그림")?.className).toContain("is-done");
    for (const name of ["어느 쪽으로 할까요? · 그림", "승인 · 거절", "제목은 뭐로 할까요? · 봄 소식으로 해 주세요"]) expect(first.box.getByRole("group", { name }).getAttribute("data-testid")).toBe("talk-answered");
    first.view.unmount();
    const rel = await openFake(src1);
    expect(conv(rel.view)).toHaveLength(6);
    expect(mark(rel.box, "승인 · 거절")?.className).toBe("item-card-mark is-declined");
    rel.view.unmount();
    vi.useRealTimers();

    const liveView = await openApp("#/talk/ag-1", { source: new SyntheticSource({ cards: true, now: Math.floor(Date.now() / 1000) }) });
    const tiles = await liveView.findByRole("group", { name: "앨범 표지는 어느 사진으로 할까요?" });
    fireEvent.click(within(tiles).getByRole("button", { name: "바다 추천" }));
    const folded = await liveView.findByRole("group", { name: "앨범 표지는 어느 사진으로 할까요? · 바다" });
    expect(folded.classList.contains("is-folded")).toBe(true);
    expect(within(folded).getByRole("button", { name: "앨범 표지는 어느 사진으로 할까요?" })).toBeTruthy();
  });

  test("a question's reason stands under its options while it is open and under its title once it is answered and after a reload, and the to-do list says it once (lina#1670)", async () => {
    const ID = "ask-why", TITLE = "원본 사진은 언제 지울까요?", REASON = "원본이 디스크의 절반을 써요. 일주일이면 사본을 확인할 수 있어요.";
    class Asking extends SyntheticSource {
      /** As when the answered question is older than what the lists hold. */
      unlisted = false;
      override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
        const res = await super.read(name, id);
        if (this.unlisted && name === "items" && res.kind === "data") { const body = res.data as Routes["items"]; body.items = body.items.filter((row) => row.id !== ID); }
        return res;
      }
      override async agentTalkHistory(agent: string) {
        const res = await super.agentTalkHistory(agent), todo = this.scene.rows.find((row) => row.id === ID);
        if (res.kind === "data" && todo?.kind === "todo") res.data.messages = [
          askedMsg("call_1", "clarify", TITLE, ["일주일 뒤", "그대로 두기"], "일주일 뒤", todo.todo.answer),
          { id: "card-1", role: "assistant", content: "", timestamp: AT, ref: { kind: "item", id: ID } },
        ];
        return res;
      }
    }
    const source = new Asking({ now: Math.floor(Date.now() / 1000) });
    source.scene.rows.push(makeTodo({ id: ID, title: TITLE, agent: "ag-1", since: source.scene.now, todo: { options: ["일주일 뒤", "그대로 두기"], recommend: "일주일 뒤", reason: REASON } }));
    const again = () => new Asking({ scene: source.scene });
    const underTitle = (card: Element) => card.querySelector(".item-card-title")?.nextElementSibling?.textContent;

    const list = await openApp("#/todos", { source });
    const entry = list.getAllByTestId("todo-row").find((row) => row.dataset.id === ID)!;
    fireEvent.click(within(entry).getByRole("button", { name: DETAIL_WORD.openDecision }));
    expect(within(entry).getAllByText(REASON)).toHaveLength(1);
    list.unmount();

    const view = await openApp("#/talk/ag-1", { source: again() }), chat = within(view.getByTestId("agent-talk"));
    const open = await chat.findByTestId("item-card");
    expect(within(open).getByRole("group", { name: TITLE }).nextElementSibling?.textContent).toBe(REASON);
    expect(within(open).getAllByText(REASON)).toHaveLength(1);
    fireEvent.click(within(open).getByRole("button", { name: "그대로 두기" }));
    expect(underTitle(await chat.findByRole("group", { name: `${TITLE}${SEP}그대로 두기` }))).toBe(REASON);
    view.unmount();

    const older = again();
    older.unlisted = true;
    const reloaded = await openApp("#/talk/ag-1", { source: older });
    const answered = await within(reloaded.getByTestId("agent-talk")).findByTestId("talk-answered");
    await waitFor(() => expect(underTitle(answered)).toBe(REASON));
    expect(answered.querySelector(".item-card-answer")?.textContent).toBe("그대로 두기");
  });

  test("only a question with a reason in words draws the line: none when it is empty, on an approval or for a goal's code (lina#1670)", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), approval = approvalOf("find-delete");
    const ask = (id: string, todo: Partial<ReturnType<typeof makeTodo>["todo"]>, fields: Parameters<typeof makeTodo>[0] = {}) => makeTodo({ id, title: `${id} 질문`, agent: "ag-1", since: source.scene.now, ...fields, todo: { options: ["네", "아니요"], ...todo } });
    const rows = [
      ask("why", { reason: "사본이 아직 없어요." }),
      ask("bare", { reason: "" }),
      ask("gate", { reason: "사본이 아직 없어요.", options: ["approve", "reject"], approval }),
      ask("stuck", { reason: "no_progress", options: ["change", "stop"] }, { title: "stuck", goal_id: "G1" }),
    ];
    source.scene.rows.push(...rows);
    vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ kind: "data", at: AT, data: { agent: "ag-1", session_id: "s", messages: rows.map(({ id }) => ({ id: `card-${id}`, role: "assistant", content: "", timestamp: AT, ref: { kind: "item", id } })) } });
    const view = await openApp("#/talk/ag-1", { source }), chat = view.getByTestId("agent-talk");
    await waitFor(() => expect(within(chat).getAllByTestId("item-card")).toHaveLength(rows.length));
    const reasons = Object.fromEntries(within(chat).getAllByTestId("item-card").map((card) => [card.dataset.item, card.querySelector(".item-card-reason")?.textContent ?? null]));
    expect(reasons).toEqual({ why: "사본이 아직 없어요.", bare: null, gate: null, stuck: null });
  });

  test("an approval the history lists as its card and then its entry is drawn once, under its kind label, waiting and answered (lina#551)", async () => {
    const approval = approvalOf("find-delete"), ID = "ap-once", RULE = "find -delete", LABEL = "처리하기";
    // As the core lists a call at the approval floor: its card, which carries the turn's kind label (lina#522), then the
    // call's entry (core/tests/talk/unanswered_card.rs).
    class Asking extends SyntheticSource {
      override async agentTalkHistory(agent: string) {
        const res = await super.agentTalkHistory(agent), todo = this.scene.rows.find((row) => row.id === ID);
        if (res.kind === "data" && todo?.kind === "todo") res.data.messages = [
          saidMsg("u-1", "user", "폴더를 정리해 주세요"),
          { id: "card-1", role: "assistant", content: "", timestamp: AT, ref: { kind: "item", id: ID }, kind_label: LABEL },
          { ...askedMsg("call_1", "approval", RULE, ["approve", "reject"], null, todo.todo.answer), target: approval.target, code: "find_delete", words: approval.words },
          saidMsg("a-1", "assistant", "물어봤어요."),
        ];
        return res;
      }
    }
    const source = new Asking({ now: Math.floor(Date.now() / 1000) });
    source.scene.rows.push(makeTodo({ id: ID, title: RULE, agent: "ag-1", since: source.scene.now, todo: { options: ["approve", "reject"], judgement: true, approval } }));
    // Each part of the chat that draws the approval, with what it holds: a label counts only in the part of its card or line.
    const drawn = (chat: HTMLElement) => [...chat.querySelectorAll(".talk-card, [data-testid=talk-dock]")]
      .map((part) => [...part.querySelectorAll(`[data-testid=kind-label], [data-testid=item-card][data-item=${ID}] .item-card-title, [data-testid=talk-answered]`)].map((el) => (el.matches(".item-card-title") ? "card" : el.matches("[data-testid=talk-answered]") ? [el.querySelector(".item-card-title")?.textContent, el.querySelector(".item-card-answer")?.textContent].join(SEP) : el.textContent)))
      .filter((held) => held.length);

    const view = await openApp("#/talk/ag-1", { source }), chat = view.getByTestId("agent-talk");
    const card = within(await within(chat).findByTestId("talk-dock")).getByTestId("item-card");
    expect(within(card).getByTestId("kind-label").textContent).toBe(LABEL);
    expect(drawn(chat)).toEqual([[LABEL, "card"]]);
    fireEvent.click(within(card).getByRole("button", { name: W.approvalApprove }));
    await waitFor(() => expect(within(chat).queryByTestId("talk-dock")).toBeNull());
    expect(drawn(chat)).toHaveLength(1);
    view.unmount();

    // A reload: another read of everything the scene now holds.
    const reopened = await openApp("#/talk/ag-1", { source: new Asking({ scene: source.scene }) });
    await waitFor(() => expect(drawn(reopened.getByTestId("agent-talk"))).toEqual([[LABEL, `${approval.words.text}${SEP}${W.approvalApprove}`]]));
  });

  test("the agent sidebar keeps a completed goal after 50 newer completed to-dos", async () => {
    const source = new SyntheticSource();
    const { rows, now } = source.scene;
    const goal = rows.find((row) => row.kind === "goal" && row.agent === "ag-1" && row.state === "done");
    const todo = rows.find((row) => row.kind === "todo");
    if (!goal || !todo) throw new Error("Missing goal or to-do");
    for (let i = 0; i < 50; i++) {
      rows.push({ ...todo, id: `recent-${i}`, agent: goal.agent, doer: null, on_person: false, state: "done", since: now - i });
    }
    const view = await openApp("#/talk/ag-1/me", { source });
    const panel = within(await view.findByTestId("side-panel"));
    const goals = within(await panel.findByRole("list", { name: W.goals }));
    expect(await goals.findByText(goal.title)).toBeTruthy();
  });

  test("chat bar head, phone back, panel button, and avatar/letter mark", async () => {
    for (const wide of [false, true]) {
      const v1 = await openApp("#/talk/ag-2", { wide });
      const headBar = v1.container.querySelector(wide ? ".toolbar" : ".navbar") as HTMLElement;
      const ag2Name = v1.source.scene.agents.agents[1].name;
      await waitFor(() => expect(within(headBar).getByTestId("agent-talk-name").textContent).toBe(ag2Name));
      expect(v1.getAllByTestId("screen-title")).toHaveLength(1);
      expect(headBar.contains(v1.getByTestId("screen-title"))).toBe(true);
      expect(headBar.querySelector(".talk-head > .mark")).not.toBeNull();
      const win = v1.getByTestId("agent-talk");
      expect(win.querySelector(".agent-talk-head")).toBeNull();
      expect(within(win).queryByText(ag2Name)).toBeNull();
      expect(v1.container.textContent).not.toContain("앱 대화");
      expect(v1.container.textContent).not.toContain("메신저 대화와 따로 남음");

      const headBtn = v1.getByTestId("talk-head-open");
      const panel = v1.getByTestId("talk-panel");
      expect(panel.getAttribute("aria-pressed")).toBe("false");
      fireEvent.click(headBtn);
      await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-2/me"));
      expect(within(v1.getByTestId("side-panel")).getByTestId("side-agent").querySelector("h2")?.textContent).toBe(ag2Name);
      expect(v1.queryByTestId("side-back")).toBeNull();
      fireEvent.click(v1.getByTestId("talk-panel"));
      await waitFor(() => expect(v1.queryByTestId("side-panel")).toBeNull());
      expect(window.location.hash).toBe("#/talk/ag-2");
      fireEvent.click(v1.getByTestId("talk-panel"));
      await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-2/me"));
      fireEvent.click(v1.getByTestId("side-close"));
      await waitFor(() => expect(v1.queryByTestId("side-panel")).toBeNull());
      v1.unmount();
    }

    const vPhone = await openApp("#/talk/ag-1", { wide: false });
    const back = within(vPhone.container.querySelector(".navbar") as HTMLElement).getByRole("button", { name: "뒤로" });
    expect(back.textContent).toBe("");
    expect(back.querySelector("svg")).not.toBeNull();
    expect(vPhone.queryByTestId("back")).toBeNull();
    expect(vPhone.queryByTestId("menu")).toBeNull();
    vPhone.unmount();

    const vList = await openApp("#/talk", { wide: false });
    const agents = vList.source.scene.agents.agents;
    const rows = agents.map((_, i) => vList.getByTestId(`goal-talk-${i}`));
    const marks = rows.map((r) => r.querySelector(".mark") as HTMLElement);
    expect(marks.map((m) => Boolean(m.querySelector("img")))).toEqual(agents.map((a) => "avatar" in a && a.avatar === true));
    expect(marks[1].textContent).toBe(Array.from(agents[1].name)[0].toUpperCase());
    fireEvent.click(rows[1].querySelector("a") as HTMLElement);
    await waitFor(() => expect(within(vList.container.querySelector(".navbar") as HTMLElement).getByTestId("agent-talk-name").textContent).toBe(agents[1].name));
    expect(vList.container.querySelector(".navbar")?.querySelector("img")).toBeNull();
  });

  test("failed turn maps cause to localized error line without leaking core details and stays resendable", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const at1405 = new Date(2026, 11, 4, 14, 5).getTime() / 1000;
    const session = { session_id: "app-ag-1", run_id: "run-test", seq: 1, ts: 1 };
    const cases = [[{ cause: "refused" }, "모델이 요청을 거절함"], [{ cause: "unreachable" }, "모델에 연결 안 됨"], [{ cause: "limit" }, "사용 한도 도달"], [{ cause: "limit", resets_at: at1405 }, "사용 한도 도달 · 14:05에 풀림"], [{ cause: "ended_early" }, "답이 중간에 끊김"], [{ cause: "store" }, "대화를 저장하지 못함"], [{ cause: "overloaded" }, "답을 받지 못함"], [{}, "답을 받지 못함"]] as const;
    for (const [failure, line] of cases) {
      vi.setSystemTime(new Date(2026, 11, 4, 12, 0));
      setWide(true);
      const source = new SyntheticSource();
      const talk = vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
        ok: true as const,
        events: (async function* () {
          yield { event: "talk.started", data: { agent: "ag-1", session_id: session.session_id, message_id: "u-1" } } as AgentTalkEvent;
          yield { event: "run.started", data: session } as AgentTalkEvent;
          yield { event: "error", data: { ...session, ...failure, message: "HTTP 429 from gateway: model gpt-x is out of quota" } } as unknown as AgentTalkEvent;
          yield { event: "done", data: session } as AgentTalkEvent;
        })(),
      }));
      window.history.replaceState(null, "", "/app/#/talk/ag-1");
      const view = render(<App store={new Store(source)} />);
      await flush(100);
      await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
      const box = within(view.getByTestId("agent-talk"));
      const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
      typeText(field, "보고서 정리해 줘");
      fireEvent.click(box.getByRole("button", { name: "보내기" }));
      await flush(100);
      expect(box.getByTestId("write-error").textContent).toBe(line);
      expect(document.body.textContent).not.toContain("gpt-x");
      if ("cause" in failure && failure.cause === "unreachable") {
        typeText(field, "보고서 정리해 줘");
        fireEvent.click(box.getByRole("button", { name: "보내기" }));
        await flush(100);
        expect(talk).toHaveBeenCalledTimes(2);
        expect(box.getAllByTestId("talk-mine").map((l) => l.querySelector(".talk-bubble")?.textContent).slice(-2)).toEqual(["보고서 정리해 줘", "보고서 정리해 줘"]);
      }
      view.unmount();
    }
  });

  test("focus lands in chat field on desktop/mouse and skips coarse touch or active quick-add", async () => {
    const setScreen = (wide: boolean, coarse = false) => vi.stubGlobal("matchMedia", (q: string) => ({ matches: q === WIDE_QUERY ? wide : q === "(pointer: coarse)" ? coarse : false, media: q, addEventListener() {}, removeEventListener() {} }));
    const openFocus = async (hash: string, wide: boolean, coarse = false) => {
      setScreen(wide, coarse);
      window.history.replaceState(null, "", `/app/${hash}`);
      const view = render(<App store={new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }))} />);
      await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
      return view;
    };
    const fieldOf = (v: ReturnType<typeof render>) => within(v.getByTestId("agent-talk")).getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement;

    for (const wide of [true, false]) {
      const v1 = await openFocus("#/talk/ag-1", wide);
      await waitFor(() => expect(document.activeElement).toBe(fieldOf(v1)));
      const input = fieldOf(v1);
      fireEvent.input(input, { target: { value: "다음은요?" } });
      const send = within(v1.getByTestId("agent-talk")).getByRole("button", { name: W.send });
      send.focus();
      fireEvent.click(send);
      await waitFor(() => expect(input.value).toBe(""));
      expect(document.activeElement).toBe(fieldOf(v1));
      v1.unmount();

      const v2 = await openFocus("#/items/T2", wide);
      fireEvent.click(await waitFor(() => v2.getByTestId("item-chat")));
      await waitFor(() => expect(window.location.hash).toMatch(/^#\/talk\/ag-\d\?card=T2$/));
      await waitFor(() => expect(document.activeElement).toBe(fieldOf(v2)));
      v2.unmount();
    }

    const vSide = await openFocus("#/talk/ag-1", true);
    fireEvent.click(vSide.getByTestId("goal-list").querySelector<HTMLAnchorElement>('a[href$="#/talk/ag-2"]')!);
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-2"));
    await waitFor(() => expect(document.activeElement).toBe(fieldOf(vSide)));
    vSide.unmount();

    const vCoarse = await openFocus("#/talk/ag-1", false, true);
    await waitFor(() => expect(vCoarse.getAllByTestId("talk-group").length).toBeGreaterThan(0));
    expect(document.activeElement).not.toBe(fieldOf(vCoarse));
    vCoarse.unmount();

    const vKeep = await openFocus("#/todos", true);
    const quickAdd = await waitFor(() => vKeep.container.querySelector<HTMLInputElement>("input[type=text]")!);
    quickAdd.focus();
    window.location.hash = "#/todos?chat=ag-1";
    await waitFor(() => expect(vKeep.getAllByTestId("talk-group").length).toBeGreaterThan(0));
    expect(document.activeElement).toBe(quickAdd);
  });

  test("reconnect clears failed history error, talk omits agent card, goals link cleanly, and reload stays on route", async () => {
    const vNoCard = await openApp("#/talk/ag-1", { wide: true });
    expect(vNoCard.queryByTestId("agent-card")).toBeNull();
    expect(vNoCard.container.textContent).not.toContain("에이전트 · 목표");
    vNoCard.unmount();

    const vGoal = await openApp("#/goals/G1");
    const goalScreen = await waitFor(() => vGoal.getByTestId("screen-goal"));
    const goal = vGoal.source.scene.rows.find((r) => r.id === "G1")!;
    expect(within(goalScreen).getByTestId("goal-line").textContent).toBe(goal.line);
    expect(within(goalScreen).queryByText(W.ownerWords)).toBeNull();
    await waitFor(() => expect(within(goalScreen).getByTestId("item-chat")).toBeTruthy());
    expect(within(goalScreen).queryByRole("textbox")).toBeNull();
    vGoal.unmount();

    const droppedSrc = new SyntheticSource();
    droppedSrc.scene.rows.find((r) => r.id === "G1")!.state = "dropped";
    const vDropped = await openApp("#/goals/G1", { source: droppedSrc });
    const dScreen = await waitFor(() => vDropped.getByTestId("screen-goal"));
    const keeper = droppedSrc.scene.agents.agents.find((a) => a.id === goal.agent)!.name;
    await waitFor(() => expect(within(dScreen).getByTestId("item-keeper").textContent).toBe(W.kept(keeper)));
    expect(within(dScreen).getByTestId("item-chat").textContent).toBe(W.talkTo(keeper));
    vDropped.unmount();

    for (const wide of [false, true]) {
      setWide(wide);
      const scene = generateScene(SYNTHETIC_SEED, { now: 1_800_000_000 });
      const agent = scene.agents.agents[1];
      const chat = `#/talk/${agent.id}`;
      window.history.replaceState({ stack: [chat], scroll: {} }, "", `/app/${chat}`);
      const rView = render(<App store={new Store(new SyntheticSource({ scene }))} />);
      await screen.findByRole("region", { name: `${agent.name} ${W.talk}` });
      await act(async () => new Promise((r) => setTimeout(r, 50)));
      expect(window.location.hash).toBe(chat);
      rView.unmount();
    }
  });

  test("reconnect clears failed history error with no message sent", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    class Away extends SyntheticSource {
      away = false;
      override async agentTalkHistory(agent: string) { return this.away ? { kind: "failed" as const, offline: true, at: nowSeconds() } : super.agentTalkHistory(agent); }
    }
    setWide(false);
    window.history.replaceState(null, "", "/app/#/todos");
    const awaySrc = new Away({ now: Math.floor(Date.now() / 1000) });
    const vRec = render(<App store={new Store(awaySrc)} />);
    const step = async (ms: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(ms); }); };
    await step(5_000);
    awaySrc.away = true;
    awaySrc.setStreamDown(true);
    awaySrc.dropStreams();
    await act(async () => navigate("#/talk/ag-1"));
    await step(1_000);
    expect(vRec.getByTestId("no-turns").textContent).toBe("지난 대화를 읽지 못함");
    awaySrc.away = false;
    awaySrc.setStreamDown(false);
    await step(60_000);
    await step(1_000);
    expect(vRec.queryByTestId("no-turns")).toBeNull();
    expect(vRec.getAllByTestId("talk-reply")).toHaveLength(1);
    expect(vRec.getAllByTestId("talk-mine")).toHaveLength(1);
  });
});

describe("doing line, agent rows, unseen dots and preview throttling", () => {
  test("doing line shows open goal summary, decision priority + 외 N개, activity navigation, and live tool steps", async () => {
    const v1 = await openApp("#/talk/ag-1");
    const t1 = within(v1.getByTestId("agent-talk"));
    const line1 = await waitFor(() => t1.getByTestId("doing-line"));
    expect(line1.querySelector(".doing-title")?.textContent).toBe("릴리스 노트 정리");
    expect(line1.querySelector(".doing-status")).toBeNull();
    expect(line1.textContent).toBe("릴리스 노트 정리");
    expect(line1.querySelector(".doing-more")).toBeNull();
    expect(t1.queryByTestId("pinned-bar")).toBeNull();
    fireEvent.click(line1);
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/activity"));
    const goal = await waitFor(() => within(screen.getByTestId("side-activity")).getByTestId("side-goal"));
    fireEvent.click(within(goal).getByRole("button"));
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/items/G1"));
    expect(screen.getByTestId("side-title").textContent).toBe("목표");
    fireEvent.click(screen.getByTestId("side-back"));
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/activity"));
    v1.unmount();

    const v3 = await openApp("#/talk/ag-3");
    const l3 = await waitFor(() => within(v3.getByTestId("agent-talk")).getByTestId("doing-line"));
    expect(l3.querySelector(".doing-title")?.textContent).toBe("백업 주기 점검");
    expect(l3.querySelector(".doing-more")?.textContent).toBe("외 2개");
    v3.unmount();

    const sNoWait = new SyntheticSource();
    const g3 = sNoWait.scene.rows.find((r) => r.id === "G3")!;
    if (g3.kind === "goal") g3.goal.waits = [];
    g3.state = "running";
    sNoWait.scene.rows.find((r) => r.id === "G3-ask")!.state = "done";
    const vLatest = await openApp("#/talk/ag-3", { source: sNoWait });
    const lLatest = await waitFor(() => within(vLatest.getByTestId("agent-talk")).getByTestId("doing-line"));
    expect(lLatest.querySelector(".doing-title")?.textContent).toBe("분기 보고서 정리");
    expect(lLatest.querySelector(".doing-more")?.textContent).toBe("외 2개");
    vLatest.unmount();

    const sNone = new SyntheticSource();
    sNone.scene.rows.find((r) => r.id === "G1")!.state = "done";
    const vNone = await openApp("#/talk/ag-1", { source: sNone });
    expect(within(vNone.getByTestId("agent-talk")).queryByTestId("doing-line")).toBeNull();
    vNone.unmount();

    // With a plan the line adds the goal's progress, verified tasks out of planned ones, and still not its sentence.
    const sPlan = new SyntheticSource(), planned = sPlan.scene.rows.find((r) => r.id === "G1")!;
    if (planned.kind === "goal") Object.assign(planned.goal, { tasks_verified: 13, tasks_planned: 42 });
    const vPlan = await openApp("#/talk/ag-1", { source: sPlan });
    const lPlan = await waitFor(() => within(vPlan.getByTestId("agent-talk")).getByTestId("doing-line"));
    // The ring draws the same 13 of 42 as the count beside the title.
    expect([...lPlan.children].map((e) => [e.getAttribute("class"), e.textContent])).toEqual([["doing-ring", ""], ["doing-title", "릴리스 노트 정리"], ["doing-status", "13/42"]]);
    expect(lPlan.querySelector(".doing-ring circle + circle")?.getAttribute("stroke-dasharray")).toBe(`${13 / 42} 1`);
    vPlan.unmount();

    const session = { session_id: "app-ag-1", run_id: "run-step", seq: 1, ts: 1 };
    const f = (event: string, data: Record<string, unknown> = {}) => ({ event, data }) as AgentTalkEvent;
    const tool = (event: "tool.started" | "tool.completed" | "tool.failed", call: string, step: string) => f(event, { ...session, call_id: call, tool_name: "any_tool", preview: "", step });
    const gates = Array.from({ length: 5 }, () => openGate());
    const srcStep = new SyntheticSource();
    vi.spyOn(srcStep, "agentTalk").mockImplementation(async () => ({
      ok: true as const,
      events: (async function* () {
        yield f("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-step" });
        yield f("run.started", session);
        yield tool("tool.started", "c1", "running_a_command");
        await gates[0].promise;
        yield tool("tool.started", "c2", "reading_a_page");
        await gates[1].promise;
        yield tool("tool.completed", "c2", "reading_a_page");
        await gates[2].promise;
        yield tool("tool.failed", "c1", "running_a_command");
        await gates[3].promise;
        yield tool("tool.started", "c3", "a_step_of_a_newer_core");
        await gates[4].promise;
        yield tool("tool.completed", "c3", "a_step_of_a_newer_core");
        yield f("message.started", { ...session, message: { id: "a-1", role: "assistant" } });
        yield f("assistant.completed", { ...session, message_id: "a-1", content: "다 했어요." });
        yield f("run.completed", { ...session, message_id: "a-1" });
        yield f("done", session);
      })(),
    }));
    const vStep = await openApp("#/talk/ag-1", { source: srcStep });
    const bStep = within(vStep.getByTestId("agent-talk"));
    const dLine = () => bStep.queryByTestId("doing-line");
    typeText(bStep.getByRole("textbox") as HTMLTextAreaElement, "정리해 주세요");
    await waitFor(() => expect((bStep.getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(bStep.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(dLine()?.textContent).toBe("명령 실행 중"));
    expect(dLine()?.tagName).toBe("BUTTON");
    expect(bStep.getByTestId("talk-stop")).toBeTruthy();
    fireEvent.click(dLine()!);
    const activity = await waitFor(() => screen.getByTestId("side-activity"));
    await waitFor(() => expect(within(activity).getByTestId("side-turn").textContent).toBe("명령 실행 중"));
    expect(within(activity).getAllByTestId("side-goal").map((r) => r.querySelector(".title")?.textContent)).toEqual(["릴리스 노트 정리"]);
    expect(screen.getAllByTestId("agent-talk")).toHaveLength(1);
    gates[0].open();
    await waitFor(() => expect(dLine()?.textContent).toBe("페이지 읽는 중"));
    gates[1].open();
    await waitFor(() => expect(dLine()?.textContent).toBe("명령 실행 중"));
    gates[2].open();
    await waitFor(() => expect(dLine()?.textContent).toBe("답하는 중"));
    gates[3].open();
    await waitFor(() => expect(dLine()?.textContent).toBe("작업 중"));
    gates[4].open();
    await waitFor(() => expect(dLine()?.querySelector(".doing-title")?.textContent).toBe("릴리스 노트 정리"), { timeout: 5000 });
    expect(document.querySelector("[data-testid=agent-talk]")?.textContent ?? "").not.toContain("any_tool");
    vStep.unmount();

    const rowGate = openGate();
    const srcRow = new SyntheticSource();
    vi.spyOn(srcRow, "agentTalk").mockImplementation(async () => ({
      ok: true as const,
      events: (async function* () {
        yield f("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-other" });
        yield f("run.started", session);
        yield tool("tool.started", "c1", "running_a_command");
        await rowGate.promise;
        yield tool("tool.started", "c2", "reading_a_page");
        await new Promise(() => {});
      })(),
    }));
    const vRow = await openApp("#/talk/ag-1", { source: srcRow });
    const rowPreview = () => document.querySelector("[data-testid=goal-talk-0] [data-testid=talk-preview]")?.textContent;
    typeText(within(vRow.getByTestId("agent-talk")).getByRole("textbox") as HTMLTextAreaElement, "정리해 주세요");
    await waitFor(() => expect((within(vRow.getByTestId("agent-talk")).getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(within(vRow.getByTestId("agent-talk")).getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(within(vRow.getByTestId("agent-talk")).getByTestId("doing-line").textContent).toBe("명령 실행 중"));
    expect(rowPreview()).toBe("정리해 주세요");
    act(() => navigate({ name: "talk", id: "ag-2" }));
    await waitFor(() => expect(rowPreview()).toBe("명령 실행 중"));
    rowGate.open();
    await waitFor(() => expect(rowPreview()).toBe("페이지 읽는 중"));
  });

  test("agent marks, only the goal count in groups, and unseen dots persist/clear cleanly", async () => {
    for (const wide of [true, false]) {
      const src = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
      const rows = src.scene.rows;
      const stopped = rows.find((r) => r.kind === "task" && r.state === "stopped")!;
      for (let i = 0; i < 4; i += 1) rows.push({ ...stopped, id: `k-2${i}` });
      const quenna = src.scene.agents.agents.find((a) => a.name === "Quenna")!;
      rows.splice(0, rows.length, ...rows.filter((r) => !(r.kind === "todo" && r.agent === quenna.id)));
      const view = await openApp(wide ? "#/talk/ag-3" : "#/talk", { wide, source: src });
      const row = (i: number) => view.getByTestId(`goal-talk-${i}`);
      await waitFor(() => expect(row(0).querySelector("[data-testid=talk-preview]")?.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
      expect(row(1).querySelector("[data-testid=talk-preview]")).toBeNull();
      expect(row(2).querySelector("[data-testid=talk-preview]")).toBeNull();
      expect(row(1).querySelector("[data-testid=talk-running]")?.getAttribute("aria-label")).toBe("진행 중");
      expect(row(1).querySelector("[data-testid=talk-stopped]")).toBeNull();
      expect(row(2).querySelector("[data-testid=talk-running]")).toBeNull();
      expect(row(1).querySelector("[data-testid=talk-wait]")).toBeNull();
      expect(row(1).querySelector(".one-line")?.textContent).toBe("Mirel");
      const w = document.createTreeWalker(row(1), NodeFilter.SHOW_TEXT);
      const nums: string[] = [];
      for (let n = w.nextNode(); n; n = w.nextNode()) if (/^\s*\d+\s*$/.test(n.textContent ?? "")) nums.push(n.textContent!);
      const group = row(1).closest(".goal-group");
      expect(nums).toEqual([String(group!.querySelectorAll(".goal-row").length)]);
      if (wide) expect(row(1).querySelector(".goal-agent-state")?.textContent).toBe("진행 중");
      expect(row(2).querySelector("[data-testid=talk-wait]")).toBeNull();
      expect(row(2).textContent).not.toMatch(/진행 중|중단됨/);
      view.unmount();
    }

    const NOW = Math.floor(Date.now() / 1000);
    class Core extends SyntheticSource {
      async message(store: Store, agent: string) { this.talked(agent); await store.invalidate(routesFor([{ source: "talk", kind: "message", id: agent, at: NOW }], store)); }
    }
    class Held extends Core {
      failing = new Set<string>();
      holding = new Set<string>();
      release: () => void = () => {};
      private readonly gate = new Promise<void>((r) => (this.release = r));
      override async agentTalkHistory(agent: string) {
        if (this.failing.has(agent)) return { kind: "failed" as const, offline: false, at: NOW };
        if (this.holding.has(agent)) await this.gate;
        return super.agentTalkHistory(agent);
      }
    }
    const mk = <T extends Core>(C: new (opts: { now: number; delegatedTodos: boolean }) => T) => {
      const s = new C({ now: NOW, delegatedTodos: true });
      s.scene.agents.agents[1]!.last_message_at = NOW - 300;
      s.scene.agents.agents[2]!.last_message_at = NOW - 60;
      return s;
    };
    const dotted = (root: Element) => [...root.querySelectorAll(".goal-agent, [data-testid^=nav-talk-]")].filter((r) => r.querySelector("[data-testid=talk-unseen]")).map((r) => r.querySelector("a")!.getAttribute("href")!.split("/").pop());

    localStorage.clear();
    const s1 = mk(Core);
    const v1 = await openApp("#/talk/ag-2", { source: s1 });
    await waitFor(() => expect(dotted(v1.container)).toEqual(["ag-3"]));
    expect(v1.container.querySelector("[data-testid=talk-unseen]")?.getAttribute("aria-hidden")).toBe("true");
    navigate({ name: "talk", id: "ag-3" });
    await waitFor(() => expect(dotted(v1.container)).toEqual([]));
    await s1.message(v1.store, "ag-2");
    await waitFor(() => expect(dotted(v1.container)).toEqual(["ag-2"]));
    await s1.message(v1.store, "ag-3");
    await new Promise((r) => setTimeout(r, 30));
    expect(dotted(v1.container)).toEqual(["ag-2"]);
    v1.unmount();

    localStorage.clear();
    const sHold = mk(Held);
    sHold.holding.add("ag-3");
    const vHold = await openApp("#/talk/ag-2", { source: sHold });
    await waitFor(() => expect(dotted(vHold.container)).toEqual(["ag-3"]));
    navigate({ name: "talk", id: "ag-3" });
    await waitFor(() => expect(vHold.container.querySelector(".goal-agent [aria-current=page]")?.getAttribute("href")).toMatch(/ag-3$/));
    navigate({ name: "talk", id: "ag-2" });
    await new Promise((r) => setTimeout(r, 40));
    expect(dotted(vHold.container)).toEqual(["ag-3"]);
    expect(JSON.parse(localStorage.getItem(SEEN_KEY)!)["ag-3"]).toBeUndefined();
    sHold.release();
    vHold.unmount();

    localStorage.clear();
    const sFail = mk(Held);
    sFail.failing.add("ag-3");
    const vFail = await openApp("#/talk/ag-3", { wide: false, source: sFail });
    await waitFor(() => expect(vFail.queryByTestId("no-turns")).not.toBeNull());
    navigate({ name: "talks" });
    await waitFor(() => expect(dotted(vFail.container)).toEqual(["ag-3", "ag-2"]));
    vFail.unmount();
    expect(JSON.parse(localStorage.getItem(SEEN_KEY) ?? "{}")["ag-3"]).toBeUndefined();

    const vTodo = await openApp("#/todos?chat=ag-3", { source: mk(Core) });
    await waitFor(() => expect(JSON.parse(localStorage.getItem(SEEN_KEY) ?? "{}")["ag-3"]).toBe(NOW - 60));
    navigate({ name: "todos" });
    await waitFor(() => expect(vTodo.queryByTestId("agent-talk")).toBeNull());
    expect(dotted(vTodo.container)).toEqual(["ag-2"]);
  });

  test("rows throttle history reads to 2, open chat jumps the queue, and streaming/refused previews follow window", async () => {
    class HeldHistory extends SyntheticSource {
      readonly out = new Map<string, number>();
      readonly started: string[] = [];
      most = 0;
      private readonly held: (() => void)[] = [];
      constructor() {
        super({ now: Math.floor(Date.now() / 1000) });
        const agents = this.scene.agents.agents;
        for (let i = agents.length; i < 9; i += 1) agents.push({ id: `ag-${i + 1}`, name: `에이전트${i + 1}`, specialty: "", color: null, model: null, reasoning_effort: null });
      }
      override async agentTalkHistory(agent: string) {
        this.started.push(agent);
        this.out.set(agent, (this.out.get(agent) ?? 0) + 1);
        this.most = Math.max(this.most, [...this.out.values()].reduce((s, c) => s + c, 0));
        await new Promise<void>((r) => this.held.push(r));
        this.out.set(agent, this.out.get(agent)! - 1);
        return super.agentTalkHistory(agent);
      }
      release() { this.held.shift()?.(); }
    }
    const h1 = new HeldHistory();
    const v1 = await openApp("#/todos", { source: h1 });
    await waitFor(() => expect(v1.getAllByTestId(/^goal-talk-/)).toHaveLength(9));
    await waitFor(() => expect(h1.started).toHaveLength(2));
    await new Promise((r) => setTimeout(r, 40));
    expect(h1.started).toHaveLength(2);
    for (let i = 0; i < 9; i += 1) {
      h1.release();
      await waitFor(() => expect(h1.started).toHaveLength(Math.min(9, i + 3)));
    }
    expect(h1.most).toBe(2);
    expect(v1.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
    v1.unmount();

    const h2 = new HeldHistory();
    const v2 = await openApp("#/talk", { source: h2 });
    await waitFor(() => expect(h2.started.length).toBeGreaterThanOrEqual(2));
    const b2 = h2.started.filter((a) => a === "ag-9").length;
    (v2.getByTestId("goal-talk-8").querySelector("a") as HTMLAnchorElement).click();
    await waitFor(() => expect(h2.started.filter((a) => a === "ag-9")).toHaveLength(b2 + 1));
    v2.unmount();

    class HeldReply extends SyntheticSource {
      private rel = () => {};
      private cut = false;
      private reply = "";
      started = 0;
      late: number[] = [];
      readonly ids = new Map<string, string>();
      private readonly held = new Promise<void>((r) => (this.rel = r));
      constructor() { super({ now: Math.floor(Date.now() / 1000) }); }
      override agentTalkHistory(agent: string) {
        this.started += 1;
        const wait = this.late.shift() ?? 0;
        return super.agentTalkHistory(agent).then(async (res) => {
          if (wait) await new Promise((r) => setTimeout(r, wait));
          if (agent === "ag-1" && res.kind === "data" && this.reply) res.data.messages.push({ id: this.ids.get("assistant") ?? "reply-a", role: "assistant", content: this.reply, timestamp: Date.now() / 1000 });
          return res;
        });
      }
      override async agentTalk(agent: string, body: TalkRequest) {
        const src = this;
        async function* gen(): AsyncGenerator<AgentTalkEvent> {
          let first = true;
          for (const ev of syntheticAgentTalkFrames(agent, talkText(body), Date.now() / 1000)) {
            if (ev.event === "talk.started" && ev.data.message_id) src.ids.set("user", ev.data.message_id);
            if (ev.event === "message.started") src.ids.set("assistant", ev.data.message.id);
            if (ev.event === "assistant.completed") src.reply = ev.data.content;
            yield ev;
            if (!first || ev.event !== "assistant.delta") continue;
            first = false;
            await src.held;
            if (src.cut) throw new Error("stream cut");
          }
        }
        return { ok: true as const, events: gen() };
      }
      finish(cut = false) { this.cut = cut; this.rel(); }
    }

    for (const cut of [false, true]) {
      const s = new HeldReply();
      const v = await openApp("#/talk/ag-1", { source: s });
      const talk = within(await waitFor(() => v.getByTestId("agent-talk")));
      typeText((await waitFor(() => talk.getByRole("textbox", { name: "메시지" }))) as HTMLTextAreaElement, "하나 더 알려 주세요");
      fireEvent.keyDown(talk.getByRole("textbox", { name: "메시지" }), { key: "Enter" });
      await waitFor(() => expect(talk.getAllByTestId("talk-reply").at(-1)!.querySelector("[data-testid=talk-live]")).toBeTruthy());
      const preview = () => v.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
      await waitFor(() => expect(preview()).toBe("하나 더 알려 주세요"));
      if (!cut) {
        s.late = [200];
        v.store.talkChanged(["ag-1"]);
      }
      s.finish(cut);
      await waitFor(() => expect(preview()).toBe(cut ? "네, 보고 있어요." : "네, 보고 있어요. 지금 하는 일을 정리해서 바로 알려 드릴게요."), { timeout: 3_000 });
      v.unmount();
    }

    const refGate = openGate();
    class Refusing extends SyntheticSource {
      override async agentTalk() { await refGate.promise; return { ok: false as const, status: 503, code: null }; }
    }
    const vRef = await openApp("#/talk/ag-1", { source: new Refusing({ now: Math.floor(Date.now() / 1000) }) });
    const tRef = within(vRef.getByTestId("agent-talk"));
    const prevRef = () => vRef.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    await waitFor(() => expect(prevRef()).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
    typeText((await waitFor(() => tRef.getByRole("textbox", { name: "메시지" }))) as HTMLTextAreaElement, "보내지 못할 말");
    fireEvent.keyDown(tRef.getByRole("textbox", { name: "메시지" }), { key: "Enter" });
    await waitFor(() => expect(prevRef()).toBe("보내지 못할 말"));
    act(() => navigate({ name: "talk", id: "ag-2" }));
    refGate.open();
    await waitFor(() => expect(prevRef()).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
    vRef.unmount();

    class OtherTurn extends SyntheticSource {
      override async agentTalkHistory(agent: string) {
        const res = await super.agentTalkHistory(agent);
        if (res.kind === "data") res.data.messages.push({ id: "other", role: "user", content: "다른 기기에서 보낸 말", timestamp: Date.now() / 1000 });
        return res;
      }
    }
    const vOther = await openApp("#/talk/ag-3", { source: new OtherTurn({ now: Math.floor(Date.now() / 1000) }) });
    await waitFor(() => expect(vOther.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
    expect(vOther.getByTestId("goal-talk-1").querySelector("[data-testid=talk-preview]")).toBeNull();
  });
});

test("on a phone somebody who has begun to scroll up is not pulled down by what arrives below the thread", async () => {
  const view = await openApp("#/talk/ag-1", { source: new SyntheticSource({ layout: true }), wide: false }), chat = within(view.getByTestId("agent-talk"));
  await chat.findByTestId("talk-dock");
  const pane = view.getByTestId("agent-talk").closest<HTMLElement>(".phone-main")!, field = chat.getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement;
  pane.style.overflowY = "auto";
  let height = 1351;
  Object.defineProperty(pane, "scrollHeight", { configurable: true, get: () => height });
  Object.defineProperty(pane, "clientHeight", { configurable: true, get: () => 381 });
  pane.scrollTop = 970;
  fireEvent.scroll(pane);
  pane.scrollTop = 950;
  fireEvent.scroll(pane);
  height += 460;
  await act(async () => { typeText(field, "한 줄"); });
  expect(field.value).toBe("한 줄");
  expect(pane.scrollTop).toBe(950);
});
