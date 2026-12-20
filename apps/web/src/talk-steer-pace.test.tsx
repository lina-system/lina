import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { sentMessageId, talkText, type AgentTalkEvent, type AgentTalkHistory } from "../../client/src/api/client";
import { APP_FIRST_LINE, SyntheticSource, TALK_FRAME_MS } from "./data/synthetic-source";
import { navigate } from "./router";
import { bubbleFrames, FAKE_TIMERS, openFakeApp, openGate, talkFrame, typeText } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const session = { session_id: "app-ag-1", run_id: "run-test", seq: 1, ts: 1 };
const started = (id: string, delivery?: "steered"): AgentTalkEvent => talkFrame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: id, ...(delivery ? { delivery } : {}) });
const msgStart = (id: string, extra?: Record<string, unknown>) => talkFrame("message.started", { ...session, message: { id, role: "assistant", ...extra } });
const delta = (id: string, text: string) => talkFrame("assistant.delta", { ...session, message_id: id, delta: text });
const doneMsg = (id: string, content: string) => talkFrame("assistant.completed", { ...session, message_id: id, content });
const runDone = (id: string) => talkFrame("run.completed", { ...session, message_id: id });
const toolEv = (phase: "started" | "completed", preview = "") => talkFrame(`tool.${phase}`, { ...session, call_id: "call-1", tool_name: "terminal", preview });
const stream = (gen: () => AsyncGenerator<AgentTalkEvent>) => ({ ok: true as const, events: gen() });
const steerOk = (id: string, onDone?: () => void) => stream(async function* () { yield started(id, "steered"); yield talkFrame("done", session); onDone?.(); });
const openTalk = async (src = new SyntheticSource()) => {
  const v = await openFakeApp("#/talk/ag-1", src);
  return { v, b: within(v.getByTestId("agent-talk")), root: () => v.getByTestId("agent-talk") };
};
const fieldOf = (box: ReturnType<typeof within>) => ({
  field: box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement,
  send: box.getByRole("button", { name: "보내기" }) as HTMLButtonElement,
});
const sendMsg = (box: ReturnType<typeof within>, text: string) => { typeText(fieldOf(box).field, text); fireEvent.click(fieldOf(box).send); };
const live = async (box: ReturnType<typeof within>) => {
  await act(async () => { await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 4); });
  expect(box.getByTestId("talk-live")).toBeTruthy();
};
const tickZero = () => act(async () => { await vi.advanceTimersByTimeAsync(0); });
const flush = async (ms = 6_000) => {
  await tickZero();
  for (let p = 0; p < ms; p += 1_000) await act(async () => { await vi.advanceTimersByTimeAsync(Math.min(1_000, ms - p)); });
};
const bubbleTexts = (root: ParentNode) => [...root.querySelectorAll("[data-testid=talk-mine] .talk-bubble, [data-testid=talk-reply] .talk-bubble, [data-testid=talk-answered]")].map((n) => n.textContent ?? "");

