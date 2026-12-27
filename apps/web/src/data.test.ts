import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { BOARD_BASE, type AgentTalkEvent, type ChangeMessage } from "../../client/src/api/client";
import { bootstrapLabel, HttpSource } from "../../client/src/data/http-source";
import { nextSeen } from "./data/seen";
import { chooseSource } from "./data/select";
import type { Source } from "../../client/src/data/source";
import { readSse, SseParser, type SseFrame } from "../../client/src/data/sse";
import { LIST_ROUTES, SLOW_ROUTES, Store } from "../../client/src/data/store";
import { STORED_FORMAT, storedCopy, storedKey, type StoredCopy } from "../../client/src/data/stored";
import { AGENT_REPLY_DELTAS, FIXTURE_REFERENCE, STREAM_TICK_MS, SyntheticSource, TALK_FRAME_MS } from "./data/synthetic-source";
import { REPORT_IDS } from "./fixtures/reports";
import { forgetToken, headerToken, readToken, TOKEN_KEY } from "../../client/src/data/token";
import { openGate, settle } from "./test/helpers";
import { APP_BUILD, APP_VERSION } from "./version";

function recordingFetch(answer: (url: string) => Response) {
  const calls: { url: string; method: string; headers: Record<string, string>; body: unknown; credentials?: RequestCredentials; signal?: AbortSignal | null }[] = [];
  const fetchImpl = (async (url: string, init?: RequestInit) => {
    calls.push({
      url,
      method: init?.method ?? "GET",
      headers: { ...(init?.headers as Record<string, string>) },
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
      credentials: init?.credentials,
      signal: init?.signal,
    });
    return answer(url);
  }) as typeof fetch;
  return { calls, fetchImpl };
}

function askedRoutes(source: Source): string[] {
  const names: string[] = [];
  const read = source.read.bind(source);
  source.read = ((name, id) => {
    names.push(id === undefined ? name : `${name}:${id}`);
    return read(name, id);
  }) as Source["read"];
  return names;
}

const slowNames = SLOW_ROUTES.map(([name, id]) => (id === undefined ? name : `${name}:${id}`));

