import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { forgetToken, readToken, TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { VIEW_WORD, W } from "../../client/src/words";
import { App } from "./app";
import { Boot } from "./boot";
import { SyntheticSource } from "./data/synthetic-source";
import { clearKeptDrafts, reloadKeepingDrafts, restoreDrafts, type KeptDrafts } from "./kept-drafts";
import { PairEntry } from "./pair-entry";
import { bindPairLink, setPairCode } from "./pair-link";
import { browserPushHost, type OpenRequest } from "./push";
import { href, navigate, relatedHref } from "./router";
import { DeskVersions } from "./screens/desk-versions";
import { keptGoalDrafts } from "./screens/goal-thread";
import { keptChats } from "./screens/talk";
import { openApp, openGate, openLink, setWide, settle } from "./test/helpers";
import { TokenEntry } from "./token-entry";
import { Ctx, type AppContext } from "./ui/parts";
import { SettingsEdits } from "./ui/settings-edits";
import { talkTarget } from "./ui/talk-target";
import { AudioTake } from "./views/view-audio";

afterEach(async () => { await act(async () => cleanup()); setPairCode(null); localStorage.clear(); sessionStorage.clear(); vi.unstubAllGlobals(); });

const CHAT = "대화에 쓰던 글", GOAL = "목표에 쓰던 글", NONE = { pictures: [], references: [], pasted: [] };

/** Only the real client signs in; what it reads comes from the synthetic scene. */
function signedIn(core: SyntheticSource): HttpSource {
  return new Proxy(new HttpSource("web"), { get: (http, key) => {
    const from = key in core ? core : http, value: unknown = Reflect.get(from, key);
    return typeof value === "function" ? value.bind(from) : value;
  } });
}

async function enter(token: string) {
  fireEvent.input(await screen.findByLabelText(W.appToken), { target: { value: token } });
  fireEvent.click(screen.getByRole("button", { name: W.enter }));
}
async function enterInAnotherWindow(token: string) {
  render(<TokenEntry store={new Store(new HttpSource("web"))} onKept={() => {}} />);
  await enter(token);
  cleanup();
}

async function startAgain(meanwhile: (core: SyntheticSource) => unknown) {
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const core = new SyntheticSource(), goal = core.scene.rows.find((row) => row.id === "G1")!;
  const drafts: KeptDrafts = {
    format: 1, account: "account-a",
    chats: [{ agent: "ag-1", target: null, refusal: null, unsent: [], goalSends: [], draft: { text: CHAT, attached: NONE, afterThis: false, prior: null, quote: null } }],
    goals: [{ key: JSON.stringify(["ag-1", "G1", goal.conversation_id]), text: GOAL, attached: NONE, sends: [], error: undefined }],
  };
  await meanwhile(core);
  setWide(true);
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  render(<Boot source={() => signedIn(core)} label={null} drafts={drafts} />);
}

async function fields() {
  const field = async () => (await screen.findByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement).value;
  const chat = await field();
  await act(async () => navigate({ name: "thread", agent: "ag-1", id: "G1" }));
  await screen.findByTestId("goal-thread");
  return [chat, await field()];
}

test("the account that wrote the kept drafts gets them back", async () => {
  await startAgain(() => enterInAnotherWindow("token-a"));
  expect(await fields()).toEqual([CHAT, GOAL]);
});

test("kept drafts are not restored once another account signed in from another window", async () => {
  await startAgain(() => enterInAnotherWindow("token-b"));
  expect(await fields()).toEqual(["", ""]);
});

test.each([["another account's token", "token-b", 0], ["the same token", "token-a", 1]])("a chat restored for a sign-in the core then refuses, once %s is entered", async (_, token, left) => {
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const store = new Store(new HttpSource("web"));
  restoreDrafts(store, { format: 1, account: "account-a", goals: [], chats: [{ agent: "ag-1", target: { kind: "goal", id: "G1" }, refusal: null, unsent: [], goalSends: [], draft: { text: CHAT, attached: NONE, afterThis: false, prior: null, quote: null } }] });
  expect(keptChats(store)).toHaveLength(1);
  render(<TokenEntry store={store} onKept={() => {}} />);
  await enter(token);
  expect(keptChats(store)).toHaveLength(left);
});

test("chat and goal drafts restored for a refused sign-in are gone once another account's token is entered", async () => {
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  setWide(true);
  const store = new Store(new HttpSource("web", { fetch: async () => new Response(null, { status: 401 }) }));
  restoreDrafts(store, {
    format: 1, account: "account-a",
    chats: [{ agent: "ag-1", target: { kind: "goal", id: "G1" }, refusal: null, unsent: [], goalSends: [], draft: { text: CHAT, attached: NONE, afterThis: false, prior: null, quote: null } }],
    goals: [{ key: JSON.stringify(["ag-1", "G1", "c1"]), text: GOAL, attached: NONE, sends: [], error: undefined }],
  });
  const left = () => [keptChats(store).length, keptGoalDrafts(store).length, talkTarget(store, "ag-1")?.id];
  expect(left()).toEqual([1, 1, "G1"]);
  store.credentialRefused();
  render(<App store={store} />);
  await enter("token-b");
  await waitFor(() => expect(left()).toEqual([0, 0, undefined]));
});

// What is stored names the sign-in the page started with, and nothing is written once another account's token is stored.
test.each([["another account", "token-b", []], ["the same account", "token-a", ["account-a"]]])("a language change after %s signed in in another window writes drafts under the names %j", async (_, token, names) => {
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const saved: string[] = [], opening = { result: { close() {}, transaction: () => change }, onsuccess: () => {} };
  const change = { error: new DOMException("full", "QuotaExceededError"), onabort: () => {}, objectStore: () => ({ put: (drafts: string) => { saved.push(drafts); queueMicrotask(() => change.onabort()); }, delete: () => { queueMicrotask(() => change.onabort()); } }) };
  vi.stubGlobal("indexedDB", { open: () => { queueMicrotask(() => opening.onsuccess()); return opening; } });
  const error = vi.spyOn(console, "error").mockImplementation(() => {});
  setWide(true);
  window.history.replaceState(null, "", "/app/#/settings/language");
  render(<App store={new Store(signedIn(new SyntheticSource()))} />);
  const english = await screen.findByRole("radio", { name: "English" });
  // The other window stores its token without this page hearing of it.
  writeToken(token);
  fireEvent.click(english);
  await screen.findByText(W.updateFailed);
  expect(saved.map((drafts) => (JSON.parse(drafts) as KeptDrafts).account)).toEqual(names);
  error.mockRestore();
});

test("kept drafts are not restored for the account that signs in on the token screen", async () => {
  await startAgain(() => forgetToken());
  await enter("token-b");
  await waitFor(() => expect(screen.queryByTestId("token-entry")).toBeNull());
  expect(await fields()).toEqual(["", ""]);
});

/** A window that holds a chat of account a, and the screen of a QR whose token is another account's. */
function pairOver(onKept: (store: Store) => void) {
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const source = new HttpSource("web"), store = new Store(source);
  vi.spyOn(source, "pair").mockResolvedValue({ ok: true, data: { token: "token-b", id: "00000000-0000-4000-8000-000000000001", name: "b" } });
  restoreDrafts(store, { format: 1, account: "account-a", goals: [], chats: [{ agent: "ag-1", target: null, refusal: null, unsent: [], goalSends: [], draft: { text: CHAT, attached: NONE, afterThis: false, prior: null, quote: null } }] });
  expect(keptChats(store)).toHaveLength(1);
  render(<PairEntry store={store} code="CODE" connected={() => null} onKept={() => onKept(store)} onLeave={() => {}} />);
  return store;
}

test("a paired token leaves neither the chats nor the kept drafts of the account before it", async () => {
  const found: unknown[] = [];
  pairOver((store) => found.push(readToken(), keptChats(store).length, localStorage.getItem("lina-app:drafts-account")));
  await waitFor(() => expect(found).toEqual(["token-b", 0, null]));
});

test("a paired token that cannot be stored leaves the chats of the sign-in that stays", async () => {
  const set = Storage.prototype.setItem;
  const full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) { if (key === TOKEN_KEY && value === "token-b") throw new DOMException("full", "QuotaExceededError"); set.call(this, key, value); });
  const store = pairOver(() => {});
  expect((await screen.findByRole("alert")).textContent).toBe(W.appTokenUnkept);
  full.mockRestore();
  expect([readToken(), keptChats(store).length]).toEqual(["token-a", 1]);
});

