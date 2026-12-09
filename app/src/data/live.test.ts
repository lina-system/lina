import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { eventsUrl, HttpSource } from "./http-source";
import { BACKOFF_MAX_MS, backoffMs, Live, LIVE_SETTLE_MS, routesFor, type LiveHost } from "./live";
import { Store } from "./store";
import { AGENT_REPLY_DELTAS, STREAM_TICK_MS, SyntheticSource, TALK_FRAME_MS } from "./synthetic-source";

/** A tab whose visibility, `online` and `pageshow` the test sets; timers are vitest's fake ones. */
function tab(random = () => 0) {
  let visibility: DocumentVisibilityState = "visible";
  const listeners = new Map<string, Set<() => void>>();
  const on = (type: string, listener: () => void) => {
    if (!listeners.has(type)) listeners.set(type, new Set());
    listeners.get(type)?.add(listener);
  };
  const off = (type: string, listener: () => void) => listeners.get(type)?.delete(listener);
  const fire = (type: string) => {
    for (const listener of listeners.get(type) ?? []) listener();
  };
  const host: LiveHost = {
    document: {
      get visibilityState() {
        return visibility;
      },
      addEventListener: on,
      removeEventListener: off,
    } as unknown as LiveHost["document"],
    addEventListener: on,
    removeEventListener: off,
    setTimeout: (handler, ms) => setTimeout(handler, ms) as unknown as number,
    clearTimeout: (handle) => clearTimeout(handle),
    random,
  };
  return {
    host,
    fire,
    show(state: DocumentVisibilityState) {
      visibility = state;
      fire("visibilitychange");
    },
  };
}

/** Lets the stream's microtasks and the store's reads (all promise-based on the synthetic source) finish. */
async function settle() {
  for (let index = 0; index < 20; index += 1) await Promise.resolve();
}

async function step(ms: number) {
  await vi.advanceTimersByTimeAsync(ms);
  await settle();
}

