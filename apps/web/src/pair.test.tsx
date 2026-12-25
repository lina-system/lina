import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import decodeQR from "qr/decode.js";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { ITEMS_PATH, routePath, type RouteName, type Routes } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import { routesFor } from "../../client/src/data/live";
import type { ReadResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { storedCopy, storedKey } from "../../client/src/data/stored";
import { forgetToken, SIGN_IN_KEY, TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { SETTINGS_WORD as S } from "../../client/src/settings-words";
import { PAIR_WORD as P, W } from "../../client/src/words";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { bindPairLink } from "./pair-link";
import { currentPath, navigate } from "./router";
import { FAKE_TIMERS, makeGoal, openApp, openGate, settle, setWide, signedIn, typeText } from "./test/helpers";
import { TICK_MS } from "./ui/actions";

const CODE = "ABCDEFGHJK", TOKEN = "paired-device-token", NAME = "거실 태블릿", PAIR = "/api/lina/pair";

let unbind = () => {};
beforeEach(() => { localStorage.clear(); sessionStorage.clear(); });
afterEach(async () => {
  await act(async () => cleanup());
  unbind();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  localStorage.clear(); sessionStorage.clear();
});

/** Reads the drawn code as a camera does: its strokes become pixels, and the pixels are decoded. */
function scan(svg: Element): string {
  const size = Number(svg.getAttribute("viewBox")!.split(" ")[2]), scale = 6, side = size * scale;
  const data = new Uint8ClampedArray(side * side * 4).fill(255);
  for (const [, x, y, steps] of svg.querySelector("path")!.getAttribute("d")!.matchAll(/M(\d+) (\d+)\.5((?:h\d+|m\d+ 0)+)/g)) {
    let at = Number(x);
    for (const [, dark, gap] of steps.matchAll(/h(\d+)|m(\d+) 0/g)) {
      if (dark) for (let py = Number(y) * scale; py < (Number(y) + 1) * scale; py += 1) for (let px = at * scale; px < (at + Number(dark)) * scale; px += 1) data.fill(0, (py * side + px) * 4, (py * side + px) * 4 + 3);
      at += Number(dark ?? gap);
    }
  }
  return decodeQR({ width: side, height: side, data });
}

describe("the device that shows the QR", () => {
  class Core extends SyntheticSource {
    /** Holds the next answer of the list back, as a slow link does. */
    hold: Promise<void> | null = null;
    override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
      const answer = await super.read(name, id), hold = this.hold;
      if (name === "pairings" && hold) { this.hold = null; await hold; }
      return answer;
    }
  }
  const core = () => new Core({ now: Math.floor(Date.now() / 1000), pairAlone: true });
  async function offer(source = core(), wide = true) {
    const view = await openApp("#/settings/devices", { source, wide });
    fireEvent.click(await view.findByTestId("device-pair"));
    typeText(await view.findByLabelText(S.pairName) as HTMLInputElement, NAME);
    fireEvent.click(view.getByTestId("pair-start"));
    return { view, source, address: scan(await view.findByRole("img", { name: S.pairQr })) };
  }
  const codeIn = (address: string) => new URL(address).hash.replace("#pair=", "");

  test("the QR reads as this server's address with the code in its fragment alone", async () => {
    for (const wide of [true, false]) {
      const { view, address } = await offer(core(), wide), url = new URL(address);
      expect(url.origin).toBe(window.location.origin);
      expect(url.search).toBe("");
      expect(codeIn(address)).toMatch(/^[A-HJ-NP-Z2-9]{10}$/);
      expect(view.getByTestId("pair-sheet").textContent).toContain(W.nodeValid("10분"));
      expect(view.getByTestId("pair-code").textContent).toBe(codeIn(address));
      await act(async () => cleanup());
    }
  });

  test("a redeemed code takes the QR away and offers to remove the pairing under the name it was given", async () => {
    const { view, source, address } = await offer(), second = new SyntheticSource({ scene: source.scene });
    const paired = await second.pair(codeIn(address));
    expect(paired).toMatchObject({ ok: true, data: { name: NAME } });
    expect(await second.pair(codeIn(address))).toEqual({ ok: false, check: "code" });
    await waitFor(() => expect(view.getByTestId("pair-sheet").dataset.step).toBe("joined"));
    expect(view.queryByRole("img", { name: S.pairQr })).toBeNull();
    expect(view.getByTestId("pair-sheet").outerHTML).not.toContain(codeIn(address));
    expect(view.getByTestId("pair-done").textContent).toBe(`${NAME} · ${S.paired}`);
    fireEvent.click(view.getByTestId("pair-remove"));
    await waitFor(() => expect(view.queryByTestId("pair-sheet")).toBeNull());
    expect(await source.read("pairings")).toMatchObject({ data: { pairings: [] } });
    expect(view.getByTestId("toast").textContent).toContain(S.unpaired(NAME));
  });

  test("the QR stays through a refresh, a reconnect and a late older answer, and a late answer brings no removed QR back", async () => {
    const { view, source, address } = await offer(), shown = () => scan(view.getByRole("img", { name: S.pairQr }));
    await act(() => view.store.refresh());
    expect(shown()).toBe(address);
    await act(async () => { source.dropStreams(); window.dispatchEvent(new Event("online")); });
    await waitFor(() => expect(source.stream.at(-1)?.open).toBe(true));
    expect(shown()).toBe(address);

    const read = vi.spyOn(source, "read");
    await act(async () => { source.dropStreams(); window.dispatchEvent(new Event("online")); });
    await waitFor(() => expect(read.mock.calls.filter(([name]) => name === "pairings")).toHaveLength(1));
    read.mockRestore();

    const gate = openGate();
    source.hold = gate.promise;
    const older = view.store.invalidate([["pairings"]]);
    await new SyntheticSource({ scene: source.scene }).pair(codeIn(address));
    expect(shown()).toBe(address);
    await act(async () => { gate.open(); await older; });
    await waitFor(() => expect(view.getByTestId("pair-sheet").dataset.step).toBe("joined"));
    // The other device is removed elsewhere: the list no longer names it, and its spent QR stays away.
    const listed = await source.read("pairings");
    if (listed.kind !== "data" && listed.kind !== "unchanged") throw new Error("no list");
    for (const { id } of view.store.get("pairings")!.pairings) await source.removePairing(id);
    await act(() => view.store.invalidate([["pairings"]]));
    expect(view.getByTestId("pair-sheet").dataset.step).toBe("joined");
  });

  test("an old offer that ends or is redeemed late neither hides the new QR nor names itself", async () => {
    const { view, source, address } = await offer();
    const clock = vi.spyOn(Date, "now"), later = Date.now() + 601_000;
    clock.mockReturnValue(later);
    await waitFor(() => expect(view.getByTestId("pair-sheet").dataset.step).toBe("late"), { timeout: 3000 });
    expect(view.queryByRole("img", { name: S.pairQr })).toBeNull();
    fireEvent.click(view.getByTestId("pair-start"));
    const next = scan(await view.findByRole("img", { name: S.pairQr }));
    expect(codeIn(next)).not.toBe(codeIn(address));
    // The core took the first code just before its end, and the news of it comes only now.
    clock.mockReturnValue(later - 602_000);
    expect(await new SyntheticSource({ scene: source.scene }).pair(codeIn(address))).toMatchObject({ ok: true });
    clock.mockReturnValue(later + 1000);
    await act(() => view.store.invalidate([["pairings"]]));
    expect(view.store.get("pairings")?.pairings).toHaveLength(1);
    expect(scan(view.getByRole("img", { name: S.pairQr }))).toBe(next);
    expect(view.queryByTestId("pair-done")).toBeNull();
  });

  test("the form says how long is left and keeps the focus as its steps change", async () => {
    const { view, source, address } = await offer(), start = Date.now(), clock = vi.spyOn(Date, "now"), line = () => view.getByTestId("pair-state");
    await waitFor(() => expect(document.activeElement).toBe(line()));
    view.getByTestId("pair-copy").focus();
    clock.mockReturnValue(start + 9 * 60_000);
    await waitFor(() => expect(line().textContent).toBe(`${NAME} · ${W.nodeValid("1분")}`), { timeout: 3000 });
    await act(settle);
    expect(document.activeElement).toBe(view.getByTestId("pair-copy"));
    clock.mockReturnValue(start + 601_000);
    await waitFor(() => expect(view.getByTestId("pair-sheet").dataset.step).toBe("late"), { timeout: 3000 });
    expect(view.getByTestId("pair-sheet").outerHTML).not.toContain(codeIn(address));
    view.getByTestId("pair-start").focus();
    fireEvent.click(view.getByTestId("pair-start"));
    const next = codeIn(scan(await view.findByRole("img", { name: S.pairQr })));
    await waitFor(() => expect(document.activeElement).toBe(line()));
    view.getByTestId("pair-copy").focus();
    await new SyntheticSource({ scene: source.scene }).pair(next);
    // The button in the same place now ends the pairing, so a second press of Enter must not land on it.
    await waitFor(() => expect(document.activeElement).toBe(view.getByTestId("pair-done")));
  });

  test("a device that may only look cannot start a pairing, and a refused name keeps the form", async () => {
    const readonly = await openApp("#/settings/devices", { source: new SyntheticSource({ settings: "readonly" }) });
    expect((await readonly.findByTestId("device-pair") as HTMLButtonElement).disabled).toBe(true);
    await act(async () => cleanup());
    const view = await openApp("#/settings/devices", { source: core() });
    fireEvent.click(await view.findByTestId("device-pair"));
    typeText(await view.findByLabelText(S.pairName) as HTMLInputElement, "가".repeat(65));
    fireEvent.click(view.getByTestId("pair-start"));
    expect((await view.findByRole("alert")).textContent).toBe(W.errNodeName);
    expect(view.getByTestId("pair-sheet").dataset.step).toBe("naming");
  });

  test("a pairing event reads the pairings alone, and a failed read is tried again", async () => {
    const source = core(), store = new Store(source);
    expect(routesFor([{ source: "goals", kind: "pairing", id: "p-1", at: 0 }], store)).toEqual([["pairings"]]);
    const read = vi.spyOn(source, "read");
    await store.invalidate([["pairings"]]);
    expect(read).not.toHaveBeenCalled();
    await store.refresh();
    read.mockImplementation(async () => ({ kind: "failed", offline: false, at: 0 }));
    store.want([["pairings"]]);
    await store.invalidate([["pairings"]]);
    expect(store.healable()).toBe(true);
  });
});

describe("the device that opens the QR's address", () => {
  type Answer = () => Response | Promise<Response>;
  const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
  const accepted: Answer = () => json({ token: TOKEN, id: "00000000-0000-4000-8000-000000000001", name: NAME });
  const refused: Answer = () => json({ error: { code: "bad_code", message: "the pairing code is unknown, used or past its time" } }, 401);

  async function open(pair: Answer, { writable = true, hash = `#pair=${CODE}` } = {}) {
    setWide(true);
    window.history.replaceState(null, "", `/app/${hash}`);
    unbind = bindPairLink();
    const scene = new SyntheticSource(), requests: { url: string; body: string; token: string | null }[] = [];
    const bodies = new Map<string, unknown>();
    for (const name of ["items", "agents", "settings", "notices"] as const) {
      const read = await scene.read(name);
      if (read.kind === "data") bodies.set(routePath(name), name === "settings" ? { ...read.data, writable } : read.data);
    }
    const fetchImpl = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      requests.push({ url, body: String(init?.body ?? ""), token: new Headers(init?.headers).get("X-Lina-Token") });
      if (url === PAIR) return pair();
      const body = bodies.get(url.split("?")[0]);
      return body === undefined ? json({}, 404) : json(body);
    }) as typeof fetch;
    const store = new Store(new HttpSource("web", { fetch: fetchImpl, webSocket: class { close() {} } as unknown as new (url: string) => WebSocket }));
    const view = render(<App store={store} restart={() => {}} />);
    return { view, store, requests, sent: () => requests.filter((r) => r.url === PAIR) };
  }
  const checks = (view: { getByTestId(id: string): HTMLElement }) => [...view.getByTestId("pair-checks").children].map((row) => row.getAttribute("data-state"));

  test("the code leaves the address at once, is sent once in a body, and its token enters as a typed one does", async () => {
    const log = (["log", "info", "warn", "error", "debug"] as const).map((level) => vi.spyOn(console, level));
    const { view, requests, sent } = await open(accepted);
    expect(window.location.href).not.toContain(CODE);
    await waitFor(() => expect(view.queryByTestId("pair-entry")).toBeNull());
    await waitFor(() => expect(requests.some((r) => r.url === ITEMS_PATH && r.token === TOKEN)).toBe(true));
    expect(sent()).toEqual([{ url: PAIR, body: JSON.stringify({ code: CODE }), token: null }]);
    expect(requests.map((r) => r.url).join()).not.toContain(CODE);
    expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN);
    expect(JSON.stringify([{ ...localStorage }, { ...sessionStorage }, history.state, window.location.href])).not.toContain(CODE);
    expect(JSON.stringify(log.map((spy) => spy.mock.calls))).not.toMatch(new RegExp(`${CODE}|${TOKEN}`));
  });

  test("a pairing without an answer can be left, and an answer that comes after that signs nobody in", async () => {
    const gate = openGate(), { view, sent } = await open(async () => { await gate.promise; return accepted(); });
    expect(view.getByRole("status").textContent).toBe(P.pairing);
    fireEvent.click(view.getByTestId("pair-leave"));
    expect(view.getByTestId("token-entry")).toBeTruthy();
    await act(async () => { gate.open(); await settle(); });
    expect([view.queryByTestId("pair-entry"), view.queryByTestId("token-entry") === null, localStorage.getItem(TOKEN_KEY), sent().length]).toEqual([null, false, null, 1]);
  });

  test("a typed code is redeemed as a scanned one, and a token shaped like a code is still a token", async () => {
    const { view, requests, sent } = await open(accepted, { hash: "" });
    const type = (label: string, text: string) => { typeText(view.getByLabelText(label) as HTMLInputElement, text); fireEvent.click(view.getByRole("button", { name: W.enter })); };
    fireEvent.click(view.getByRole("button", { name: P.typeCode }));
    expect(document.activeElement).toBe(view.getByLabelText(P.code));
    type(P.code, " abcde-fghjk ");
    await waitFor(() => expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN));
    expect(sent()).toEqual([{ url: PAIR, body: JSON.stringify({ code: "abcde-fghjk" }), token: null }]);
    expect(JSON.stringify([requests.map((r) => r.url), { ...localStorage }, { ...sessionStorage }, history.state, window.location.href])).not.toMatch(/abcde-fghjk/i);
    await act(async () => cleanup());
    unbind();
    localStorage.clear();

    const second = await open(accepted, { hash: "" });
    typeText(second.view.getByLabelText(W.appToken) as HTMLInputElement, CODE);
    fireEvent.click(second.view.getByRole("button", { name: W.enter }));
    expect(localStorage.getItem(TOKEN_KEY)).toBe(CODE);
    expect(second.sent()).toEqual([]);
  });

  test("a token this browser cannot keep signs nobody in", async () => {
    const { view, requests } = await open(async () => {
      const set = Storage.prototype.setItem;
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) { if (key === TOKEN_KEY) throw new DOMException("full", "QuotaExceededError"); set.call(this, key, value); });
      return accepted();
    });
    await waitFor(() => expect(view.getByRole("alert").textContent).toBe(W.appTokenUnkept));
    expect(document.activeElement).toBe(view.getByRole("heading", { name: P.title }));
    expect(requests.map((r) => r.url)).toEqual([PAIR]);
    fireEvent.click(view.getByTestId("pair-leave"));
    expect(view.getByTestId("token-entry")).toBeTruthy();
  });

  test("a QR opened after another starts anew, and the first one's late answer signs nobody in", async () => {
    const gate = openGate(), answers: Answer[] = [async () => { await gate.promise; return json({ token: "late-token", id: "p-1", name: NAME }); }, refused, accepted];
    const { view, sent } = await open(() => answers.shift()!());
    const scan = async (code: string) => { await act(async () => { window.location.hash = `#pair=${code}`; await new Promise((done) => window.addEventListener("hashchange", done, { once: true })); }); };
    await scan("BCDEFGHJKL");
    await waitFor(() => expect(checks(view)).toEqual(["done", "done", "failed"]));
    await act(async () => { gate.open(); await settle(); });
    expect(localStorage.getItem(TOKEN_KEY)).toBeNull();
    await scan("CDEFGHJKLM");
    await waitFor(() => expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN));
    expect(sent().map((r) => JSON.parse(r.body).code)).toEqual([CODE, "BCDEFGHJKL", "CDEFGHJKLM"]);
  });

  test("a refused code stops at the code check and never reads as a connection error", async () => {
    const { view, sent } = await open(refused);
    await waitFor(() => expect(checks(view)).toEqual(["done", "done", "failed"]));
    expect(view.getByRole("alert").textContent).toBe(P.failed.code);
    expect(document.activeElement).toBe(view.getByRole("heading", { name: P.title }));
    expect(view.queryByRole("button", { name: W.retry })).toBeNull();
    fireEvent.click(view.getByTestId("pair-leave"));
    expect(view.getByTestId("token-entry")).toBeTruthy();
    expect(sent()).toHaveLength(1);
    expect(localStorage.getItem(TOKEN_KEY)).toBeNull();
  });

  test("an unreachable address and a server that is not LINA stop at their own check and can be tried again", async () => {
    let answer: Answer = () => { throw new TypeError("no route"); };
    const { view } = await open(() => answer());
    await waitFor(() => expect(checks(view)).toEqual(["failed", "skipped", "skipped"]));
    expect(view.getByRole("alert").textContent).toBe(P.failed.address);
    for (const other of [() => new Response("<html>", { status: 200 }), () => new Response("", { status: 502 }), () => json({ detail: "Not Found" }, 404), () => json({ error: { code: "store_error", message: "" } }, 500)]) {
      answer = other;
      fireEvent.click(view.getByRole("button", { name: W.retry }));
      await waitFor(() => expect(checks(view)).toEqual(["done", "failed", "skipped"]));
      expect(view.getByRole("alert").textContent).toBe(P.failed.core);
    }
    answer = accepted;
    fireEvent.click(view.getByRole("button", { name: W.retry }));
    await waitFor(() => expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN));
  });

  test("a device that is signed in is asked first, and keeps its sign-in when it declines", async () => {
    localStorage.setItem(TOKEN_KEY, "token-a");
    const { view, sent } = await open(accepted);
    expect(view.getByTestId("pair-entry").textContent).toContain(P.replaceLoss);
    expect(document.activeElement).toBe(view.getByRole("heading", { name: P.connected }));
    expect(sent()).toHaveLength(0);
    fireEvent.click(view.getByTestId("pair-leave"));
    expect(view.queryByTestId("pair-entry")).toBeNull();
    expect(localStorage.getItem(TOKEN_KEY)).toBe("token-a");

    // The same tab opens another QR while the app runs.
    await act(async () => { window.location.hash = `#pair=${CODE}`; await new Promise((done) => window.addEventListener("hashchange", done, { once: true })); });
    expect(window.location.href).not.toContain(CODE);
    expect(JSON.stringify({ ...sessionStorage })).not.toContain(CODE);
    fireEvent.click(await view.findByTestId("pair-replace"));
    await waitFor(() => expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN));
    expect(sent()).toEqual([{ url: PAIR, body: JSON.stringify({ code: CODE }), token: null }]);
  });

  test("a device that may not write is told once what it can do, and one that may write is told nothing", async () => {
    const limited = await open(accepted, { writable: false });
    const told = await limited.view.findByTestId("device-limits");
    expect(told.textContent).toContain(P.limits);
    fireEvent.click(limited.view.getByRole("button", { name: P.understood }));
    expect(limited.view.queryByTestId("device-limits")).toBeNull();
    await act(async () => cleanup());
    unbind();
    const kept = await open(accepted, { writable: false, hash: "" });
    await waitFor(() => expect(kept.store.get("settings")?.writable).toBe(false));
    expect(kept.view.queryByTestId("device-limits")).toBeNull();
    await act(async () => cleanup());
    unbind();
    localStorage.clear();
    const owner = await open(accepted);
    await waitFor(() => expect(owner.store.get("settings")?.writable).toBe(true));
    expect(owner.view.queryByTestId("device-limits")).toBeNull();
  });
});