test("the place in an open audio take is no unsaved text, at its start or later", async () => {
  // This page has no database for drafts, so a reload that nothing holds stops there and is reported.
  vi.spyOn(console, "error").mockImplementation(() => {});
  const store = new Store(new SyntheticSource()), { container } = render(<AudioTake content="https://core.example/take.wav" name="Take" about={null} />);
  const edits = new SettingsEdits(store, { note() {} }, () => {});
  const place = screen.getByRole("slider") as HTMLInputElement, audio = container.querySelector("audio")!;
  expect(place.value).toBe("0");
  expect(await reloadKeepingDrafts(store, null, edits)).toBe("failed");
  Object.defineProperties(audio, { duration: { value: 90 }, currentTime: { value: 30, writable: true } });
  fireEvent(audio, new Event("timeupdate"));
  await waitFor(() => expect(place.value).toBe("30"));
  expect(await reloadKeepingDrafts(store, null, edits)).toBe("failed");
});

test("a new version of a Desk file holds the reload until the core answered", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const answer = openGate(), changed = vi.fn(), puts: unknown[] = [];
  const store = new Store(new HttpSource("web", { fetch: async (url, init) => {
    if (String(url) === "/api/lina/large-files") return Response.json({ pointer_threshold: 8 * 1024 * 1024 });
    if (init?.method !== "PUT") return Response.json({ versions: [] });
    puts.push(init.body);
    await answer.promise;
    return Response.json({ commit: "new" });
  } }));
  writeToken("token-a");
  const edits = new SettingsEdits(store, { note() {} }, () => {}), blob = new Blob(["old"]), upload = new File(["new"], "take.bin");
  render(<Ctx.Provider value={{ store } as unknown as AppContext}><DeskVersions repo="inbox" path="take.bin" file={{ ok: true, kind: "bytes", blob, size: blob.size, etag: '"old"' }} onChanged={changed} /></Ctx.Provider>);
  fireEvent.change(screen.getByLabelText("새 버전 올리기"), { target: { files: [upload] } });
  fireEvent.click(screen.getByRole("button", { name: W.save }));
  await waitFor(() => expect(puts).toEqual([upload]));
  expect(await reloadKeepingDrafts(store, "token-a", edits)).toBe("busy");
  answer.open();
  await waitFor(() => expect(changed).toHaveBeenCalledOnce());
  expect(await reloadKeepingDrafts(store, "token-a", edits)).toBe("failed");
});

