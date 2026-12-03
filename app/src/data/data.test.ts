import { describe, expect, test, vi } from "vitest";
import { bootstrapLabel, HttpSource } from "./http-source";
import { chooseSource } from "./select";
import { Store } from "./store";
import { BOARD_BASE, type ChangeMessage, type ItemTalkEvent, type TalkEvent } from "../api/client";
import { SCENE_COUNTS } from "../fixtures/synthetic";
import { STREAM_TICK_MS, SyntheticSource, TALK_FRAME_MS, TALK_REPLY_DELTAS } from "./synthetic-source";

test("reads each route on the core's path under /api/lina with the session token and the last ETag", async () => {
  const calls: { url: string; headers: Record<string, string> }[] = [];
  const fetchImpl = (async (url: string, init?: RequestInit) => {
    calls.push({ url, headers: { ...(init?.headers as Record<string, string>) } });
    if ((init?.headers as Record<string, string>)["If-None-Match"] === '"v1"') return new Response(null, { status: 304 });
    return new Response(JSON.stringify({ items: [] }), { status: 200, headers: { ETag: '"v1"' } });
  }) as typeof fetch;
  const source = new HttpSource({ fetch: fetchImpl, token: () => "token-a" });

  expect((await source.read("items")).kind).toBe("data");
  expect((await source.read("items")).kind).toBe("unchanged");
  await source.read("items", "final:50");
  await source.read("item", "a b");
  await source.read("agents");
  await source.read("checks");
  await source.read("modelsState");
  await source.read("reports", "k-101");

  expect(calls.map((call) => call.url)).toEqual([
    "/api/lina/work/items",
    "/api/lina/work/items",
    "/api/lina/work/items?final=true&limit=50",
    "/api/lina/work/items/a%20b",
    "/api/lina/agents",
    "/api/lina/status/checks",
    "/api/lina/models/state",
    "/api/lina/reports?item=k-101",
  ]);
  expect(calls[0].headers["X-Hermes-Session-Token"]).toBe("token-a");
  expect(calls[0].headers["If-None-Match"]).toBeUndefined();
  expect(calls[1].headers["If-None-Match"]).toBe('"v1"');
  expect(calls[2].headers["If-None-Match"]).toBeUndefined();
});

test("tells an unreachable core from a failed route, a refused token and a missing record", async () => {
  const offline = new HttpSource({ fetch: (async () => Promise.reject(new TypeError("network"))) as typeof fetch });
  expect(await offline.read("items")).toMatchObject({ kind: "failed", offline: true });
  const failing = new HttpSource({ fetch: (async (url: string) => new Response("{}", { status: url.endsWith("/status/checks") ? 500 : url.endsWith("/devices") ? 401 : 404 })) as typeof fetch });
  expect(await failing.read("checks")).toMatchObject({ kind: "failed", offline: false });
  expect(await failing.read("devices")).toMatchObject({ kind: "failed", denied: true });
  expect(await failing.read("item", "gone")).toMatchObject({ kind: "missing" });
});

// lina-app#181: the install's label in the head, as the core sets it on /app/ (lina#730).
test("reads the install label only in its agreed shape, trimmed, with an unknown kind as none", () => {
  expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "  시험 사본 ", kind: "test" } })).toEqual({ text: "시험 사본", kind: "test" });
  expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "실제 · 읽기 전용", kind: "real" } })).toEqual({ text: "실제 · 읽기 전용", kind: "real" });
  expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "사본" } })).toEqual({ text: "사본", kind: null });
  expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "사본", kind: "prod" } })).toEqual({ text: "사본", kind: null });
  expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "가".repeat(20) } })?.text).toBe("가".repeat(20));
  for (const value of [undefined, null, "시험 사본", [], {}, { text: 3 }, { text: "   " }, { text: "가".repeat(21) }]) {
    expect(bootstrapLabel({ __LINA_APP_LABEL__: value }), JSON.stringify(value)).toBeNull();
  }
  expect(bootstrapLabel({})).toBeNull();
});

test("picks the synthetic scene only when asked", () => {
  expect(chooseSource({ search: "?source=synthetic" }, undefined)).toBeInstanceOf(SyntheticSource);
  expect(chooseSource({ search: "" }, "synthetic")).toBeInstanceOf(SyntheticSource);
  expect(chooseSource({ search: "" }, undefined)).toBeInstanceOf(HttpSource);
});