describe("the change stream", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  test("one socket for the app: the first message is the tail, and the screens read once more after it", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const refresh = vi.spyOn(store, "refresh");
    const live = new Live(store, tab().host);
    const stop = live.start();
    await settle();
    expect(source.stream).toEqual([{ since: null, first: "tail", missed: 0, open: true }]);
    expect(store.live).toBe("open");
    expect(live.cursor).toMatch(/^s\.\d+\.0$/);
    expect(refresh).toHaveBeenCalledTimes(2);
    stop();
    expect(source.stream[0].open).toBe(false);
  });

  test("a reconnect with the cursor replays what was missed, and reads only what it touched", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const live = new Live(store, tab(() => 0).host);
    const stop = live.start();
    await settle();
    await store.refresh();
    store.ensure([["item", "T2"]]);
    await settle();
    const kept = live.cursor;

    source.dropStreams();
    // The reconnect lands inside the settle time, so the line never left 실시간 (lina-app#150).
    expect(store.live).toBe("open");
    const otherDevice = new SyntheticSource({ scene: source.scene });
    await otherDevice.answer("T2", { text: "폭도 봐 주세요" });
    const refresh = vi.spyOn(store, "refresh");
    const invalidate = vi.spyOn(store, "invalidate");

    await step(backoffMs(0, () => 0));
    expect(source.stream[1]).toEqual({ since: kept, first: "missed", missed: 1, open: true });
    expect(store.live).toBe("open");
    expect(refresh).not.toHaveBeenCalled();
    expect(invalidate).toHaveBeenCalledWith([["items"], ["items", "final:50"], ["item", "T2"]]);
    await settle();
    expect(store.get("item", "T2")?.state).toBe("done");
    expect(live.cursor).not.toBe(kept);
    stop();
  });

  test("a turn added to an agent's conversation elsewhere re-reads that agent's conversation only", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const stop = new Live(store, tab().host).start();
    await settle();
    const [first, second] = source.scene.agents.agents.map((agent) => agent.id);
    const before = { first: store.talkChanges(first), second: store.talkChanges(second), reads: source.reads };
    const otherDevice = new SyntheticSource({ scene: source.scene });
    const turn = await otherDevice.agentTalk(first, { message: "배포 순서는 정해졌어요?", after_this: false, images: [] });
    if (!turn.ok) throw new Error("the turn was refused");
    const frames = (async () => {
      for await (const _ of turn.events);
    })();
    await step(TALK_FRAME_MS * (AGENT_REPLY_DELTAS.length + 6));
    await frames;
    await step(STREAM_TICK_MS);
    expect(store.talkChanges(first)).toBe(before.first + 1);
    expect(store.talkChanges(second)).toBe(before.second);
    // A talk turn changes one list: the agents, whose newest message orders the sidebar (lina-app#468).
    expect(source.reads).toBe(before.reads + 1);
    const history = await source.agentTalkHistory(first);
    expect(history.kind === "data" && history.data.messages.at(-2)?.content).toBe("[LINA app]\n배포 순서는 정해졌어요?");
    stop();
  });

  test("the first tail makes the open conversation read its history again, and leaves the rows' last lines alone (lina-app#209)", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const [first] = source.scene.agents.agents.map((agent) => agent.id);
    const before = { window: store.talkWindowChanges(first), rows: store.talkChanges(first) };
    const stop = new Live(store, tab().host).start();
    await settle();
    expect(store.talkWindowChanges(first)).toBe(before.window + 1);
    expect(store.talkChanges(first)).toBe(before.rows);
    stop();
  });

  test("a resync reads every snapshot once", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const stop = new Live(store, tab().host).start();
    await settle();
    const refresh = vi.spyOn(store, "refresh");
    source.resyncStreams();
    await step(STREAM_TICK_MS * 10);
    expect(refresh).toHaveBeenCalledTimes(1);
    stop();
  });

  test("a since the stream no longer keeps gets one resync, which reads every snapshot once", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const live = new Live(store, tab().host);
    const stop = live.start();
    await settle();
    live.cursor = "s.999.4";
    source.dropStreams();
    const refresh = vi.spyOn(store, "refresh");
    await step(BACKOFF_MAX_MS);
    expect(source.stream[1]).toMatchObject({ since: "s.999.4", first: "resync" });
    expect(refresh).toHaveBeenCalledTimes(1);
    stop();
  });

  test("a failed connection waits longer each time, with jitter, and nothing polls meanwhile; a stream never open stays connecting", async () => {
    const source = new SyntheticSource({ live: "down" });
    const store = new Store(source);
    const stop = new Live(store, tab(() => 0).host).start();
    await settle();
    const reads = source.reads;
    // random 0 waits half of each doubled wait: 0.5 s, 1 s, 2 s, 4 s.
    await step(499);
    expect(source.stream).toHaveLength(1);
    await step(1);
    expect(source.stream).toHaveLength(2);
    await step(1_000);
    expect(source.stream).toHaveLength(3);
    await step(2_000);
    expect(source.stream).toHaveLength(4);
    await step(60_000);
    expect(source.stream.length).toBeLessThan(10);
    expect(source.reads).toBe(reads);
    // Nothing is late before the stream was ever open (lina-app#172).
    expect(store.live).toBe("connecting");
    source.setStreamDown(false);
    await step(BACKOFF_MAX_MS);
    expect(store.live).toBe("open");
    stop();
  });

  // lina-app#150: the header word follows the stream, but a drop the reconnect mends within the settle time never
  // shows, so 실시간 and 갱신 지연 cannot alternate faster than it.
  test("a drop mended within the settle time never says down; one that lasts says down after it, and open at once when mended", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const states: string[] = [];
    const setLive = store.setLive.bind(store);
    vi.spyOn(store, "setLive").mockImplementation((state) => {
      if (state !== store.live) states.push(state);
      setLive(state);
    });
    const stop = new Live(store, tab(() => 0).host).start();
    await settle();
    expect(store.live).toBe("open");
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
    stop();
  });

  test("the wait doubles up to the cap and jitters between half and all of it", () => {
    expect([0, 1, 2, 3].map((attempt) => backoffMs(attempt, () => 1))).toEqual([1_000, 2_000, 4_000, 8_000]);
    expect(backoffMs(20, () => 1)).toBe(BACKOFF_MAX_MS);
    expect(backoffMs(20, () => 0)).toBe(BACKOFF_MAX_MS / 2);
  });

  test("a hidden tab closes the socket; shown again or back online, it resumes from the cursor at once", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const page = tab();
    const live = new Live(store, page.host);
    const stop = live.start();
    await settle();
    page.show("hidden");
    expect(source.stream[0].open).toBe(false);
    await step(BACKOFF_MAX_MS * 2);
    expect(source.stream).toHaveLength(1);
    const kept = live.cursor;
    page.show("visible");
    await settle();
    expect(source.stream[1]).toMatchObject({ since: kept, first: "missed", open: true });
    source.dropStreams();
    page.fire("online");
    await settle();
    expect(source.stream).toHaveLength(3);
    expect(source.stream[2]).toMatchObject({ since: kept, open: true });
    stop();
  });
});