test("access given from a view holds the reload until the core answered", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const answer = openGate(), source = new SyntheticSource(), allow = source.allowAccess;
  const asked = vi.spyOn(source, "allowAccess").mockImplementation(async (...request) => { await answer.promise; return allow(...request); });
  const { store } = await openApp("#/views/view_3f9a1c20b7de", { source });
  const edits = new SettingsEdits(store, { note() {} }, () => {}), panel = await screen.findByTestId("view-sharing");
  fireEvent.click(within(panel).getByText(VIEW_WORD.share));
  await waitFor(() => expect(within(panel).getAllByTestId("share-now").some((now) => now.textContent === VIEW_WORD.unchecked)).toBe(false));
  fireEvent.click(within(within(panel).getAllByTestId("share-file")[0]).getByRole("checkbox"));
  fireEvent.click(within(panel).getByRole("button", { name: VIEW_WORD.allowRead }));
  await waitFor(() => expect(asked).toHaveBeenCalledOnce());
  expect(await reloadKeepingDrafts(store, null, edits)).toBe("busy");
  await act(async () => answer.open());
  await within(panel).findByTestId("share-summary");
  expect(await reloadKeepingDrafts(store, null, edits)).toBe("failed");
});

test.each([["whose sign-in stands is written", false, 1], ["that another window's sign-out overtakes writes none of the words", true, 0]] as const)("a save for the reload %s", async (_, leaves, written) => {
  const saved: string[] = [], opened: (() => void)[] = [];
  const drafts = { put: (text: string) => { saved.push(text); return {}; }, delete: () => ({}), clear: () => ({}) };
  const database = { close() {}, transaction: () => {
    const change = { objectStore: () => drafts, oncomplete: () => {} };
    queueMicrotask(() => change.oncomplete());
    return change;
  } };
  vi.stubGlobal("IDBKeyRange", { upperBound: (key: string) => key });
  vi.stubGlobal("indexedDB", { open: () => {
    const opening = { result: database, onsuccess: () => {} };
    opened.push(() => opening.onsuccess());
    return opening;
  } });
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const store = new Store(new HttpSource("web"));
  restoreDrafts(store, { format: 1, account: "account-a", goals: [], chats: [{ agent: "ag-1", target: null, refusal: null, unsent: [], goalSends: [], draft: { text: CHAT, attached: NONE, afterThis: false, prior: null, quote: null } }] });
  const save = reloadKeepingDrafts(store, "token-a", new SettingsEdits(store, { note() {} }, () => {}));
  if (leaves) { forgetToken(); void clearKeptDrafts(); }
  // Holds the page after this save, so that the test does not reload.
  store.writing = 1;
  for (const open of opened.splice(0)) open();
  await waitFor(() => expect(opened.length).toBeGreaterThan(0));
  for (const open of opened.splice(0)) open();
  expect(await save).toBe("busy");
  expect(saved.filter((text) => text.includes(CHAT))).toHaveLength(written);
});