test("&error=checks fails the checks read and leaves the other slow routes answering", async () => {
  const source = chooseSource({ search: "?source=synthetic&error=checks" }, undefined);
  expect(source).toBeInstanceOf(SyntheticSource);
  expect(await source.read("checks")).toMatchObject({ kind: "failed", offline: false });
  expect((await source.read("devices")).kind).toBe("data");
});

test("machines, OCX's state and checks are read on the same refresh, at most once a minute", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  try {
    const reads: string[] = [];
    const inner = new SyntheticSource();
    const source = new Proxy(inner, {
      get(target, key, receiver) {
        if (key !== "read") return Reflect.get(target, key, receiver);
        return (name: Parameters<SyntheticSource["read"]>[0], id?: string) => {
          reads.push(name);
          return target.read(name, id);
        };
      },
    });
    const store = new Store(source);
    const slow = () => ["devices", "modelsState", "checks"].map((route) => reads.filter((name) => name === route).length);
    await store.refresh();
    expect(slow()).toEqual([1, 1, 1]);
    expect(store.get("checks")?.checks).toHaveLength(SCENE_COUNTS.checks);
    expect(store.input().modelsState?.enabled).toBe(SCENE_COUNTS.modelsEnabled);
    for (let tick = 1; tick <= 5; tick += 1) {
      vi.advanceTimersByTime(10_000);
      await store.refresh();
    }
    expect(slow()).toEqual([1, 1, 1]);
    expect(reads.filter((name) => name === "items")).toHaveLength(12);
    vi.advanceTimersByTime(10_000);
    await store.refresh();
    expect(slow()).toEqual([2, 2, 2]);
  } finally {
    vi.useRealTimers();
  }
});

function recordingFetch(answer: (url: string) => Response) {
  const calls: { url: string; method: string; headers: Record<string, string>; body: unknown }[] = [];
  const fetchImpl = (async (url: string, init?: RequestInit) => {
    calls.push({ url, method: init?.method ?? "GET", headers: { ...(init?.headers as Record<string, string>) }, body: init?.body ? JSON.parse(String(init.body)) : undefined });
    return answer(url);
  }) as typeof fetch;
  return { calls, fetchImpl };
}

test("an answer posts one of option, text or rest to the item's answer route with the session token", async () => {
  const { calls, fetchImpl } = recordingFetch(() => new Response(JSON.stringify({ items: [] }), { status: 200 }));
  const source = new HttpSource({ fetch: fetchImpl, token: () => "token-a" });
  expect(await source.answer("T 2", { option: "금요일 오후" })).toEqual({ ok: true, data: { items: [] } });
  await source.answer("T2", { text: "네" });
  await source.answer("T2", { rest: "as_recommended" });
  expect(calls.map((call) => [call.method, call.url, call.body])).toEqual([
    ["POST", "/api/lina/work/items/T%202/answer", { option: "금요일 오후" }],
    ["POST", "/api/lina/work/items/T2/answer", { text: "네" }],
    ["POST", "/api/lina/work/items/T2/answer", { rest: "as_recommended" }],
  ]);
  expect(calls.every((call) => call.headers["X-Hermes-Session-Token"] === "token-a" && call.headers["Content-Type"] === "application/json")).toBe(true);
});

test("a refused write answers the core's status and its error message; no answer reads status 0", async () => {
  const refused = new HttpSource({ fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "not_waiting", message: "no open decision" } }), { status: 409 })).fetchImpl });
  expect(await refused.answer("T4", { text: "네" })).toEqual({ ok: false, status: 409, detail: "no open decision" });
  const broken = new HttpSource({ fetch: recordingFetch(() => new Response("oops", { status: 500 })).fetchImpl });
  expect(await broken.answer("T4", { text: "네" })).toEqual({ ok: false, status: 500, detail: null });
  const offline = new HttpSource({ fetch: (async () => Promise.reject(new TypeError("network"))) as typeof fetch });
  expect(await offline.answer("T4", { text: "네" })).toEqual({ ok: false, status: 0, detail: null });
});

