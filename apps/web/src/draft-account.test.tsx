import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { storedCopy, storedKey } from "../../client/src/data/stored";
import { forgetToken, SIGN_IN_KEY, TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { VIEW_WORD, W } from "../../client/src/words";
import { Boot } from "./boot";
import { SyntheticSource } from "./data/synthetic-source";
import { VIEW_EXAMPLES } from "./data/synthetic-views";
import { href, navigate } from "./router";
import { clearViewDrafts, viewTextUnsaved } from "./views/view";
import { makeTodo, openApp, openLink, openGate, setWide, settle, signedIn, typeText } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  clearViewDrafts();
  localStorage.clear();
  sessionStorage.clear();
});

// Of an agent whose chat stays closed: an open one settles its own against the history.
const STEERS = "lina-app:steers:ag-2";
const chat = () => within(screen.getByTestId("agent-talk"));
const field = () => chat().getByRole("textbox") as HTMLTextAreaElement;
const send = () => fireEvent.click(chat().getByRole("button", { name: W.send }));
const enter = async (token: string) => {
  fireEvent.input(await screen.findByLabelText(W.appToken), { target: { value: token } });
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: W.enter })); });
};
const otherWindow = (token: string) => act(async () => {
  writeToken(token);
  window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY, newValue: token }));
});
/** The app on a page of its own; `token` is what another page stored before it opened. */
async function open({ token, answer = async () => new Response(null, { status: 429 }) }: { token?: string; answer?: () => Promise<Response> } = {}) {
  const posted: { token: string | null; body: string }[] = [], restart = vi.fn();
  const source = signedIn(new SyntheticSource(), ["agentTalk"], async (_, init) => {
    posted.push({ token: new Headers(init?.headers).get("X-Lina-Token"), body: String(init?.body) });
    return answer();
  });
  if (token) writeToken(token);
  await openApp("#/talk/ag-1", { source, restart });
  return { posted, restart };
}
async function openWithDraft(answer?: () => Promise<Response>) {
  const app = await open({ answer });
  typeText(field(), "draft of the first account");
  return app;
}

test("a draft is not sent with the token another window stored", async () => {
  const { posted } = await openWithDraft();
  localStorage.setItem(TOKEN_KEY, "token-b");
  send();
  await act(settle);
  expect(posted).toEqual([]);
});

test("a different token opens the app again, without the draft and sending as its own person", async () => {
  const { restart } = await openWithDraft();
  await otherWindow("token-b");
  expect(restart).not.toHaveBeenCalled();
  await enter("token-b");
  expect(restart).toHaveBeenCalledTimes(1);
  expect(screen.queryByTestId("agent-talk")).toBeNull();
  await act(async () => cleanup());

  const { posted } = await open({ token: "token-b" });
  expect(field().value).toBe("");
  typeText(field(), "words of the second account");
  send();
  await waitFor(() => expect(posted.map((each) => each.token)).toEqual(["token-b"]));
});

test("a message under way is not posted again as the person who signed in meanwhile", async () => {
  const gate = openGate();
  const { posted, restart } = await openWithDraft(async () => {
    await gate.promise;
    return Response.json({ error: { code: "id_in_use", message: "used" } }, { status: 409 });
  });
  send();
  await waitFor(() => expect(posted).toHaveLength(1));
  await otherWindow("token-b");
  await enter("token-b");
  gate.open();
  await act(settle);
  expect(restart).toHaveBeenCalledTimes(1);
  expect(posted.map((each) => each.token)).toEqual(["token-a"]);
});

test("a source sends nothing for any token but its first", async () => {
  const request = vi.fn(async (_: RequestInfo | URL, _init?: RequestInit) => Response.json({}));
  let stored = "token-a";
  const source = new HttpSource("web", { fetch: request as typeof fetch, token: () => stored });
  expect(source.signInAs("token-a")).toBe(true);
  stored = "token-b";
  expect(source.signInAs("token-b")).toBe(false);
  expect(await source.answer("T1", { text: "words" })).toMatchObject({ ok: false, status: 401 });
  expect(request).not.toHaveBeenCalled();
  stored = "token-a";
  expect(source.signInAs("token-a")).toBe(true);
});

test("words this window kept are not shown to someone who signed in from another window", async () => {
  const keep = () => sessionStorage.setItem(STEERS, JSON.stringify([{ id: "m1", message: "steer of the first account", at: 1 }]));
  await open();
  keep();
  await act(async () => cleanup());
  await open({ token: "token-a" });
  expect(sessionStorage.getItem(STEERS)).not.toBeNull();
  await act(async () => cleanup());

  keep();
  await open({ token: "token-b" });
  expect(sessionStorage.getItem(STEERS)).toBeNull();
});