test("a save that begins between the two steps of another sign-in is not the next person's", async () => {
  const rows = new Map<string, string>(), opens: (() => void)[] = [], answer = (result?: unknown) => ({ result });
  const all = { put: (text: string, key: string) => answer(void rows.set(key, text)), get: (key: string) => answer(rows.get(key)), delete: (key: string) => answer(void rows.delete(key)), clear: () => answer(rows.clear()) };
  vi.stubGlobal("IDBKeyRange", { upperBound: (key: string) => key });
  vi.stubGlobal("indexedDB", { open: () => {
    const opening = { result: { close() {}, transaction: () => { const change = { objectStore: () => all, oncomplete: () => {} }; queueMicrotask(() => change.oncomplete()); return change; } }, onsuccess: () => {} };
    opens.push(() => opening.onsuccess());
    return opening;
  } });
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const source = new HttpSource("web"), store = new Store(source);
  source.signInAs("token-a");
  restoreDrafts(store, { format: 1, account: "account-a", goals: [], chats: [{ agent: "ag-1", target: null, refusal: null, unsent: [], goalSends: [], draft: { text: CHAT, attached: NONE, afterThis: false, prior: null, quote: null } }] });
  void clearKeptDrafts();                      // window 2: the name goes
  void reloadKeepingDrafts(store, "token-a", new SettingsEdits(store, { note() {} }, () => {}));  // window 1: a save begins
  writeToken("token-b");                       // window 2: the token is stored
  for (let go = opens.shift(); go; go = opens.shift()) { go(); await act(settle); }
  expect([...rows.values()].join()).not.toContain(CHAT);
});

/** Holds the clearing of the kept drafts until the returned function is called. */
function heldClearing(): () => void {
  let answer = () => {};
  const change = { objectStore: () => ({ delete: () => ({}) }), oncomplete: () => {} };
  vi.stubGlobal("IDBKeyRange", { upperBound: (key: string) => key });
  vi.stubGlobal("indexedDB", { open: () => {
    const opening = { result: { close() {}, transaction: () => { queueMicrotask(() => change.oncomplete()); return change; } }, onsuccess: () => {} };
    answer = () => opening.onsuccess();
    return opening;
  } });
  return () => answer();
}

test("a paired token asks about the sign-in another window stored while the older drafts were cleared", async () => {
  const answer = heldClearing(), source = new HttpSource("web"), onKept = vi.fn();
  const pair = vi.spyOn(source, "pair").mockResolvedValue({ ok: true, data: { token: "token-b", id: "00000000-0000-4000-8000-000000000001", name: "b" } });
  render(<PairEntry store={new Store(source)} code="CODE" connected={() => readToken()} onKept={onKept} onLeave={() => {}} />);
  await act(settle);
  expect(readToken()).toBe("token-b");
  writeToken("token-c");
  await act(async () => { answer(); await settle(); });
  expect(await screen.findByTestId("pair-replace")).toBeTruthy();
  expect([readToken(), onKept.mock.calls.length, pair.mock.calls.length]).toEqual(["token-c", 0, 1]);
});