describe("stop, steer and after-this queue", () => {
  test("a restored reset wait can be stopped before generation", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const source = new SyntheticSource(), stop = vi.spyOn(source, "stopAgentTalk");
    const history = source.agentTalkHistory.bind(source);
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => {
      const result = await history(agent);
      if (result.kind === "data") {
        result.data.awaiting_reset = "waiting";
        result.data.messages = [
          { id: "waiting", role: "user", content: "다음 일정은?", timestamp: 1, state: "failed", cause: "limit", resets_at: Date.now() / 1000 + 3600 },
        ];
      }
      return result;
    });
    const { b } = await openTalk(source);
    expect(b.queryByTestId("talk-live")).toBeNull();
    expect(b.getByTestId("write-error").textContent).toContain("사용 한도");
    fireEvent.click(b.getByTestId("talk-stop"));
    expect(stop).toHaveBeenCalledWith("ag-1", "waiting");
  });

  test("the sending window can stop a reset reply on the failed opener", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const source = new SyntheticSource(), stop = vi.spyOn(source, "stopAgentTalk");
    vi.spyOn(source, "agentTalk").mockImplementation(async () => stream(async function* () {
      yield started("opening");
      yield talkFrame("error", { ...session, cause: "limit", resets_at: Date.now() / 1000 + 1 });
      yield talkFrame("done", session);
    }));
    const { v, b } = await openTalk(source);
    sendMsg(b, "다음 일정은?");
    await tickZero();
    expect(b.getByTestId("write-error").textContent).toContain("사용 한도");
    expect(b.queryByTestId("talk-stop")).toBeNull();
    const history = source.agentTalkHistory.bind(source);
    let waiting = true;
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => {
      const result = await history(agent);
      if (result.kind === "data" && waiting) {
        result.data.awaiting_reset = "opening";
        result.data.messages = [{ id: "opening", role: "user", content: "다음 일정은?", timestamp: 1, state: "failed", cause: "limit", resets_at: Date.now() / 1000 + 1 }];
        return result;
      }
      if (result.kind === "data") result.data.messages = [
        { id: "opening", role: "user", content: "다음 일정은?", timestamp: 1, state: "running" },
      ];
      return result;
    });
    await act(async () => { v.store.talkChanged(["ag-1"]); });
    await tickZero();
    expect(b.getByTestId("talk-stop")).toBeTruthy();
    expect(b.queryByTestId("talk-live")).toBeNull();
    await flush(1000);
    waiting = false;
    await act(async () => { v.store.talkChanged(["ag-1"]); });
    await tickZero();
    fireEvent.click(b.getByTestId("talk-stop"));
    expect(stop).toHaveBeenCalledWith("ag-1", "opening");
    expect(b.queryByTestId("write-error")).toBeNull();
    expect(b.getAllByTestId("talk-mine")).toHaveLength(1);
  });

  test("delivering a stop twice after reconnect leaves the next reply streaming", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const source = new SyntheticSource(), delay = openGate(), deliver = source.stopAgentTalk.bind(source);
    const history = source.agentTalkHistory.bind(source);
    const reload = vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => {
      const result = await history(agent);
      if (result.kind === "data") result.data.messages = [
        { id: "opening", role: "user", content: "먼저", timestamp: 1, state: "running" },
        { id: "steer", role: "user", content: "추가", timestamp: 2, state: "running" },
      ];
      return result;
    });
    const pending = vi.spyOn(source, "stopAgentTalk").mockImplementation(async (...args) => {
      await delay.promise;
      await deliver(...args);
      return deliver(...args);
    });
    const { v, b } = await openTalk(source);
    await tickZero();
    fireEvent.click(b.getByTestId("talk-stop"));
    v.unmount();
    reload.mockRestore();
    const { b: next } = await openTalk(source);
    sendMsg(next, "다음");
    await live(next);
    delay.open();
    await flush();
    expect(next.queryByTestId("talk-stopped-turn")).toBeNull();
    expect(next.getAllByTestId("talk-reply").at(-1)?.textContent).toContain("알려 드릴게요.");
    expect(pending).toHaveBeenCalledWith("ag-1", "opening");
  });

  test("stop ends turn so next message runs cleanly; sending while running steers and after_this queues", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const s1 = new SyntheticSource(), stopSpy = vi.spyOn(s1, "stopAgentTalk");
    const sent = vi.spyOn(s1, "agentTalk");
    const { v: v1, b: b1 } = await openTalk(s1);
    sendMsg(b1, "멈춰 주세요");
    await live(b1);
    fireEvent.click(b1.getByRole("button", { name: "중단" }));
    await act(async () => { await vi.advanceTimersByTimeAsync(TALK_FRAME_MS); });
    expect(stopSpy).toHaveBeenCalledWith("ag-1", sentMessageId("ag-1", sent.mock.calls[0][1].id!));
    expect(b1.getByTestId("talk-stopped-turn").textContent).toBe("중단됨");
    expect([b1.queryByTestId("write-error"), b1.queryByTestId("talk-live")]).toEqual([null, null]);
    sendMsg(b1, "다시");
    await live(b1);
    expect(b1.getAllByTestId("talk-mine").map((l) => l.querySelector(".talk-bubble")?.textContent)).toEqual(["어디까지 왔어요?", "멈춰 주세요", "다시"]);
    v1.unmount();

    const s2 = new SyntheticSource(), t2 = vi.spyOn(s2, "agentTalk");
    const { v: v2, b: b2 } = await openTalk(s2);
    sendMsg(b2, "먼저"); await live(b2);
    typeText(fieldOf(b2).field, "  이어서 ");
    expect(b2.getByTestId("after-this").getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(fieldOf(b2).send);
    await tickZero();
    expect(b2.getAllByTestId("talk-mine").map((l) => l.textContent)).toEqual(["어디까지 왔어요?", "먼저", "이어서"]);
    expect(t2.mock.calls.at(-1)?.[1]).toEqual({ parts: [{ type: "text", text: "이어서" }], after_this: false, id: expect.stringMatching(UUID) });
    v2.unmount();

    const s3 = new SyntheticSource(), t3 = vi.spyOn(s3, "agentTalk");
    const { b: b3 } = await openTalk(s3);
    sendMsg(b3, "먼저"); await live(b3);
    typeText(fieldOf(b3).field, " 나중\n");
    fireEvent.click(b3.getByTestId("after-this"));
    fireEvent.click(fieldOf(b3).send);
    await tickZero();
    expect(b3.getAllByTestId("talk-mine").map((l) => l.textContent)).toEqual(["어디까지 왔어요?", "먼저", "나중"]);
    const baseReplies = b3.getAllByTestId("talk-reply").length;
    expect(t3.mock.calls.at(-1)?.[1]).toEqual({ parts: [{ type: "text", text: "나중" }], after_this: true, id: expect.stringMatching(UUID) });
    await act(async () => { await vi.advanceTimersByTimeAsync(TALK_FRAME_MS * 30); });
    expect(b3.getAllByTestId("talk-reply")).toHaveLength(baseReplies + 1);
  });

  test("steer on finishing reply shows stop & cancels; steer during tool places answer under steered turn across navigation", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const sFin = new SyntheticSource(), h1 = openGate(), h2 = openGate();
    const stopSpy = vi.spyOn(sFin, "stopAgentTalk").mockImplementation(() => { h2.open(); return Promise.resolve({ ok: true, data: null }); });
    let callFin = 0;
    vi.spyOn(sFin, "agentTalk").mockImplementation(async () => (++callFin === 1
      ? stream(async function* () { yield started("u-first"); yield talkFrame("run.started", session); yield msgStart("a-first"); yield delta("a-first", "첫째 "); await h1.promise; yield doneMsg("a-first", "첫째 답."); yield runDone("a-first"); yield talkFrame("done", session); })
      : stream(async function* () { yield started("u-second", "steered"); yield talkFrame("run.started", session); yield msgStart("a-second"); yield delta("a-second", "둘째 "); await h2.promise; yield talkFrame("run.cancelled", { ...session, message_id: "a-second" }); yield talkFrame("done", session); })));
    const { v: vFin, b: bFin } = await openTalk(sFin);
    sendMsg(bFin, "먼저"); await flush();
    sendMsg(bFin, "이어서"); await flush();
    h1.open(); await flush();
    expect(bFin.getByRole("button", { name: "중단" })).toBeTruthy();
    expect(bFin.queryByTestId("talk-live")).toBeTruthy();
    typeText(fieldOf(bFin).field, "더");
    expect(bFin.getByTestId("after-this").textContent).toBe("이 다음에");
    fireEvent.click(bFin.getByRole("button", { name: "중단" }));
    await flush();
    expect(stopSpy).toHaveBeenCalledWith("ag-1", "u-second");
    expect(bFin.getByTestId("talk-stopped-turn").textContent).toBe("중단됨");
    expect([bFin.queryByTestId("talk-live"), bFin.queryByTestId("write-error")]).toEqual([null, null]);
    vFin.unmount();

    const sTool = new SyntheticSource(), toolDone = openGate(), steerDone = openGate(), extra: AgentTalkHistory["messages"] = [], origHist = SyntheticSource.prototype.agentTalkHistory;
    vi.spyOn(sTool, "agentTalkHistory").mockImplementation(async (a) => { const r = await origHist.call(sTool, a); return r.kind !== "data" ? r : { ...r, data: { ...r.data, messages: [...r.data.messages, ...extra] } }; });
    let callTool = 0;
    vi.spyOn(sTool, "agentTalk").mockImplementation(async (_a, body) => {
      callTool += 1;
      if (callTool === 1) {
        extra.push({ id: "u-start", role: "user", content: `${APP_FIRST_LINE}\n${talkText(body)}`, timestamp: 1 });
        return stream(async function* () { yield started("u-start"); yield talkFrame("run.started", session); yield toolEv("started"); await toolDone.promise; yield toolEv("completed"); await steerDone.promise; yield* bubbleFrames(session, "a-answer", "바꿨어요."); extra.push({ id: "a-answer", role: "assistant", content: "바꿨어요.", timestamp: 2 }); yield runDone("a-answer"); yield talkFrame("done", session); });
      }
      if (callTool === 2) return stream(async function* () { yield started("u-steer", "steered"); await toolDone.promise; yield talkFrame("done", session); extra.push({ id: "u-steer", role: "user", content: `${APP_FIRST_LINE}\n${talkText(body)}`, timestamp: 1 }); steerDone.open(); });
      const id = `u-next-${callTool}`, aid = `a-next-${callTool}`;
      extra.push({ id, role: "user", content: `${APP_FIRST_LINE}\n${talkText(body)}`, timestamp: 1 }, { id: aid, role: "assistant", content: "이어서 답.", timestamp: 2 });
      return stream(async function* () { yield started(id); yield talkFrame("run.started", session); yield* bubbleFrames(session, aid, "이어서 답."); yield runDone(aid); yield talkFrame("done", session); });
    });
    const { v: vTool, b: bTool, root } = await openTalk(sTool);
    sendMsg(bTool, "툴 돌려 주세요"); await flush();
    sendMsg(bTool, "방향 바꿔 주세요"); await flush();
    toolDone.open(); await flush();
    const expected = ["어디까지 왔어요?", "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", "툴 돌려 주세요", "방향 바꿔 주세요", "바꿨어요."];
    expect(bubbleTexts(root())).toEqual(expected);
    sendMsg(bTool, "그다음"); await flush();
    expect(bubbleTexts(root())).toEqual([...expected, "그다음", "이어서 답."]);
    await act(async () => { navigate({ name: "todos" }); await vi.advanceTimersByTimeAsync(0); });
    expect(vTool.queryByTestId("agent-talk")).toBeNull();
    await act(async () => { navigate({ name: "talk", id: "ag-1" }); await vi.advanceTimersByTimeAsync(0); });
    let shown: string[] = [];
    for (let i = 0; i < 5; i += 1) { await tickZero(); shown = bubbleTexts(root()); if (shown[0] === "어디까지 왔어요?") break; }
    expect(shown).toEqual([...expected, "그다음", "이어서 답."]);
  });

  test("stream fail or second steer on handed-off answer ends cleanly in its own bubble", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const sErr = new SyntheticSource(), tFin1 = openGate(), st1 = openGate(), broken = openGate();
    let c1 = 0;
    vi.spyOn(sErr, "agentTalk").mockImplementation(async () => (++c1 === 1
      ? stream(async function* () { yield started("u-start"); yield talkFrame("run.started", session); yield toolEv("started"); await tFin1.promise; yield toolEv("completed"); await st1.promise; yield msgStart("a-answer"); yield delta("a-answer", "앞부분"); await broken.promise; yield talkFrame("error", { ...session, cause: "ended_early" }); })
      : steerOk("u-steer", () => st1.open())));
    const { v: vErr, b: bErr, root: rErr } = await openTalk(sErr);
    sendMsg(bErr, "먼저"); await flush();
    sendMsg(bErr, "방향"); await flush();
    tFin1.open(); await flush();
    expect(bubbleTexts(rErr())).not.toContain("앞부분");
    expect(bErr.getByTestId("talk-live")).toBeTruthy();
    broken.open(); await flush();
    expect(bErr.getByTestId("write-error").textContent).toBe("답이 중간에 끊김");
    expect([bErr.queryByTestId("talk-live"), bErr.queryByRole("button", { name: "중단" })]).toEqual([null, null]);
    expect(bubbleTexts(rErr())).toContain("앞부분");
    vErr.unmount();

    const sTwo = new SyntheticSource(), tFin2 = openGate(), st2 = openGate(), secSt = openGate();
    let c2 = 0;
    vi.spyOn(sTwo, "agentTalk").mockImplementation(async () => (++c2 === 1
      ? stream(async function* () { yield started("u-start"); yield talkFrame("run.started", session); yield toolEv("started"); await tFin2.promise; yield toolEv("completed"); await st2.promise; yield msgStart("a-answer"); yield delta("a-answer", "앞부분 "); await secSt.promise; yield delta("a-answer", "뒷부분"); yield doneMsg("a-answer", "앞부분 뒷부분"); yield* bubbleFrames(session, "a-next", "다음 답"); yield runDone("a-next"); yield talkFrame("done", session); })
      : steerOk(c2 === 2 ? "u-steer" : "u-again", () => (c2 === 2 ? st2 : secSt).open())));
    const { b: bTwo, root: rTwo } = await openTalk(sTwo);
    sendMsg(bTwo, "먼저"); await flush();
    sendMsg(bTwo, "방향"); await flush();
    tFin2.open(); await flush();
    expect(bubbleTexts(rTwo())).not.toContain("앞부분 ");
    sendMsg(bTwo, "다시"); await flush();
    const texts = bubbleTexts(rTwo()), firstIdx = texts.indexOf("앞부분 뒷부분");
    expect(firstIdx).toBeGreaterThan(texts.indexOf("방향"));
    expect(texts.indexOf("다시")).toBeGreaterThan(firstIdx);
    expect(texts.indexOf("다음 답")).toBeGreaterThan(texts.indexOf("다시"));
    expect(bTwo.queryByTestId("talk-live")).toBeNull();
  });

  test("reload preserves stopped turn mark/partial reply and keeps 답하는 중 for steered running turns", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const stoppedLines = (root: HTMLElement) => {
      const rows = [...root.querySelectorAll<HTMLElement>("[data-testid=talk-mine], [data-testid=talk-reply]")];
      const start = rows.findIndex((r) => r.getAttribute("data-testid") === "talk-mine" && r.querySelector("[data-testid=talk-stopped-turn]"));
      return start < 0 ? [] : rows.slice(start).map((r) => (r.getAttribute("data-testid") !== "talk-mine" ? r.querySelector(".talk-bubble")?.textContent ?? "" : `${r.querySelector(".talk-bubble")?.textContent ?? ""}\n${r.querySelector("[data-testid=talk-stopped-turn]")?.textContent ?? ""}`));
    };
    const { v: vLive, b: bLive, root: rLive } = await openTalk();
    sendMsg(bLive, "멈춰 주세요"); await live(bLive);
    fireEvent.click(bLive.getByRole("button", { name: "중단" }));
    await act(async () => { await vi.advanceTimersByTimeAsync(TALK_FRAME_MS); });
    const drawn = stoppedLines(rLive());
    expect(drawn.length).toBeGreaterThan(1);
    const words = drawn[0]?.split("\n")[0] ?? "", partial = drawn.at(-1) ?? "", at = 1_700_000_000;
    vLive.unmount();

    const sHist = new SyntheticSource(), rOrig = sHist.agentTalkHistory.bind(sHist);
    sHist.agentTalkHistory = async (a) => {
      const res = await rOrig(a);
      if (res.kind === "data") res.data.messages = [
        { id: "earlier", role: "user", content: `${APP_FIRST_LINE}\n어디까지 왔어요?`, timestamp: at, state: "complete" },
        { id: "earlier-reply", role: "assistant", content: "변경 목록을 모으는 중이에요.", timestamp: at + 1 },
        { id: "stopped", role: "user", content: `${APP_FIRST_LINE}\n${words}`, timestamp: at + 2, state: "interrupted" },
        { id: "partial", role: "assistant", content: partial, timestamp: at + 3 },
      ];
      return res;
    };
    const { v: vHist, root: rHist } = await openTalk(sHist);
    await waitFor(() => expect(vHist.getAllByTestId("talk-mine").length).toBeGreaterThan(1));
    expect(stoppedLines(rHist())).toEqual(drawn);
    expect(vHist.getAllByTestId("talk-mine").find((r) => r.querySelector(".talk-bubble")?.textContent === "어디까지 왔어요?")?.querySelector("[data-testid=talk-stopped-turn]")).toBeNull();
    vHist.unmount();

    const sRel = new SyntheticSource(), rRel = sRel.agentTalkHistory.bind(sRel);
    sRel.agentTalkHistory = async (a) => { const r = await rRel(a); if (r.kind === "data") r.data.messages = [{ id: "run", role: "user", content: `${APP_FIRST_LINE}\n진행 중`, timestamp: 1, state: "running" }]; return r; };
    sRel.agentTalk = async () => steerOk("u-steer");
    const { v: vSteer, b: bSteer } = await openTalk(sRel);
    const preview = () => vSteer.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    await waitFor(() => expect(bSteer.getByTestId("doing-line").textContent).toBe("답하는 중"));
    expect(bSteer.getByTestId("talk-stop")).toBeTruthy();
    sendMsg(bSteer, "방향을 바꿔");
    await tickZero();
    await waitFor(() => expect(bSteer.getAllByTestId("talk-mine").some((r) => r.textContent?.includes("방향을 바꿔"))).toBe(true));
    await tickZero();
    expect(bSteer.getByTestId("doing-line").textContent).toBe("답하는 중");
    expect(preview()).toBe("방향을 바꿔");
    act(() => navigate({ name: "talk", id: "ag-2" }));
    await tickZero();
    expect(preview()).toBe("답하는 중");
  });
});