test("a draft stays while the same token is stored again", async () => {
  const { restart } = await openWithDraft();
  await otherWindow("token-a");
  expect(field().value).toBe("draft of the first account");
  expect(restart).not.toHaveBeenCalled();
});

test("a draft stays when the token is only refused and then entered again", async () => {
  const { store } = await openApp("#/talk/ag-1", { source: signedIn(new SyntheticSource()) });
  typeText(field(), "draft of the first account");
  await act(async () => store.credentialRefused());
  await enter("token-a");
  await screen.findByTestId("agent-talk");
  expect(field().value).toBe("draft of the first account");
});

test("a goal's draft is gone after signing out, also for the same token", async () => {
  const thread = { name: "thread", id: "G1", agent: "ag-1" } as const;
  await openApp("#/threads/ag-1/G1", { source: signedIn(new SyntheticSource()) });
  typeText(await goalField(), "goal draft of the first account");
  await act(async () => navigate({ name: "setting", page: "devices" }));
  await act(async () => navigate(thread));
  expect((await goalField()).value).toBe("goal draft of the first account");
  await act(async () => navigate({ name: "setting", page: "devices" }));
  fireEvent.click(await screen.findByTestId("forget-device"));
  await openLink(href(thread));
  await enter("token-a");
  expect((await goalField()).value).toBe("");
});

const GOAL_THREAD = "#/threads/ag-1/G1", GOAL_DRAFT = "goal draft of the first account";
const goalThread = async () => within(await screen.findByTestId("goal-thread"));
const goalField = async () => (await goalThread()).getByRole("textbox") as HTMLTextAreaElement;

test("a goal's draft stays when the core refuses the token to the open conversation and the same token is entered again", async () => {
  const core = new SyntheticSource(), { store } = await openApp(GOAL_THREAD, { source: signedIn(core) });
  typeText(await goalField(), GOAL_DRAFT);
  vi.spyOn(core, "itemTalkHistory").mockResolvedValueOnce({ kind: "failed", offline: false, at: 0, denied: true });
  await act(async () => store.talkTailed());
  await screen.findByTestId("token-entry");
  expect(document.body.textContent).not.toContain(GOAL_DRAFT);
  await enter("token-a");
  await waitFor(async () => expect((await goalField()).value).toBe(GOAL_DRAFT));
});

test("a message to a goal that a refused token stopped is there again, unsent, and goes out once under its own id", async () => {
  const core = new SyntheticSource(), talk = vi.spyOn(core, "talk").mockResolvedValueOnce({ ok: false, status: 401, code: "unauthorized" });
  await openApp(GOAL_THREAD, { source: signedIn(core) });
  typeText(await goalField(), GOAL_DRAFT);
  const button = (await goalThread()).getByRole("button", { name: W.send });
  await waitFor(() => expect(button).toHaveProperty("disabled", false));
  fireEvent.click(button);
  await screen.findByTestId("token-entry");
  await enter("token-a");
  expect((await (await goalThread()).findByTestId("talk-unsent")).closest("[data-testid=talk-mine]")!.textContent).toContain(GOAL_DRAFT);
  expect(talk).toHaveBeenCalledTimes(1);
  await waitFor(() => { fireEvent.click(screen.getByTestId("talk-resend")); expect(talk).toHaveBeenCalledTimes(2); });
  expect(talk.mock.calls[1]).toEqual(talk.mock.calls[0]);
});

const TOOL = VIEW_EXAMPLES.queue, TOOL_AT = `#/views/${TOOL.id}`, TYPED = "tool text of the first account";
const toolField = async () => (await screen.findByLabelText("Note")) as HTMLInputElement;
/** The app of someone who signed in with token-a, with unsaved text in a tool. `answers` go before the tool's own. */
async function openTool() {
  const core = new SyntheticSource(), source = signedIn(core), restart = vi.fn(), edit = vi.spyOn(core, "editView");
  const { store } = await openApp(TOOL_AT, { source, restart });
  typeText(await toolField(), TYPED);
  return { core, store, restart, edit, refuse: () => act(async () => store.credentialRefused()) };
}
const add = () => fireEvent.click(screen.getByRole("button", { name: VIEW_WORD.add }));
const toolHidden = async () => {
  await screen.findByTestId("token-entry");
  expect(screen.queryByTestId("view")).toBeNull();
  expect(screen.queryByDisplayValue(TYPED)).toBeNull();
};
type Tool = Awaited<ReturnType<typeof openTool>>;