describe("what a change touches", () => {
  test("a work event names the open and final items and that item; worker and kanban events name nothing", () => {
    const store = { readIds: (name: string) => (name === "items" ? ["final:50"] : []) };
    expect(routesFor([{ source: "work", kind: "answered", id: "T4", at: 1 }], store)).toEqual([["items"], ["items", "final:50"], ["item", "T4"]]);
    expect(routesFor([{ source: "worker", kind: "exec_end", id: "job-1", at: 1 }], store)).toEqual([]);
    expect(routesFor([{ source: "kanban", kind: "moved", id: "k-102", at: null }], store)).toEqual([]);
  });

  test("a settings event reads the settings, the history lists a screen read and the model list", () => {
    const store = { readIds: () => [] };
    expect(routesFor([{ source: "settings", kind: "revised", id: "r4", at: 1 }], store)).toEqual([["settings"], ["settingsHistory", "5"], ["settingsHistory", "500"], ["settingsModels"]]);
  });

  test("a notice reads the list again and every older page already read", () => {
    const store = { readIds: (name: string) => (name === "notices" ? ["before:n1"] : []) };
    expect(routesFor([{ source: "work", kind: "notice", id: "n9", at: 1 }], store)).toEqual([["notices"], ["notices", "before:n1"]]);
  });

  test("a notices event names no snapshot route; a talk event reads the agents again (lina-app#468)", () => {
    const store = { readIds: () => [] };
    expect(routesFor([{ source: "notices", kind: "read", id: "owner", at: 1 }], store)).toEqual([]);
    expect(routesFor([{ source: "talk", kind: "message", id: "alpha", at: 1 }], store)).toEqual([["agents"]]);
  });

  test("a reports event reads the report again and every card's report list a screen read (lina-app#50)", () => {
    const store = { readIds: (name: string) => (name === "reports" ? ["k-101", "k-102"] : []) };
    expect(routesFor([{ source: "reports", kind: "updated", id: "rep_5e1f0a7c2b90", at: 1 }], store)).toEqual([["report", "rep_5e1f0a7c2b90"], ["reports", "k-101"], ["reports", "k-102"]]);
  });

  test("a reports event reads again each version of that report a screen read, whose history and newest move too, and no other report (lina-app#274)", () => {
    const store = { readIds: (name: string) => (name === "report" ? ["rep_a", "rep_a@1", "rep_a@3", "rep_ab@1", "rep_b@2"] : []) };
    expect(routesFor([{ source: "reports", kind: "updated", id: "rep_a", at: 1 }], store)).toEqual([["report", "rep_a"], ["report", "rep_a@1"], ["report", "rep_a@3"]]);
  });
});