describe("paced bubble arrival and sidebar row sync", () => {
  const TICK_MS = 100, ONE = "하나.", TWO = "둘, 조금 더 긴 줄이에요.", THREE = "셋, 이 줄은 세 줄 중에서 가장 길게 쓴 줄이에요. 끝까지 읽어 주세요.";
  const threeAtOnce = async function* (): AsyncGenerator<AgentTalkEvent> {
    yield started("u-pace"); yield talkFrame("run.started", session);
    yield* [...bubbleFrames(session, "a-1", ONE), ...bubbleFrames(session, "a-2", TWO), ...bubbleFrames(session, "a-3", THREE)];
    yield runDone("a-3"); yield talkFrame("done", session);
  };
  const silent = async function* (): AsyncGenerator<AgentTalkEvent> { yield started("u-later"); await new Promise(() => {}); };
  const after = (root: HTMLElement, msg: string) => {
    const rows = [...root.querySelectorAll("[data-testid=talk-mine], [data-testid=talk-reply], .talk-card")];
    return rows.slice(rows.findIndex((r) => r.textContent === msg) + 1).map((r) => (r.matches(".talk-card") ? "card" : r.querySelector("[data-testid=talk-live]") ? "…" : (r.querySelector(".talk-bubble")?.textContent ?? "")));
  };
  const watch = async (root: HTMLElement, msg: string, ms: number) => {
    const seen: { at: number; shown: string[] }[] = [];
    for (let at = 0; at <= ms; at += TICK_MS) {
      const shown = after(root, msg);
      if (shown.length && JSON.stringify(shown) !== JSON.stringify(seen.at(-1)?.shown)) seen.push({ at, shown });
      await act(async () => { await vi.advanceTimersByTimeAsync(TICK_MS); });
    }
    return seen;
  };

  test("three bubbles pace proportionally by length, cards appear in order, and interrupting message flushes completed bubbles", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const s1 = new SyntheticSource(); vi.spyOn(s1, "agentTalk").mockImplementation(async () => stream(threeAtOnce));
    const { v: v1, b: b1, root: r1 } = await openTalk(s1);
    sendMsg(b1, "세 줄로 답해 주세요");
    const seen1 = await watch(r1(), "세 줄로 답해 주세요", 6_000);
    expect(seen1.map((s) => s.shown)).toEqual([["…"], [ONE, "…"], [ONE, TWO, "…"], [ONE, TWO, THREE]]);
    const gaps = seen1.slice(1).map((s, i) => s.at - seen1[i].at);
    for (const gap of gaps) { expect(gap).toBeGreaterThanOrEqual(500); expect(gap).toBeLessThanOrEqual(1_800 + TICK_MS); }
    expect(gaps[2]).toBeGreaterThan(gaps[0]);
    v1.unmount();

    const sSlow = new SyntheticSource(), gSlow = openGate();
    vi.spyOn(sSlow, "agentTalk").mockImplementation(async () => stream(async function* () {
      yield started("u-slow"); yield talkFrame("run.started", session); yield* bubbleFrames(session, "a-1", ONE);
      yield msgStart("a-2"); yield delta("a-2", "둘, "); await gSlow.promise;
      yield msgStart("a-3"); yield delta("a-3", THREE); await new Promise(() => {});
    }));
    const { v: vSlow, b: bSlow, root: rSlow } = await openTalk(sSlow);
    sendMsg(bSlow, "천천히요");
    await watch(rSlow(), "천천히요", 3_000);
    expect(after(rSlow(), "천천히요")).toEqual([ONE, "…"]);
    gSlow.open(); await tickZero();
    expect(after(rSlow(), "천천히요")).toEqual([ONE, "둘, ", "…"]);
    vSlow.unmount();

    const sCard = new SyntheticSource(), todoId = sCard.scene.rows.find((r) => r.kind === "todo")!.id;
    vi.spyOn(sCard, "agentTalk").mockImplementation(async () => stream(async function* () {
      yield started("u-card"); yield talkFrame("run.started", session); yield* bubbleFrames(session, "a-1", ONE);
      yield msgStart("a-card", { ref: { kind: "item", id: todoId } }); yield doneMsg("a-card", "");
      yield* bubbleFrames(session, "a-2", TWO); yield runDone("a-2"); yield talkFrame("done", session);
    }));
    const { v: vCard, b: bCard, root: rCard } = await openTalk(sCard);
    sendMsg(bCard, "할 일로 남겨 주세요");
    expect((await watch(rCard(), "할 일로 남겨 주세요", 6_000)).map((s) => s.shown)).toEqual([["…"], [ONE, "…"], [ONE, "card", "…"], [ONE, "card", TWO]]);
    vCard.unmount();

    const sMid = new SyntheticSource();
    let midCall = 0;
    vi.spyOn(sMid, "agentTalk").mockImplementation(async () => stream(++midCall === 1 ? threeAtOnce : silent));
    const { b: bMid, root: rMid } = await openTalk(sMid);
    sendMsg(bMid, "세 줄로 답해 주세요");
    expect((await watch(rMid(), "세 줄로 답해 주세요", 1_000)).at(-1)?.shown).toEqual([ONE, "…"]);
    sendMsg(bMid, "잠깐만요"); await tickZero();
    expect(after(rMid(), "세 줄로 답해 주세요").slice(0, 4)).toEqual([ONE, TWO, THREE, "잠깐만요"]);
  });

  test("reopen/reload shows all at once; deferred assistant.completed, tools, relay, and row sync match window", async () => {
    vi.useFakeTimers(FAKE_TIMERS);
    const sFirst = new SyntheticSource(); vi.spyOn(sFirst, "agentTalk").mockImplementation(async () => stream(threeAtOnce));
    const { v: vFirst, b: bFirst, root: rFirst } = await openTalk(sFirst);
    sendMsg(bFirst, "세 줄로 답해 주세요");
    expect((await watch(rFirst(), "세 줄로 답해 주세요", 1_000)).at(-1)?.shown).toEqual([ONE, "…"]);
    vFirst.unmount();
    const { v: vAgain, root: rAgain } = await openTalk(sFirst);
    expect(after(rAgain(), "세 줄로 답해 주세요")).toEqual([ONE, TWO, THREE]);
    vAgain.unmount();

    const sRel = new SyntheticSource(), now = Date.now() / 1000;
    vi.spyOn(sRel, "agentTalkHistory").mockResolvedValue({ kind: "data", data: { agent: "ag-1", session_id: session.session_id, messages: [{ id: "u-pace", role: "user", content: `${APP_FIRST_LINE}\n세 줄로 답해 주세요`, timestamp: now }, { id: "a-1", role: "assistant", content: ONE, timestamp: now }, { id: "a-2", role: "assistant", content: TWO, timestamp: now }, { id: "a-3", role: "assistant", content: THREE, timestamp: now }] }, at: now });
    const { v: vRel, root: rRel } = await openTalk(sRel);
    expect(after(rRel(), "세 줄로 답해 주세요")).toEqual([ONE, TWO, THREE]);
    vRel.unmount();

    const sLate = new SyntheticSource();
    vi.spyOn(sLate, "agentTalk").mockImplementation(async () => stream(async function* () {
      yield started("u-late"); yield talkFrame("run.started", session);
      yield msgStart("a-1"); yield delta("a-1", ONE); yield msgStart("a-2"); yield delta("a-2", TWO);
      await new Promise((r) => setTimeout(r, 10_000));
      yield doneMsg("a-1", ONE); yield doneMsg("a-2", TWO); yield runDone("a-2"); yield talkFrame("done", session);
    }));
    const { v: vLate, b: bLate, root: rLate } = await openTalk(sLate);
    sendMsg(bLate, "늦게 끝나요");
    expect((await watch(rLate(), "늦게 끝나요", 9_000)).at(-1)?.shown).toEqual([ONE, "…"]);
    vLate.unmount();

    const sTool = new SyntheticSource();
    vi.spyOn(sTool, "agentTalk").mockImplementation(async () => stream(async function* () {
      yield started("u-tool"); yield talkFrame("run.started", session); yield msgStart("a-1"); yield delta("a-1", ONE);
      yield toolEv("started", "ls"); await new Promise((r) => setTimeout(r, 10_000)); yield toolEv("completed", "ls");
      yield msgStart("a-2"); yield delta("a-2", TWO); yield doneMsg("a-1", ONE); yield doneMsg("a-2", TWO); yield runDone("a-2"); yield talkFrame("done", session);
    }));
    const { v: vTool, b: bTool, root: rTool } = await openTalk(sTool);
    sendMsg(bTool, "찾아봐 주세요");
    expect((await watch(rTool(), "찾아봐 주세요", 9_000)).at(-1)?.shown).toEqual([ONE, "…"]);
    expect((await watch(rTool(), "찾아봐 주세요", 4_000)).at(-1)?.shown).toEqual([ONE, TWO]);
    vTool.unmount();

    const sRelay = new SyntheticSource();
    vi.spyOn(sRelay, "agentTalk").mockImplementation(async () => stream(async function* () {
      yield started("u-relay"); yield talkFrame("run.started", session); yield delta("r-1", ONE);
      yield toolEv("started", "ls"); yield toolEv("completed", "ls");
      yield delta("r-1", ` ${TWO}`); yield doneMsg("r-1", `${ONE} ${TWO}`); yield runDone("r-1"); yield talkFrame("done", session);
    }));
    const { v: vRelay, b: bRelay, root: rRelay } = await openTalk(sRelay);
    sendMsg(bRelay, "릴레이로요");
    expect((await watch(rRelay(), "릴레이로요", 4_000)).at(-1)?.shown).toEqual([`${ONE} ${TWO}`]);
    expect(document.body.textContent).not.toContain("답을 받지 못함");
    vRelay.unmount();

    const sRow = new SyntheticSource(); vi.spyOn(sRow, "agentTalk").mockImplementation(async () => stream(threeAtOnce));
    const { v: vRow, b: bRow, root: rRow } = await openTalk(sRow);
    const row = () => vRow.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    sendMsg(bRow, "세 줄로 답해 주세요");
    const rows: string[] = [];
    for (let at = 0; at <= 6_000; at += TICK_MS) {
      const shown = after(rRow(), "세 줄로 답해 주세요").filter((w) => w !== "…");
      expect(row()).toBe(shown.at(-1) ?? "세 줄로 답해 주세요");
      if (rows.at(-1) !== row()) rows.push(row() ?? "");
      await act(async () => { await vi.advanceTimersByTimeAsync(TICK_MS); });
    }
    expect(rows).toEqual(["세 줄로 답해 주세요", ONE, TWO, THREE]);
    vRow.unmount();

    const sLeave = new SyntheticSource(); vi.spyOn(sLeave, "agentTalk").mockImplementation(async () => stream(threeAtOnce));
    const { v: vLeave, b: bLeave, root: rLeave } = await openTalk(sLeave);
    const rowL = () => vLeave.getByTestId("goal-talk-0").querySelector("[data-testid=talk-preview]")?.textContent;
    sendMsg(bLeave, "세 줄로 답해 주세요");
    expect((await watch(rLeave(), "세 줄로 답해 주세요", 1_000)).at(-1)?.shown).toEqual([ONE, "…"]);
    expect(rowL()).toBe(ONE);
    await act(async () => { navigate({ name: "talk", id: "ag-2" }); await vi.advanceTimersByTimeAsync(0); });
    expect(rowL()).toBe(THREE);
  });
});