test("an item posts its agent, text and due date to the items route and answers the row the list shows", async () => {
  const row = { id: "T40", kind: "todo", title: "영수증 정리", state: "waiting", detail: [], since: 1, line: "", agent: "ag-1", doer: null, on_person: true, goal_id: null, task_id: null, conversation_id: null, due: "2026-12-01" };
  const { calls, fetchImpl } = recordingFetch(() => new Response(JSON.stringify(row), { status: 201 }));
  const source = new HttpSource({ fetch: fetchImpl, token: () => "token-a" });
  expect(await source.addItem({ agent: "ag-1", text: "영수증 정리", due: "2026-12-01" })).toEqual({ ok: true, data: row });
  await source.addItem({ agent: "ag-1", text: "전화하기", due: null });
  expect(calls.map((call) => [call.method, call.url, call.body, call.headers["X-Hermes-Session-Token"]])).toEqual([
    ["POST", "/api/lina/work/items", { agent: "ag-1", text: "영수증 정리", due: "2026-12-01" }, "token-a"],
    ["POST", "/api/lina/work/items", { agent: "ag-1", text: "전화하기", due: null }, "token-a"],
  ]);
  const refused = new HttpSource({ fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "bad_request", message: "text is required" } }), { status: 400 })).fetchImpl });
  expect(await refused.addItem({ agent: "ag-1", text: "", due: null })).toEqual({ ok: false, status: 400, detail: "text is required" });
});

test("the synthetic copy adds an item to the list with a work event, and refuses empty text, a bad date and an unknown agent", async () => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] });
  try {
    const source = new SyntheticSource();
    const scene = source.scene;
    const agent = scene.agents.agents[0].id;
    const messages: ChangeMessage[] = [];
    const socket = source.changes(null, { message: (message) => messages.push(message), closed() {} });
    await Promise.resolve();
    const added = await source.addItem({ agent, text: "  영수증 정리  ", due: "2026-12-01" });
    expect(added).toMatchObject({ ok: true, data: { kind: "todo", title: "영수증 정리", due: "2026-12-01", agent, on_person: true, goal_id: null, state: "waiting" } });
    const id = added.ok ? added.data.id : "";
    expect(id).toMatch(/^T\d+$/);
    expect(scene.rows.find((row) => row.id === id)).toEqual(added.ok ? added.data : null);
    vi.advanceTimersByTime(STREAM_TICK_MS);
    expect(messages.flatMap((message) => ("events" in message ? message.events : []))).toContainEqual(expect.objectContaining({ source: "work", id }));
    socket.close();
    expect(await source.addItem({ agent, text: "   ", due: null })).toEqual({ ok: false, status: 400, detail: "text is required" });
    expect(await source.addItem({ agent, text: "전화하기", due: "12월 1일" })).toMatchObject({ ok: false, status: 400, detail: expect.any(String) });
    expect(await source.addItem({ agent, text: "가".repeat(2001), due: null })).toMatchObject({ ok: false, status: 400, detail: "text must be 1-2000 characters after trimming" });
    expect(await source.addItem({ agent: "ag-404", text: "전화하기", due: null })).toMatchObject({ ok: false, status: 404 });
    expect(scene.rows.filter((row) => row.title === "전화하기")).toEqual([]);
  } finally {
    vi.useRealTimers();
  }
});

test("the synthetic copy closes a wait with an option, with text or with the recommendation, and refuses what the wait does not offer", async () => {
  const source = new SyntheticSource();
  const wait = (id: string) => source.scene.rows.find((row) => row.id === id);
  expect(await source.answer("T2", { option: "없는 선택" })).toMatchObject({ ok: false, status: 400 });
  expect(await source.answer("T2", { option: "금요일 오후" })).toMatchObject({ ok: true });
  expect(wait("T2")).toMatchObject({ state: "done", on_person: false, todo: { answer: "금요일 오후", answered_by: "person" } });
  expect(await source.answer("T2", { text: "네" })).toMatchObject({ ok: false, status: 409 });
  expect(await source.answer("k-102-ask", { text: "  네, 여섯 자리까지요  " })).toMatchObject({ ok: true });
  expect(wait("k-102-ask")).toMatchObject({ state: "done", todo: { answer: "네, 여섯 자리까지요" } });
  expect(await source.answer("T404", { text: "네" })).toMatchObject({ ok: false, status: 404 });
});

