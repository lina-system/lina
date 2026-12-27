import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { sentMessageId, type AgentTalkHistory } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import { Live } from "../../client/src/data/live";
import type { ReadResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { STORED_TALK_MESSAGES, storedCopy, storedKey, storedTalk, storedTalksKey, type StoredCopy, type StoredTalks } from "../../client/src/data/stored";
import { TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { W } from "../../client/src/words";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { keptLines } from "./screens/talk";
import { openGate, sendTalk, setWide } from "./test/helpers";

const ORIGIN = "https://hub.test", TALKS = storedTalksKey(ORIGIN, false), LISTS = storedKey(ORIGIN, false);
const SAID = "변경 목록을 모으는 중이에요", NOW = Math.floor(Date.now() / 1000);
type Read = ReadResult<AgentTalkHistory>;

class HeldCore extends SyntheticSource {
  gate: Promise<void> | null = null; forgotten: string | null = null; fails: "offline" | "error" | "denied" | null = null; running = false; asked: string[] = [];
  private async held(address: string, read: Promise<Read>): Promise<Read> {
    const { gate, forgotten, fails, running } = this;
    this.asked.push(address);
    const result = await read;
    await gate;
    if (fails) return { kind: "failed", offline: fails === "offline", denied: fails === "denied", at: NOW };
    if (running && result.kind === "data") return { ...result, data: { ...result.data, messages: result.data.messages.map((m) => (m.role === "user" ? { ...m, state: "running" as const } : m)) } };
    return result.kind === "data" && forgotten ? { ...result, data: { ...result.data, messages: result.data.messages.filter((m) => !m.content.includes(forgotten)) } } : result;
  }
  override agentTalkHistory(agent: string) { return this.held(`agent:${agent}`, super.agentTalkHistory(agent)); }
  override itemTalkHistory(id: string) { return this.held(`goal:${id}`, super.itemTalkHistory(id)); }
}

const copyOf = (source = new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" })): StoredCopy => storedCopy(source, { origin: ORIGIN, app: "test-1" })!;
const kept = () => localStorage.getItem(TALKS) ?? "";

function open(source: HeldCore, hash: string, wide = true) {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const store = new Store(source, { stored: copyOf() });
  return Object.assign(render(<App store={store} />), { store });
}

async function keptByOneVisit(hash = "#/talk/ag-1", text = SAID, options: ConstructorParameters<typeof SyntheticSource>[0] = { now: NOW }) {
  const first = new HeldCore(options), view = open(first, hash);
  await waitFor(() => expect(view.container.textContent).toContain(text));
  await waitFor(() => expect(kept()).toContain(text));
  await waitFor(() => expect(localStorage.getItem(LISTS)).not.toBeNull());
  await act(async () => cleanup());
  return first;
}

beforeEach(() => localStorage.clear());
afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks(); vi.unstubAllGlobals();
  localStorage.clear();
});

test("opening a chat shows this device's copy at once, says the latest is being fetched, then shows the core's", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), gate = openGate();
  source.gate = gate.promise;
  const view = open(source, "#/talk/ag-1");
  expect(view.container.textContent).toContain(SAID);
  expect(view.getByTestId("talk-copy").textContent).toBe(W.talkCopyFetching);
  expect(view.queryByTestId("talk-loading")).toBeNull();
  const line = [...view.container.querySelectorAll("[data-thread-key]")].at(-1);
  gate.open();
  await waitFor(() => expect(view.queryByTestId("talk-copy")).toBeNull());
  expect(view.container.textContent).toContain(SAID);
  expect(line?.isConnected).toBe(true);
});

test("on a phone the copy opens at its latest message", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene });
  source.gate = openGate().promise;
  vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(1000);
  vi.spyOn(window, "getComputedStyle").mockImplementation((el) => ({ overflowY: el.classList.contains("phone-main") ? "auto" : "visible" }) as CSSStyleDeclaration);
  const view = open(source, "#/talk/ag-1", false);
  expect(view.getByTestId("talk-copy")).toBeTruthy();
  expect(view.container.querySelector(".phone-main")!.scrollTop).toBe(1000);
});

