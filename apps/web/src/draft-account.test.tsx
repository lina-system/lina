import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { storedCopy, storedKey } from "../../client/src/data/stored";
import { forgetToken, SIGN_IN_KEY, TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { W } from "../../client/src/words";
import { Boot } from "./boot";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";
import { makeTodo, openApp, openGate, setWide, settle, signedIn, typeText } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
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
  const thread = { name: "thread", id: "G1", agent: "ag-1" } as const, goalField = async () => within(await screen.findByTestId("goal-thread")).getByRole("textbox") as HTMLTextAreaElement;
  await openApp("#/threads/ag-1/G1", { source: signedIn(new SyntheticSource()) });
  typeText(await goalField(), "goal draft of the first account");
  await act(async () => navigate({ name: "setting", page: "devices" }));
  await act(async () => navigate(thread));
  expect((await goalField()).value).toBe("goal draft of the first account");
  await act(async () => navigate({ name: "setting", page: "devices" }));
  fireEvent.click(await screen.findByTestId("forget-device"));
  await act(async () => navigate(thread));
  await enter("token-a");
  expect((await goalField()).value).toBe("");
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
  await act(async () => navigate({ name: "talk", id: "ag-1" }));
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