test("the synthetic talk turn streams the core's frames one TALK_FRAME_MS apart, the same on every run", async () => {
  vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
  try {
    const runs: string[][] = [];
    for (const _run of [1, 2]) {
      vi.setSystemTime(new Date("2026-03-02T09:00:00Z"));
      const source = new SyntheticSource();
      const row = source.scene.rows.find((each) => each.id === "k-101")!;
      const result = await source.talk("k-101", { message: "  입력 폼 봐 주세요  ", after_this: false, images: [] });
      if (!result.ok) throw new Error("refused");
      const seen: TalkEvent[] = [];
      const reading = (async () => {
        for await (const event of result.events) seen.push(event);
      })();
      await vi.advanceTimersByTimeAsync(TALK_FRAME_MS - 1);
      expect(seen).toEqual([]);
      await vi.advanceTimersByTimeAsync(1);
      expect(seen.map((event) => event.event)).toEqual(["talk.started"]);
      await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 20);
      await reading;
      expect(seen.map((event) => event.event)).toEqual(["talk.started", "run.started", "message.started", ...TALK_REPLY_DELTAS.map(() => "assistant.delta"), "assistant.completed", "talk.carried", "run.completed", "done"]);
      const started = seen[0];
      expect(started.event === "talk.started" && started.data).toMatchObject({ item: { id: "k-101", title: row.title }, agent: row.doer ?? row.agent });
      const run = seen[1];
      expect(run.event === "run.started" && run.data.user_message).toEqual({ role: "user", content: "입력 폼 봐 주세요" });
      const completed = seen.find((event) => event.event === "assistant.completed");
      expect(completed?.event === "assistant.completed" && completed.data.content).toBe(TALK_REPLY_DELTAS.join(""));
      runs.push(seen.map((event) => JSON.stringify(event)));
    }
    expect(runs[0]).toEqual(runs[1]);
  } finally {
    vi.useRealTimers();
  }
});

test("the synthetic talk turn refuses like the core: one status per case", async () => {
  const cases = [
    [new SyntheticSource({ talk: "busy" }), "k-101", "안녕", 429, null],
    [new SyntheticSource({ talk: "down" }), "k-101", "안녕", 503, "gateway_unreachable"],
    [new SyntheticSource({ talk: "none" }), "k-101", "안녕", 409, "no_owning_agent"],
    [new SyntheticSource(), "T404", "안녕", 404, "unknown_item"],
    [new SyntheticSource(), "k-101", "   ", 400, "empty_message"],
    [new SyntheticSource(), "k-101", "가".repeat(4001), 413, "message_too_long"],
  ] as const;
  for (const [source, id, message, status, code] of cases) {
    expect(await source.talk(id, { message, after_this: false, images: [] })).toMatchObject({ ok: false, status, code });
  }
  const busy = chooseSource({ search: "?source=synthetic&talk=busy" });
  expect(busy instanceof SyntheticSource).toBe(true);
  expect(await busy.talk("k-101", { message: "안녕", after_this: false, images: [] })).toMatchObject({ ok: false, status: 429, code: null });
});

test("talk posts the message with the session token and reads the reply off the fetch body as server-sent events", async () => {
  const calls: { url: string; init: RequestInit }[] = [];
  const stream = 'event: talk.started\r\ndata: {"item":{"id":"T1","title":"t"},"agent":"a","session_id":"s"}\r\n\r\n: keepalive\r\n\r\nevent: assistant.delta\r\ndata: {"session_id":"s","run_id":"r","seq":1,"ts":1,"message_id":"m","delta":"안녕"}\r\n\r\n';
  const bytes = new TextEncoder().encode(stream);
  const fetchImpl = (async (url: string, init: RequestInit) => {
    calls.push({ url, init });
    if (url.includes("busy")) return new Response("gateway busy", { status: 429 });
    if (url.includes("none")) return new Response(JSON.stringify({ error: { code: "no_owning_agent", message: "x" } }), { status: 409 });
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        for (let at = 0; at < bytes.length; at += 7) controller.enqueue(bytes.slice(at, at + 7));
        controller.close();
      },
    });
    return new Response(body, { status: 200, headers: { "Content-Type": "text/event-stream" } });
  }) as typeof fetch;
  const source = new HttpSource({ fetch: fetchImpl, token: () => "token-a" });
  const result = await source.talk("T1", { message: "안녕", after_this: false, images: [] });
  if (!result.ok) throw new Error("refused");
  const events: ItemTalkEvent[] = [];
  for await (const event of result.events) events.push(event);
  expect(events.map((event) => event.event)).toEqual(["talk.started", "assistant.delta"]);
  expect(events[1].event === "assistant.delta" && events[1].data.delta).toBe("안녕");
  expect(calls[0].url).toBe("/api/lina/work/items/T1/talk");
  expect(calls[0].init.method).toBe("POST");
  expect(calls[0].init.body).toBe('{"message":"안녕","after_this":false,"images":[]}');
  expect((calls[0].init.headers as Record<string, string>)["X-Hermes-Session-Token"]).toBe("token-a");
  expect((calls[0].init.headers as Record<string, string>).Accept).toBe("text/event-stream");
  expect(await source.talk("busy", { message: "안녕", after_this: false, images: [] })).toEqual({ ok: false, status: 429, code: null, message: null });
  expect(await source.talk("none", { message: "안녕", after_this: false, images: [] })).toEqual({ ok: false, status: 409, code: "no_owning_agent", message: "x" });
});