test("a goal's conversation shows its copy at once, before the goal itself is read", async () => {
  const said = "항목별 설명을 쓰고 있어요", hash = "#/threads/ag-1/G1/talk", { scene } = await keptByOneVisit(hash, said), source = new HeldCore({ scene }), gate = openGate();
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (name: Parameters<typeof read>[0], id?: string) => { if (name === "item") await gate.promise; return read(name, id); }) as typeof source.read);
  source.gate = gate.promise;
  const snapshot = JSON.parse(localStorage.getItem(LISTS)!);
  delete snapshot.routes["item:G1"];
  localStorage.setItem(LISTS, JSON.stringify(snapshot));
  const view = open(source, hash);
  expect(view.container.textContent).toContain(said);
  expect(view.getByTestId("talk-copy").textContent).toBe(W.talkCopyFetching);
  gate.open();
  await waitFor(() => expect(view.queryByTestId("talk-copy")).toBeNull());
  expect(view.container.textContent).toContain(said);
  expect(view.getByTestId("talk-target")).toBeTruthy();
});

test("without the core the copy stays and says so; a core that answers with a failure takes it away", async () => {
  const { scene } = await keptByOneVisit(), away = new HeldCore({ scene, live: "down" });
  away.fails = "offline";
  const view = open(away, "#/talk/ag-1");
  await waitFor(() => expect(view.getByTestId("talk-copy").textContent).toBe(W.talkCopyOnly));
  expect(view.container.textContent).toContain(SAID);
  expect(kept()).toContain(SAID);
  await act(async () => cleanup());

  const broken = new HeldCore({ scene });
  broken.fails = "error";
  const failed = open(broken, "#/talk/ag-1");
  await waitFor(() => expect(failed.getByTestId("no-turns").textContent).toBe(W.historyFailed));
  expect(failed.container.textContent).not.toContain(SAID);
  expect(kept()).not.toContain(SAID);
});

test("a message forgotten while this device was away leaves the copy when the core is reached, before the chat is read again", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), gate = openGate();
  expect(kept()).toContain(SAID);
  source.gate = gate.promise; source.forgotten = SAID;
  const stop = new Live(new Store(source, { stored: copyOf() })).start();
  await waitFor(() => expect(source.asked).toContain("agent:ag-1"));
  expect(kept()).not.toContain(SAID);
  gate.open();
  await waitFor(() => expect(kept()).toContain("어디까지 왔어요?"));
  expect(kept()).not.toContain(SAID);
  stop();
});

test("a change in an agent's chat drops its copy, and an answer that began before the change is not kept", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  source.gate = gate.promise;
  const early = store.readTalk("agent:ag-1");
  source.gate = null; source.forgotten = SAID;
  store.talksDoubted(["ag-1"]);
  expect(kept()).not.toContain(SAID);
  gate.open();
  const late = await early;
  expect(late.kind === "data" && late.data.messages.some((m) => m.content.includes(SAID))).toBe(true);
  await waitFor(() => expect(kept()).toContain("어디까지 왔어요?"));
  expect(kept()).not.toContain(SAID);
});

test("without the core a goal's conversation keeps its copy, also when the goal itself cannot be read", async () => {
  const said = "항목별 설명을 쓰고 있어요", hash = "#/threads/ag-1/G1/talk", { scene } = await keptByOneVisit(hash, said), away = new HeldCore({ scene, live: "down" });
  away.fails = "offline";
  const read = away.read.bind(away), item = vi.fn();
  vi.spyOn(away, "read").mockImplementation((async (name: Parameters<typeof read>[0], id?: string) => { if (name !== "item") return read(name, id); item(); return { kind: "failed", offline: true, at: NOW }; }) as typeof away.read);
  const snapshot = JSON.parse(localStorage.getItem(LISTS)!);
  delete snapshot.routes["item:G1"];
  localStorage.setItem(LISTS, JSON.stringify(snapshot));
  const view = open(away, hash);
  await waitFor(() => expect(item).toHaveBeenCalled());
  await waitFor(() => expect(view.getByTestId("talk-copy").textContent).toContain(W.talkCopyOnly));
  await waitFor(() => expect(view.store.status("item", "G1")).toBe("failed"));
  expect(view.container.textContent).toContain(said);
  vi.mocked(away.read).mockImplementation(read as typeof away.read);
  away.fails = null;
  await act(async () => view.store.talkChanged(["ag-1"]));
  await waitFor(() => expect(view.getByTestId("talk-target")).toBeTruthy());
});

test("a copy shown without the core goes when the core then answers with a failure in the same window", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene, live: "down" });
  source.fails = "offline";
  const view = open(source, "#/talk/ag-1");
  await waitFor(() => expect(view.getByTestId("talk-copy").textContent).toBe(W.talkCopyOnly));
  source.fails = "error";
  await act(async () => view.store.talkChanged(["ag-1"]));
  await waitFor(() => expect(view.getByTestId("no-turns").textContent).toBe(W.historyFailed));
  expect(view.container.textContent).not.toContain(SAID);
});