test.each<[string, (tool: Tool) => Promise<unknown>, number]>([
  ["another read", ({ refuse }) => refuse(), 0],
  ["the open tool's own read", async ({ core, store }) => {
    vi.spyOn(core, "openView").mockResolvedValueOnce({ ok: false, code: "token_refused" });
    await act(async () => store.refreshViews(true));
  }, 0],
  ["the open tool's save", async ({ edit }) => { edit.mockResolvedValueOnce({ ok: false, code: "token_refused" }); add(); }, 1],
])("unsaved tool text is hidden when the core refuses the token to %s, and the same token brings it back", async (_, refuse, sent) => {
  const tool = await openTool();
  await refuse(tool);
  await toolHidden();
  await enter("token-a");
  expect((await toolField()).value).toBe(TYPED);
  expect(tool.edit).toHaveBeenCalledTimes(sent);
  expect(tool.restart).not.toHaveBeenCalled();
});

test("tool text that a refused token hid is still saved over the version it was typed on, so a change made meanwhile is a conflict", async () => {
  const { core, edit, refuse } = await openTool(), version = () => core.viewCore.data(TOOL.id, "items")!.version, typedOn = version();
  await refuse();
  core.viewCore.other(TOOL.id, "items", { add: { values: { title: "theirs" } } });
  const changed = version();
  await enter("token-a");
  await toolField();
  add();
  expect((await screen.findByTestId("view-notice")).textContent).toBe(VIEW_WORD.conflict);
  expect((await toolField()).value).toBe(TYPED);
  add();
  await waitFor(async () => expect((await toolField()).value).toBe(""));
  expect(edit.mock.calls.map(([sent]) => sent.base)).toEqual([typedOn, changed]);
});

const signOutTool = async () => { await forget(); await openLink(TOOL_AT); };
test.each<[string, (tool: Tool) => Promise<unknown>, "token-a" | "token-b"]>([
  ["signing out", signOutTool, "token-a"],
  ["another token in another window", () => otherWindow("token-b"), "token-b"],
  ["a refusal and another token here", ({ refuse }) => refuse(), "token-b"],
  ["a refusal and another token in another window", async ({ refuse }) => { await refuse(); await otherWindow("token-b"); expect(viewTextUnsaved()).toBe(false); }, "token-a"],
])("unsaved tool text is gone after %s, also when a save is answered late", async (_, leave, token) => {
  const tool = await openTool(), gate = openGate();
  tool.edit.mockImplementationOnce(async () => { await gate.promise; return { ok: false, code: "failed" }; });
  add();
  await waitFor(() => expect(tool.edit).toHaveBeenCalledOnce());
  await leave(tool);
  await toolHidden();
  await enter(token);
  await waitFor(() => expect(viewTextUnsaved()).toBe(false));
  await act(async () => { gate.open(); await settle(); });
  expect(viewTextUnsaved()).toBe(false);
  // Another token starts a new page; the first one goes on in this page.
  expect(tool.restart).toHaveBeenCalledTimes(token === "token-b" ? 1 : 0);
  if (token === "token-a") { await openLink(TOOL_AT); expect((await toolField()).value).toBe(""); }
  expect(tool.edit).toHaveBeenCalledOnce();
});

test("a settings change still queued is not sent after signing out, also for the same token", async () => {
  const core = new SyntheticSource(), gate = openGate(), patch = core.patchSettings.bind(core), saved: Promise<unknown>[] = [];
  const sent = vi.spyOn(core, "patchSettings").mockImplementation((...args) => { const answer = gate.promise.then(() => patch(...args)); saved.push(answer); return answer; });
  const { store } = await openApp("#/settings/devices", { source: signedIn(core) });
  const flip = screen.getByRole("switch", { name: "모래톱 켜기" }), before = store.get("settings")!.revision.id;
  fireEvent.click(flip);
  fireEvent.click(flip);
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  fireEvent.click(await screen.findByTestId("forget-device"));
  await enter("token-a");
  await act(async () => { gate.open(); await saved[0]; });
  await waitFor(() => expect(store.get("settings")!.revision.id).not.toBe(before));
  await act(settle);
  expect(sent).toHaveBeenCalledTimes(1);
});

test("a draft is gone after signing out, also for the same token", async () => {
  const { restart } = await openWithDraft();
  await act(async () => navigate({ name: "setting", page: "devices" }));
  fireEvent.click(await screen.findByTestId("forget-device"));
  await openLink("#/talk/ag-1");
  await enter("token-a");
  await screen.findByTestId("agent-talk");
  expect(field().value).toBe("");
  expect(restart).not.toHaveBeenCalled();
});

test("signing out drops the words this window kept, before anyone signs in again", async () => {
  await open();
  sessionStorage.setItem(STEERS, JSON.stringify([{ id: "m1", message: "steer of the first account", at: 1 }]));
  await act(async () => navigate({ name: "setting", page: "devices" }));
  fireEvent.click(await screen.findByTestId("forget-device"));
  await screen.findByTestId("token-entry");
  expect(sessionStorage.getItem(STEERS)).toBeNull();
});

