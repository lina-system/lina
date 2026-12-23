import { act, fireEvent, render } from "@testing-library/preact";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { App } from "./app";
import { eventsUrl, HttpSource } from "../../client/src/data/http-source";
import { BACKOFF_MAX_MS, backoffMs, Live, LIVE_SETTLE_MS, routesFor, type LiveHost } from "../../client/src/data/live";
import { nowSeconds, type Source } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { storedCopy, storedKey } from "../../client/src/data/stored";
import { clock, clockAt } from "../../client/src/time";
import { AGENT_REPLY_DELTAS, STREAM_TICK_MS, SyntheticSource, TALK_FRAME_MS } from "./data/synthetic-source";
import { navigate } from "./router";
import { FAKE_TIMERS, settle, setWide } from "./test/helpers";
import { APP_VERSION } from "./version";

function makeTab(random = () => 0) {
  let visibility: DocumentVisibilityState = "visible";
  const listeners = new Map<string, Set<() => void>>();
  const on = (type: string, fn: () => void) => {
    if (!listeners.has(type)) listeners.set(type, new Set());
    listeners.get(type)?.add(fn);
  };
  const off = (type: string, fn: () => void) => listeners.get(type)?.delete(fn);
  const fire = (type: string) => {
    for (const fn of listeners.get(type) ?? []) fn();
  };
  const host: LiveHost = {
    document: { get visibilityState() { return visibility; }, addEventListener: on, removeEventListener: off } as unknown as LiveHost["document"],
    addEventListener: on,
    removeEventListener: off,
    setTimeout: (fn, ms) => setTimeout(fn, ms) as unknown as number,
    clearTimeout: (h) => clearTimeout(h),
    random,
  };
  return { host, fire, show(s: DocumentVisibilityState) { visibility = s; fire("visibilitychange"); } };
}

async function step(ms: number) {
  await vi.advanceTimersByTimeAsync(ms);
  await settle();
}