test.each([[null], ["token-a"]])("a QR opened while the one before it is still signing in stays, and leaving it goes on with that sign-in (before: %s)", async (former) => {
  if (former) writeToken(former);
  const answer = heldClearing(), core = new SyntheticSource(), restart = vi.fn();
  vi.spyOn(core, "pair").mockImplementation(async (code) => ({ ok: true, data: { token: `token-of-${code}`, id: "00000000-0000-4000-8000-000000000001", name: "b" } }));
  render(<App store={new Store(signedIn(core))} restart={restart} />);
  await act(async () => setPairCode("FIRST"));
  if (former) fireEvent.click(screen.getByTestId("pair-replace"));
  await act(settle);
  expect(readToken()).toBe("token-of-FIRST");
  // The token stands, so leaving could no longer keep it out.
  expect(screen.queryByTestId("pair-leave")).toBeNull();
  await act(async () => setPairCode("SECOND"));
  await act(async () => { answer(); await settle(); });
  expect(screen.getByTestId("pair-replace")).toBeTruthy();
  expect(restart).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId("pair-leave"));
  await act(settle);
  // Where the app starts again, the screen stands until the new page does.
  expect([screen.queryByTestId("pair-entry") !== null, readToken(), restart.mock.calls.length]).toEqual([former !== null, "token-of-FIRST", former ? 1 : 0]);
});

test("a QR opened while a typed token is still signing in stays, and leaving it goes on with that sign-in", async () => {
  writeToken("token-a");
  const answer = heldClearing(), restart = vi.fn();
  render(<App store={new Store(signedIn(new SyntheticSource()))} restart={restart} />);
  await act(async () => { localStorage.removeItem("lina-app:token"); window.dispatchEvent(new StorageEvent("storage", { key: "lina-app:token" })); });
  await enter("token-b");
  await act(async () => setPairCode("SECOND"));
  await act(async () => { answer(); await settle(); });
  expect(screen.getByTestId("pair-replace")).toBeTruthy();
  expect(restart).not.toHaveBeenCalled();
  fireEvent.click(screen.getByTestId("pair-leave"));
  await act(settle);
  expect([readToken(), restart.mock.calls.length]).toEqual(["token-b", 1]);
});

test("a QR opened after the former person's paths were forgotten leaves its code in no address", async () => {
  writeToken("token-a");
  const answer = heldClearing(), core = new SyntheticSource(), unbind = bindPairLink();
  vi.spyOn(core, "pair").mockImplementation(async (code) => ({ ok: true, data: { token: `token-of-${code}`, id: "00000000-0000-4000-8000-000000000001", name: "b" } }));
  const scan = (code: string) => act(async () => { const heard = new Promise((done) => window.addEventListener("hashchange", done, { once: true })); window.location.hash = `#pair=${code}`; await heard; });
  render(<App store={new Store(signedIn(core))} restart={() => {}} />);
  await scan("FIRST");
  fireEvent.click(screen.getByTestId("pair-replace"));
  await act(settle);
  expect(readToken()).toBe("token-of-FIRST");
  await scan("SECOND");
  expect(window.location.href).not.toContain("SECOND");
  await act(async () => { answer(); await settle(); });
  unbind();
});

test("a window that another one signed out keeps no path of the former person for the next one", async () => {
  writeToken("token-a");
  window.history.replaceState(null, "", "/app/#/desk?file=former");
  const paths = () => sessionStorage.getItem("lina-app:paths") ?? "", left: string[] = [];
  render(<App store={new Store(signedIn(new SyntheticSource()))} restart={() => left.push(paths())} />);
  await act(settle);
  expect(paths()).toContain("former");
  await act(async () => { localStorage.removeItem("lina-app:token"); window.dispatchEvent(new StorageEvent("storage", { key: "lina-app:token" })); });
  await enter("token-b");
  await waitFor(() => expect(left).toHaveLength(1));
  expect(left[0]).not.toContain("former");
});