test("stop posts no body and takes 204 as success", async () => {
  const calls: { url: string; init: RequestInit }[] = [];
  const fetchImpl = (async (url: string, init: RequestInit) => {
    calls.push({ url, init });
    return new Response(null, { status: 204 });
  }) as typeof fetch;
  const source = new HttpSource({ fetch: fetchImpl, token: () => "token-a" });
  expect(await source.stopAgentTalk("ag-1")).toEqual({ ok: true, data: null });
  expect(calls[0].url).toBe("/api/lina/agents/ag-1/talk/stop");
  expect(calls[0].init.method).toBe("POST");
  expect(calls[0].init.body).toBeUndefined();
  expect((calls[0].init.headers as Record<string, string>)["X-Hermes-Session-Token"]).toBe("token-a");
});

const WRITTEN = { ok: true, changes: [{ path: "devices.workers.machine-a.cap", from: 1, to: 2 }], revision: { id: "r4", at: 1, base: "r3", by: { kind: "app", principal: "owner", device: "laptop-a" } } };

test("a settings write is a merge patch (or a bare rollback) with the ETag of the settings read last as If-Match, never another revision's", async () => {
  let tag = '"r3-aaa"';
  const { calls, fetchImpl } = recordingFetch(() => {
    if (calls.at(-1)?.method === "GET") return new Response(JSON.stringify({ settings: {} }), { status: 200, headers: { ETag: tag } });
    return new Response(JSON.stringify(WRITTEN), { status: 200 });
  });
  const source = new HttpSource({ fetch: fetchImpl, token: () => "token-a" });
  await source.read("settings");
  const patch = { devices: { workers: { "machine-a": { cap: 2, fast: null } } } };
  expect(await source.patchSettings(patch, "r3")).toEqual({ ok: true, data: WRITTEN });
  tag = '"r4-bbb"';
  await source.read("settings");
  expect(await source.patchSettings(patch, "r3")).toEqual({ ok: false, status: 412, detail: null });
  await source.rollbackSettings("r4");
  expect(calls.slice(1).filter((call) => call.method !== "GET")).toEqual([
    {
      url: "/api/lina/work/settings",
      method: "PATCH",
      headers: { Accept: "application/json", "Content-Type": "application/merge-patch+json", "X-Hermes-Session-Token": "token-a", "If-Match": '"r3-aaa"' },
      body: patch,
    },
    {
      url: "/api/lina/work/settings/rollback",
      method: "POST",
      headers: { Accept: "application/json", "X-Hermes-Session-Token": "token-a", "If-Match": '"r4-bbb"' },
      body: undefined,
    },
  ]);
  // The read after a write sends the read's own tag, so the core answers with the new revision.
  expect(calls[2]).toMatchObject({ method: "GET", url: "/api/lina/work/settings", headers: { "If-None-Match": '"r3-aaa"' } });
});

test("the settings, their history by limit and the OCX model list are read on the settings schema's urls", async () => {
  const { calls, fetchImpl } = recordingFetch(() => new Response("{}", { status: 200 }));
  const source = new HttpSource({ fetch: fetchImpl });
  await source.read("settingsHistory", "5");
  await source.read("settingsHistory");
  await source.read("settingsModels");
  expect(calls.map((call) => call.url)).toEqual(["/api/lina/work/settings/history?limit=5", "/api/lina/work/settings/history?limit=5", "/api/lina/work/settings/models"]);
});

test("a refused settings write answers the core's status and detail: stale 412, invalid 422", async () => {
  const stale = new HttpSource({ fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "stale", message: "the settings changed since you read them (now r5): read again" } }), { status: 412 })).fetchImpl });
  expect(await stale.patchSettings({ worker: { default_runner: "codex" } }, "r4")).toEqual({ ok: false, status: 412, detail: "the settings changed since you read them (now r5): read again" });
  const invalid = new HttpSource({ fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "invalid", message: "worker.default_runner: runner 'omo' is off" } }), { status: 422 })).fetchImpl });
  expect(await invalid.rollbackSettings("r4")).toEqual({ ok: false, status: 422, detail: "worker.default_runner: runner 'omo' is off" });
});