describe("change stream, routesFor, settings events and socket lifecycle", () => {
  beforeEach(() => { vi.useFakeTimers(FAKE_TIMERS); });
  afterEach(() => { vi.useRealTimers(); });

  test("stream opens tail, reconnects with missed replay, handles talk & resync, backoff, settle & visibility", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const states: string[] = [];
    const setLive = store.setLive.bind(store);
    vi.spyOn(store, "setLive").mockImplementation((s) => { if (s !== store.live) states.push(s); setLive(s); });
    const page = makeTab(() => 0);
    const live = new Live(store, page.host);
    const refresh = vi.spyOn(store, "refresh");
    const invalidate = vi.spyOn(store, "invalidate");
    const stop = live.start();
    await settle();
    expect(source.stream).toEqual([{ since: null, first: "tail", missed: 0, open: true }]);
    expect(store.live).toBe("open");
    expect(live.cursor).toMatch(/^s\.\d+\.0$/);
    expect(refresh).toHaveBeenCalledTimes(2);

    await store.refresh();
    store.ensure([["item", "T2"]]);
    await settle();
    const kept = live.cursor;
    source.dropStreams();
    expect(store.live).toBe("open");
    await new SyntheticSource({ scene: source.scene }).answer("T2", { text: "폭도 봐 주세요" });
    refresh.mockClear();
    invalidate.mockClear();
    await step(backoffMs(0, () => 0));
    expect(source.stream[1]).toEqual({ since: kept, first: "missed", missed: 1, open: true });
    expect(store.live).toBe("open");
    expect(refresh).not.toHaveBeenCalled();
    expect(invalidate).toHaveBeenCalledWith([["items"], ["items", "final:50"], ["item", "T2"]]);
    await settle();
    expect(store.get("item", "T2")?.state).toBe("done");
    expect(live.cursor).not.toBe(kept);

    const [first, second] = source.scene.agents.agents.map((a) => a.id);
    const beforeTalk = { first: store.talkChanges(first), second: store.talkChanges(second), reads: source.reads };
    const turn = await new SyntheticSource({ scene: source.scene }).agentTalk(first, { parts: [{ type: "text", text: "배포 순서는 정해졌어요?" }], after_this: false });
    if (!turn.ok) throw new Error("turn refused");
    const frames = (async () => { for await (const _ of turn.events); })();
    await step(TALK_FRAME_MS * (AGENT_REPLY_DELTAS.length + 6));
    await frames;
    await step(STREAM_TICK_MS);
    expect(store.talkChanges(first)).toBe(beforeTalk.first + 1);
    expect(store.talkChanges(second)).toBe(beforeTalk.second);
    expect(source.reads).toBe(beforeTalk.reads + 1);
    const hist = await source.agentTalkHistory(first);
    expect(hist.kind === "data" && hist.data.messages.at(-2)?.content).toBe("[LINA app]\n배포 순서는 정해졌어요?");

    refresh.mockClear();
    source.resyncStreams();
    await step(STREAM_TICK_MS * 10);
    expect(refresh).toHaveBeenCalledTimes(1);

    live.cursor = "s.999.4";
    source.dropStreams();
    refresh.mockClear();
    await step(BACKOFF_MAX_MS);
    expect(source.stream.at(-1)).toMatchObject({ since: "s.999.4", first: "resync" });
    expect(refresh).toHaveBeenCalledTimes(1);

    for (let round = 0; round < 5; round += 1) {
      source.dropStreams();
      await step(backoffMs(0, () => 0));
      expect(store.live).toBe("open");
    }
    expect(states).toEqual(["open"]);
    source.setStreamDown(true);
    source.dropStreams();
    await step(LIVE_SETTLE_MS - 1);
    expect(store.live).toBe("open");
    await step(1);
    expect(store.live).toBe("down");
    source.setStreamDown(false);
    await step(BACKOFF_MAX_MS);
    expect(store.live).toBe("open");
    expect(states).toEqual(["open", "down", "open"]);

    page.show("hidden");
    expect(source.stream.at(-1)?.open).toBe(false);
    const lenHidden = source.stream.length;
    await step(BACKOFF_MAX_MS * 2);
    expect(source.stream).toHaveLength(lenHidden);
    const cHidden = live.cursor;
    page.show("visible");
    await settle();
    expect(source.stream.at(-1)).toMatchObject({ since: cHidden, first: "missed", open: true });
    source.dropStreams();
    page.fire("online");
    await settle();
    expect(source.stream.at(-1)).toMatchObject({ since: cHidden, open: true });
    stop();
    expect(source.stream.at(-1)?.open).toBe(false);
  });

  test("first tail re-reads open conversation window without touching row preview lines, and down stream backs off with jitter", async () => {
    const src1 = new SyntheticSource();
    const st1 = new Store(src1);
    const [first] = src1.scene.agents.agents.map((a) => a.id);
    const before = { window: st1.talkWindowChanges(first), rows: st1.talkChanges(first) };
    const stop1 = new Live(st1, makeTab().host).start();
    await settle();
    expect(st1.talkWindowChanges(first)).toBe(before.window + 1);
    expect(st1.talkChanges(first)).toBe(before.rows);
    stop1();

    const downSrc = new SyntheticSource({ live: "down" });
    const downStore = new Store(downSrc);
    const stop2 = new Live(downStore, makeTab(() => 0).host).start();
    await settle();
    const reads = downSrc.reads;
    await step(499);
    expect(downSrc.stream).toHaveLength(1);
    await step(1);
    expect(downSrc.stream).toHaveLength(2);
    await step(1_000);
    expect(downSrc.stream).toHaveLength(3);
    await step(2_000);
    expect(downSrc.stream).toHaveLength(4);
    await step(60_000);
    expect(downSrc.stream.length).toBeLessThan(10);
    expect(downSrc.reads).toBe(reads);
    expect(downStore.live).toBe("connecting");
    downSrc.setStreamDown(false);
    await step(BACKOFF_MAX_MS);
    expect(downStore.live).toBe("open");
    stop2();

    expect([0, 1, 2, 3].map((a) => backoffMs(a, () => 1))).toEqual([1_000, 2_000, 4_000, 8_000]);
    expect(backoffMs(20, () => 1)).toBe(BACKOFF_MAX_MS);
    expect(backoffMs(20, () => 0)).toBe(BACKOFF_MAX_MS / 2);
  });

  test("routesFor maps work, settings, notices, talk and report events", () => {
    const empty = { wantedIds: () => [], readIds: () => [] };
    expect(routesFor([{ source: "goals", kind: "answered", id: "T4", at: 1 }], { wantedIds: () => [], readIds: (n) => (n === "items" ? ["final:50"] : []) })).toEqual([["items"], ["items", "final:50"], ["item", "T4"]]);
    expect(routesFor([{ source: "worker", kind: "exec_end", id: "job-1", at: 1 }], empty)).toEqual([]);
    expect(routesFor([{ source: "kanban", kind: "moved", id: "k-102", at: null }], empty)).toEqual([]);
    expect(routesFor([{ source: "settings", kind: "revised", id: "r4", at: 1 }], empty)).toEqual([["settings"], ["dnd"], ["modelUses"], ["settingsHistory", "5"], ["settingsHistory", "500"], ["settingsModels"]]);
    expect(routesFor([{ source: "goals", kind: "notice", id: "n9", at: 1 }], { wantedIds: () => [], readIds: (n) => (n === "notices" ? ["before:n1"] : []) })).toEqual([["notices"], ["notices", "before:n1"]]);
    expect(routesFor([{ source: "notices", kind: "read", id: "owner", at: 1 }], empty)).toEqual([]);
    expect(routesFor([{ source: "talk", kind: "message", id: "alpha", at: 1 }], empty)).toEqual([["agents"]]);
    expect(routesFor([{ source: "agents", kind: "responsibilities", id: "beta", at: 1 }], empty)).toEqual([["agents"], ["settings"], ["dnd"], ["modelUses"], ["settingsHistory", "5"], ["settingsHistory", "500"]]);
    expect(routesFor([{ source: "reports", kind: "updated", id: "rep_5e1f0a7c2b90", at: 1 }], { wantedIds: () => [], readIds: (n) => (n === "reports" ? ["k-101", "k-102"] : []) })).toEqual([["report", "rep_5e1f0a7c2b90"], ["reports", "k-101"], ["reports", "k-102"]]);
    expect(routesFor([{ source: "goals", kind: "run", id: "r-2", at: 1 }], { readIds: () => [], wantedIds: (n) => (n === "item" ? ["k-101"] : []) })).toEqual([["items"], ["item", "r-2"], ["item", "k-101"]]);
    expect(routesFor([{ source: "reports", kind: "updated", id: "rep_a", at: 1 }], { wantedIds: () => [], readIds: (n) => (n === "report" ? ["rep_a", "rep_a@1", "rep_a@3", "rep_ab@1", "rep_b@2"] : []) })).toEqual([["report", "rep_a"], ["report", "rep_a@1"], ["report", "rep_a@3"]]);
  });

  test("settings changes from other devices and tab visibility sync settings/models", async () => {
    const src1 = new SyntheticSource();
    const st1 = new Store(src1);
    const stop1 = new Live(st1, makeTab().host).start();
    await settle();
    st1.want([["settings"], ["settingsHistory", "5"]]);
    await settle();
    expect(st1.get("settings")?.revision.id).toBe("r3");
    const invalidate = vi.spyOn(st1, "invalidate");
    new SyntheticSource({ scene: src1.scene }).settingsWrittenElsewhere();
    await step(STREAM_TICK_MS);
    expect(invalidate).toHaveBeenCalledWith([["settings"], ["dnd"], ["modelUses"], ["settingsHistory", "5"], ["settingsHistory", "500"], ["settingsModels"]]);
    await settle();
    expect(st1.get("settings")?.revision.id).toBe("r4");
    expect(st1.get("settingsHistory", "5")?.revisions[0].rev).toBe("r4");
    expect(st1.status("settingsHistory", "500")).toBe("pending");
    stop1();

    const src2 = new SyntheticSource();
    const st2 = new Store(src2);
    const stop2 = new Live(st2, makeTab().host).start();
    await settle();
    st2.want([["settings"], ["settingsModels"]]);
    await settle();
    const dsh = () => st2.get("settingsModels")?.runners.find((r) => r.name === "dsh");
    expect(dsh()).toMatchObject({ model: "openai/model-d", usable: false });
    const other = new SyntheticSource({ scene: src2.scene });
    await other.read("settings");
    expect(await other.patchSettings({ worker: { runners: { dsh: { model: "anthropic/model-a" } } } }, "r3")).toMatchObject({ ok: true });
    await step(STREAM_TICK_MS);
    await settle();
    expect(st2.get("settings")?.revision.id).toBe("r4");
    expect(dsh()).toMatchObject({ model: "anthropic/model-a", usable: true, warning: null });
    expect(st2.get("settingsModels")?.warnings.some((l) => l.includes("dsh"))).toBe(false);
    stop2();

    const src3 = new SyntheticSource();
    const st3 = new Store(src3);
    const p3 = makeTab();
    const stop3 = new Live(st3, p3.host).start();
    await settle();
    const read = vi.spyOn(src3, "read");
    p3.show("hidden");
    p3.show("visible");
    await settle();
    expect(read.mock.calls.filter(([n]) => n === "settings")).toHaveLength(1);
    st3.want([["settings"]]);
    await settle();
    read.mockClear();
    p3.show("hidden");
    p3.show("visible");
    await settle();
    expect(read.mock.calls.filter(([n]) => n === "settings")).toHaveLength(1);
    stop3();
  });

  test("HttpSource WebSocket ticket, message dispatch, pre-open 1006, and 1008 refusal recovery", async () => {
    expect(eventsUrl("https://core.example/app/#/inbox", "tick et", "c2.abc")).toBe("wss://core.example/api/lina/events?ticket=tick+et&since=c2.abc");
    expect(eventsUrl("http://127.0.0.1:9119/app/?source=x", "tk", null)).toBe("ws://127.0.0.1:9119/api/lina/events?ticket=tk");

    const sockets: FakeSocket[] = [];
    class FakeSocket {
      onmessage: ((e: MessageEvent) => void) | null = null;
      onerror: (() => void) | null = null;
      onclose: ((e: CloseEvent) => void) | null = null;
      onopen: (() => void) | null = null;
      closed = 0;
      constructor(readonly url: string) { sockets.push(this); }
      close() { this.closed += 1; }
    }
    const posts: { url: string; token: string | undefined }[] = [];
    const fetchImpl = (async (url: string, init?: RequestInit) => {
      if (url.includes("/events/ticket")) {
        posts.push({ url, token: (init?.headers as Record<string, string>)["X-Lina-Token"] });
        return new Response(JSON.stringify({ ticket: "tk", expires_in: 30 }), { status: 200 });
      }
      return new Response(JSON.stringify({ items: [], agents: [], notices: [] }), { status: 200 });
    }) as typeof fetch;
    const source = new HttpSource("web", { fetch: fetchImpl, token: () => "t", webSocket: FakeSocket as unknown as new (url: string) => WebSocket, location: { href: "http://h/app/" } });
    const messages: unknown[] = [];
    const refused: boolean[] = [];
    source.changes("c2.x", { message: (m) => messages.push(m), closed: (r) => refused.push(r) });
    await vi.waitFor(() => expect(sockets).toHaveLength(1));
    expect(posts).toEqual([{ url: "/api/lina/events/ticket", token: "t" }]);
    expect(sockets[0].url).toBe("ws://h/api/lina/events?ticket=tk&since=c2.x");
    sockets[0].onmessage?.({ data: JSON.stringify({ cursor: "c2.y", events: [] }) } as MessageEvent);
    sockets[0].onerror?.();
    sockets[0].onclose?.({ code: 1006 } as CloseEvent);
    expect(messages).toEqual([{ cursor: "c2.y", events: [] }]);
    expect(refused).toEqual([false]);

    const mine = source.changes(null, { message: () => {}, closed: (r) => refused.push(r) });
    await vi.waitFor(() => expect(sockets).toHaveLength(2));
    mine.close();
    sockets[1].onclose?.({ code: 1000 } as CloseEvent);
    expect(sockets[1].closed).toBe(1);
    expect(refused).toEqual([false]);

    source.changes(null, { message: () => {}, closed: (r) => refused.push(r) });
    await vi.waitFor(() => expect(sockets).toHaveLength(3));
    sockets[2].onmessage?.({ data: "not json" } as MessageEvent);
    expect(refused).toEqual([false, false]);

    const store = new Store(source);
    const page = makeTab();
    const stop = new Live(store, page.host).start();
    await vi.waitFor(() => expect(sockets).toHaveLength(4));
    sockets[3].onclose?.({ code: 1008 } as CloseEvent);
    expect(store.denied).toBe(true);
    page.fire("online");
    await vi.waitFor(() => expect(sockets).toHaveLength(5));
    stop();
    expect(sockets[4].closed).toBe(1);
  });
});