test("another agent's news neither loses nor repeats a conversation that is being read again", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  source.gate = gate.promise;
  store.talksDoubted();
  await waitFor(() => expect(source.asked).toEqual(["agent:ag-1"]));
  store.talksDoubted(["ag-2"]);
  gate.open();
  await waitFor(() => expect(kept()).toContain(SAID));
  expect(source.asked).toEqual(["agent:ag-1"]);
});

test("news about the conversation itself while it is being read again reads it once more", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  source.gate = gate.promise;
  store.talksDoubted();
  await waitFor(() => expect(source.asked).toEqual(["agent:ag-1"]));
  source.gate = null; source.forgotten = SAID;
  store.talksDoubted(["ag-1"]);
  gate.open();
  await waitFor(() => expect(kept()).toContain("어디까지 왔어요?"));
  expect(kept()).not.toContain(SAID);
  expect(source.asked).toEqual(["agent:ag-1", "agent:ag-1"]);
});

test("while a reply runs its conversation is written once, not at every read", async () => {
  const source = new HeldCore({ now: NOW }), store = new Store(source, { stored: copyOf() }), set = vi.spyOn(Storage.prototype, "setItem");
  source.running = true;
  for (let i = 0; i < 3; i += 1) await store.readTalk("agent:ag-1");
  expect(set.mock.calls.filter(([key]) => key === TALKS)).toHaveLength(1);
  source.running = false;
  await store.readTalk("agent:ag-1");
  expect(set.mock.calls.filter(([key]) => key === TALKS)).toHaveLength(2);
});

test("a reread that fails with the old connection starts again when the core has been reached since", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  source.gate = gate.promise; source.fails = "offline";
  store.talksDoubted();
  await waitFor(() => expect(source.asked).toHaveLength(1));
  source.gate = null; source.fails = null;
  store.talksDoubted();
  gate.open();
  await waitFor(() => expect(kept()).toContain(SAID));
  expect(source.asked).toHaveLength(2);
});

test("a chat left between two contacts is read again when its own read fails with the old connection", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  store.talksDoubted();
  source.gate = gate.promise; source.fails = "offline";
  const own = store.readTalk("agent:ag-1");
  await new Promise((done) => setTimeout(done));
  expect(source.asked).toHaveLength(1);
  source.gate = null; source.fails = null;
  store.talksDoubted();
  gate.open();
  await own;
  await waitFor(() => expect(kept()).toContain(SAID));
});

test("a screen's read settles a due conversation only when it began after the news", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), hung = openGate();
  source.gate = hung.promise;
  const before = store.readTalk("agent:ag-1");
  source.gate = null;
  store.talksDoubted();
  await waitFor(() => expect(kept()).toContain(SAID));
  expect(source.asked).toHaveLength(2);
  store.talksDoubted();
  await store.readTalk("agent:ag-1");
  expect(kept()).toContain(SAID);
  expect(source.asked).toHaveLength(3);
  hung.open();
  await before;
});

test("a copy dropped for room is kept again while its reply runs", async () => {
  const source = new HeldCore({ now: NOW }), store = new Store(source, { stored: copyOf() });
  source.running = true;
  await store.readTalk("agent:ag-1");
  localStorage.removeItem(TALKS);
  await store.readTalk("agent:ag-1");
  expect(kept()).toContain(SAID);
});

test.each(["signOut", "credentialRefused"] as const)("after another tab's %s, answers to earlier reads are not kept", async (leave) => {
  let access = true;
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  await store.refresh(); await store.caughtUp("s.1");
  source.gate = gate.promise;
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (name: Parameters<typeof read>[0], id?: string) => { const had = access; await gate.promise; return had ? read(name, id) : { kind: "failed", offline: false, denied: true, at: NOW }; }) as typeof source.read);
  const talk = store.readTalk("agent:ag-1"), lists = store.refresh();
  await waitFor(() => expect(source.read).toHaveBeenCalledWith("agents", undefined));
  new Store(new HeldCore({ scene }), { stored: copyOf() })[leave]();
  access = false; source.fails = "denied";
  const saved = vi.spyOn(Storage.prototype, "setItem");
  gate.open();
  await Promise.all([talk, lists]);
  await waitFor(() => expect(source.asked).toHaveLength(2));
  expect(saved.mock.calls.filter(([key]) => key === TALKS || key === LISTS)).toEqual([]);
  expect([kept(), localStorage.getItem(LISTS)]).toEqual(["", null]);
});