describe("HttpSource, SyntheticSource and Store", () => {
  test("a late report answer discarded after a failed update cannot leave a retry without a body", async () => {
    const first = openGate(), id = "rep_000000000001";
    let reads = 0;
    const store = new Store(new HttpSource("web", { fetch: async (_url, init) => {
      const attempt = ++reads;
      if (attempt === 1) await first.promise;
      if (attempt === 2) return new Response(null, { status: 503 });
      if (new Headers(init?.headers).get("If-None-Match") === '"v1"') return new Response(null, { status: 304 });
      return Response.json({ id, title: "첫 보고" }, { headers: { ETag: '"v1"' } });
    } }));
    store.watchReportCard(id);
    store.reportsChanged([id]);
    await store.invalidate([["report", id]]);
    expect(store.status("report", id)).toBe("failed");
    first.open();
    await settle();
    expect(store.get("report", id)).toBeUndefined();
    await store.readFailed();
    expect(store.get("report", id)?.title).toBe("첫 보고");
    expect(store.status("report", id)).toBe("ok");
  });

  test("opening a synthetic report during a resync still delivers the body", async () => {
    const store = new Store(new SyntheticSource({ reports: true })), id = REPORT_IDS.long;
    store.watchReportCard(id);
    store.reportsChanged();
    store.want([["report", id]]);
    await settle();
    expect(store.get("report", id)?.title).toBe("가상 릴리스 변경 정리 · 중간 보고");
  });

  test("a failed click without a visible card stays eligible for healing and the pending refresh", async () => {
    const source = new SyntheticSource({ reports: true }), id = REPORT_IDS.long, paint = openGate();
    const store = new Store(source, { afterPaint: () => paint.promise }), refresh = store.refresh();
    await settle();
    vi.spyOn(source, "read").mockResolvedValueOnce({ kind: "failed", offline: false, at: 1 });
    store.want([["report", id]]);
    await settle();
    expect(store.status("report", id)).toBe("failed");
    expect.soft(store.healable()).toBe(true);
    paint.open();
    await refresh;
    expect(store.get("report", id)?.title).toBe("가상 릴리스 변경 정리 · 중간 보고");
    expect(store.healable()).toBe(false);
  });

  test("a failed card retries once when it returns to view, even if healing ran while hidden", async () => {
    const id = "rep_000000000002";
    let reads = 0;
    const store = new Store(new HttpSource("web", { fetch: async () =>
      ++reads === 1 ? new Response(null, { status: 503 }) : Response.json({ id, title: "다시 열린 보고" }),
    }));
    const hide = store.watchReportCard(id);
    await vi.waitFor(() => expect(store.status("report", id)).toBe("failed"));
    hide();
    await store.readFailed();
    expect(reads).toBe(1);
    store.watchReportCard(id);
    store.watchReportCard(id);
    await vi.waitFor(() => expect(store.get("report", id)?.title).toBe("다시 열린 보고"));
    expect(reads).toBe(2);
  });

  test("returning to a failed card joins a retry already in flight", async () => {
    const id = "rep_000000000003", retry = openGate();
    let reads = 0;
    const store = new Store(new HttpSource("web", { fetch: async () => {
      if (++reads === 1) return new Response(null, { status: 503 });
      await retry.promise;
      return Response.json({ id, title: "복구된 보고" });
    } }));
    const hide = store.watchReportCard(id);
    await vi.waitFor(() => expect(store.status("report", id)).toBe("failed"));
    const healing = store.readFailed();
    await vi.waitFor(() => expect(reads).toBe(2));
    hide();
    store.watchReportCard(id);
    retry.open();
    await healing;
    expect(reads).toBe(2);
    expect(store.get("report", id)?.title).toBe("복구된 보고");
  });

  test("the badge count and an opened item go to the core's outgoing routes", async () => {
    const { calls, fetchImpl } = recordingFetch((url) => Response.json(url.endsWith("/badge") ? { count: 2 } : { ok: true, dropped: 1 }));
    const source = new HttpSource("web", { fetch: fetchImpl }), seen = { item_kind: "report", item_id: "rep_1" };
    expect(await source.outgoingBadge()).toMatchObject({ kind: "data", data: { count: 2 } });
    expect(await source.markOutgoingSeen(seen)).toEqual({ ok: true, data: { ok: true, dropped: 1 } });
    expect(calls.map(({ method, url, body }) => [method, url, body])).toEqual([["GET", "/api/lina/outgoing/badge", undefined], ["POST", "/api/lina/outgoing/seen", seen]]);
  });

  test("a goal retry asks for a fresh list and cannot reuse a previous response", async () => {
    const responses = [Response.json({ items: [{ id: "G1" }] }, { headers: { ETag: "v1" } }), new Response(null, { status: 304 }), new Response(null, { status: 503 }), Response.json({}), Response.json({ items: [{ id: "G1" }] }, { status: 206 })];
    const source = new HttpSource("web", { fetch: async (url, init) => {
      expect(url).toBe("/api/lina/goals/items?kind=goal&agent=ag-1");
      expect(init?.cache).toBe("no-store");
      expect(new Headers(init?.headers).has("If-None-Match")).toBe(false);
      return responses.shift()!;
    } });
    expect(await source.freshGoals("ag-1")).toEqual([{ id: "G1" }]);
    for (let i = 0; i < 4; i++) expect(await source.freshGoals("ag-1")).toEqual([]);
    expect(responses).toHaveLength(0);
  });

  test("only the node list skips the browser's cache, whose copy holds an old reading's time", async () => {
    const asked: [string, RequestCache | undefined][] = [];
    const source = new HttpSource("web", { fetch: async (url, init) => { asked.push([String(url), init?.cache]); return Response.json({}); }, token: () => "token-a" });
    await source.read("devices");
    await source.read("agents");
    expect(asked).toEqual([["/api/lina/nodes", "no-store"], ["/api/lina/agents", "default"]]);
  });

  test("reads each route on /api/lina with token & ETag, and distinguishes offline/failed/denied/missing", async () => {
    const calls: { url: string; headers: Record<string, string> }[] = [];
    const fetchImpl = (async (url: string, init?: RequestInit) => {
      calls.push({ url, headers: { ...(init?.headers as Record<string, string>) } });
      if ((init?.headers as Record<string, string>)["If-None-Match"] === '"v1"') return new Response(null, { status: 304 });
      return new Response(JSON.stringify({ items: [] }), { status: 200, headers: { ETag: '"v1"' } });
    }) as typeof fetch;
    const source = new HttpSource("web", { fetch: fetchImpl, token: () => "token-a" });
    expect((await source.read("items")).kind).toBe("data");
    expect((await source.read("items")).kind).toBe("unchanged");
    await Promise.all([source.read("items", "final:50"), source.read("item", "a b"), source.read("agents"), source.read("reports", "k-101")]);
    expect(calls.map((call) => call.url)).toEqual(["/api/lina/goals/items", "/api/lina/goals/items", "/api/lina/goals/items?final=true&limit=50", "/api/lina/goals/items/a%20b", "/api/lina/agents", "/api/lina/reports?item=k-101"]);
    expect(calls[0].headers["X-Lina-Token"]).toBe("token-a");
    expect(calls[0].headers["If-None-Match"]).toBeUndefined();
    expect(calls[1].headers["If-None-Match"]).toBe('"v1"');
    expect(calls[2].headers["If-None-Match"]).toBeUndefined();

    const offline = new HttpSource("web", { fetch: (async () => Promise.reject(new TypeError("network"))) as typeof fetch });
    expect(await offline.read("items")).toMatchObject({ kind: "failed", offline: true });
    const failing = new HttpSource("web", { fetch: (async (url: string) => new Response("{}", { status: url.endsWith("/agents") ? 500 : url.endsWith("/notices") ? 401 : 404 })) as typeof fetch });
    expect(await failing.read("agents")).toMatchObject({ kind: "failed", offline: false });
    expect(await failing.read("notices")).toMatchObject({ kind: "failed", denied: true });
    expect(await failing.read("item", "gone")).toMatchObject({ kind: "missing" });
  });

  test("bootstrapLabel and chooseSource", () => {
    expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "  시험 사본 ", kind: "test" } })).toEqual({ text: "시험 사본", kind: "test" });
    expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "실제 · 읽기 전용", kind: "real" } })).toEqual({ text: "실제 · 읽기 전용", kind: "real" });
    expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "사본" } })).toEqual({ text: "사본", kind: null });
    expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "사본", kind: "prod" } })).toEqual({ text: "사본", kind: null });
    expect(bootstrapLabel({ __LINA_APP_LABEL__: { text: "가".repeat(20) } })?.text).toBe("가".repeat(20));
    for (const value of [undefined, null, "시험 사본", [], {}, { text: 3 }, { text: "   " }, { text: "가".repeat(21) }]) expect(bootstrapLabel({ __LINA_APP_LABEL__: value })).toBeNull();
    expect(bootstrapLabel({})).toBeNull();

    expect(chooseSource({ search: "?source=synthetic" }, undefined)).toBeInstanceOf(SyntheticSource);
    expect(chooseSource({ search: "" }, "synthetic")).toBeInstanceOf(SyntheticSource);
    expect(chooseSource({ search: "" }, undefined)).toBeInstanceOf(HttpSource);
  });

  test("settingsModels throttles to once a minute", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      const inner = new SyntheticSource();
      const reads = askedRoutes(inner);
      const store = new Store(inner);
      const slow = () => reads.filter((name) => name === "settingsModels").length;
      await store.refresh();
      expect(slow()).toBe(1);
      for (let tick = 1; tick <= 5; tick += 1) {
        vi.advanceTimersByTime(10_000);
        await store.refresh();
      }
      expect(slow()).toBe(1);
      expect(reads.filter((name) => name === "items" || name.startsWith("items:"))).toHaveLength(12);
      vi.advanceTimersByTime(10_000);
      await store.refresh();
      expect(slow()).toBe(2);
    } finally {
      vi.useRealTimers();
    }
  });

  test("answer and addItem HTTP writes, status errors, and synthetic validation", async () => {
    const ansRec = recordingFetch(() => new Response(JSON.stringify({ items: [] }), { status: 200 }));
    const src = new HttpSource("web", { fetch: ansRec.fetchImpl, token: () => "token-a" });
    expect(await src.answer("T 2", { option: "금요일 오후" })).toEqual({ ok: true, data: { items: [] } });
    await src.answer("T2", { text: "네" });
    await src.answer("T2", { rest: "as_recommended" });
    expect(ansRec.calls.map((c) => [c.method, c.url, c.body])).toEqual([
      ["POST", "/api/lina/goals/items/T%202/answer", { option: "금요일 오후" }],
      ["POST", "/api/lina/goals/items/T2/answer", { text: "네" }],
      ["POST", "/api/lina/goals/items/T2/answer", { rest: "as_recommended" }],
    ]);
    expect(ansRec.calls.every((c) => c.headers["X-Lina-Token"] === "token-a" && c.headers["Content-Type"] === "application/json")).toBe(true);

    expect(await new HttpSource("web", { fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "not_waiting", message: "no open decision" } }), { status: 409 })).fetchImpl }).answer("T4", { text: "네" })).toEqual({ ok: false, status: 409, detail: "no open decision", code: "not_waiting" });
    expect(await new HttpSource("web", { fetch: recordingFetch(() => new Response("oops", { status: 500 })).fetchImpl }).answer("T4", { text: "네" })).toEqual({ ok: false, status: 500, detail: null, code: null });
    expect(await new HttpSource("web", { fetch: (async () => Promise.reject(new TypeError("network"))) as typeof fetch }).answer("T4", { text: "네" })).toEqual({ ok: false, status: 0, detail: null });

    const row = { id: "T40", kind: "todo", title: "영수증 정리", state: "waiting", detail: [], since: 1, line: "", agent: "ag-1", doer: null, on_person: true, goal_id: null, task_id: null, conversation_id: null, due: "2026-12-01" };
    const addRec = recordingFetch(() => new Response(JSON.stringify(row), { status: 201 }));
    const addSrc = new HttpSource("web", { fetch: addRec.fetchImpl, token: () => "token-a" });
    expect(await addSrc.addItem({ agent: "ag-1", text: "영수증 정리", due: "2026-12-01" })).toEqual({ ok: true, data: row });
    await addSrc.addItem({ agent: "ag-1", text: "전화하기", due: null });
    expect(addRec.calls.map((c) => [c.method, c.url, c.body, c.headers["X-Lina-Token"]])).toEqual([
      ["POST", "/api/lina/goals/items", { agent: "ag-1", text: "영수증 정리", due: "2026-12-01" }, "token-a"],
      ["POST", "/api/lina/goals/items", { agent: "ag-1", text: "전화하기", due: null }, "token-a"],
    ]);
    expect(await new HttpSource("web", { fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "bad_request", message: "text is required" } }), { status: 400 })).fetchImpl }).addItem({ agent: "ag-1", text: "", due: null })).toEqual({ ok: false, status: 400, detail: "text is required", code: "bad_request" });

    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] });
    try {
      const syn = new SyntheticSource();
      const agent = syn.scene.agents.agents[0].id;
      const messages: ChangeMessage[] = [];
      const socket = syn.changes(null, { message: (m) => messages.push(m), closed() {} });
      await Promise.resolve();
      const added = await syn.addItem({ agent, text: "  영수증 정리  ", due: "2026-12-01" });
      expect(added).toMatchObject({ ok: true, data: { kind: "todo", title: "영수증 정리", due: "2026-12-01", agent, on_person: true, goal_id: null, state: "waiting" } });
      const id = added.ok ? added.data.id : "";
      expect(id).toMatch(/^T\d+$/);
      expect(syn.scene.rows.find((r) => r.id === id)).toEqual(added.ok ? added.data : null);
      vi.advanceTimersByTime(STREAM_TICK_MS);
      expect(messages.flatMap((m) => ("events" in m ? m.events : []))).toContainEqual(expect.objectContaining({ source: "goals", id }));
      socket.close();
      expect(await syn.addItem({ agent, text: "   ", due: null })).toEqual({ ok: false, status: 400, detail: "text is required" });
      expect(await syn.addItem({ agent, text: "전화하기", due: "12월 1일" })).toMatchObject({ ok: false, status: 400, detail: expect.any(String) });
      expect(await syn.addItem({ agent, text: "가".repeat(2001), due: null })).toMatchObject({ ok: false, status: 400, detail: "text must be 1-2000 characters after trimming" });
      expect(await syn.addItem({ agent: "ag-404", text: "전화하기", due: null })).toMatchObject({ ok: false, status: 404 });
      expect(syn.scene.rows.filter((r) => r.title === "전화하기")).toEqual([]);
    } finally {
      vi.useRealTimers();
    }

    const syn2 = new SyntheticSource();
    const wait = (id: string) => syn2.scene.rows.find((r) => r.id === id);
    expect(await syn2.answer("T2", { option: "없는 선택" })).toMatchObject({ ok: false, status: 400 });
    expect(await syn2.answer("T2", { option: "금요일 오후" })).toMatchObject({ ok: true });
    expect(wait("T2")).toMatchObject({ state: "done", on_person: false, todo: { answer: "금요일 오후", answered_by: "person" } });
    expect(await syn2.answer("T2", { text: "네" })).toMatchObject({ ok: false, status: 409 });
    expect(await syn2.answer("k-102-ask", { text: "  네, 여섯 자리까지요  " })).toMatchObject({ ok: true });
    expect(wait("k-102-ask")).toMatchObject({ state: "done", todo: { answer: "네, 여섯 자리까지요" } });
    expect(await syn2.answer("T404", { text: "네" })).toMatchObject({ ok: false, status: 404 });
  });

  test("cancelling targets the exact node and sign-in request and accepts an empty 204", async () => {
    const rec = recordingFetch(() => new Response(null, { status: 204 }));
    const result = await new HttpSource("web", { fetch: rec.fetchImpl }).cancelDeviceSignIn("box /1", "ask?#");
    expect(rec.calls.map((c) => [c.method, c.url, c.body])).toEqual([["POST", `${BOARD_BASE}/nodes/box%20%2F1/sign-in/ask%3F%23/cancel`, undefined]]);
    expect(rec.calls[0].headers["Content-Type"]).toBeUndefined();
    expect(result).toEqual({ ok: true, data: null });
  });

  test("a device sign-in names the tool in its body, and the synthetic node refuses a tool it does not report", async () => {
    const rec = recordingFetch(() => new Response(JSON.stringify({ ok: true, device: "box", action: "sign-in", state: "started" }), { status: 202 }));
    await new HttpSource("web", { fetch: rec.fetchImpl }).signInDevice("box 1", "codex");
    expect(rec.calls.map((c) => [c.method, c.url, c.body])).toEqual([["POST", `${BOARD_BASE}/nodes/box%201/sign-in`, { tool: "codex" }]]);

    const syn = new SyntheticSource();
    const node = syn.scene.devices.nodes.find((n) => n.tools.length > 0)!;
    expect(await syn.signInDevice(node.name, "nothing")).toMatchObject({ ok: false, status: 404, detail: "the machine reports no tool of this name" });
    expect(await syn.signInDevice(node.name, node.tools[0].name)).toMatchObject({ ok: true, data: { action: "sign-in", state: "started" } });
  });

  test("talk streaming, refusals, HTTP SSE talk and stopAgentTalk", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    try {
      const runs: string[][] = [];
      for (const _run of [1, 2]) {
        vi.setSystemTime(new Date("2026-03-02T09:00:00Z"));
        const source = new SyntheticSource();
        const row = source.scene.rows.find((each) => each.id === "k-101")!;
        const result = await source.talk("k-101", { parts: [{ type: "text", text: "  입력 폼 봐 주세요  " }], after_this: false });
        if (!result.ok) throw new Error("refused");
        const seen: AgentTalkEvent[] = [];
        const reading = (async () => { for await (const event of result.events) seen.push(event); })();
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS - 1);
        expect(seen).toEqual([]);
        await vi.advanceTimersByTimeAsync(1);
        expect(seen.map((e) => e.event)).toEqual(["talk.started"]);
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 20);
        await reading;
        expect(seen.map((e) => e.event)).toEqual(["talk.started", "run.started", "message.started", ...AGENT_REPLY_DELTAS.map(() => "assistant.delta"), "assistant.completed", "run.completed", "done"]);
        expect(seen[0].event === "talk.started" && seen[0].data).toMatchObject({ agent: row.doer ?? row.agent });
        expect(seen[1].event === "run.started" && seen[1].data.user_message).toEqual({ role: "user", content: "입력 폼 봐 주세요" });
        expect(seen.find((e) => e.event === "assistant.completed")?.data).toMatchObject({ content: AGENT_REPLY_DELTAS.join("") });
        runs.push(seen.map((e) => JSON.stringify(e)));
      }
      expect(runs[0]).toEqual(runs[1]);
    } finally {
      vi.useRealTimers();
    }

    for (const [source, id, message, status, code] of [
      [new SyntheticSource({ talk: "busy" }), "k-101", "안녕", 429, null],
      [new SyntheticSource({ talk: "down" }), "k-101", "안녕", 503, "gateway_unreachable"],
      [new SyntheticSource({ talk: "none" }), "k-101", "안녕", 409, "no_owning_agent"],
      [new SyntheticSource(), "T404", "안녕", 404, "unknown_item"],
      [new SyntheticSource(), "k-101", "   ", 400, "empty_message"],
      [new SyntheticSource(), "k-101", "가".repeat(4001), 413, "message_too_long"],
    ] as const) expect(await source.talk(id, { parts: [{ type: "text", text: message }], after_this: false })).toMatchObject({ ok: false, status, code });
    const busy = chooseSource({ search: "?source=synthetic&talk=busy" });
    expect(busy instanceof SyntheticSource).toBe(true);
    expect(await busy.talk("k-101", { parts: [{ type: "text", text: "안녕" }], after_this: false })).toMatchObject({ ok: false, status: 429, code: null });

    const stream = 'event: talk.started\r\ndata: {"agent":"a","session_id":"s"}\r\n\r\n: keepalive\r\n\r\nevent: assistant.delta\r\ndata: {"session_id":"s","run_id":"r","seq":1,"ts":1,"message_id":"m","delta":"안녕"}\r\n\r\n';
    const bytes = new TextEncoder().encode(stream);
    const calls: { url: string; init: RequestInit }[] = [];
    const http = new HttpSource("web", {
      fetch: (async (url: string, init: RequestInit) => {
        calls.push({ url, init });
        if (url.includes("busy")) return new Response("gateway busy", { status: 429 });
        if (url.includes("none")) return new Response(JSON.stringify({ error: { code: "no_owning_agent", message: "x" } }), { status: 409 });
        if (url.includes("/talk/stop")) return new Response(null, { status: 204 });
        const body = new ReadableStream<Uint8Array>({ start(c) { for (let at = 0; at < bytes.length; at += 7) c.enqueue(bytes.slice(at, at + 7)); c.close(); } });
        return new Response(body, { status: 200, headers: { "Content-Type": "text/event-stream" } });
      }) as typeof fetch,
      token: () => "token-a",
    });
    const res = await http.talk("T1", { parts: [{ type: "text", text: "안녕" }], after_this: false });
    if (!res.ok) throw new Error("refused");
    const events: AgentTalkEvent[] = [];
    for await (const e of res.events) events.push(e);
    expect(events.map((e) => e.event)).toEqual(["talk.started", "assistant.delta"]);
    expect(events[1].event === "assistant.delta" && events[1].data.delta).toBe("안녕");
    expect(calls[0].url).toBe("/api/lina/goals/items/T1/talk");
    expect(calls[0].init.method).toBe("POST");
    expect(calls[0].init.body).toBe('{"parts":[{"type":"text","text":"안녕"}],"after_this":false}');
    expect((calls[0].init.headers as Record<string, string>)["X-Lina-Token"]).toBe("token-a");
    expect((calls[0].init.headers as Record<string, string>).Accept).toBe("text/event-stream");
    expect(await http.talk("busy", { parts: [{ type: "text", text: "안녕" }], after_this: false })).toEqual({ ok: false, status: 429, code: null, message: null });
    expect(await http.talk("none", { parts: [{ type: "text", text: "안녕" }], after_this: false })).toEqual({ ok: false, status: 409, code: "no_owning_agent", message: "x" });
    expect(await http.stopAgentTalk("ag-1")).toEqual({ ok: true, data: null });
    expect(calls.at(-1)?.url).toBe("/api/lina/agents/ag-1/talk/stop");
    expect(calls.at(-1)?.init.method).toBe("POST");
    expect(calls.at(-1)?.init.body).toBeUndefined();
    expect(await http.stopAgentTalk("ag-1", "agent:ag-1:a&b")).toEqual({ ok: true, data: null });
    expect(calls.at(-1)?.url).toBe("/api/lina/agents/ag-1/talk/stop?message_id=agent%3Aag-1%3Aa%26b");
  });

  test("a source names its client once: the header goes out on talk, agentTalk, answer, addItem and rename, and the parts body on talk and agentTalk", async () => {
    const events = () => new Response(new ReadableStream<Uint8Array>({ start(c) { c.close(); } }), { status: 200, headers: { "Content-Type": "text/event-stream" } });
    const body = { parts: [{ type: "text" as const, text: "하나" }, { type: "text" as const, text: "둘" }], after_this: true };
    const web = recordingFetch(() => events());
    const asWeb = new HttpSource("web", { fetch: web.fetchImpl, token: () => "token-a" });
    await asWeb.agentTalk("ag-1", body);
    await asWeb.talk("T1", body);
    expect(web.calls.map((c) => [c.url, c.headers["X-Lina-Client"], c.body])).toEqual([
      ["/api/lina/agents/ag-1/talk", "web", body],
      ["/api/lina/goals/items/T1/talk", "web", body],
    ]);

    const answered = recordingFetch(() => new Response(JSON.stringify({ items: [] }), { status: 200 }));
    await new HttpSource("web", { fetch: answered.fetchImpl }).answer("T2", { text: "네" });
    await new HttpSource("glasses", { fetch: answered.fetchImpl }).answer("T2", { option: "화요일" });
    expect(answered.calls.map((c) => c.headers["X-Lina-Client"])).toEqual(["web", "glasses"]);

    const typed = recordingFetch(() => new Response(JSON.stringify({}), { status: 200 }));
    await new HttpSource("glasses", { fetch: typed.fetchImpl }).addItem({ agent: "ag-1", text: "전화하기", due: null });
    await new HttpSource("mobile", { fetch: typed.fetchImpl }).rename("G1", { title: "새 제목" });
    expect(typed.calls.map((c) => [c.url, c.headers["X-Lina-Client"]])).toEqual([
      ["/api/lina/goals/items", "glasses"],
      ["/api/lina/goals/items/G1/title", "mobile"],
    ]);
  });

  test("a talk body keeps its message id on both routes, and a request that gets no answer reads as status 0", async () => {
    const id = "0b9d1f8e-6a52-4c1e-9d3b-7f2a4c5e8b10", body = { parts: [{ type: "text" as const, text: "하나" }], after_this: false, id };
    const sent = recordingFetch(() => new Response(new ReadableStream<Uint8Array>({ start(c) { c.close(); } }), { status: 200, headers: { "Content-Type": "text/event-stream" } }));
    const http = new HttpSource("web", { fetch: sent.fetchImpl, token: () => "token-a" });
    await http.agentTalk("ag-1", body);
    await http.talk("T1", body);
    expect(sent.calls.map((c) => [c.url, (c.body as { id?: string }).id])).toEqual([["/api/lina/agents/ag-1/talk", id], ["/api/lina/goals/items/T1/talk", id]]);

    const dropped = new HttpSource("web", { fetch: (async () => { throw new TypeError("network"); }) as typeof fetch, token: () => "token-a" });
    expect(await dropped.agentTalk("ag-1", body)).toEqual({ ok: false, status: 0, code: null });
    const taken = new HttpSource("web", { fetch: (async () => new Response(JSON.stringify({ error: { code: "id_in_use", message: "x" } }), { status: 409 })) as typeof fetch, token: () => "token-a" });
    expect(await taken.agentTalk("ag-1", body)).toMatchObject({ ok: false, status: 409, code: "id_in_use" });
  });

  test("the synthetic core posts nothing for an id it already took: it answers duplicate with the first message id, and refuses an id of another agent or a bad one", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    try {
      const source = new SyntheticSource(), id = "0b9d1f8e-6a52-4c1e-9d3b-7f2a4c5e8b10", body = { parts: [{ type: "text" as const, text: "한 번만" }], after_this: false, id };
      const frames = async (result: Awaited<ReturnType<SyntheticSource["agentTalk"]>>) => {
        if (!result.ok) throw new Error("refused");
        const seen: AgentTalkEvent[] = [];
        const reading = (async () => { for await (const event of result.events) seen.push(event); })();
        await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 20);
        await reading;
        return seen;
      };
      const first = await frames(await source.agentTalk("ag-1", body));
      const firstId = first[0].event === "talk.started" ? first[0].data.message_id : undefined;
      const again = await frames(await source.agentTalk("ag-1", body));
      expect(again.map((event) => event.event)).toEqual(["talk.started", "done"]);
      expect(again[0]).toMatchObject({ data: { agent: "ag-1", message_id: firstId, delivery: "duplicate" } });
      const kept = (await source.agentTalkHistory("ag-1"));
      expect(kept.kind === "data" && kept.data.messages.filter((m) => m.role === "user" && m.text === "한 번만").map((m) => m.id)).toEqual([firstId]);

      expect(await source.agentTalk("ag-2", body)).toMatchObject({ ok: false, status: 409, code: "id_in_use" });
      expect(await source.agentTalk("ag-1", { ...body, id: "not-a-uuid" })).toMatchObject({ ok: false, status: 400, code: "invalid_talk_body" });
    } finally {
      vi.useRealTimers();
    }
  });

  test("the synthetic core reads a message's text parts joined by a blank line", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    try {
      const result = await new SyntheticSource().agentTalk("ag-1", { parts: [{ type: "text", text: "  하나" }, { type: "text", text: "둘  " }], after_this: false });
      if (!result.ok) throw new Error("refused");
      const seen: AgentTalkEvent[] = [];
      const reading = (async () => { for await (const event of result.events) seen.push(event); })();
      await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 20);
      await reading;
      expect(seen.find((e) => e.event === "run.started")?.data).toMatchObject({ user_message: { role: "user", content: "하나\n\n둘" } });
    } finally {
      vi.useRealTimers();
    }
  });

  test("settings HTTP + synthetic patches, rollbacks, models view and ensure healing", async () => {
    const written = { ok: true, changes: [{ path: "devices.nodes.machine-a.cap", from: 1, to: 2 }], revision: { id: "r4", at: 1, base: "r3", by: { kind: "app", principal: "owner", device: "laptop-a" } } };
    let tag = '"r3-aaa"';
    const rec = recordingFetch(() => (rec.calls.at(-1)?.method === "GET" ? new Response(JSON.stringify({ settings: {} }), { status: 200, headers: { ETag: tag } }) : new Response(JSON.stringify(written), { status: 200 })));
    const http = new HttpSource("web", { fetch: rec.fetchImpl, token: () => "token-a" });
    await http.read("settings");
    const patch = { devices: { nodes: { "machine-a": { cap: 2, fast: null } } } };
    expect(await http.patchSettings(patch, "r3")).toEqual({ ok: true, data: written });
    tag = '"r4-bbb"';
    await http.read("settings");
    expect(await http.patchSettings(patch, "r3")).toEqual({ ok: false, status: 412, detail: null });
    await http.rollbackSettings("r4");
    expect(rec.calls.slice(1).filter((c) => c.method !== "GET")).toEqual([
      { url: "/api/lina/settings", method: "PATCH", headers: { Accept: "application/json", "Content-Type": "application/merge-patch+json", "X-Lina-Token": "token-a", "If-Match": '"r3-aaa"' }, body: patch, credentials: "same-origin" },
      { url: "/api/lina/settings/rollback", method: "POST", headers: { Accept: "application/json", "X-Lina-Token": "token-a", "If-Match": '"r4-bbb"' }, body: undefined, credentials: "same-origin" },
    ]);
    expect(rec.calls[2]).toMatchObject({ method: "GET", url: "/api/lina/settings", headers: { "If-None-Match": '"r3-aaa"' } });

    const sUrls = recordingFetch(() => new Response("{}", { status: 200 }));
    const sSrc = new HttpSource("web", { fetch: sUrls.fetchImpl });
    await Promise.all([sSrc.read("settingsHistory", "5"), sSrc.read("settingsHistory"), sSrc.read("settingsModels")]);
    expect(sUrls.calls.map((c) => c.url)).toEqual(["/api/lina/settings/history?limit=5", "/api/lina/settings/history?limit=5", "/api/lina/settings/models"]);

    expect(await new HttpSource("web", { fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "stale", message: "the settings changed since you read them (now r5): read again" } }), { status: 412 })).fetchImpl }).patchSettings({ worker: { default_runner: "codex" } }, "r4")).toEqual({ ok: false, status: 412, detail: "the settings changed since you read them (now r5): read again", code: "stale" });
    expect(await new HttpSource("web", { fetch: recordingFetch(() => new Response(JSON.stringify({ error: { code: "invalid", message: "worker.default_runner: runner 'claude' is off" } }), { status: 422 })).fetchImpl }).rollbackSettings("r4")).toEqual({ ok: false, status: 422, detail: "worker.default_runner: runner 'claude' is off", code: "invalid" });

    const syn = new SyntheticSource();
    expect(await syn.patchSettings({ worker: { default_runner: "codex" } }, "r3")).toMatchObject({ ok: false, status: 428 });
    await syn.read("settings");
    expect(await syn.patchSettings({ worker: { routing: [{ name: "docs", runner: "nobody" }] } }, "r3")).toEqual({ ok: false, status: 422, detail: "worker.routing[0].runner: unknown runner 'nobody'" });
    expect(await syn.patchSettings({ devices: { nodes: { 나침반: { cap: 2 } } } }, "r3")).toMatchObject({ ok: false, status: 422, detail: "devices.nodes.나침반.cap: a person device takes no work" });
    expect(await syn.patchSettings({ worker: { default_runner: "codex" } }, "r3")).toMatchObject({ ok: true, data: { changes: [{ path: "worker.default_runner", from: "claude", to: "codex" }], revision: { id: "r4", base: "r3", by: { kind: "app" } } } });
    expect(await syn.patchSettings({ worker: { default_runner: "claude" } }, "r3")).toMatchObject({ ok: false, status: 412, detail: "the settings changed since you read them (now r4): read again" });
    const after = await syn.read("settings");
    expect(after.kind === "data" ? after.data.settings.worker?.default_runner : null).toBe("codex");
    const hist = await syn.read("settingsHistory", "2");
    expect(hist.kind === "data" ? hist.data.revisions.map((l) => l.rev) : []).toEqual(["r4", "r3"]);

    const race = new SyntheticSource({ settings: "race" });
    await race.read("settings");
    expect(await race.patchSettings({ worker: { default_runner: "codex" } }, "r3")).toMatchObject({ ok: true, data: { revision: { id: "r4" } } });
    expect(race.scene.settings.history.at(-1)).toMatchObject({ rev: "r5", by: { device: "먹물" } });
    await race.read("settings");
    expect(await race.patchSettings({ worker: { default_runner: "dsh" } }, "r4")).toEqual({ ok: false, status: 412, detail: null });
    expect(race.settingsWrites).toEqual([{ kind: "patch", ifMatch: "r3", status: 200 }]);

    const down = new SyntheticSource({ settings: "models-down" });
    const downRead = await down.read("settingsModels");
    const view = downRead.kind === "data" ? downRead.data : null;
    // As the core answers when it cannot read the gateway: no model, and nothing claimed about a saved one.
    expect(view?.errors).toEqual([{ source: "magpie", message: expect.any(String) }]);
    expect([view?.models, view?.warnings]).toEqual([[], []]);
    expect([...(view?.runners ?? []), view?.fallback].map((each) => [each?.state, each?.usable])).toEqual(Array(4).fill(["unknown", true]));

    const rbSrc = new SyntheticSource();
    const beforeRb = structuredClone(rbSrc.scene.settings.revisions[3]);
    await rbSrc.read("settings");
    expect(await rbSrc.rollbackSettings("r3")).toMatchObject({ ok: true, data: { revision: { id: "r4", by: { kind: "rollback" } } } });
    expect(rbSrc.scene.settings.history.at(-1)).toMatchObject({ rev: "r4", rollback_of: "r3" });
    await rbSrc.read("settings");
    await rbSrc.rollbackSettings("r4");
    expect(rbSrc.scene.settings.revisions[5]).toEqual(beforeRb);
    const emptyRb = new SyntheticSource({ settings: "empty" });
    await emptyRb.read("settings");
    expect(await emptyRb.rollbackSettings("r0")).toMatchObject({ ok: false, status: 422 });

    const mv = await new SyntheticSource().read("settingsModels");
    const mvData = mv.kind === "data" ? mv.data : null;
    expect(mvData?.errors).toEqual([]);
    expect(mvData?.models.map((m) => `${m.provider}/${m.id}`)).toEqual(["anthropic/model-a", "anthropic/model-b", "openai/model-c"]);
    expect(mvData?.runners.map((r) => [r.name, r.state, r.usable])).toEqual([["claude", "ok", true], ["codex", "out_of_quota", false], ["dsh", "off", false]]);
    expect(mvData?.fallback).toMatchObject({ model: "anthropic/model-b", usable: true, warning: null });
    expect(mvData?.warnings).toHaveLength(2);
    const worse = new SyntheticSource();
    await worse.read("settings");
    expect(await worse.patchSettings({ worker: { models: { fallback: "openai/model-d" }, runners: { dsh: { on: false } } } }, "r3")).toMatchObject({ ok: true });
    const both = await worse.read("settingsModels");
    expect(both.kind === "data" && both.data.runners.find((r) => r.name === "dsh")).toMatchObject({ usable: false, warning: "dsh 모델이 꺼져 있습니다 · 다음 실행은 openai/model-d로 갑니다" });

    const store = new Store(new SyntheticSource());
    store.want([["settingsModels"]]);
    await store.refresh();
    expect(store.status("settingsModels")).toBe("ok");
    expect(store.get("settingsModels")?.models).toHaveLength(3);

    const eSrc = new SyntheticSource();
    const eStore = new Store(eSrc);
    await eStore.refresh();
    eStore.ensure([["item", "T2"]]);
    await vi.waitFor(() => expect(eStore.get("item", "T2")).toBeTruthy());
    expect(eStore.get("item", "T2")?.state).toBe("waiting");
    await new SyntheticSource({ scene: eSrc.scene }).answer("T2", { text: "다른 기기에서 한 답" });
    expect(eStore.get("item", "T2")?.state).toBe("waiting");
    await eStore.refresh();
    expect(eStore.get("item", "T2")?.state).toBe("done");

    const fInner = new SyntheticSource();
    let failingItem = true;
    const fSrc = new Proxy(fInner, { get: (t, k, r) => k !== "read" ? Reflect.get(t, k, r) : (n: Parameters<SyntheticSource["read"]>[0], id?: string) => (failingItem && n === "item" && id === "T2" ? Promise.resolve({ kind: "failed", offline: false } as Awaited<ReturnType<SyntheticSource["read"]>>) : t.read(n, id)) });
    const fStore = new Store(fSrc);
    await fStore.refresh();
    expect(fStore.healable()).toBe(false);
    fStore.ensure([["item", "T2"]]);
    await vi.waitFor(() => expect(fStore.status("item", "T2")).toBe("failed"));
    expect(fStore.ensuredFailed()).toBe(true);
    expect(fStore.healable()).toBe(true);
    failingItem = false;
    await fStore.readFailed();
    expect(fStore.status("item", "T2")).toBe("ok");
    expect(fStore.ensuredFailed()).toBe(false);
    expect(fStore.healable()).toBe(false);

    const nInner = new SyntheticSource();
    let failingNotices = true;
    const nSrc = new Proxy(nInner, { get: (t, k, r) => k !== "read" ? Reflect.get(t, k, r) : (n: Parameters<SyntheticSource["read"]>[0], id?: string) => (failingNotices && n === "notices" ? Promise.resolve({ kind: "failed", offline: false } as Awaited<ReturnType<SyntheticSource["read"]>>) : t.read(n, id)) });
    const nStore = new Store(nSrc);
    await nStore.refresh();
    expect(nStore.status("notices")).toBe("failed");
    expect(nStore.get("notices")).toBeUndefined();
    expect(nStore.healable()).toBe(true);
    failingNotices = false;
    await nStore.readFailed();
    expect(nStore.get("notices")?.unread).toBe(2);
    expect(nStore.healable()).toBe(false);
  });

  test("reportImage, person picture, gate cookie handling and headerToken control char guard", async () => {
    const png = () => new Response(new Blob([new Uint8Array([137, 80, 78, 71])], { type: "image/png" }), { status: 200, headers: { "Content-Type": "image/png" } });
    const created = vi.spyOn(URL, "createObjectURL").mockReturnValueOnce("blob:report-image-1").mockReturnValueOnce("blob:person-picture").mockReturnValueOnce("blob:report-image-2");
    const revoked = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    try {
      const r1 = recordingFetch(png), signal = new AbortController().signal;
      const img = await new HttpSource("web", { fetch: r1.fetchImpl, token: () => "token-a" }).reportImage("rep_5e1f0a7c2b90", 2, 7, signal);
      expect(r1.calls.map(({ url, headers, credentials }) => ({ url, headers, credentials }))).toEqual([{ url: "/api/lina/reports/rep_5e1f0a7c2b90/images/2?version=7", headers: { Accept: "image/*", "X-Lina-Token": "token-a" }, credentials: "same-origin" }]);
      expect(r1.calls[0].signal).toBe(signal);
      expect(img).toMatchObject({ ok: true, url: "blob:report-image-1" });
      if (img.ok) img.release();
      expect(revoked).toHaveBeenCalledWith("blob:report-image-1");

      const r2 = recordingFetch(png);
      expect(await new HttpSource("web", { fetch: r2.fetchImpl, token: () => "token-a" }).picture(`${BOARD_BASE}/person/avatar`)).toMatchObject({ ok: true, url: "blob:person-picture" });
      expect(r2.calls[0].headers).toEqual({ Accept: "image/*", "X-Lina-Token": "token-a" });
      expect(r2.calls[0].credentials).toBe("same-origin");

      const gated = recordingFetch(png);
      expect(await new HttpSource("web", { fetch: gated.fetchImpl }).reportImage("rep_5e1f0a7c2b90", 0, 1)).toMatchObject({ ok: true, url: "blob:report-image-2" });
      expect(gated.calls[0].headers).toEqual({ Accept: "image/*" });
      expect(gated.calls[0].credentials).toBe("same-origin");
      expect(await new HttpSource("web", { fetch: recordingFetch(() => new Response("<html>sign in</html>", { status: 200, headers: { "Content-Type": "text/html" } })).fetchImpl }).reportImage("rep_5e1f0a7c2b90", 0, 1)).toEqual({ ok: false, status: 401 });
      expect(await new HttpSource("web", { fetch: recordingFetch(() => new Response(JSON.stringify({ detail: "Unauthorized" }), { status: 401 })).fetchImpl, token: () => "stale" }).reportImage("rep_5e1f0a7c2b90", 0, 1)).toEqual({ ok: false, status: 401 });
      expect(await new HttpSource("web", { fetch: (async () => Promise.reject(new TypeError("network"))) as typeof fetch }).reportImage("rep_5e1f0a7c2b90", 0, 1)).toEqual({ ok: false, status: 0 });
      expect(created).toHaveBeenCalledTimes(3);
    } finally {
      created.mockRestore();
      revoked.mockRestore();
    }
    expect(headerToken("valid-token-123")).toBe(true);
    for (const bad of ["abc\ndef", "abc\rdef", "abc\0def", "abc\x7fdef"]) expect(headerToken(bad)).toBe(false);
  });
});