describe("live UI integration (freshness, stored open, failed open)", () => {
  let visibility: DocumentVisibilityState = "visible";

  beforeEach(() => { vi.useFakeTimers(FAKE_TIMERS); });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    Reflect.deleteProperty(document, "visibilityState");
    visibility = "visible";
    document.body.innerHTML = "";
  });

  const show = (s: DocumentVisibilityState) => { visibility = s; document.dispatchEvent(new Event("visibilitychange")); };
  const stepUi = async (ms: number) => { await act(async () => { await vi.advanceTimersByTimeAsync(ms); }); };
  const go = async (hash: string) => { await act(async () => navigate(hash)); };
  const openUi = (source: SyntheticSource, hash = "#/todos", wide = true) => {
    setWide(wide);
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
    window.history.replaceState(null, "", `/app/${hash}`);
    const store = new Store(source);
    return { store, view: render(<App store={store} />) };
  };
  const trackWords = (container: Element, textOf: () => string) => {
    const words = [textOf()];
    new MutationObserver(() => { if (words.at(-1) !== textOf()) words.push(textOf()); }).observe(container, { subtree: true, childList: true, characterData: true });
    return words;
  };
  const flakyCore = (options: { denied?: boolean; only?: string[] } = {}) => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const core = { source, failing: true, reads: 0 };
    const read = source.read.bind(source);
    source.read = ((n, id) => {
      core.reads += 1;
      if (core.failing && (!options.only || options.only.includes(n))) return Promise.resolve({ kind: "failed", offline: false, at: nowSeconds(), denied: options.denied });
      return read(n, id);
    }) as Source["read"];
    return core;
  };

  const keptCopies = () => {
    const items = new Map<string, string>();
    const copyIn = () => storedCopy(new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" }), {
      storage: () => ({ getItem: (k) => items.get(k) ?? null, setItem: (k, v) => void items.set(k, v), removeItem: (k) => void items.delete(k) }),
      origin: "https://hub.test",
      app: "test-1",
    });
    return { items, copyIn };
  };

  test("freshness line counts consistently across shells, shows 방금 then seconds, and hides/shows across settle", async () => {
    const src1 = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const { store: s1, view: v1 } = openUi(src1);
    await stepUi(60_000);
    expect(v1.getByTestId("freshness-line").textContent).toBe("");
    const r1 = src1.read.bind(src1);
    vi.spyOn(src1, "read").mockImplementation(((n: Parameters<typeof r1>[0], id?: string) => (n === "items" ? Promise.resolve({ kind: "failed", offline: false, at: Date.now() / 1000 }) : r1(n, id))) as typeof src1.read);
    await act(async () => s1.refresh());
    expect(v1.getByTestId("freshness-line").textContent).toBe("갱신 방금");
    const words1 = trackWords(v1.container, () => v1.queryByTestId("freshness-line")?.textContent ?? "");
    await stepUi(4_000);
    expect(v1.getByTestId("freshness-line").textContent).toBe("갱신 방금");
    await stepUi(1_000);
    expect(v1.getByTestId("freshness-line").textContent).toBe("갱신 5초 전");
    for (const hash of ["#/talk", "#/goals/G2", "#/talk/ag-1", "#/todos"]) {
      await go(hash);
      await stepUi(5_000);
    }
    expect(v1.getByTestId("freshness-line").textContent).toBe("갱신 25초 전");
    expect(words1).not.toContain("갱신 지연");
    await stepUi(6_000);
    expect(v1.getByTestId("freshness-line").textContent).toBe("갱신 지연");
    document.body.innerHTML = "";

    const { view: v2 } = openUi(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }));
    await stepUi(5_000);
    const words2 = trackWords(v2.container, () => v2.queryByTestId("freshness-line")?.textContent ?? "");
    show("hidden");
    await stepUi(200);
    await go("#/talk");
    show("visible");
    await stepUi(LIVE_SETTLE_MS * 2);
    expect(words2).toEqual([""]);
    document.body.innerHTML = "";

    const src3 = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const { view: v3 } = openUi(src3);
    await stepUi(5_000);
    show("hidden");
    await stepUi(60_000);
    src3.setStreamDown(true);
    show("visible");
    await stepUi(LIVE_SETTLE_MS - 1);
    expect(v3.getByTestId("freshness-line").textContent).toBe("");
    await stepUi(1);
    expect(v3.getByTestId("freshness-line").textContent).toBe("갱신 지연");
  });

  test("a page hidden for minutes and reopened offline says when the to-dos last arrived", async () => {
    vi.setSystemTime(new Date(2026, 6, 29, 8, 0, 0));
    const source = new SyntheticSource();
    const { view } = openUi(source);
    await stepUi(5_000);
    show("hidden");
    await stepUi(5 * 60_000);
    source.setStreamDown(true);
    show("visible");
    await stepUi(LIVE_SETTLE_MS - 1);
    expect(view.queryByTestId("connection-banner")).toBeNull();
    await stepUi(1);
    expect(view.getByTestId("connection-banner").textContent).toBe("실시간 연결을 다시 잇는 중마지막 갱신 08:00");
  });

  test("a failed to-do read shows the banner only once it outlasts the settle, and heals on the open stream", async () => {
    vi.setSystemTime(new Date(2026, 6, 29, 8, 0, 0));
    const source = new SyntheticSource(), read = source.read.bind(source);
    let away = false;
    source.read = ((name, id) => (away ? Promise.resolve({ kind: "failed", offline: true, at: nowSeconds() }) : read(name, id))) as Source["read"];
    const { store, view } = openUi(source);
    await stepUi(5 * 60_000);
    const banners = trackWords(view.container, () => view.queryByTestId("connection-banner")?.textContent ?? "");

    away = true;
    await act(async () => store.refresh());
    await stepUi(400);
    away = false;
    await stepUi(60_000);
    expect(banners).toEqual([""]);

    away = true;
    const arrived = clock(store.lastOk!);
    await act(async () => store.refresh());
    await stepUi(LIVE_SETTLE_MS + 1_000);
    expect(banners).toEqual(["", `연결 끊김마지막 갱신 ${arrived}`]);
    expect(store.live).toBe("open");
    away = false;
    await stepUi(BACKOFF_MAX_MS);
    expect(banners.at(-1)).toBe("");
  });

  test("the banner leaves by itself when the network returns long after the reads failed on an open stream", async () => {
    const source = new SyntheticSource(), read = source.read.bind(source);
    let away = false;
    source.read = ((name, id) => (away ? Promise.resolve({ kind: "failed", offline: true, at: nowSeconds() }) : read(name, id))) as Source["read"];
    const { store, view } = openUi(source);
    await stepUi(5_000);
    away = true;
    await act(async () => store.refresh());
    await stepUi(10 * 60_000);
    expect(view.getByTestId("connection-banner").textContent).toContain("연결 끊김");
    expect(store.live).toBe("open");
    away = false;
    await stepUi(BACKOFF_MAX_MS);
    expect(view.queryByTestId("connection-banner")).toBeNull();
  });

  test("the core version is asked again when the network returns after a long outage on an open stream", async () => {
    const source = new SyntheticSource({ core: "0.0.1-alpha.1.1" }), read = source.read.bind(source);
    const failed = () => ({ kind: "failed", offline: true, at: nowSeconds() }) as const;
    let away = false, holding = false, failHeld = () => {};
    source.read = ((name, id) => {
      if (!away) return read(name, id);
      return name === "status" && holding ? new Promise((resolve) => { failHeld = () => resolve(failed()); }) : Promise.resolve(failed());
    }) as Source["read"];
    const { view } = openUi(source);
    await stepUi(5_000);
    expect(view.getByTestId("version-notice").textContent).toBe("코어 업데이트 필요");
    source.setStreamDown(true);
    await act(async () => source.dropStreams());
    await stepUi(LIVE_SETTLE_MS);
    away = true;
    source.core = APP_VERSION;
    source.setStreamDown(false);
    await stepUi(10 * 60_000);
    expect(source.stream.at(-1)?.open).toBe(true);
    expect(view.getByTestId("connection-banner")).toBeTruthy();
    // A version read sent during the outage can fail after the to-dos are back.
    holding = true;
    await stepUi(BACKOFF_MAX_MS);
    away = false;
    await stepUi(BACKOFF_MAX_MS);
    expect(view.queryByTestId("connection-banner")).toBeNull();
    failHeld();
    await stepUi(BACKOFF_MAX_MS);
    expect(view.queryByTestId("version-notice")).toBeNull();
  });

  test("a kept copy opened on a core that never answers shows the banner after the settle", async () => {
    const { copyIn } = keptCopies();
    const first = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const stop = new Live(new Store(first, { stored: copyIn() })).start();
    await stepUi(100);
    stop();
    setWide(true);
    window.history.replaceState(null, "", "/app/#/todos");
    const source = new SyntheticSource({ scene: first.scene });
    source.changes = () => ({ close() {} });
    const view = render(<App store={new Store(source, { stored: copyIn() })} />);
    await stepUi(LIVE_SETTLE_MS - 1);
    expect(view.queryByTestId("connection-banner")).toBeNull();
    await stepUi(1);
    expect(view.getByTestId("connection-banner").textContent).toContain("실시간 연결을 다시 잇는 중");
    expect(view.getByTestId("connection-status").textContent).toBe("연결 끊김");
    expect(view.getAllByTestId("todo-row").length).toBeGreaterThan(0);
  });

  test("a read that never answers is given up, so the banner leaves once the core can be read again", async () => {
    vi.spyOn(AbortSignal, "timeout").mockImplementation((ms) => { const limit = new AbortController(); setTimeout(() => limit.abort(), ms); return limit.signal; });
    const source = new SyntheticSource(), read = source.read.bind(source);
    const dead = new HttpSource("web", { token: () => "token-a", fetch: (_, init) => new Promise((_, reject) => init?.signal?.addEventListener("abort", () => reject(new Error("aborted")))) });
    let hanging = false;
    source.read = ((name, id) => (hanging ? dead.read(name, id) : read(name, id))) as Source["read"];
    const { store, view } = openUi(source);
    await stepUi(5_000);
    hanging = true;
    void store.refresh();
    await stepUi(10);
    hanging = false;
    source.setStreamDown(true);
    await act(async () => source.dropStreams());
    await stepUi(LIVE_SETTLE_MS);
    expect(view.getByTestId("connection-banner")).toBeTruthy();
    source.setStreamDown(false);
    await stepUi(2 * 60_000);
    expect(view.queryByTestId("connection-banner")).toBeNull();
    expect(store.live).toBe("open");
  });

  test("a connection that is closed gives up the ticket request it still waits for", async () => {
    let asked: AbortSignal | null | undefined;
    const source = new HttpSource("web", { token: () => "token-a", fetch: (_, init) => { asked = init?.signal; return new Promise(() => {}); } });
    const connection = source.changes(null, { message: () => {}, closed: () => {} });
    await vi.waitFor(() => expect(asked).toBeTruthy());
    expect(asked!.aborted).toBe(false);
    connection.close();
    expect(asked!.aborted).toBe(true);
  });

  test("a read whose body stalls past the limit counts as no answer from the core", async () => {
    const limit = new AbortController();
    vi.spyOn(AbortSignal, "timeout").mockReturnValue(limit.signal);
    const body = new ReadableStream({ start: (stream) => limit.signal.addEventListener("abort", () => stream.error(new Error("aborted"))) });
    const source = new HttpSource("web", { token: () => "token-a", fetch: async () => new Response(body, { status: 200 }) });
    const read = source.read("items");
    await Promise.resolve();
    limit.abort();
    expect(await read).toMatchObject({ kind: "failed", offline: true });
  });

  test("a reconnect that never answers is given up and tried again", async () => {
    const source = new SyntheticSource(), changes = source.changes.bind(source);
    const { store, view } = openUi(source);
    await stepUi(5_000);
    source.changes = () => ({ close() {} });
    await act(async () => source.dropStreams());
    await stepUi(LIVE_SETTLE_MS + BACKOFF_MAX_MS);
    expect(view.getByTestId("connection-banner")).toBeTruthy();
    source.changes = changes;
    await stepUi(2 * 60_000);
    expect(view.queryByTestId("connection-banner")).toBeNull();
    expect(store.live).toBe("open");
  });

  test("to-dos confirmed unchanged keep the time of that answer across a reload", async () => {
    vi.setSystemTime(new Date(2026, 6, 29, 8, 0, 0));
    const { copyIn } = keptCopies(), source = new SyntheticSource();
    const store = new Store(source, { stored: copyIn() }), stop = new Live(store).start();
    await stepUi(60 * 60_000);
    source.read = (async () => ({ kind: "unchanged", at: nowSeconds() })) as Source["read"];
    await store.refresh();
    await store.caughtUp("later");
    stop();
    expect(clock(store.lastOk!)).toBe("09:00");
    expect(new Store(source, { stored: copyIn() }).lastOk).toBe(store.lastOk);
  });

  test("an outage is announced once when the stream returns before the to-dos can be read", async () => {
    const source = new SyntheticSource(), read = source.read.bind(source);
    let away = false;
    // Slow to fail, and stepped faster than that below: an outage that ends before the answer is drawn as ended.
    source.read = ((name, id) => (away ? new Promise((resolve) => setTimeout(() => resolve({ kind: "failed", offline: true, at: nowSeconds() }), 500)) : read(name, id))) as Source["read"];
    const { store, view } = openUi(source);
    await stepUi(5_000);
    const region = view.getByTestId("connection-status"), said = trackWords(view.container, () => region.textContent ?? "");
    source.setStreamDown(true);
    await act(async () => source.dropStreams());
    await stepUi(20_000);
    away = true;
    source.setStreamDown(false);
    for (let ms = 0; ms < 60_000; ms += 100) await stepUi(100);
    expect(source.stream.at(-1)?.open).toBe(true);
    expect(said).toEqual(["", "연결 끊김"]);
    away = false;
    await stepUi(BACKOFF_MAX_MS);
    expect(said).toEqual(["", "연결 끊김", ""]);
    expect(store.live).toBe("open");
  });

  test("an outage is announced once, however often the to-dos are left and reopened", async () => {
    const source = new SyntheticSource();
    const { view } = openUi(source, "#/todos", false);
    await stepUi(5_000);
    const region = view.getByTestId("connection-status"), said = trackWords(view.container, () => region.textContent ?? "");
    source.setStreamDown(true);
    await act(async () => source.dropStreams());
    await stepUi(LIVE_SETTLE_MS);
    for (const hash of ["#/items/T4", "#/todos"]) {
      await go(hash);
      await stepUi(1_000);
    }
    expect(view.getByTestId("connection-banner").closest("[role=status], [aria-live]")).toBeNull();
    expect(view.getByTestId("connection-status")).toBe(region);
    expect(region.getAttribute("aria-live")).toBe("polite");
    source.setStreamDown(false);
    await stepUi(BACKOFF_MAX_MS);
    expect(said).toEqual(["", "연결 끊김", ""]);
  });

  test("kept copy two minutes old draws rows immediately and updates freshness after catchup", async () => {
    const { items, copyIn } = keptCopies();
    const first = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const stop = new Live(new Store(first, { stored: copyIn() })).start();
    await stepUi(100);
    stop();
    const key = storedKey("https://hub.test", false);
    const kept = JSON.parse(items.get(key) ?? "null");
    kept.routes.items.receivedAt -= 120;
    items.set(key, JSON.stringify(kept));

    setWide(true);
    window.history.replaceState(null, "", "/app/#/todos");
    const source = new SyntheticSource({ scene: first.scene, live: "down" });
    const read = vi.spyOn(source, "read");
    const view = render(<App store={new Store(source, { stored: copyIn() })} />);
    const line = () => view.queryByTestId("freshness-line")?.textContent ?? "";
    const words = trackWords(view.container, line);
    expect(view.getAllByTestId("todo-row").length).toBeGreaterThan(0);
    expect(read).not.toHaveBeenCalled();
    expect(view.queryByTestId("connection-banner")).toBeNull();
    await stepUi(LIVE_SETTLE_MS * 2);
    expect(line()).toBe("갱신 지연");
    expect(view.getByTestId("connection-banner").textContent).toContain(`마지막 갱신 ${clockAt(kept.routes.items.receivedAt, nowSeconds())}`);
    source.setStreamDown(false);
    await stepUi(LIVE_SETTLE_MS * 10);
    expect(line()).toBe("");
    expect(view.queryByTestId("connection-banner")).toBeNull();
    expect(words).toEqual(["갱신 지연", ""]);
  });

  test("failed open self-heals when core recovers, backs off when down, stops on 401/403, and shows 읽기 실패", async () => {
    const c1 = flakyCore();
    const s1 = new Store(c1.source);
    const stop1 = new Live(s1, makeTab().host).start();
    await vi.advanceTimersByTimeAsync(100);
    expect(s1.status("items")).toBe("failed");
    expect(s1.live).toBe("open");
    await vi.advanceTimersByTimeAsync(15_000);
    c1.failing = false;
    await vi.advanceTimersByTimeAsync(60_000);
    for (const list of ["items", "agents"] as const) expect(s1.status(list)).toBe("ok");
    expect(s1.get("items")?.items.length).toBeGreaterThan(0);
    const steadyReads = c1.reads;
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(c1.reads).toBe(steadyReads);
    stop1();

    const c2 = flakyCore();
    const p2 = makeTab();
    const stop2 = new Live(new Store(c2.source), p2.host).start();
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    const tried = c2.reads;
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(c2.reads).toBe(tried);
    p2.show("hidden");
    p2.show("visible");
    await vi.advanceTimersByTimeAsync(100);
    expect(c2.reads).toBeGreaterThan(tried);
    p2.show("hidden");
    const hiddenReads = c2.reads;
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(c2.reads).toBe(hiddenReads);
    stop2();

    const c3 = flakyCore({ denied: true });
    const s3 = new Store(c3.source);
    const stop3 = new Live(s3, makeTab().host).start();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(s3.denied).toBe(true);
    const deniedReads = c3.reads;
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(c3.reads).toBe(deniedReads);
    stop3();

    const { view: vNarrow } = openUi(new SyntheticSource({ now: Math.floor(Date.now() / 1000), live: "down" }), "#/todos", false);
    const band = () => (vNarrow.getByTestId("freshness").hasAttribute("data-quiet") ? "" : vNarrow.getByTestId("freshness").textContent);
    const bands: (string | null)[] = [];
    for (let ms = 0; ms < 2_000; ms += 100) {
      await stepUi(100);
      if (vNarrow.container.querySelector("[data-testid=todo-row], [data-testid=goal-row]")) bands.push(band());
    }
    expect(bands.length).toBeGreaterThan(0);
    expect(bands.filter(Boolean)).toEqual([]);
    await stepUi(3_000);
    expect(band()).toBe("연결 중");
    (vNarrow.container as unknown) && document.body.innerHTML;
    document.body.innerHTML = "";

    const slowSrc = new SyntheticSource({ now: Math.floor(Date.now() / 1000), live: "down" });
    const { view: vSlow } = openUi(slowSrc, "#/todos", false);
    await stepUi(5_000);
    slowSrc.setStreamDown(false);
    await stepUi(30_000);
    expect(vSlow.getByTestId("freshness").hasAttribute("data-quiet") ? "" : vSlow.getByTestId("freshness").textContent).toBe("");
    document.body.innerHTML = "";

    for (const wide of [false, true]) {
      const cHeal = flakyCore();
      const { view: vHeal } = openUi(cHeal.source, "#/todos", wide);
      await stepUi(15_000);
      cHeal.failing = false;
      await stepUi(60_000);
      expect(vHeal.container.querySelectorAll("[data-testid=todo-row], [data-testid=goal-row]").length).toBeGreaterThan(0);
      expect(vHeal.queryByTestId("read-failed")).toBeNull();
      document.body.innerHTML = "";

      const cFail = flakyCore();
      const { view: vFail } = openUi(cFail.source, "#/todos", wide);
      await stepUi(1_000);
      const head = vFail.getByTestId("freshness");
      expect(head.textContent).not.toContain("불러오는 중");
      expect(head.textContent).not.toContain("연결 중");
      expect(head.textContent?.match(/읽기 실패/g)).toHaveLength(1);
      const page = document.body.textContent ?? "";
      expect(page).not.toContain("없음");
      expect(page).not.toContain("불러오는 중");
      expect(vFail.queryByTestId("home-mine")).toBeNull();
      expect(vFail.queryByText("할 일 추가")).toBeNull();
      expect(vFail.queryByTestId("count")).toBeNull();
      cFail.failing = false;
      await act(async () => {
        fireEvent.click(vFail.getByRole("button", { name: "다시 시도" }));
        await vi.advanceTimersByTimeAsync(100);
      });
      expect(vFail.container.querySelectorAll("[data-testid=todo-row], [data-testid=goal-row]").length).toBeGreaterThan(0);
      expect(vFail.queryByTestId("read-failed")).toBeNull();
      document.body.innerHTML = "";
    }
  });
});