test("another person's token takes the pins of the one before off the device, and the same token keeps them", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const pins = ["lina-app:desk-pins", "lina-app:tool-pins"], left = () => pins.map((key) => localStorage.getItem(key));
  writeToken("token-a");
  for (const key of pins) localStorage.setItem(key, '["one"]');
  const onKept = vi.fn();
  render(<TokenEntry store={new Store(new HttpSource("web"))} onKept={onKept} />);
  await enter("token-a");
  await waitFor(() => expect(onKept).toHaveBeenCalledTimes(1));
  expect(left()).toEqual(['["one"]', '["one"]']);
  await enter("token-b");
  await waitFor(() => expect(onKept).toHaveBeenCalledTimes(2));
  expect(left()).toEqual([null, null]);
});

test.each([["stays the one stored", "token-b", 1], ["is replaced by another window's", "token-c", 0]] as const)("a token entered goes on only once the older drafts are cleared, and if it %s", async (_, stored, times) => {
  const answer = heldClearing();
  writeToken("token-a");
  const onKept = vi.fn();
  render(<TokenEntry store={new Store(new HttpSource("web"))} onKept={onKept} />);
  await enter("token-b");
  await enter("token-b");
  await settle();
  expect(onKept).not.toHaveBeenCalled();
  writeToken(stored);
  answer();
  await settle();
  expect(onKept).toHaveBeenCalledTimes(times);
});

test("a save that ends between the two steps of another sign-in is not the next person's", async () => {
  const rows = new Map<string, string>(), opens: (() => void)[] = [], answer = () => ({ result: undefined });
  const all = { put: (text: string, key: string) => (rows.set(key, text), answer()), clear: () => (rows.clear(), answer()),
    delete: (key: string | { upper: string }) => { for (const each of [...rows.keys()]) if (typeof key === "string" ? each === key : each <= key.upper) rows.delete(each); return answer(); } };
  vi.stubGlobal("IDBKeyRange", { upperBound: (upper: string) => ({ upper }) });
  vi.stubGlobal("indexedDB", { open: () => {
    const opening = { result: { close() {}, transaction: () => { const change = { objectStore: () => all, oncomplete: () => {} }; queueMicrotask(() => change.oncomplete()); return change; } }, onsuccess: () => {} };
    opens.push(() => opening.onsuccess());
    return opening;
  } });
  const now = Date.now(), clock = vi.spyOn(Date, "now").mockReturnValue(now);
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const source = new HttpSource("web"), store = new Store(source), next = new Store(new HttpSource("web"));
  source.signInAs("token-a");
  restoreDrafts(store, { format: 1, account: "account-a", goals: [], chats: [{ agent: "ag-1", target: null, refusal: null, unsent: [], goalSends: [], draft: { text: CHAT, attached: NONE, afterThis: false, prior: null, quote: null } }] });
  // Window 2 signs in as the entry form does; window 1 presses update between its steps.
  forgetToken();
  void clearKeptDrafts();
  clock.mockReturnValue(now + 1);
  void reloadKeepingDrafts(store, "token-a", new SettingsEdits(store, { note() {} }, () => {}));
  opens.splice(1, 1)[0]!();
  await Promise.resolve(); await Promise.resolve();
  writeToken("token-b");
  for (let go = opens.shift(); go; go = opens.shift()) { go(); await act(settle); }
  clock.mockRestore();
  for (const text of rows.values()) restoreDrafts(next, JSON.parse(text));
  expect([rows.size, keptChats(next).length]).toEqual([0, 0]);
});

test("no token stands once the account's name is cleared for another sign-in", async () => {
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const remove = Storage.prototype.removeItem, standing: (string | null)[] = [];
  const spy = vi.spyOn(Storage.prototype, "removeItem").mockImplementation(function (this: Storage, key) {
    if (key === "lina-app:drafts-account") standing.push(localStorage.getItem("lina-app:token"));
    remove.call(this, key);
  });
  render(<TokenEntry store={new Store(new HttpSource("web"))} onKept={() => {}} />);
  await enter("token-b");
  spy.mockRestore();
  expect(standing).toEqual([null]);
});