describe("first-screen route discipline", () => {
  const NOW = Math.floor(Date.now() / 1000);

  test("first paint reads lists, notices, and settings only; slow routes follow after paint unless wanted", async () => {
    expect(LIST_ROUTES).toEqual([["items"], ["items", "final:50"], ["agents"]]);
    expect(SLOW_ROUTES.map(([n]) => n)).toEqual(["settingsModels", "quota"]);

    const src1 = new SyntheticSource({ now: NOW });
    const names1 = askedRoutes(src1);
    const gate = openGate();
    const store1 = new Store(src1, { afterPaint: () => gate.promise });
    const refresh1 = store1.refresh();
    await vi.waitFor(() => expect(store1.version).toBe(1));
    expect(names1).toEqual(["items", "items:final:50", "agents", "settings", "notices"]);
    gate.open();
    await refresh1;
    expect(names1.slice(5)).toEqual(slowNames);

    const src2 = new SyntheticSource({ now: NOW });
    const names2 = askedRoutes(src2);
    const store2 = new Store(src2, { afterPaint: () => new Promise(() => {}) });
    void store2.refresh();
    store2.want([["settingsModels"]]);
    await vi.waitFor(() => expect(store2.version).toBeGreaterThan(0));
    expect(names2.filter((n) => n === "settingsModels")).toHaveLength(1);

    const src3 = new SyntheticSource({ now: NOW });
    const read3 = src3.read.bind(src3);
    const [stalled] = SLOW_ROUTES;
    src3.read = ((n, id) => (n === stalled[0] && id === stalled[1] ? new Promise(() => {}) : read3(n, id))) as Source["read"];
    const store3 = new Store(src3, { afterPaint: async () => {} });
    void store3.refresh();
    let started = false;
    void store3.painted.then(() => (started = true));
    await vi.waitFor(() => expect(started).toBe(true));
  });

  test("slow route keeps 1-minute pace unless replacement token forces reread", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      const src = new SyntheticSource({ now: NOW });
      const names = askedRoutes(src);
      const store = new Store(src, { afterPaint: async () => {} });
      await store.refresh();
      store.want([["settingsModels"]]);
      names.length = 0;
      await store.refresh();
      expect(names.filter((n) => n === "settingsModels")).toEqual([]);
      vi.setSystemTime(Date.now() + 61_000);
      await store.refresh();
      expect(names.filter((n) => n === "settingsModels")).toHaveLength(1);

      names.length = 0;
      store.credentialRefused();
      store.replaceToken();
      await store.refresh();
      expect(slowNames.every((n) => names.includes(n))).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });
});