describe("the settings", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  test("another device's write reaches the page as a settings event; only the history read so far is read again", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const stop = new Live(store, tab().host).start();
    await settle();
    store.want([["settings"], ["settingsHistory", "5"]]);
    await settle();
    expect(store.get("settings")?.revision.id).toBe("r3");
    const invalidate = vi.spyOn(store, "invalidate");
    new SyntheticSource({ scene: source.scene }).settingsWrittenElsewhere();
    await step(STREAM_TICK_MS);
    expect(invalidate).toHaveBeenCalledWith([["settings"], ["settingsHistory", "5"], ["settingsHistory", "500"], ["settingsModels"]]);
    await settle();
    expect(store.get("settings")?.revision.id).toBe("r4");
    expect(store.get("settingsHistory", "5")?.revisions[0].rev).toBe("r4");
    expect(store.status("settingsHistory", "500")).toBe("pending");
    stop();
  });

  test("another device's model change reaches the model list too, so its warnings follow the new settings", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const stop = new Live(store, tab().host).start();
    await settle();
    store.want([["settings"], ["settingsModels"]]);
    await settle();
    const dsh = () => store.get("settingsModels")?.runners.find((runner) => runner.name === "dsh");
    expect(dsh()).toMatchObject({ model: "openai/model-d", usable: false });
    const other = new SyntheticSource({ scene: source.scene });
    await other.read("settings");
    expect(await other.patchSettings({ worker: { runners: { dsh: { model: "anthropic/model-a" } } } }, "r3")).toMatchObject({ ok: true });
    await step(STREAM_TICK_MS);
    await settle();
    expect(store.get("settings")?.revision.id).toBe("r4");
    expect(dsh()).toMatchObject({ model: "anthropic/model-a", usable: true, warning: null });
    expect(store.get("settingsModels")?.warnings.some((line) => line.includes("dsh"))).toBe(false);
    stop();
  });

  test("shown again reads the settings with the lists, once, including when the settings screen is open", async () => {
    const source = new SyntheticSource();
    const store = new Store(source);
    const page = tab();
    const stop = new Live(store, page.host).start();
    await settle();
    const read = vi.spyOn(source, "read");
    page.show("hidden");
    page.show("visible");
    await settle();
    expect(read.mock.calls.filter(([name]) => name === "settings")).toHaveLength(1);
    store.want([["settings"]]);
    await settle();
    read.mockClear();
    page.show("hidden");
    page.show("visible");
    await settle();
    expect(read.mock.calls.filter(([name]) => name === "settings")).toHaveLength(1);
    stop();
  });
});