describe("the addresses a window visited belong to one sign-in", () => {
  const paths = () => sessionStorage.getItem("lina-app:paths") ?? "", left = () => [paths().includes("former"), window.location.hash.includes("former")];
  const restart = vi.fn();
  const start = async () => { restart.mockClear(); render(<App store={new Store(signedIn(new SyntheticSource()))} restart={restart} />); await act(settle); };
  const reload = async () => { await act(async () => cleanup()); await start(); };
  const elsewhere = (token: string | null) => act(async () => {
    if (token === null) forgetToken(); else writeToken(token);
    window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY }));
  });
  async function visit() {
    writeToken("token-a");
    window.history.replaceState(null, "", "/app/#/desk?file=former");
    await start();
    expect(left()).toEqual([true, true]);
  }

  test("the same person keeps them over a reload", async () => {
    await visit();
    await reload();
    expect(left()).toEqual([true, true]);
  });

  test("signed out in another window and reloaded, the next person starts at the root", async () => {
    await visit();
    await elsewhere(null);
    await reload();
    await enter("token-b");
    await waitFor(() => expect(screen.queryByTestId("token-entry")).toBeNull());
    expect(left()).toEqual([false, false]);
  });

  test.each([true, false])("signed in as the next person in another window, it starts at the root after a reload (heard of it: %s)", async (heard) => {
    await visit();
    if (heard) await elsewhere("token-b"); else writeToken("token-b");
    await reload();
    expect(screen.queryByTestId("token-entry")).toBeNull();
    expect(left()).toEqual([false, false]);
  });

  test("without a reload the address in use goes too, and neither the saved paths nor the history entry hold the token", async () => {
    await visit();
    expect(paths() + JSON.stringify(window.history.state)).not.toContain("token-a");
    await elsewhere(null);
    expect(left()).toEqual([false, false]);
  });

  test("another person's token that replaces this one here takes them before the app starts again", async () => {
    writeToken("token-a");
    window.history.replaceState(null, "", "/app/#/desk?file=former");
    const core = new SyntheticSource(), found: boolean[][] = [];
    vi.spyOn(core, "pair").mockResolvedValue({ ok: true, data: { token: "token-b", id: "00000000-0000-4000-8000-000000000001", name: "b" } });
    render(<App store={new Store(signedIn(core))} restart={() => found.push(left())} />);
    await act(settle);
    expect(left()).toEqual([true, true]);
    await act(async () => setPairCode("CODE"));
    fireEvent.click(screen.getByTestId("pair-replace"));
    await waitFor(() => expect(found).toEqual([[false, false]]));
  });

  test("Back does not return to an entry of the former person", async () => {
    await visit();
    await act(async () => navigate("#/desk"));
    writeToken("token-b");
    await reload();
    await act(async () => { const heard = new Promise((done) => window.addEventListener("popstate", done, { once: true })); window.history.back(); await heard; });
    expect(left()).toEqual([false, false]);
  });

  test("an address opened from a link while nobody is signed in opens for the one who signs in, and stays over a reload", async () => {
    await visit();
    await elsewhere(null);
    await act(async () => cleanup());
    window.history.pushState(null, "", "/app/#/desk?file=linked");
    await start();
    await enter("token-b");
    await waitFor(() => expect(screen.queryByTestId("token-entry")).toBeNull());
    await reload();
    expect([...left(), window.location.hash]).toEqual([false, false, "#/desk?file=linked"]);
  });

  test("an address opened on the token screen belongs to the one who then signs in, also after the app starts again", async () => {
    await visit();
    await elsewhere(null);
    await openLink("#/desk?file=linked");
    await enter("token-b");
    await waitFor(() => expect(restart).toHaveBeenCalledOnce());
    await reload();
    expect(window.location.hash).toBe("#/desk?file=linked");
    writeToken("token-c");
    await reload();
    expect([window.location.hash.includes("linked"), paths().includes("linked")]).toEqual([false, false]);
  });

  test("Back does not lead the next person to an address opened before the last sign-in", async () => {
    window.history.replaceState(null, "", "/app/#/desk?file=linked");
    await start();
    await act(async () => navigate("#/desk"));
    await enter("token-b");
    await waitFor(() => expect(screen.queryByTestId("token-entry")).toBeNull());
    writeToken("token-c");
    await reload();
    await act(async () => { const heard = new Promise((done) => window.addEventListener("popstate", done, { once: true })); window.history.back(); await heard; });
    expect([window.location.hash.includes("linked"), paths().includes("linked")]).toEqual([false, false]);
  });

  describe("after a sign-out the app moves nowhere by itself", () => {
    const at = (hash: string) => { writeToken("token-a"); window.history.replaceState(null, "", `/app/${hash}`); };
    const device = href({ name: "setting", page: "device/솔방울" });
    /** A device's page with a change that is answered only when the gate opens. */
    async function changing(wide: boolean, method: "updateNode" | "removeNode") {
      const core = new SyntheticSource(), gate = openGate(), real = core[method].bind(core) as (...args: unknown[]) => Promise<unknown>;
      const write = vi.spyOn(core, method).mockImplementation((async (...args: unknown[]) => { await gate.promise; return real(...args); }) as never);
      setWide(wide);
      at(device);
      render(<App store={new Store(signedIn(core))} restart={restart} />);
      const answer = () => act(async () => { gate.open(); await write.mock.results[0].value; await settle(); });
      return { write, answer };
    }

    test("not when the window narrows with a goal open", async () => {
      let wide = true;
      const heard = new Set<() => void>();
      vi.stubGlobal("matchMedia", (media: string) => ({ get matches() { return wide; }, media, addEventListener: (_: string, listener: () => void) => heard.add(listener), removeEventListener: (_: string, listener: () => void) => heard.delete(listener) }));
      at(relatedHref("G1"));
      await start();
      expect(paths()).toContain("G1");
      await elsewhere(null);
      expect(window.location.hash).toBe("#/talk");
      await act(async () => { wide = false; for (const listener of [...heard]) listener(); });
      expect(window.location.hash).toBe("#/talk");
      expect(paths()).not.toContain("G1");
    });

    test.each([["rename", "updateNode", "former", "node-save"], ["remove", "removeNode", "솔방울", "node-confirm"]] as const)("not when a device's %s is answered late", async (kind, method, text, confirm) => {
      const { write, answer } = await changing(true, method);
      fireEvent.click(await screen.findByTestId(`node-${kind}`));
      fireEvent.input(within(screen.getByTestId("node-action-sheet")).getByLabelText(W.nodeName), { target: { value: text } });
      fireEvent.click(screen.getByTestId(confirm));
      await waitFor(() => expect(write).toHaveBeenCalledOnce());
      await elsewhere(null);
      await answer();
      expect(window.location.hash).toBe("#/talk");
      expect(JSON.parse(paths()).paths).toEqual({ home: ["#/talk"] });
    });

    test("not off a link that the person opened, when a form closes late on a phone", async () => {
      const { write, answer } = await changing(false, "updateNode"), stepBack = vi.spyOn(window.history, "back");
      fireEvent.click(await screen.findByTestId("node-keeper-edit"));
      const choices = within(await screen.findByTestId("node-action-sheet")).getAllByRole("radio");
      fireEvent.click(choices.find((choice) => choice.getAttribute("aria-checked") !== "true")!);
      await waitFor(() => expect(write).toHaveBeenCalledOnce());
      await elsewhere(null);
      await openLink("#/desk?file=linked");
      await answer();
      expect(stepBack).not.toHaveBeenCalled();
      expect(window.location.hash).toBe("#/desk?file=linked");
      stepBack.mockRestore();
    });

    test("a notification that the person opens still opens, and the app moves again once someone signed in", async () => {
      let open!: (request: OpenRequest) => void;
      at("#/desk?file=former");
      render(<App store={new Store(signedIn(new SyntheticSource()))} restart={restart} pushHost={{ ...browserPushHost(), onOpen: (listener) => { open = listener; return () => {}; } }} />);
      await act(settle);
      await elsewhere(null);
      await act(async () => open({ kind: "reply", target: "ag-2", hash: "#/talk/ag-2", tag: "reply:ag-2:1" }));
      expect(window.location.hash).toBe("#/talk/ag-2");
      await enter("token-a");
      await waitFor(() => expect(screen.queryByTestId("token-entry")).toBeNull());
      await act(async () => navigate("#/desk"));
      expect(window.location.hash).toBe("#/desk");
    });
  });

  test("a QR opened while the page is still starting leaves its code in no address", async () => {
    // A page that is still starting has a router that knows no path yet.
    vi.resetModules();
    const unbind = (await import("./pair-link")).bindPairLink(), heard = new Promise((done) => window.addEventListener("hashchange", done, { once: true }));
    window.location.hash = "#pair=EARLY";
    await heard;
    unbind();
    expect(window.location.href).not.toContain("EARLY");
  });
});