test("the synthetic core takes a settings write only against the revision the page read, and refuses an invalid one", async () => {
  const source = new SyntheticSource();
  expect(await source.patchSettings({ worker: { default_runner: "codex" } }, "r3")).toMatchObject({ ok: false, status: 428 });
  await source.read("settings");
  expect(await source.patchSettings({ worker: { routing: [{ name: "docs", runner: "nobody" }] } }, "r3")).toEqual({ ok: false, status: 422, detail: "worker.routing[0].runner: unknown runner 'nobody'" });
  expect(await source.patchSettings({ devices: { workers: { 나침반: { cap: 2 } } } }, "r3")).toMatchObject({ ok: false, status: 422, detail: "devices.workers.나침반.cap: a person device takes no work" });
  const written = await source.patchSettings({ worker: { default_runner: "codex" } }, "r3");
  expect(written).toMatchObject({ ok: true, data: { changes: [{ path: "worker.default_runner", from: "omo", to: "codex" }], revision: { id: "r4", base: "r3", by: { kind: "app" } } } });
  expect(await source.patchSettings({ worker: { default_runner: "omo" } }, "r3")).toMatchObject({ ok: false, status: 412, detail: "the settings changed since you read them (now r4): read again" });
  const after = await source.read("settings");
  expect(after.kind === "data" ? after.data.settings.worker?.default_runner : null).toBe("codex");
  const history = await source.read("settingsHistory", "2");
  expect(history.kind === "data" ? history.data.revisions.map((line) => line.rev) : []).toEqual(["r4", "r3"]);
});

test("&settings=race: another device writes right after the page's first write lands, so the next one is not sent", async () => {
  const source = new SyntheticSource({ settings: "race" });
  await source.read("settings");
  expect(await source.patchSettings({ worker: { default_runner: "codex" } }, "r3")).toMatchObject({ ok: true, data: { revision: { id: "r4" } } });
  expect(source.scene.settings.history.at(-1)).toMatchObject({ rev: "r5", by: { device: "먹물" } });
  await source.read("settings");
  expect(await source.patchSettings({ worker: { default_runner: "dsh" } }, "r4")).toEqual({ ok: false, status: 412, detail: null });
  expect(source.settingsWrites).toEqual([{ kind: "patch", ifMatch: "r3", status: 200 }]);
});

test("&settings=ocx-down: the models view is the last good list, timed when it was read, with OCX's error", async () => {
  const source = new SyntheticSource({ settings: "ocx-down" });
  const read = await source.read("settingsModels");
  const view = read.kind === "data" ? read.data : null;
  expect(view?.errors).toEqual([{ source: "ocx", message: "ocx did not answer; the models are the last good list" }]);
  expect(view?.at).toBe(source.scene.settings.ocxReadAt);
  expect(view?.models).toHaveLength(3);
  const fine = await new SyntheticSource().read("settingsModels");
  expect(fine.kind === "data" ? fine.data.errors : null).toEqual([]);
});

test("a synthetic rollback writes the revision before as a new one, and a second rollback undoes the first", async () => {
  const source = new SyntheticSource();
  const before = structuredClone(source.scene.settings.revisions[3]);
  await source.read("settings");
  expect(await source.rollbackSettings("r3")).toMatchObject({ ok: true, data: { revision: { id: "r4", by: { kind: "rollback" } } } });
  expect(source.scene.settings.history.at(-1)).toMatchObject({ rev: "r4", rollback_of: "r3" });
  await source.read("settings");
  await source.rollbackSettings("r4");
  expect(source.scene.settings.revisions[5]).toEqual(before);
  const empty = new SyntheticSource({ settings: "empty" });
  await empty.read("settings");
  expect(await empty.rollbackSettings("r0")).toMatchObject({ ok: false, status: 422 });
});

test("the synthetic models view warns for each runner whose model does not run now, in the core's words", async () => {
  const source = new SyntheticSource();
  const read = await source.read("settingsModels");
  const view = read.kind === "data" ? read.data : null;
  expect(view?.models.map((model) => `${model.provider}/${model.id}`)).toEqual(["anthropic/model-a", "anthropic/model-b", "openai/model-c"]);
  expect(view?.runners.map((runner) => [runner.name, runner.state, runner.usable])).toEqual([
    ["omo", "ok", true],
    ["codex", "out_of_quota", false],
    ["dsh", "off", false],
  ]);
  expect(view?.fallback).toMatchObject({ model: "anthropic/model-b", usable: true, warning: null });
  expect(view?.warnings).toHaveLength(2);
});