test("after another tab's sign-out, lists asked for before it are not kept, and lists asked for after it are", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  await store.refresh(); await store.caughtUp("s.1");
  await source.answer("T2", { text: "다른 기기에서" });
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (name: Parameters<typeof read>[0], id?: string) => { await gate.promise; return read(name, id); }) as typeof source.read);
  const lists = store.refresh();
  await waitFor(() => expect(source.read).toHaveBeenCalledWith("agents", undefined));
  new Store(new HeldCore({ scene }), { stored: copyOf() }).signOut();
  gate.open();
  await lists;
  expect(localStorage.getItem(LISTS)).toBeNull();
  // One answer after the sign-out does not bring back the lists read before it.
  await store.invalidate([["agents"]]); await store.caughtUp("s.2");
  expect(localStorage.getItem(LISTS)).toBeNull();
  await store.refresh();
  expect(localStorage.getItem(LISTS)).not.toBeNull();
  // The same lists are written again once another tab has emptied the storage.
  new Store(new HeldCore({ scene }), { stored: copyOf() }).signOut();
  await store.refresh();
  expect(localStorage.getItem(LISTS)).not.toBeNull();
});

test("a message to a goal, sent while the copy shows, stands after the copy's last message", async () => {
  const options = { now: NOW, todoList: true }, { scene } = await keptByOneVisit("#/talk/ag-1", SAID, options), source = new HeldCore({ scene, todoList: true });
  source.gate = openGate().promise;
  vi.spyOn(source, "talk").mockReturnValue(new Promise(() => undefined));
  const view = open(source, "#/talk/ag-1");
  fireEvent.click(await view.findByRole("button", { name: "릴리스 노트 정리 인용" }));
  sendTalk(view.getByTestId("agent-talk"), "맨 위에 올려 주세요");
  await waitFor(() => expect(source.talk).toHaveBeenCalled());
  expect(view.getByTestId("talk-copy")).toBeTruthy();
  const text = view.getByTestId("agent-talk").textContent!;
  expect(text.indexOf("맨 위에 올려 주세요")).toBeGreaterThan(text.indexOf(SAID));
});

test("a message sent while the copy shows is drawn once when the read already under way answers with it", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), gate = openGate(), read = source.agentTalkHistory.bind(source), words = "번역도 붙여 주세요";
  vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => { await gate.promise; return read(agent); });
  vi.spyOn(source, "agentTalk").mockImplementation((agent, body) => {
    source.agentTalks.get(agent)!.push({ id: sentMessageId(agent, body.id!), role: "user", content: words, text: words, timestamp: NOW });
    return new Promise(() => undefined);
  });
  const view = open(source, "#/talk/ag-1"), mine = () => view.getAllByTestId("talk-mine").filter((each) => each.textContent!.includes(words));
  sendTalk(view.getByTestId("agent-talk"), words);
  await waitFor(() => expect(source.agentTalk).toHaveBeenCalled());
  expect(view.getByTestId("talk-copy")).toBeTruthy();
  expect(mine()).toHaveLength(1);
  gate.open();
  await waitFor(() => expect(view.queryByTestId("talk-copy")).toBeNull());
  expect(mine()).toHaveLength(1);
});

test("a conversation refused for its token clears everything this device kept", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() });
  source.fails = "denied";
  await store.readTalk("agent:ag-1");
  expect([kept(), localStorage.getItem(LISTS)]).toEqual(["", null]);
});

test.each(["signOut", "credentialRefused"] as const)("%s clears the conversations and the lists, and a late answer brings neither back", async (leave) => {
  let access = true;
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  await store.refresh(); await store.caughtUp("s.1");
  await waitFor(() => expect(kept()).toContain(SAID));
  source.gate = gate.promise;
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (name: Parameters<typeof read>[0], id?: string) => { const had = access; await gate.promise; return had ? read(name, id) : { kind: "failed", offline: false, denied: true, at: NOW }; }) as typeof source.read);
  const late = Promise.all([store.readTalk("agent:ag-1"), store.refresh()]);
  await waitFor(() => expect(source.read).toHaveBeenCalledWith("agents", undefined));
  store[leave](); access = false;
  expect([kept(), localStorage.getItem(LISTS)]).toEqual(["", null]);
  gate.open();
  await late;
  expect([kept(), localStorage.getItem(LISTS)]).toEqual(["", null]);
  access = true; store.replaceToken();
  await store.refresh();
  await store.readTalk("agent:ag-1");
  expect(kept()).toContain(SAID);
  expect(localStorage.getItem(LISTS)).not.toBeNull();
});