const forget = async () => {
  await act(async () => navigate({ name: "setting", page: "devices" }));
  fireEvent.click(await screen.findByTestId("forget-device"));
  await screen.findByTestId("token-entry");
};
test.each([
  ["the device was forgotten", forget],
  ["another window replaced the token, before this one hears of it", async () => { writeToken("token-b"); }],
  ["the device was forgotten and the same token entered again", async () => { await forget(); await enter("token-a"); }],
] as const)("a reply that goes on after %s keeps no more words in this window", async (_how, leave) => {
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  await open({ answer: async () => new Response(new ReadableStream({ start(controller) { stream = controller; } }), { headers: { "Content-Type": "text/event-stream" } }) });
  const frame = async (event: string, data: object) => {
    stream.enqueue(new TextEncoder().encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`));
    await waitFor(() => expect(stream.desiredSize).toBe(1));
    await act(settle);
  };
  const words = () => Object.entries(sessionStorage).filter(([key]) => /^lina-app:(steers|report-draft):/.test(key));
  typeText(field(), "words of the first account");
  send();
  await act(settle);
  await frame("talk.started", { session_id: "s", message_id: "m1", delivery: "steered" });
  expect(JSON.stringify(words())).toContain("words of the first account");

  await leave();
  const left = words();
  await frame("talk.started", { session_id: "s", message_id: "m2", delivery: "steered" });
  await frame("report.card", { call_id: "c1", title: "report of the first account", line: "", ts: 1 });
  expect(words()).toEqual(left);
});

class SilentSocket { close() {} addEventListener() {} removeEventListener() {} }
const TITLE = "to-do of the first account";
const silent = () => new HttpSource("web", { fetch: () => new Promise(() => {}), webSocket: SilentSocket as unknown as new (url: string) => WebSocket });
const snapshot = () => {
  const receivedAt = Math.floor(Date.now() / 1000);
  return { cursor: "s.1", owner: null, routes: { items: { data: { items: [makeTodo({ title: TITLE })] }, receivedAt }, agents: { data: { agents: [] }, receivedAt } } };
};
/** The app as a page opens it, with a core that never answers: whatever it draws comes from the stored copy. */
function openPage() {
  setWide(true);
  window.history.replaceState(null, "", "/app/#/todos");
  render(<Boot source={silent} label={null} />);
}

test("the copy one person's page stored is drawn for them again, and never for the next person after a sign-out", async () => {
  writeToken("token-a");
  storedCopy(silent())!.save(snapshot());
  openPage();
  expect((await screen.findAllByText(TITLE)).length).toBeGreaterThan(0);
  await act(async () => cleanup());

  storedCopy(silent())!.save(snapshot());
  forgetToken();
  openPage();
  await enter("token-b");
  await waitFor(() => expect(screen.queryByTestId("token-entry")).toBeNull());
  expect(screen.queryByText(TITLE)).toBeNull();
});

test("a copy is dropped once another token was stored, and a page of the first person cannot write it back", () => {
  writeToken("token-a");
  const source = silent(), copy = storedCopy(source)!, key = storedKey(window.location.origin);
  source.signInAs("token-a");
  copy.save(snapshot());
  expect(storedCopy(silent())!.load()).not.toBeNull();
  writeToken("token-b");
  expect(storedCopy(silent())!.load()).toBeNull();
  copy.save(snapshot());
  expect(localStorage.getItem(key)).toBeNull();
});

test("lists the first person's page stores in the middle of another sign-in are not the next person's", () => {
  writeToken("token-a");
  const source = silent(), copy = storedCopy(source)!, set = Storage.prototype.setItem;
  source.signInAs("token-a");
  const between = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
    set.call(this, key, value);
    if (key === SIGN_IN_KEY) copy.save(snapshot());
  });
  writeToken("token-b");
  between.mockRestore();
  expect(localStorage.getItem(TOKEN_KEY)).toBe("token-b");
  expect(storedCopy(silent())!.load()).toBeNull();
});

test("words kept while another window is still signing in stay the first person's", async () => {
  await open();
  localStorage.setItem(SIGN_IN_KEY, "of-the-second-person");
  await act(async () => { window.dispatchEvent(new StorageEvent("storage", { key: SIGN_IN_KEY })); });
  sessionStorage.setItem(STEERS, JSON.stringify([{ id: "m1", message: "steer of the first account", at: 1 }]));
  await act(async () => cleanup());
  localStorage.setItem(TOKEN_KEY, "token-b");
  const source = silent();
  setWide(true);
  render(<Boot source={() => source} label={null} />);
  expect(sessionStorage.getItem(STEERS)).toBeNull();
});