test("a panel whose read a refused token stopped is read again with the new one", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  let refused = true;
  vi.spyOn(source, "read").mockImplementation(async (name, id) => refused ? { kind: "failed", offline: false, at: 0, denied: true } : read(name, id));
  const store = new Store(source);
  store.want([["automations", "ag-1"]]);
  await vi.waitFor(() => expect(store.status("automations", "ag-1")).toBe("failed"));
  refused = false;
  store.replaceToken();
  store.want([["automations", "ag-1"]]);
  await vi.waitFor(() => expect(store.status("automations", "ag-1")).toBe("ok"));
});

describe("stored copy", () => {
  const ORIGIN = "https://hub.test";
  const KEY = storedKey(ORIGIN, false);
  const LISTS = ["items", "items:final:50", "agents"];
  const host = {
    document: { visibilityState: "visible", addEventListener() {}, removeEventListener() {} } as unknown as Document,
    addEventListener() {},
    removeEventListener() {},
    setTimeout: (fn: () => void, ms: number) => setTimeout(fn, ms) as unknown as number,
    clearTimeout: (h: number) => clearTimeout(h),
    random: () => 0,
  };

  function memory(fail: { get?: boolean; set?: boolean } = {}) {
    const items = new Map([[TOKEN_KEY, "token-a"]]);
    return {
      items,
      getItem: (k: string) => { if (fail.get) throw new Error("storage refused"); return items.get(k) ?? null; },
      setItem: (k: string, v: string) => { if (fail.set) throw new DOMException("full", "QuotaExceededError"); items.set(k, v); },
      removeItem: (k: string) => { if (fail.get) throw new Error("storage refused"); items.delete(k); },
    };
  }

  function copyIn(storage: ReturnType<typeof memory>, app = "test-1", workOnly?: boolean): StoredCopy {
    const copy = storedCopy(new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => readToken(storage) }), { storage: () => storage, origin: ORIGIN, app, workOnly });
    if (!copy) throw new Error("expected copy");
    return copy;
  }

  async function openStored(source: Source, copy: StoredCopy | null) {
    const { Live } = await import("../../client/src/data/live");
    const store = new Store(source, { stored: copy });
    const drawn = { version: store.version, items: store.get("items") !== undefined };
    const stop = new Live(store, host).start();
    await settle(30);
    return { store, drawn, stop };
  }

  test("an answer that arrives after the device was forgotten saves nothing until a new token is kept", async () => {
    const storage = memory(), source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const { store, stop } = await openStored(source, copyIn(storage));
    expect(storage.items.has(KEY)).toBe(true);
    let answer = () => {};
    const late = new Promise<void>((resolve) => { answer = resolve; }), read = source.read.bind(source);
    vi.spyOn(source, "read").mockImplementation((async (...route: Parameters<typeof read>) => { await late; return read(...route); }) as typeof source.read);
    const reading = store.refresh();
    forgetToken(storage);
    store.signOut();
    expect(storage.items.has(KEY)).toBe(false);
    answer();
    await reading;
    expect(storage.items.has(KEY)).toBe(false);
    storage.items.set(TOKEN_KEY, "token-b");
    store.replaceToken();
    await store.refresh();
    expect(storage.items.has(KEY)).toBe(true);
    stop();
  });

  test("another open window does not save the lists again after the device was forgotten", async () => {
    const storage = memory(), source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const here = await openStored(new SyntheticSource({ scene: source.scene }), copyIn(storage)), other = await openStored(source, copyIn(storage));
    let answer = () => {};
    const late = new Promise<void>((resolve) => { answer = resolve; }), read = source.read.bind(source);
    vi.spyOn(source, "read").mockImplementation((async (...route: Parameters<typeof read>) => { await late; return read(...route); }) as typeof source.read);
    const reading = other.store.refresh(), before = other.store.version;
    forgetToken(storage);
    here.store.signOut();
    answer();
    await reading;
    expect(other.store.version).toBeGreaterThan(before);
    expect(storage.items.has(KEY)).toBe(false);
    here.stop();
    other.stop();
  });

  function askedWithStream(source: Source) {
    const names = askedRoutes(source);
    const atStream: number[] = [];
    const changes = source.changes.bind(source);
    source.changes = (since, handlers) => { atStream.push(names.length); return changes(since, handlers); };
    return { names, atStream };
  }

  async function firstVisit(storage: ReturnType<typeof memory>) {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const page = await openStored(source, copyIn(storage));
    page.stop();
    return source;
  }

  const kept = (storage: ReturnType<typeof memory>) => JSON.parse(storage.items.get(KEY) ?? "null");

  beforeEach(() => { vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout"] }); });
  afterEach(() => { vi.useRealTimers(); });

  test("restores snapshot before stream, fetches missed routes & unread notices, drops wrong version/resync, handles storage failures", async () => {
    const storage = memory();
    const first = await firstVisit(storage);
    const cursor = kept(storage).cursor;
    expect(cursor).toMatch(/^s\./);
    expect(Object.keys(kept(storage).routes)).toContain("notices");
    await new SyntheticSource({ scene: first.scene }).answer("T2", { text: "다른 기기에서" });

    const s1 = new SyntheticSource({ scene: first.scene });
    const a1 = askedWithStream(s1);
    const p1 = await openStored(s1, copyIn(storage));
    expect(p1.drawn).toEqual({ version: 1, items: true });
    expect(a1.atStream).toEqual([0]);
    expect(s1.stream[0]).toMatchObject({ since: cursor, first: "missed", missed: 1 });
    expect(a1.names.filter((n) => !slowNames.includes(n))).toEqual(["settings", "items", "items:final:50", "status"]);
    expect(a1.names.filter((n) => slowNames.includes(n))).toEqual(slowNames);
    expect(p1.store.catchingUp).toBe(false);
    expect(kept(storage).cursor).not.toBe(cursor);
    expect(p1.store.get("notices")?.unread).toBe(2);
    p1.stop();

    const older = kept(storage);
    delete older.routes.notices;
    storage.items.set(KEY, JSON.stringify(older));
    const sNotices = new SyntheticSource({ scene: first.scene });
    const nNames = askedRoutes(sNotices);
    const pNotices = await openStored(sNotices, copyIn(storage));
    expect(nNames).toContain("notices");
    expect(pNotices.store.get("notices")?.unread).toBe(2);
    pNotices.stop();

    const emptyStore = memory();
    const s0 = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const n0 = askedRoutes(s0);
    const p0 = await openStored(s0, copyIn(emptyStore));
    expect(p0.drawn).toEqual({ version: 0, items: false });
    expect(n0.slice(0, 3)).toEqual(LISTS);
    expect(kept(emptyStore)).toMatchObject({ format: STORED_FORMAT, app: "test-1", owner: null });
    p0.stop();

    storage.items.set(KEY, JSON.stringify({ ...kept(storage), cursor: "s.gone" }));
    const sResync = new SyntheticSource({ scene: first.scene });
    const aResync = askedWithStream(sResync);
    const pResync = await openStored(sResync, copyIn(storage));
    expect(pResync.drawn.items).toBe(true);
    expect(aResync.atStream).toEqual([0]);
    expect(sResync.stream[0].first).toBe("resync");
    expect(aResync.names.slice(0, 4)).toEqual(["settings", ...LISTS]);
    expect(pResync.store.catchingUp).toBe(false);
    pResync.stop();

    const full = memory({ set: true });
    full.items.set(KEY, storage.items.get(KEY) ?? "");
    const pFull = await openStored(new SyntheticSource({ scene: first.scene }), copyIn(full));
    expect(pFull.drawn.items).toBe(true);
    expect(full.items.has(KEY)).toBe(false);
    pFull.stop();

    const sVer = new SyntheticSource({ scene: first.scene });
    const nVer = askedRoutes(sVer);
    const pVer = await openStored(sVer, copyIn(storage, "test-2"));
    expect(pVer.drawn).toEqual({ version: 0, items: false });
    expect(nVer.slice(0, 3)).toEqual(LISTS);
    expect(kept(storage).app).toBe("test-2");
    pVer.stop();

    storage.items.set(KEY, JSON.stringify({ ...kept(storage), app: `${APP_VERSION}+0000000000000000000000000000000000000000` }));
    const sBuild = new SyntheticSource({ scene: first.scene });
    const nBuild = askedRoutes(sBuild);
    const pBuild = await openStored(sBuild, storedCopy(new HttpSource("web", { fetch: (() => Promise.reject(new Error("no core"))) as typeof fetch, token: () => "token-a" }), { storage: () => storage, origin: ORIGIN }));
    expect(pBuild.drawn).toEqual({ version: 0, items: false });
    expect(nBuild.slice(0, 3)).toEqual(LISTS);
    expect(kept(storage).app).toBe(APP_BUILD);
    pBuild.stop();

    const throwing = memory({ get: true, set: true });
    const sThrow = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const nThrow = askedRoutes(sThrow);
    const pThrow = await openStored(sThrow, copyIn(throwing));
    expect(nThrow.slice(0, 3)).toEqual(LISTS);
    expect(pThrow.store.live).toBe("open");
    expect(pThrow.store.get("items")).toBeDefined();
    pThrow.stop();

    const sSyn = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    expect(storedCopy(sSyn, { storage: () => emptyStore, origin: ORIGIN })).toBeNull();
    const synMem = memory();
    const pSyn = await openStored(sSyn, storedCopy(sSyn, { storage: () => synMem, origin: ORIGIN }));
    expect(pSyn.store.version).toBeGreaterThan(0);
    expect([...synMem.items.keys()]).toEqual([TOKEN_KEY]);
    pSyn.stop();
  });

  test("cursor waits for route reads to land; failed list or route leaves earlier cursor; settings are excluded; full vs work-only keys are isolated", async () => {
    const storage = memory();
    const first = await firstVisit(storage);
    const cursor = kept(storage).cursor;
    await new SyntheticSource({ scene: first.scene }).answer("T2", { text: "다른 기기에서" });
    const heldSrc = new SyntheticSource({ scene: first.scene });
    const readHeld = heldSrc.read.bind(heldSrc);
    const gate = openGate();
    heldSrc.read = ((n, id) => (n === "items" ? gate.promise.then(() => readHeld(n, id)) : readHeld(n, id))) as Source["read"];
    const pHeld = await openStored(heldSrc, copyIn(storage));
    expect(heldSrc.stream[0].missed).toBe(1);
    expect(kept(storage).cursor).toBe(cursor);
    expect(pHeld.store.catchingUp).toBe(true);
    gate.open();
    await settle(30);
    expect(kept(storage).cursor).not.toBe(cursor);
    pHeld.stop();

    const before = storage.items.get(KEY);
    const cursor2 = kept(storage).cursor;
    await new SyntheticSource({ scene: first.scene }).answer("k-102-ask", { text: "다른 기기에서" });
    const failSrc = new SyntheticSource({ scene: first.scene });
    const readFail = failSrc.read.bind(failSrc);
    failSrc.read = ((n, id) => (n === "items" ? Promise.resolve({ kind: "failed", offline: false, at: Math.floor(Date.now() / 1000) }) : readFail(n, id))) as Source["read"];
    const pFail = await openStored(failSrc, copyIn(storage));
    expect(pFail.store.status("items")).toBe("failed");
    expect(storage.items.get(KEY)).toBe(before);
    expect(kept(storage).cursor).toBe(cursor2);
    pFail.stop();

    const nextSrc = new SyntheticSource({ scene: first.scene });
    const nextNames = askedRoutes(nextSrc);
    const pNext = await openStored(nextSrc, copyIn(storage));
    expect(nextNames).toContain("items");
    expect(kept(storage).cursor).not.toBe(cursor2);
    pNext.stop();

    const noListMem = memory();
    const agFailSrc = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const readAg = agFailSrc.read.bind(agFailSrc);
    agFailSrc.read = ((n, id) => (n === "agents" ? Promise.resolve({ kind: "failed", offline: false, at: Math.floor(Date.now() / 1000) }) : readAg(n, id))) as Source["read"];
    const pAgFail = await openStored(agFailSrc, copyIn(noListMem));
    expect(pAgFail.store.status("agents")).toBe("failed");
    expect(noListMem.items.get(KEY)).toBeUndefined();
    pAgFail.stop();

    const setMem = memory();
    const setStore = new Store(new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), { stored: copyIn(setMem) });
    const { Live } = await import("../../client/src/data/live");
    const stopSet = new Live(setStore, host).start();
    setStore.want([["settings"], ["settingsHistory", "5"], ["settingsModels"], ["quota"]]);
    await settle(30);
    expect(setStore.get("quota")).toBeDefined();
    expect(setStore.get("settingsModels")).toBeDefined();
    expect(setStore.get("settings")).toBeDefined();
    setStore.refresh();
    await settle(30);
    expect(Object.keys(kept(setMem).routes).filter((k) => k.startsWith("settings") || k === "quota")).toEqual([]);
    stopSet();

    expect(storedKey(ORIGIN, false)).toBe(`lina-app:stored:${ORIGIN}`);
    expect(storedKey(ORIGIN, true)).toBe(`lina-app:stored:${ORIGIN}:work`);
    const isoMem = memory();
    const fullCopy = copyIn(isoMem, "test-1", false);
    const workCopy = copyIn(isoMem, "test-1", true);
    fullCopy.save({ cursor: "s.full", owner: "o", routes: { items: { data: { items: [] } }, agents: { data: { agents: [] } } } });
    expect(fullCopy.load()?.cursor).toBe("s.full");
    expect(workCopy.load()).toBeNull();
    expect(kept(isoMem).mode).toBe("full");
    workCopy.save({ cursor: "s.work", owner: "o", routes: { items: { data: {} }, agents: { data: {} } } });
    expect(workCopy.load()?.cursor).toBe("s.work");
    expect(fullCopy.load()?.cursor).toBe("s.full");
    isoMem.items.set(storedKey(ORIGIN, true), isoMem.items.get(KEY) ?? "");
    expect(workCopy.load()).toBeNull();
    expect(isoMem.items.has(storedKey(ORIGIN, true))).toBe(false);

    const legacyMem = memory();
    legacyMem.items.set(KEY, JSON.stringify({ format: STORED_FORMAT, app: "test-1", cursor: "s.old", owner: "o", routes: { items: { data: {} } } }));
    expect(copyIn(legacyMem).load()).toMatchObject({ cursor: "s.old" });
    legacyMem.items.set(storedKey(ORIGIN, true), legacyMem.items.get(KEY) ?? "");
    expect(copyIn(legacyMem, "test-1", true).load()).toBeNull();
  });
});