test("one person's conversations are never the next person's, and the first one's page neither writes nor clears theirs", () => {
  const page = (token: string) => { const source = new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch }); source.signInAs(token); return { source, copy: copyOf(source) }; };
  const talk = (content: string) => ({ "agent:ag-1": storedTalk({ agent: "ag-1", session_id: "s", messages: [{ id: "m1", role: "assistant", content, timestamp: 1 }] } as AgentTalkHistory, NOW) });
  writeToken("token-a");
  const first = page("token-a");
  first.copy.saveTalks(talk("of the first"));
  expect(page("token-a").copy.loadTalks()).toEqual(talk("of the first"));

  writeToken("token-b");
  const next = page("token-b");
  expect(next.copy.loadTalks()).toEqual({});
  next.copy.saveTalks(talk("of the next"));
  next.copy.save({ cursor: "s.1", owner: null, routes: {} });
  expect(first.copy.loadTalks()).toEqual({});
  first.copy.saveTalks(talk("of the first"));
  new Store(first.source, { stored: first.copy }).signOut();
  expect(next.copy.loadTalks()).toEqual(talk("of the next"));
  expect(next.copy.load()?.cursor).toBe("s.1");
  next.copy.clear();
  expect([kept(), localStorage.getItem(LISTS)]).toEqual(["", null]);
});

test("the button that forgets this device clears what it kept", async () => {
  await keptByOneVisit();
  localStorage.setItem(TOKEN_KEY, "token-a");
  setWide(true);
  window.history.replaceState(null, "", "/app/#/settings/devices");
  const source = new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch });
  const view = render(<App store={new Store(source, { stored: copyOf(source) })} />);
  fireEvent.click(await view.findByText(W.forgetDevice));
  await view.findByTestId("token-entry");
  expect([kept(), localStorage.getItem(LISTS), localStorage.getItem(TOKEN_KEY)]).toEqual(["", null, null]);
});

test("a long chat keeps its newest messages under the keys of the full history, and the lists win over chats for room", () => {
  const messages = Array.from({ length: STORED_TALK_MESSAGES + 5 }, (_, i) => ({ id: `m${i}`, role: i % 2 ? "assistant" : "user", content: `말 ${i}`, timestamp: i })) as AgentTalkHistory["messages"];
  const history: AgentTalkHistory = { agent: "ag-1", session_id: "s", messages }, talk = storedTalk(history, NOW);
  expect(talk.history.messages).toHaveLength(STORED_TALK_MESSAGES);
  expect(keptLines(talk.history, talk.skipped)).toEqual(keptLines(history).slice(5));

  const copy = copyOf(), set = Storage.prototype.setItem;
  copy.saveTalks({ "agent:ag-1": talk });
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
    if (key === LISTS && this.getItem(TALKS)) throw new DOMException("full", "QuotaExceededError");
    set.call(this, key, value);
  });
  copy.save({ cursor: "s.1", owner: null, routes: {} });
  expect(copy.load()?.cursor).toBe("s.1");
  expect(copy.loadTalks()).toEqual({});
});

test("kept conversations stay with the sign-in they were read under", () => {
  const pageOf = (token: string) => {
    const source = new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch });
    source.signInAs(token);
    return copyOf(source);
  };
  const talks = (text: string): StoredTalks => ({ "agent:ag-1": storedTalk({ agent: "ag-1", session_id: "s1", messages: [{ id: "m1", role: "assistant", content: text, timestamp: NOW }] }, NOW) });
  writeToken("token-a");
  const first = pageOf("token-a");
  first.saveTalks(talks("from the first person"));
  expect(JSON.stringify(first.loadTalks())).toContain("from the first person");
  const left = kept();
  writeToken("token-b");
  const second = pageOf("token-b");
  expect(second.loadTalks()).toEqual({});
  expect(kept()).toBe("");
  second.saveTalks(talks("from the second person"));
  first.saveTalks(talks("late words of the first person"));
  expect(first.loadTalks()).toEqual({});
  expect(JSON.stringify(second.loadTalks())).toContain("from the second person");
  localStorage.setItem(TALKS, left);
  expect(second.loadTalks()).toEqual({});
});