describe("the core's socket", () => {
  test("goes to /api/lina/events on the page's origin with the one-use ticket and the cursor, never the token", () => {
    expect(eventsUrl("https://core.example/app/#/inbox", "tick et", "c2.abc")).toBe("wss://core.example/api/lina/events?ticket=tick+et&since=c2.abc");
    expect(eventsUrl("http://127.0.0.1:9119/app/?source=x", "tk", null)).toBe("ws://127.0.0.1:9119/api/lina/events?ticket=tk");
  });

  test("asks for a ticket first, passes each message on, and an error or close ends it once; closing it ourselves says nothing", async () => {
    const sockets: FakeSocket[] = [];
    class FakeSocket {
      onmessage: ((event: MessageEvent) => void) | null = null;
      onerror: (() => void) | null = null;
      onclose: ((event: CloseEvent) => void) | null = null;
      closed = 0;
      constructor(readonly url: string) {
        sockets.push(this);
      }
      close() {
        this.closed += 1;
      }
    }
    const posts: { url: string; token: string | undefined }[] = [];
    const fetchImpl = (async (url: string, init?: RequestInit) => {
      posts.push({ url, token: (init?.headers as Record<string, string>)["X-Hermes-Session-Token"] });
      return new Response(JSON.stringify({ ticket: "tk", expires_in: 30 }), { status: 200 });
    }) as typeof fetch;
    const source = new HttpSource({ fetch: fetchImpl, token: () => "t", webSocket: FakeSocket as unknown as new (url: string) => WebSocket, location: { href: "http://h/app/" } });
    const messages: unknown[] = [];
    let closed = 0;
    source.changes("c2.x", { message: (message) => messages.push(message), closed: () => (closed += 1) });
    await vi.waitFor(() => expect(sockets).toHaveLength(1));
    expect(posts).toEqual([{ url: "/api/lina/events/ticket", token: "t" }]);
    expect(sockets[0].url).toBe("ws://h/api/lina/events?ticket=tk&since=c2.x");
    sockets[0].onmessage?.({ data: JSON.stringify({ cursor: "c2.y", events: [] }) } as MessageEvent);
    sockets[0].onerror?.();
    sockets[0].onclose?.({ code: 1006 } as CloseEvent);
    expect(messages).toEqual([{ cursor: "c2.y", events: [] }]);
    expect(closed).toBe(1);

    const mine = source.changes(null, { message: () => {}, closed: () => (closed += 1) });
    await vi.waitFor(() => expect(sockets).toHaveLength(2));
    mine.close();
    sockets[1].onclose?.({ code: 1000 } as CloseEvent);
    expect(sockets[1].closed).toBe(1);
    expect(closed).toBe(1);

    source.changes(null, { message: () => {}, closed: () => (closed += 1) });
    await vi.waitFor(() => expect(sockets).toHaveLength(3));
    sockets[2].onmessage?.({ data: "not json" } as MessageEvent);
    expect(closed).toBe(2);
  });

  test("treats a pre-open close with code 1006 after a 200 ticket as transient, not credential refusal", async () => {
    const sockets: { onclose: ((event: CloseEvent) => void) | null; close: () => void }[] = [];
    class FakeSocket {
      onopen: (() => void) | null = null;
      onclose: ((event: CloseEvent) => void) | null = null;
      onerror: (() => void) | null = null;
      onmessage: ((event: MessageEvent) => void) | null = null;
      close() {}
      constructor() {
        sockets.push(this);
      }
    }
    const fetchImpl = (async () => new Response(JSON.stringify({ ticket: "tk", expires_in: 30 }), { status: 200 })) as typeof fetch;
    const source = new HttpSource({ fetch: fetchImpl, token: () => "t", webSocket: FakeSocket as unknown as new (url: string) => WebSocket, location: { href: "http://h/app/" } });
    const refused: boolean[] = [];
    source.changes(null, { message: () => {}, closed: (isRefused) => refused.push(isRefused) });
    await vi.waitFor(() => expect(sockets).toHaveLength(1));
    sockets[0].onclose?.({ code: 1006 } as CloseEvent);
    expect(refused).toEqual([false]);
  });

  test("resuming after a credential refusal opens one socket and stop closes every opened socket", async () => {
    const sockets: { onclose: ((event: CloseEvent) => void) | null; closed: number; close: () => void }[] = [];
    class FakeSocket {
      onopen: (() => void) | null = null;
      onclose: ((event: CloseEvent) => void) | null = null;
      onerror: (() => void) | null = null;
      onmessage: ((event: MessageEvent) => void) | null = null;
      closed = 0;
      constructor() {
        sockets.push(this);
      }
      close() {
        this.closed += 1;
      }
    }
    const fetchImpl = (async (url: string) => {
      if (url.includes("/events/ticket")) {
        return new Response(JSON.stringify({ ticket: "tk", expires_in: 30 }), { status: 200 });
      }
      return new Response(JSON.stringify({ items: [], agents: [], notices: [] }), { status: 200 });
    }) as typeof fetch;
    const source = new HttpSource({ fetch: fetchImpl, token: () => "t", webSocket: FakeSocket as unknown as new (url: string) => WebSocket, location: { href: "http://h/app/" } });
    const store = new Store(source);
    const page = tab();
    const stop = new Live(store, page.host).start();
    await vi.waitFor(() => expect(sockets).toHaveLength(1));
    sockets[0].onclose?.({ code: 1008 } as CloseEvent);
    expect(store.denied).toBe(true);

    page.fire("online");
    await vi.waitFor(() => expect(sockets).toHaveLength(2));
    expect(sockets).toHaveLength(2);
    stop();
    expect(sockets[1].closed).toBe(1);
  });
});