describe("SseParser, readSse and nextSeen", () => {
  const STREAM = 'event: talk.started\ndata: {"agent":"a"}\n\nevent: assistant.delta\ndata: {"delta":"안녕"}\n\nevent: done\ndata: {}\n\n';
  const FRAMES: SseFrame[] = [{ event: "talk.started", data: '{"agent":"a"}' }, { event: "assistant.delta", data: '{"delta":"안녕"}' }, { event: "done", data: "{}" }];
  const parseChunks = (chunks: readonly string[]) => { const p = new SseParser(); return [...chunks.flatMap((c) => p.push(c)), ...p.end()]; };

  test("SseParser and readSse handle arbitrary splits, CRLF/CR, comments, multi-line data and UTF-8 byte splits", async () => {
    expect(parseChunks([STREAM])).toEqual(FRAMES);
    for (let size = 1; size <= STREAM.length; size += 1) {
      const chunks: string[] = [];
      for (let at = 0; at < STREAM.length; at += size) chunks.push(STREAM.slice(at, at + size));
      expect(parseChunks(chunks)).toEqual(FRAMES);
    }
    const crlf = STREAM.replaceAll("\n", "\r\n");
    expect(parseChunks([crlf])).toEqual(FRAMES);
    expect(parseChunks(crlf.split(/(?<=\r)/))).toEqual(FRAMES);
    expect(parseChunks([STREAM.replaceAll("\n", "\r")])).toEqual(FRAMES);
    expect(parseChunks([": keepalive\n\nevent: done\n: still here\ndata: {}\n\n:\n\n"])).toEqual([{ event: "done", data: "{}" }]);
    expect(parseChunks(["event: assistant.completed\ndata: 첫 줄\ndata:  둘째 줄\ndata\ndata:셋째\n\n"])).toEqual([{ event: "assistant.completed", data: "첫 줄\n 둘째 줄\n\n셋째" }]);
    expect(parseChunks(["data: 1\n\ndata: 2\n"])).toEqual([{ event: "message", data: "1" }]);

    const bytes = new TextEncoder().encode(STREAM);
    const body = new ReadableStream<Uint8Array>({ start(c) { for (const b of bytes) c.enqueue(Uint8Array.of(b)); c.close(); } });
    const out: SseFrame[] = [];
    for await (const f of readSse(body)) out.push(f);
    expect(out).toEqual(FRAMES);
  });

  test("nextSeen advances only when drawn with a newer message time", () => {
    const k = new Map([["a", 10]]);
    expect(nextSeen(k, "b", 20, true)).toEqual(new Map([["a", 10], ["b", 20]]));
    expect(nextSeen(k, "a", 30, true)).toEqual(new Map([["a", 30]]));
    expect(nextSeen(k, "b", 20, false)).toBe(k);
    expect(nextSeen(k, "a", 30, false)).toBe(k);
    expect(nextSeen(k, null, 20, true)).toBe(k);
    expect(nextSeen(k, "b", null, true)).toBe(k);
    expect(nextSeen(k, "a", 10, true)).toBe(k);
  });
});

