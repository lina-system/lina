import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { forgetToken, writeToken } from "../../client/src/data/token";
import { VIEW_WORD, W } from "../../client/src/words";
import { App } from "./app";
import { Boot } from "./boot";
import { SyntheticSource } from "./data/synthetic-source";
import { reloadKeepingDrafts, restoreDrafts, type KeptDrafts } from "./kept-drafts";
import { navigate } from "./router";
import { DeskVersions } from "./screens/desk-versions";
import { keptGoalDrafts } from "./screens/goal-thread";
import { keptChats } from "./screens/talk";
import { openApp, openGate, setWide } from "./test/helpers";
import { TokenEntry } from "./token-entry";
import { Ctx, type AppContext } from "./ui/parts";
import { SettingsEdits } from "./ui/settings-edits";
import { talkTarget } from "./ui/talk-target";
import { AudioTake } from "./views/view-audio";

afterEach(async () => { await act(async () => cleanup()); localStorage.clear(); sessionStorage.clear(); vi.unstubAllGlobals(); });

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
  expect(left()).toEqual([0, 0, undefined]);
});

// What is stored names the sign-in the page started with, so the core of another account is never sent it.
test.each([["another account signed in", "token-b", ""], ["the same account signed in", "token-a", "account-a"]])("drafts kept after %s in another window go under the name %j", async (_, token, name) => {
  writeToken("token-a");
  localStorage.setItem("lina-app:drafts-account", "account-a");
  const saved: string[] = [], opening = { result: { close() {}, transaction: () => change }, onsuccess: () => {} };
  const change = { error: new DOMException("full", "QuotaExceededError"), onabort: () => {}, objectStore: () => ({ put: (drafts: string) => { saved.push(drafts); queueMicrotask(() => change.onabort()); } }) };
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
  expect(saved.map((drafts) => (JSON.parse(drafts) as KeptDrafts).account)).toEqual([name]);
  error.mockRestore();
});

test("kept drafts are not restored for the account that signs in on the token screen", async () => {
  await startAgain(() => forgetToken());
  await enter("token-b");
  await waitFor(() => expect(screen.queryByTestId("token-entry")).toBeNull());
  expect(await fields()).toEqual(["", ""]);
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