describe("a QR that takes the place of a sign-in", () => {
  type Sent = { url: string; token: string | null; body: string };
  const COPY = storedKey(window.location.origin), FORMER = "goal of the first account";

  /** The app on a page of its own, with the token and the saved copy that the browser holds. */
  async function page(hash: string, core = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), wide = true) {
    const token = localStorage.getItem(TOKEN_KEY), sent: Sent[] = [], restart = vi.fn();
    const source = signedIn(core, ["pair", "answer", "agentTalk"], async (input, init) => {
      const url = String(input);
      sent.push({ url, token: new Headers(init?.headers).get("X-Lina-Token"), body: String(init?.body ?? "") });
      return url === PAIR ? Response.json({ token: TOKEN, id: "00000000-0000-4000-8000-000000000001", name: NAME }) : new Response(null, { status: 429 });
    });
    if (token === null) localStorage.removeItem(TOKEN_KEY); else localStorage.setItem(TOKEN_KEY, token);
    // A wide screen has a mouse and a phone a finger, which decides whether the message field takes the focus.
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("coarse") ? !wide : wide, media: query, addEventListener() {}, removeEventListener() {} }));
    window.history.replaceState(null, "", `/app/${hash}`);
    unbind();
    unbind = bindPairLink();
    const store = new Store(source, { stored: storedCopy(source) });
    render(<App store={store} restart={restart} />);
    await act(settle);
    return { store, source, sent, restart, writes: () => sent.filter((each) => each.url !== PAIR) };
  }
  const scanQr = () => act(async () => { window.location.hash = `#pair=${CODE}`; await new Promise((done) => window.addEventListener("hashchange", done, { once: true })); });
  const accept = async () => { fireEvent.click(screen.getByTestId("pair-replace")); await act(settle); expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN); };
  const field = () => within(screen.getByTestId("agent-talk")).getByRole("textbox") as HTMLTextAreaElement;
  const sendWords = async () => { fireEvent.click(within(screen.getByTestId("agent-talk")).getByRole("button", { name: W.send })); await act(settle); };
  const keepCopy = (source: HttpSource) => storedCopy(source)!.save({ cursor: "cursor-of-a", owner: null, routes: { items: { data: { items: [makeGoal({ title: FORMER })] }, receivedAt: 1 } } });

  beforeEach(() => localStorage.setItem(TOKEN_KEY, "token-a"));

  test("an unsent chat message stays with a device that declines and is neither shown nor sent after it accepts", async () => {
    const first = await page("#/talk");
    await act(async () => navigate("#/talk/ag-1"));
    typeText(field(), "words of the first account");
    const path = currentPath();
    await scanQr();
    fireEvent.click(screen.getByTestId("pair-leave"));
    await act(settle);
    expect(window.location.hash).toBe("#/talk/ag-1");
    expect(currentPath()).toEqual(path);
    expect(field().value).toBe("words of the first account");
    await scanQr();
    await accept();
    expect(first.restart).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId("agent-talk")).toBeNull();
    await act(async () => cleanup());

    const second = await page("#/talk/ag-1");
    expect(field().value).toBe("");
    typeText(field(), "words of the second account");
    await sendWords();
    expect(second.sent.map((each) => each.token)).toEqual([TOKEN]);
    expect(JSON.stringify([...first.writes(), ...second.writes()])).not.toContain("words of the first account");
  });

  test("a to-do marked as done just before the QR is accepted is not written as the new sign-in", async () => {
    const { writes, restart } = await page("#/todos");
    vi.useFakeTimers(FAKE_TIMERS);
    fireEvent.click(screen.getAllByRole("button", { name: /완료로 표시$/ })[0]);
    window.location.hash = `#pair=${CODE}`;
    await act(async () => { window.dispatchEvent(new HashChangeEvent("hashchange")); });
    await accept();
    await act(async () => { await vi.advanceTimersByTimeAsync(2 * TICK_MS); });
    expect(restart).toHaveBeenCalledTimes(1);
    expect(writes()).toEqual([]);
  });

  test("the former sign-in's connection closes, and the app is asked to start again once", async () => {
    const core = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const { restart, sent } = await page("#/todos", core);
    await waitFor(() => expect(core.stream.at(-1)?.open).toBe(true));
    await scanQr();
    await accept();
    expect(core.stream.filter((each) => each.open)).toEqual([]);
    expect(restart).toHaveBeenCalledTimes(1);
    // Until the new page stands there is nothing to type a token into.
    expect(screen.getByTestId("pair-entry")).toBeTruthy();
    expect(screen.queryByTestId("token-entry")).toBeNull();
    expect(sent.filter((each) => each.url === PAIR)).toHaveLength(1);
  });

  test("the saved copy and its place in the event stream end with the sign-in, also when its last answer comes late", async () => {
    const core = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), gate = openGate(), read = core.read.bind(core);
    const { store, source } = await page("#/todos", core);
    keepCopy(source);
    vi.spyOn(core, "read").mockImplementation(async (name, id) => { const answer = await read(name, id); await gate.promise; return answer; });
    const late = store.refresh();
    await scanQr();
    await accept();
    expect(localStorage.getItem(COPY)).toBeNull();
    await act(async () => { gate.open(); await late; });
    expect(localStorage.getItem(COPY)).toBeNull();
  });

  test("a copy that a signed-out device still holds is not shown to the one that pairs there next", async () => {
    const { source } = await page("#/todos");
    keepCopy(source);
    await act(async () => cleanup());
    localStorage.removeItem(TOKEN_KEY);
    const { store } = await page(`#pair=${CODE}`);
    expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN);
    expect(store.restored).toBeNull();
    expect(JSON.stringify(store.listed())).not.toContain(FORMER);
  });

  test("a copy that someone saved and left while this window stood signed out ends when it pairs", async () => {
    localStorage.removeItem(TOKEN_KEY);
    const core = new SyntheticSource();
    // Nothing is read, so no copy of the new sign-in takes the place of the former one.
    vi.spyOn(core, "read").mockReturnValue(new Promise(() => {}));
    await page("#/todos", core);
    localStorage.setItem(TOKEN_KEY, "token-a");
    keepCopy(new HttpSource("web"));
    localStorage.removeItem(TOKEN_KEY);
    expect(localStorage.getItem(COPY)).toContain(FORMER);
    await scanQr();
    await act(settle);
    expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN);
    expect(localStorage.getItem(COPY)).toBeNull();
  });

  test("a refused read of the former sign-in leaves the copy that the new one saved, and one of its own ends it", async () => {
    const gate = openGate(), source = new HttpSource("web", { fetch: (async () => { await gate.promise; return Response.json({}); }) as typeof fetch });
    const store = new Store(source, { stored: storedCopy(source) });
    source.signInAs("token-a");
    const late = store.refresh();
    writeToken(TOKEN);
    keepCopy(new HttpSource("web"));
    gate.open();
    await late;
    expect(store.denied).toBe(true);
    expect(localStorage.getItem(COPY)).not.toBeNull();

    const own = new HttpSource("web", { fetch: (async () => new Response(null, { status: 401 })) as typeof fetch });
    own.signInAs(TOKEN);
    await new Store(own, { stored: storedCopy(own) }).refresh();
    expect(localStorage.getItem(COPY)).toBeNull();
  });

  test("a window on the token screen asks before it replaces the sign-in another window stored, but not one the core refused", async () => {
    const { store, sent } = await page("#/todos");
    await act(async () => { writeToken("token-b"); window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY })); });
    // What this window still read as the former one is refused, which says nothing about the token stored now.
    await act(async () => store.credentialRefused());
    expect(screen.getByTestId("token-entry")).toBeTruthy();
    await scanQr();
    expect(screen.getByTestId("pair-replace")).toBeTruthy();
    expect(sent).toEqual([]);
    expect(localStorage.getItem(TOKEN_KEY)).toBe("token-b");
    await act(async () => cleanup());

    const next = await page("#/todos");
    await act(async () => next.store.credentialRefused());
    await scanQr();
    await act(settle);
    expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN);
  });

  const heard = (key: string) => window.dispatchEvent(new StorageEvent("storage", { key }));
  /** A browser too full for this token. The former one still fits where it stood. */
  const noRoomFor = (token: string) => {
    const set = Storage.prototype.setItem;
    return vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) { if (key === TOKEN_KEY && value === token) throw new DOMException("full", "QuotaExceededError"); set.call(this, key, value); });
  };

  test("a window that read on after the sign-out asks before it replaces the same person's new sign-in", async () => {
    const { store, sent } = await page("#/todos");
    await act(async () => { forgetToken(); heard(TOKEN_KEY); });
    // Its next read finds no token, which counts as refused.
    await act(async () => store.credentialRefused());
    await act(async () => { writeToken("token-a"); heard(TOKEN_KEY); });
    await scanQr();
    expect(screen.getByTestId("pair-replace")).toBeTruthy();
    expect(sent).toEqual([]);
    expect(localStorage.getItem(TOKEN_KEY)).toBe("token-a");
  });

  test("a QR that failed asks on the next try about a sign-in stored meanwhile, and once only", async () => {
    localStorage.removeItem(TOKEN_KEY);
    const { source, sent } = await page("#/todos"), pair = vi.spyOn(source, "pair"), retry = async () => { fireEvent.click(screen.getByRole("button", { name: W.retry })); await act(settle); };
    pair.mockResolvedValueOnce({ ok: false, check: "address" }).mockResolvedValueOnce({ ok: false, check: "address" });
    await scanQr();
    await act(settle);
    await act(async () => { writeToken("token-b"); heard(TOKEN_KEY); });
    await retry();
    expect(document.activeElement).toBe(screen.getByRole("heading", { name: P.connected }));
    expect(pair).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem(TOKEN_KEY)).toBe("token-b");
    fireEvent.click(screen.getByTestId("pair-replace"));
    await act(settle);
    expect(pair).toHaveBeenCalledTimes(2);
    // The answer holds for this sign-in, so trying again does not ask about it again.
    await retry();
    expect(localStorage.getItem(TOKEN_KEY)).toBe(TOKEN);
    expect(sent.map((each) => each.url)).toEqual([PAIR]);
  });

  test("a sign-in stored while the code is redeemed is asked about, and the code is not sent again", async () => {
    // A device that was signed in and said yes to replacing that, and one that was not signed in at all.
    for (const former of ["token-a", null]) for (const replace of [false, true]) {
      if (former === null) localStorage.removeItem(TOKEN_KEY); else localStorage.setItem(TOKEN_KEY, former);
      const { source, sent, restart } = await page("#/todos"), gate = openGate(), pair = source.pair.bind(source);
      vi.spyOn(source, "pair").mockImplementation(async (code) => { const answer = await pair(code); await gate.promise; return answer; });
      await scanQr();
      if (former !== null) { fireEvent.click(screen.getByTestId("pair-replace")); await act(settle); }
      await act(async () => { writeToken("token-b"); heard(TOKEN_KEY); });
      await act(async () => { gate.open(); await settle(); });
      expect(localStorage.getItem(TOKEN_KEY)).toBe("token-b");
      expect(document.activeElement).toBe(screen.getByRole("heading", { name: P.connected }));
      fireEvent.click(screen.getByTestId(replace ? "pair-replace" : "pair-leave"));
      await act(settle);
      expect(localStorage.getItem(TOKEN_KEY)).toBe(replace ? TOKEN : "token-b");
      expect(restart).toHaveBeenCalledTimes(replace && former !== null ? 1 : 0);
      expect(sent.filter((each) => each.url === PAIR)).toHaveLength(1);
      await act(async () => cleanup());
    }
  });

  test("another window that could not store a token costs this one none of its kept words", async () => {
    localStorage.removeItem(TOKEN_KEY);
    writeToken("token-a");
    await page("#/todos");
    const steers = "lina-app:steers:ag-2", former = localStorage.getItem(SIGN_IN_KEY), full = noRoomFor("token-b");
    sessionStorage.setItem(steers, JSON.stringify([{ id: "m1", message: "steer of the first account", at: 1 }]));
    expect(writeToken("token-b")).toBe(false);
    full.mockRestore();
    for (const key of [TOKEN_KEY, SIGN_IN_KEY, SIGN_IN_KEY, TOKEN_KEY]) await act(async () => { heard(key); });
    expect([localStorage.getItem(TOKEN_KEY), localStorage.getItem(SIGN_IN_KEY)]).toEqual(["token-a", former]);
    expect(screen.queryByTestId("token-entry")).toBeNull();
    expect(sessionStorage.getItem(steers)).not.toBeNull();
  });

  test("a dropped copy is saved again by the next full read, also when nothing changed", async () => {
    const answer = (async (input: RequestInfo | URL, init?: RequestInit) => new Headers(init?.headers).has("If-None-Match") ? new Response(null, { status: 304 })
      : Response.json({ items: [], agents: [], notices: [] }, { headers: { ETag: `"${String(input)}"` } })) as typeof fetch;
    const source = new HttpSource("web", { fetch: answer }), store = new Store(source, { stored: storedCopy(source) });
    source.signInAs("token-a");
    await store.refresh();
    await store.caughtUp("c1");
    expect(localStorage.getItem(COPY)).not.toBeNull();
    store.dropCopy();
    expect(localStorage.getItem(COPY)).toBeNull();
    await store.refresh();
    expect(localStorage.getItem(COPY)).not.toBeNull();
  });

  test("a token that cannot be stored leaves the words this window kept for the former sign-in", async () => {
    localStorage.removeItem(TOKEN_KEY);
    writeToken("token-a");
    await page("#/todos");
    // Of an agent whose chat stays closed: an open one settles its own against the history.
    const steers = "lina-app:steers:ag-2";
    sessionStorage.setItem(steers, JSON.stringify([{ id: "m1", message: "steer of the first account", at: 1 }]));
    const full = noRoomFor(TOKEN);
    await scanQr();
    fireEvent.click(screen.getByTestId("pair-replace"));
    await act(settle);
    expect(screen.getByRole("alert").textContent).toBe(W.appTokenUnkept);
    full.mockRestore();
    await act(async () => cleanup());
    await page("#/todos");
    expect(localStorage.getItem(TOKEN_KEY)).toBe("token-a");
    expect(sessionStorage.getItem(steers)).not.toBeNull();
  });

  test("declining on a phone moves the focus to the screen's heading", async () => {
    await page("#/settings/devices", undefined, false);
    await scanQr();
    fireEvent.click(screen.getByTestId("pair-leave"));
    await act(settle);
    await waitFor(() => expect(document.activeElement).toBe(screen.getByTestId("screen-title")));
  });

  test("the heading that took the focus cannot be focused again once it has lost it", async () => {
    await page("#/settings/devices", undefined, false);
    await scanQr();
    fireEvent.click(screen.getByTestId("pair-leave"));
    const title = screen.getByTestId("screen-title");
    await waitFor(() => expect(document.activeElement).toBe(title));
    screen.getByTestId("device-pair").focus();
    title.focus();
    expect(document.activeElement).toBe(screen.getByTestId("device-pair"));
  });

  test("declining over a wide chat leaves the focus in the message field", async () => {
    await page("#/talk/ag-1");
    await scanQr();
    fireEvent.click(screen.getByTestId("pair-leave"));
    await act(settle);
    expect(document.activeElement).toBe(field());
  });

  test("declining over a phone's side panel moves the focus into the panel, not to the covered heading", async () => {
    await page("#/talk/ag-1/me", undefined, false);
    await scanQr();
    fireEvent.click(screen.getByTestId("pair-leave"));
    await act(settle);
    expect(screen.getByTestId("screen-title").closest("[inert]")).not.toBeNull();
    expect(document.activeElement).toBe(within(screen.getByTestId("side-panel")).getAllByRole("heading")[0]);
  });

  test("a start without a QR moves no focus", async () => {
    await page("#/settings/devices", undefined, false);
    expect(document.activeElement).toBe(document.body);
  });
});
