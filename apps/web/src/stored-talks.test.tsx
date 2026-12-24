import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { AgentTalkHistory } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import { Live } from "../../client/src/data/live";
import type { ReadResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { STORED_TALK_MESSAGES, storedCopy, storedKey, storedTalk, storedTalksKey, type StoredCopy } from "../../client/src/data/stored";
import { TOKEN_KEY } from "../../client/src/data/token";
import { W } from "../../client/src/words";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { keptLines } from "./screens/talk";
import { openGate, setWide, settle } from "./test/helpers";

const ORIGIN = "https://hub.test", TALKS = storedTalksKey(ORIGIN, false), LISTS = storedKey(ORIGIN, false);
const SAID = "변경 목록을 모으는 중이에요", NOW = Math.floor(Date.now() / 1000);
type Read = ReadResult<AgentTalkHistory>;

class HeldCore extends SyntheticSource {
  gate: Promise<void> | null = null; forgotten: string | null = null; fails: "offline" | "error" | null = null; asked: string[] = [];
  private async held(address: string, read: Promise<Read>): Promise<Read> {
    const { gate, forgotten, fails } = this;
    this.asked.push(address);
    const result = await read;
    await gate;
    if (fails) return { kind: "failed", offline: fails === "offline", at: NOW };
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
  const said = "항목별 설명을 쓰고 있어요", hash = "#/threads/ag-1/G1", { scene } = await keptByOneVisit(hash, said), source = new HeldCore({ scene }), gate = openGate();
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
  await waitFor(() => expect(kept()).toContain("어디까지 왔어요?"));
  gate.open();
  const late = await early;
  expect(late.kind === "data" && late.data.messages.some((m) => m.content.includes(SAID))).toBe(true);
  await settle();
  expect(kept()).not.toContain(SAID);
});

test("signing out clears the conversations and the lists, and a late answer brings neither back", async () => {
  const { scene } = await keptByOneVisit(), source = new HeldCore({ scene }), store = new Store(source, { stored: copyOf() }), gate = openGate();
  const stop = new Live(store).start();
  await waitFor(() => expect(kept()).toContain(SAID));
  source.gate = gate.promise;
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (name: Parameters<typeof read>[0], id?: string) => { await gate.promise; return read(name, id); }) as typeof source.read);
  const late = Promise.all([store.readTalk("agent:ag-1"), store.refresh()]);
  store.signOut();
  expect([kept(), localStorage.getItem(LISTS)]).toEqual(["", null]);
  gate.open();
  await late;
  expect([kept(), localStorage.getItem(LISTS)]).toEqual(["", null]);
  store.replaceToken();
  await store.refresh();
  await store.readTalk("agent:ag-1");
  expect(kept()).toContain(SAID);
  expect(localStorage.getItem(LISTS)).not.toBeNull();
  stop();
});

test("the button that forgets this device clears what it kept", async () => {
  await keptByOneVisit();
  localStorage.setItem(TOKEN_KEY, "token-a");
  setWide(true);
  window.history.replaceState(null, "", "/app/#/settings/devices");
  const source = new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" });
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