test("restart and sign-in post to the device's routes with the session token", async () => {
  const answer = (url: string) =>
    new Response(JSON.stringify({ ok: true, device: "솔 방울", action: url.endsWith("/sign-in") ? "sign-in" : "restart", state: url.endsWith("/sign-in") ? "started" : "restarted", reason: null }), {
      status: url.endsWith("/sign-in") ? 202 : 200,
    });
  const { calls, fetchImpl } = recordingFetch(answer);
  const source = new HttpSource({ fetch: fetchImpl, token: () => "token-a" });
  expect(await source.restartDevice("솔 방울", "worker")).toMatchObject({ ok: true, data: { action: "restart", state: "restarted" } });
  expect(await source.signInDevice("솔 방울", "글결")).toMatchObject({ ok: true, data: { action: "sign-in", state: "started" } });
  expect(calls.map((call) => [call.method, call.url, call.body])).toEqual([
    ["POST", "/api/lina/devices/%EC%86%94%20%EB%B0%A9%EC%9A%B8/restart", { service: "worker" }],
    ["POST", "/api/lina/devices/%EC%86%94%20%EB%B0%A9%EC%9A%B8/sign-in", { runner: "글결" }],
  ]);
  expect(calls.every((call) => call.headers["X-Hermes-Session-Token"] === "token-a")).toBe(true);
});

test("sign-in waits and answers started, refuses one already running, an unknown machine and an unknown runner; restart takes worker or proxy", async () => {
  const source = new SyntheticSource();
  const machine = source.scene.devices.machines[0];
  const runner = machine.runners[0].name;
  const first = source.signInDevice(machine.name, runner);
  expect(await source.signInDevice(machine.name, runner)).toMatchObject({ ok: false, status: 409 });
  expect(await first).toMatchObject({ ok: true, data: { action: "sign-in", state: "started" } });
  expect(await source.signInDevice("없는 기기", runner)).toMatchObject({ ok: false, status: 404 });
  expect(await source.signInDevice(machine.name, "없는 실행기")).toMatchObject({ ok: false, status: 404 });
  expect(await source.restartDevice(machine.name, "proxy")).toMatchObject({ ok: true, data: { action: "restart", state: "restarted" } });
  expect(await source.restartDevice("없는 기기", "worker")).toMatchObject({ ok: false, status: 404 });
  expect(source.deviceWrites).toEqual([
    { device: machine.name, action: "sign-in", runner },
    { device: machine.name, action: "restart", service: "proxy" },
  ]);
});

test("a read that lands after another read of the same route keeps the data the first one brought", async () => {
  const source = new SyntheticSource();
  const store = new Store(source);
  store.want([["settingsModels"]]);
  await store.refresh();
  expect(store.status("settingsModels")).toBe("ok");
  expect(store.get("settingsModels")?.models).toHaveLength(3);
});

test("a route read once with ensure is read again with the lists, so a resync leaves it current (lina-app#209)", async () => {
  const source = new SyntheticSource();
  const store = new Store(source);
  await store.refresh();
  store.ensure([["item", "T2"]]);
  await vi.waitFor(() => expect(store.get("item", "T2")).toBeTruthy());
  expect(store.get("item", "T2")?.state).toBe("waiting");
  const otherDevice = new SyntheticSource({ scene: source.scene });
  await otherDevice.answer("T2", { text: "다른 기기에서 한 답" });
  expect(store.get("item", "T2")?.state).toBe("waiting");
  await store.refresh();
  expect(store.get("item", "T2")?.state).toBe("done");
});

test("a route read once with ensure whose read failed is healable and is read again (lina-app#209)", async () => {
  const inner = new SyntheticSource();
  let failing = true;
  const source = new Proxy(inner, {
    get(target, key, receiver) {
      if (key !== "read") return Reflect.get(target, key, receiver);
      return (name: Parameters<SyntheticSource["read"]>[0], id?: string) => {
        if (failing && name === "item" && id === "T2") return Promise.resolve({ kind: "failed", offline: false } as Awaited<ReturnType<SyntheticSource["read"]>>);
        return target.read(name, id);
      };
    },
  });
  const store = new Store(source);
  await store.refresh();
  expect(store.healable()).toBe(false);
  store.ensure([["item", "T2"]]);
  await vi.waitFor(() => expect(store.status("item", "T2")).toBe("failed"));
  expect(store.ensuredFailed()).toBe(true);
  expect(store.healable()).toBe(true);
  failing = false;
  await store.readFailed();
  expect(store.status("item", "T2")).toBe("ok");
  expect(store.ensuredFailed()).toBe(false);
  expect(store.healable()).toBe(false);
});