describe("pictures and references of the write field", () => {
  test("HttpSource asks a message's picture and what @ names with the token header, and a picture it cannot show is a failure", async () => {
    const created = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:talk-picture");
    try {
      const png = recordingFetch(() => new Response(new Blob([new Uint8Array([137, 80, 78, 71])], { type: "image/png" }), { status: 200, headers: { "Content-Type": "image/png" } }));
      const picture = await new HttpSource("web", { fetch: png.fetchImpl, token: () => "token-a" }).talkImage("ag-1", "msg/1", 1);
      expect(picture).toMatchObject({ ok: true, url: "blob:talk-picture" });
      expect(png.calls.map(({ url, headers, credentials }) => ({ url, headers, credentials }))).toEqual([{ url: `${BOARD_BASE}/agents/ag-1/talk/messages/msg%2F1/images/1`, headers: { Accept: "image/*", "X-Lina-Token": "token-a" }, credentials: "same-origin" }]);

      const octet = recordingFetch(() => new Response(new Blob([new Uint8Array([1])]), { status: 200, headers: { "Content-Type": "application/octet-stream" } }));
      expect((await new HttpSource("web", { fetch: octet.fetchImpl, token: () => "token-a" }).talkImage("ag-1", "m", 0)).ok).toBe(false);

      const listed = recordingFetch(() => new Response(JSON.stringify({ files: [{ path: "docs/a b.md" }] }), { status: 200, headers: { "Content-Type": "application/json", ETag: '"t1"' } }));
      const http = new HttpSource("web", { fetch: listed.fetchImpl, token: () => "token-a" });
      expect(await http.talkReferences("ag-1", "a b&c")).toMatchObject({ kind: "data", data: { files: [{ path: "docs/a b.md" }] } });
      await http.talkReferences("ag-1", "a b&c");
      expect(listed.calls.map(({ url, headers }) => ({ url, headers }))).toEqual(Array(2).fill({ url: `${BOARD_BASE}/agents/ag-1/talk/references?q=a%20b%26c`, headers: { Accept: "application/json", "X-Lina-Token": "token-a" } }));
    } finally { created.mockRestore(); }
  });

  test("the synthetic core keeps what was sent with text and parts, serves its pictures, lists work files and refuses over 20 MiB", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    try {
      const source = new SyntheticSource({ attached: true });
      const first = await source.agentTalkHistory("ag-1");
      if (first.kind !== "data") throw new Error("no history");
      const fixture = first.data.messages.find((m) => m.parts?.length);
      expect(fixture).toMatchObject({ role: "user", text: expect.any(String), parts: [{ type: "image" }, { type: "reference", kind: "file", target: FIXTURE_REFERENCE }] });
      expect(await source.talkImage("ag-1", fixture!.id, 0)).toMatchObject({ ok: true });
      expect(await source.talkImage("ag-1", fixture!.id, 1)).toMatchObject({ ok: false, status: 404 });

      expect(await source.talkReferences("ag-1", "RELEASE")).toMatchObject({ kind: "data", data: { files: [{ path: FIXTURE_REFERENCE }] } });
      const all = await source.talkReferences("ag-1", "");
      expect(all.kind === "data" ? all.data.files.length : 0).toBeGreaterThan(3);

      const url = "data:image/png;base64,AAAA";
      const sent = await source.agentTalk("ag-1", { parts: [{ type: "image", url }, { type: "reference", kind: "url", target: "https://example.com/a" }], after_this: false });
      if (!sent.ok) throw new Error("refused");
      const reading = (async () => { for await (const _event of sent.events) { /* drain */ } })();
      await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 20);
      await reading;
      const after = await source.agentTalkHistory("ag-1");
      const mine = after.kind === "data" ? after.data.messages.filter((m) => m.role === "user").at(-1) : undefined;
      expect(mine).toMatchObject({ text: "", parts: [{ type: "image" }, { type: "reference", kind: "url", target: "https://example.com/a" }] });
      expect(await source.talkImage("ag-1", mine!.id, 0)).toMatchObject({ ok: true, url });

      const big = await source.agentTalk("ag-1", { parts: [{ type: "image", url: `data:image/png;base64,${"A".repeat(20 * 1024 * 1024)}` }], after_this: false });
      expect(big).toMatchObject({ ok: false, status: 413, code: "image_too_large" });
    } finally { vi.useRealTimers(); }
  });
});

test("a refresh reads an ensured item by id when neither item list holds it", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  source.read = (async (name, id) => {
    const result = await read(name, id);
    if (name !== "items" || result.kind !== "data") return result;
    const list = result.data as { items: { id: string }[] };
    return { ...result, data: { ...list, items: list.items.filter((row) => row.id !== "T2") } };
  }) as typeof source.read;
  const store = new Store(source);
  await store.refresh();
  store.ensure([["item", "T2"]]);
  await vi.waitFor(() => expect(store.status("item", "T2")).toBe("ok"));
  expect(store.listed().some((row) => row.id === "T2")).toBe(false);
  await new SyntheticSource({ scene: source.scene }).answer("T2", { text: "다른 기기에서 한 답" });
  await store.refresh();
  expect(store.get("item", "T2")?.state).toBe("done");
});