// lina-app#114: a report's own image route sits outside /api and admits a request by the session token header or the
// gate's cookie only, so an <img> pointed at it fails on a loopback core. The source reads the bytes itself.
describe("a report image", () => {
  const png = () => new Response(new Blob([new Uint8Array([137, 80, 78, 71])], { type: "image/png" }), { status: 200, headers: { "Content-Type": "image/png" } });
  const record = (answer: () => Response) => {
    const calls: { url: string; headers: Record<string, string>; credentials?: RequestCredentials }[] = [];
    const fetchImpl = (async (url: string, init?: RequestInit) => {
      calls.push({ url, headers: { ...(init?.headers as Record<string, string>) }, credentials: init?.credentials });
      return answer();
    }) as typeof fetch;
    return { calls, fetchImpl };
  };

  test("on a loopback core carries the session token in its header, never in the address, and draws from an object address it releases", async () => {
    const created = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:report-image-1");
    const revoked = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    try {
      const { calls, fetchImpl } = record(png);
      const image = await new HttpSource({ fetch: fetchImpl, token: () => "token-a" }).reportImage("rep_5e1f0a7c2b90", 2);
      expect(calls).toEqual([{ url: "/reports/rep_5e1f0a7c2b90/images/2", headers: { Accept: "image/*", "X-Hermes-Session-Token": "token-a" }, credentials: "same-origin" }]);
      expect(calls[0].url).not.toContain("token");
      expect(image).toMatchObject({ ok: true, url: "blob:report-image-1" });
      expect(created).toHaveBeenCalledTimes(1);
      if (image.ok) image.release();
      expect(revoked).toHaveBeenCalledWith("blob:report-image-1");
    } finally {
      created.mockRestore();
      revoked.mockRestore();
    }
  });

  test("a person picture carries the session token in its header, never in the address, and draws from an object address", async () => {
    const created = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:person-picture");
    try {
      const { calls, fetchImpl } = record(png);
      const image = await new HttpSource({ fetch: fetchImpl, token: () => "token-a" }).picture(`${BOARD_BASE}/person/avatar`);
      expect(calls).toEqual([{ url: `${BOARD_BASE}/person/avatar`, headers: { Accept: "image/*", "X-Hermes-Session-Token": "token-a" }, credentials: "same-origin" }]);
      expect(calls[0].url).not.toContain("token");
      expect(image).toMatchObject({ ok: true, url: "blob:person-picture" });
      expect(created).toHaveBeenCalledTimes(1);
    } finally {
      created.mockRestore();
    }
  });

  test("behind the gate sends no token, only the page's cookie, and reads a sign-in page or a refusal as not given", async () => {
    const created = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:report-image-2");
    try {
      const gated = record(png);
      expect(await new HttpSource({ fetch: gated.fetchImpl }).reportImage("rep_5e1f0a7c2b90", 0)).toMatchObject({ ok: true, url: "blob:report-image-2" });
      expect(gated.calls[0].headers).toEqual({ Accept: "image/*" });
      expect(gated.calls[0].credentials).toBe("same-origin");
      const signIn = record(() => new Response("<html>sign in</html>", { status: 200, headers: { "Content-Type": "text/html" } }));
      expect(await new HttpSource({ fetch: signIn.fetchImpl }).reportImage("rep_5e1f0a7c2b90", 0)).toEqual({ ok: false, status: 401 });
      const refused = record(() => new Response(JSON.stringify({ detail: "Unauthorized" }), { status: 401, headers: { "Content-Type": "application/json" } }));
      expect(await new HttpSource({ fetch: refused.fetchImpl, token: () => "stale" }).reportImage("rep_5e1f0a7c2b90", 0)).toEqual({ ok: false, status: 401 });
      const offline = new HttpSource({ fetch: (async () => Promise.reject(new TypeError("network"))) as typeof fetch });
      expect(await offline.reportImage("rep_5e1f0a7c2b90", 0)).toEqual({ ok: false, status: 0 });
      expect(created).toHaveBeenCalledTimes(1);
    } finally {
      created.mockRestore();
    }
  });
});
