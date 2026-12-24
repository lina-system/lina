import { act, cleanup, fireEvent, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { sentMessageId, talkText, type AgentTalkEvent, type AgentTalkHistory, type TalkRequest } from "../../client/src/api/client";
import type { AgentTalkResult } from "../../client/src/data/source";
import { SyntheticSource } from "./data/synthetic-source";
import { keptLines, threadOf } from "./screens/talk";
import { bubbleFrames, FAKE_TIMERS, openFakeApp, openGate, sendTalk, talkFrame, typeText } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
});

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const session = { session_id: "app-ag-1", run_id: "run-test", seq: 1, ts: 1 };
const NO_ANSWER: AgentTalkResult = { ok: false, status: 0, code: null };
const sameId: AgentTalkResult = { ok: false, status: 409, code: "id_in_use" };
const streamOf = (events: () => AsyncGenerator<AgentTalkEvent>): AgentTalkResult => ({ ok: true, events: events() });
const answered = (messageId: string, reply: string) => streamOf(async function* () {
  yield talkFrame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: `u-${messageId}` });
  yield talkFrame("run.started", session);
  yield* bubbleFrames(session, `a-${messageId}`, reply);
  yield talkFrame("run.completed", { ...session, message_id: `a-${messageId}` });
  yield talkFrame("done", session);
});

// Each call of the source's agentTalk takes the next scripted answer and records the body it was given.
async function open(script: readonly AgentTalkResult[] = [], source = new SyntheticSource()) {
  vi.useFakeTimers(FAKE_TIMERS);
  const bodies: TalkRequest[] = [], next = [...script], real = source.agentTalk.bind(source);
  vi.spyOn(source, "agentTalk").mockImplementation(async (agent, body, signal) => { bodies.push(body); return next.shift() ?? real(agent, body, signal); });
  const view = await openFakeApp("#/talk/ag-1", source);
  const root = view.getByTestId("agent-talk"), box = within(root);
  const flush = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  const mine = () => box.getAllByTestId("talk-mine"), mineTexts = () => mine().map((each) => each.querySelector(".talk-bubble")?.textContent);
  const field = box.getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement;
  const resend = () => fireEvent.click(box.getByRole("button", { name: W.talkResend }));
  return { source, bodies, root, box, field, flush, mine, mineTexts, resend };
}

describe("a message carries an id the client made, and a send again reuses it", () => {
  test("a reply keeps its agent message on retry and leaves the next send unaddressed", async () => {
    const { root, box, bodies, flush, resend } = await open([NO_ANSWER, answered("1", "확인했어요"), answered("2", "네")]);
    fireEvent.click(box.getByRole("button", { name: "답장" }));
    sendTalk(root, "1 완료"); await flush();
    expect(bodies[0].reply_to).toBe("seed-ag-1-assistant");
    resend(); await flush(3_000);
    expect(bodies[1]).toEqual(bodies[0]);
    sendTalk(root, "다음 글"); await flush();
    expect(bodies[2].reply_to).toBeUndefined();
  });

  test("each message in one agent group selects its own reply text and id", async () => {
    const source = new SyntheticSource(), history = source.agentTalkHistory.bind(source);
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async agent => {
      const result = await history(agent);
      if (result.kind === "data") {
        const first = result.data.messages.at(-1)!;
        result.data.messages.push({ ...first, id: "second", content: "두 번째 글" });
      }
      return result;
    });
    const { root, box, bodies, flush } = await open([NO_ANSWER], source);
    const group = box.getAllByTestId("talk-group").at(-1)!;
    const replies = within(group).getAllByRole("button", { name: "답장" });
    expect(replies.map(button => button.textContent)).toEqual(["답장", "답장"]);
    fireEvent.click(replies[0]);
    expect(root.querySelector(".talk-target-name")?.textContent).toContain("변경 목록");
    fireEvent.click(replies[1]);
    expect(root.querySelector(".talk-target-name")?.textContent).toBe("두 번째 글");
    sendTalk(root, "확인"); await flush();
    expect(bodies[0].reply_to).toBe("second");
  });

  test("every send posts a UUID, a new one for each message, also when the same words are sent twice", async () => {
    const { root, bodies, flush } = await open([answered("1", "첫 답"), answered("2", "둘째 답")]);
    sendTalk(root, "같은 말"); await flush(3_000);
    sendTalk(root, "같은 말"); await flush(3_000);
    expect(bodies).toHaveLength(2);
    expect(bodies.map((body) => body.id)).toEqual([expect.stringMatching(UUID), expect.stringMatching(UUID)]);
    expect(bodies[0].id).not.toBe(bodies[1].id);
  });

  test("a page opened over plain http, where the browser gives no randomUUID, still sends with a UUID of its own", async () => {
    const { root, bodies, flush, mineTexts } = await open([answered("1", "첫 답"), answered("2", "둘째 답")]);
    // Shadows the method the browser's Crypto gives, as a page outside a secure context sees it; the delete brings it back.
    Object.defineProperty(crypto, "randomUUID", { value: undefined, configurable: true });
    try {
      sendTalk(root, "첫 글"); await flush(3_000);
      sendTalk(root, "둘째 글"); await flush(3_000);
    } finally {
      delete (crypto as { randomUUID?: unknown }).randomUUID;
    }
    expect(typeof crypto.randomUUID).toBe("function");
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "첫 글", "둘째 글"]);
    expect(bodies.map((body) => body.id)).toEqual([expect.stringMatching(UUID), expect.stringMatching(UUID)]);
    expect(bodies[0].id).not.toBe(bodies[1].id);
  });

  test("a send with no answer stays where it was, marked not sent with a button, and the field stays free", async () => {
    const { root, box, bodies, field, flush, mine, mineTexts } = await open([NO_ANSWER, answered("2", "둘째 답")]);
    sendTalk(root, "첫 글"); await flush();
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "첫 글"]);
    const unsent = mine().at(-1)!;
    expect(unsent.getAttribute("data-state")).toBe("unsent");
    expect(unsent.getAttribute("aria-label")).toBe(W.talkUnsentTurn);
    expect(within(unsent).getByText(W.talkUnsent)).toBeTruthy();
    expect(within(unsent).getByRole("button", { name: W.talkResend })).toBeTruthy();
    expect([field.value, field.disabled, box.queryByTestId("write-error")]).toEqual(["", false, null]);

    sendTalk(root, "다음 글"); await flush(3_000);
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "첫 글", "다음 글"]);
    expect(mine().filter((each) => each.getAttribute("data-state") === "unsent")).toHaveLength(1);
    expect(bodies[1].id).not.toBe(bodies[0].id);
  });

  test("sending again posts the same id and the same parts, pictures and references too, and the reply streams as for any send", async () => {
    const { box, bodies, field, flush, mine, mineTexts, resend } = await open([NO_ANSWER, answered("1", "다시 온 답")]);
    fireEvent.change(box.getByTestId("talk-picker"), { target: { files: [new File([new Uint8Array(8)], "a.png", { type: "image/png" })] } });
    await flush();
    typeText(field, "이 파일 봐 주세요 @README"); field.setSelectionRange(field.value.length, field.value.length); fireEvent.keyUp(field);
    await flush(200);
    fireEvent.click(box.getAllByTestId("mention-option")[0]);
    fireEvent.click(box.getByRole("button", { name: W.send })); await flush();
    expect(mine().at(-1)!.getAttribute("data-state")).toBe("unsent");
    expect([field.value, box.queryAllByTestId("attach-picture").length]).toEqual(["", 0]);

    resend(); await flush(3_000);
    expect(bodies).toHaveLength(2);
    expect(bodies[1]).toEqual(bodies[0]);
    expect(bodies[0].id).toMatch(UUID);
    expect(bodies[0].parts.map((part) => part.type)).toEqual(["text", "image", "reference"]);
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "이 파일 봐 주세요"]);
    expect(mine().at(-1)!.getAttribute("data-state")).toBeNull();
    expect(box.queryByTestId("talk-resend")).toBeNull();
    expect(box.getAllByTestId("talk-reply").at(-1)!.textContent).toContain("다시 온 답");
    expect(box.getAllByTestId("talk-mine").at(-1)!.querySelector("[data-testid=talk-picture]")).toBeTruthy();
  });

  test("when the first attempt had arrived and the history does not show it yet, the button ends in duplicate: the message shows once with the history's reply", async () => {
    const source = new SyntheticSource({ talk: "arrived" }), real = source.agentTalkHistory.bind(source);
    let hidden = true;
    // The core took the message, but the page's reads do not show it until the test lets them.
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => {
      const read = await real(agent);
      return hidden && read.kind === "data" ? { ...read, data: { ...read.data, messages: read.data.messages.filter((m) => !m.id?.startsWith("agent:")) } } : read;
    });
    const { source: same, root, box, bodies, flush, mineTexts, resend } = await open([], source);
    sendTalk(root, "오늘 어디까지 했어요?"); await flush();
    expect(box.getByTestId("talk-unsent")).toBeTruthy();

    hidden = false; resend(); await flush(3_000);
    expect(bodies).toHaveLength(2);
    expect(bodies[1].id).toBe(bodies[0].id);
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
    expect([box.queryByTestId("talk-unsent"), box.queryByTestId("write-error"), box.queryByTestId("talk-live")]).toEqual([null, null, null]);
    expect(box.getAllByTestId("talk-reply").map((each) => each.textContent).at(-1)).toContain("알려 드릴게요.");
    expect(box.getAllByTestId("talk-reply")).toHaveLength(2);
    expect(same.agentTalks.get("ag-1")?.filter((each) => each.role === "user" && each.text === "오늘 어디까지 했어요?")).toHaveLength(1);
  });

  test("an id the core says names something else is replaced once and the message goes out by itself", async () => {
    const { root, box, bodies, field, flush, mineTexts } = await open([sameId, answered("1", "답")]);
    sendTalk(root, "한 번 더"); await flush(3_000);
    expect(bodies).toHaveLength(2);
    expect(bodies[1].id).toMatch(UUID);
    expect(bodies[1].id).not.toBe(bodies[0].id);
    expect(bodies[1].parts).toEqual(bodies[0].parts);
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "한 번 더"]);
    expect([box.queryByTestId("talk-unsent"), box.queryByTestId("write-error"), field.value]).toEqual([null, null, ""]);
  });

  test("a second refusal of the id is a refusal like any other: two posts, then the words are back in the field", async () => {
    const { root, box, bodies, field, flush, mineTexts } = await open([sameId, sameId]);
    sendTalk(root, "안 들어가요"); await flush();
    expect(bodies).toHaveLength(2);
    expect(box.getByTestId("write-error")).toBeTruthy();
    expect([field.value, mineTexts()]).toEqual(["안 들어가요", ["어디까지 왔어요?"]]);
  });

  test("a refusal with a code puts the words back and marks nothing not sent", async () => {
    const { root, box, field, flush, mineTexts } = await open([{ ok: false, status: 429, code: null }]);
    sendTalk(root, "바쁠 때 보낸 말"); await flush();
    expect(box.getByTestId("write-error").textContent).toBe(W.talkBusy);
    expect([field.value, box.queryByTestId("talk-unsent"), mineTexts()]).toEqual(["바쁠 때 보낸 말", null, ["어디까지 왔어요?"]]);
  });

  test("text typed while a send waits for its answer is kept, also when that send ends not sent", async () => {
    let answer!: (result: AgentTalkResult) => void;
    const { source, root, box, field, flush, mine } = await open();
    vi.spyOn(source, "agentTalk").mockImplementation(() => new Promise<AgentTalkResult>((resolve) => { answer = resolve; }));
    sendTalk(root, "기다리는 글"); await flush();
    typeText(field, "그 사이에 쓴 글");
    answer(NO_ANSWER); await flush();
    expect(field.value).toBe("그 사이에 쓴 글");
    expect(mine().at(-1)!.getAttribute("data-state")).toBe("unsent");
    expect(box.getByRole("button", { name: W.send }).hasAttribute("disabled")).toBe(false);
  });
});

describe("an unsent message and the history", () => {
  test("the message id is the agent and the client id as 32 lowercase hex digits", () => {
    expect(sentMessageId("ag-1", "0B9D1F8E-6A52-4C1E-9D3B-7F2A4C5E8B10")).toBe("agent:ag-1:0b9d1f8e6a524c1e9d3b7f2a4c5e8b10");
  });

  test("a history that holds it makes it the message: one bubble, no mark, no button, the reply as the history gives it, and nothing posted again", async () => {
    const { root, box, bodies, flush, mineTexts } = await open([], new SyntheticSource({ talk: "arrived" }));
    sendTalk(root, "오늘 어디까지 했어요?"); await flush(3_000);
    expect(bodies).toHaveLength(1);
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "오늘 어디까지 했어요?"]);
    expect([box.queryByTestId("talk-unsent"), box.queryByTestId("talk-resend"), box.queryByTestId("write-error")]).toEqual([null, null, null]);
    expect(box.getAllByTestId("talk-reply").map((each) => each.textContent).at(-1)).toContain("알려 드릴게요.");
    expect(box.getAllByTestId("talk-reply")).toHaveLength(2);
  });

  test("a history that does not hold it leaves it unsent with its button, until a read shows the message", async () => {
    class Core extends SyntheticSource {
      take(text: string, id: string) {
        const at = Date.now() / 1000;
        this.agentTalks.get("ag-1")?.push({ id: sentMessageId("ag-1", id), role: "user", content: `[LINA app]\n${text}`, text, timestamp: at }, { id: "m-late", role: "assistant", content: "늦게 보인 답", timestamp: at + 1 });
        this.talked("ag-1");
      }
    }
    const source = new Core({ talk: "lost" }), { root, box, bodies, flush, mineTexts } = await open([], source);
    sendTalk(root, "아직 안 보이는 말"); await flush(3_000);
    expect(box.getByTestId("talk-unsent")).toBeTruthy();
    expect(box.getByTestId("talk-resend")).toBeTruthy();
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "아직 안 보이는 말"]);

    source.take("아직 안 보이는 말", bodies[0].id!); await flush(3_000); await flush(500);
    expect(mineTexts()).toEqual(["어디까지 왔어요?", "아직 안 보이는 말"]);
    expect([box.queryByTestId("talk-unsent"), box.queryByTestId("talk-resend")]).toEqual([null, null]);
    expect(box.getAllByTestId("talk-reply").map((each) => each.textContent).at(-1)).toContain("늦게 보인 답");
    expect(bodies).toHaveLength(1);
  });
});

// The core stores a message and tells every window of it before it answers the send (lina#2769).
class StoresFirst extends SyntheticSource {
  readonly history = () => this.agentTalks.get("ag-1")!;
  readonly tell = () => this.talked("ag-1");
  hold(answer: (id: string) => AgentTalkResult) {
    const gate = openGate();
    vi.spyOn(this as SyntheticSource, "agentTalk").mockImplementationOnce(async (agent, body) => {
      const text = talkText(body), id = sentMessageId(agent, body.id!);
      this.history().push({ id, role: "user", content: `[LINA app]\n${text}`, text, timestamp: Date.now() / 1000 });
      this.tell();
      await gate.promise;
      return answer(id);
    });
    return gate.open;
  }
}
const takenAs = (delivery?: "steered") => (id: string) => streamOf(async function* () {
  yield talkFrame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: id, ...(delivery ? { delivery } : {}) });
  if (!delivery) { yield talkFrame("run.started", session); yield* bubbleFrames(session, `a-${id}`, "받았어요"); yield talkFrame("run.completed", { ...session, message_id: `a-${id}` }); }
  yield talkFrame("done", session);
});

describe("a message the history holds before its send is answered", () => {
  async function opened() {
    vi.useFakeTimers(FAKE_TIMERS);
    const source = new StoresFirst(), view = await openFakeApp("#/talk/ag-1", source), root = view.getByTestId("agent-talk"), box = within(root);
    const flush = async (ms = 1_000) => { for (let round = 0; round < 3; round += 1) await act(async () => { await vi.advanceTimersByTimeAsync(ms); }); };
    const said = () => box.queryAllByTestId(/^talk-(mine|reply)$/).map((each) => each.querySelector(".talk-bubble")?.textContent).slice(2);
    return { source, root, box, flush, said };
  }

  test("is drawn once, and the same words sent again are a second line", async () => {
    const { source, root, box, flush, said } = await opened();
    for (const [sent, before] of [[1, []], [2, ["계속해 주세요", "받았어요"]]] as const) {
      const answer = source.hold(takenAs());
      sendTalk(root, "계속해 주세요"); await flush();
      expect(said()).toEqual([...before, "계속해 주세요"]);
      expect(box.getAllByTestId("talk-mine").at(-1)!.dataset.state).toBe("sending");
      answer(); await flush(3_000);
      expect(said()).toEqual(Array.from({ length: sent }, () => ["계속해 주세요", "받았어요"]).flat());
    }
  });

  test("is drawn once by a read that began before the send, until the stream names it and after", async () => {
    const { source, root, flush, said } = await opened(), real = source.agentTalkHistory.bind(source), early = openGate(), later = openGate(), named = openGate();
    let gate = early, reads = 0;
    vi.spyOn(source, "agentTalkHistory").mockImplementation(async (agent) => { reads += 1; await gate.promise; return real(agent); });
    source.tell(); await flush();
    expect(reads).toBeGreaterThan(0);
    gate = later;
    const answer = source.hold((id) => streamOf(async function* () { await named.promise; const taken = takenAs()(id); if (taken.ok) yield* taken.events; }));
    sendTalk(root, "먼저 읽기 시작"); await flush();
    early.open(); await flush();
    expect(said()).toEqual(["먼저 읽기 시작"]);
    answer(); await flush();
    expect(said().filter(Boolean)).toEqual(["먼저 읽기 시작"]);
    named.open(); later.open(); await flush(3_000);
    expect(said()).toEqual(["먼저 읽기 시작", "받았어요"]);
  });

  test("is drawn once beside the turn it steers, which goes on", async () => {
    const { source, root, box, flush, said } = await opened(), rest = openGate();
    vi.spyOn(source, "agentTalk").mockImplementationOnce(async (agent, body) => {
      const id = sentMessageId(agent, body.id!), text = talkText(body);
      source.history().push({ id, role: "user", content: text, text, state: "running", timestamp: Date.now() / 1000 }); source.tell();
      return streamOf(async function* () {
        yield talkFrame("talk.started", { agent, session_id: session.session_id, message_id: id });
        yield talkFrame("run.started", session);
        yield* bubbleFrames(session, "a-first", "살펴볼게요");
        await rest.promise;
        yield* bubbleFrames(session, "a-last", "다 봤어요");
        yield talkFrame("run.completed", { ...session, message_id: "a-last" });
        yield talkFrame("done", session);
      });
    });
    sendTalk(root, "확인해 주세요"); await flush(3_000);
    const answer = source.hold(takenAs("steered"));
    sendTalk(root, "이것도요"); await flush();
    expect(said().filter((text) => text === "이것도요")).toHaveLength(1);
    expect(said().slice(0, 2)).toEqual(["확인해 주세요", "살펴볼게요"]);
    answer(); await flush(3_000);
    expect(said().filter((text) => text === "이것도요")).toHaveLength(1);
    rest.open(); await flush(3_000);
    expect(said().filter(Boolean).sort()).toEqual(["다 봤어요", "살펴볼게요", "이것도요", "확인해 주세요"]);
    expect(box.queryByTestId("write-error")).toBeNull();
  });

  test("keeps the reply the history already gives under it", async () => {
    const { source, root, flush, said } = await opened(), answer = source.hold(takenAs());
    sendTalk(root, "빨리 답해 주세요"); await flush();
    source.history().push({ id: `a-${source.history().at(-1)!.id}`, role: "assistant", content: "받았어요", timestamp: Date.now() / 1000 }); source.tell(); await flush();
    expect(said()).toEqual(["빨리 답해 주세요", "받았어요"]);
    answer(); await flush(3_000);
    expect(said()).toEqual(["빨리 답해 주세요", "받았어요"]);
  });

  test("is no unsent message when the answer is then lost, also while the history cannot be read again", async () => {
    const { source, root, box, flush, said } = await opened(), answer = source.hold(() => NO_ANSWER);
    sendTalk(root, "답이 끊긴 말"); await flush();
    vi.spyOn(source, "agentTalkHistory").mockImplementation(() => new Promise(() => undefined));
    answer(); await flush(3_000);
    expect(said()).toEqual(["답이 끊긴 말"]);
    expect([box.queryByTestId("talk-unsent"), box.queryByTestId("talk-resend"), box.queryByTestId("write-error")]).toEqual([null, null, null]);
  });
});

describe("a stream that ends", () => {
  test("after talk.started is no unsent message: the core has it", async () => {
    const cut = streamOf(async function* () { yield talkFrame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-cut" }); throw new Error("stream cut"); });
    vi.spyOn(console, "warn").mockImplementation(() => undefined);
    const { root, box, flush, mine } = await open([cut]);
    sendTalk(root, "끊기는 말"); await flush();
    expect(box.getByTestId("write-error").textContent).toBe(W.talkFailed);
    expect([box.queryByTestId("talk-unsent"), box.queryByTestId("talk-resend")]).toEqual([null, null]);
    expect(mine().at(-1)!.getAttribute("data-state")).toBeNull();
  });

  test("before any frame leaves the message not sent, and sending again posts it unchanged", async () => {
    const { root, box, bodies, flush, mineTexts, resend } = await open([streamOf(async function* () { /* closed with nothing sent */ }), answered("1", "받았어요")]);
    sendTalk(root, "아무 소식 없는 말"); await flush();
    expect(box.getByTestId("talk-unsent")).toBeTruthy();
    resend(); await flush(3_000);
    expect(bodies[1]).toEqual(bodies[0]);
    expect([box.queryByTestId("talk-unsent"), mineTexts().filter((text) => text === "아무 소식 없는 말")]).toEqual([null, ["아무 소식 없는 말"]]);
  });
});

describe("the card a message starts", () => {
  test("is drawn right under that message, before the reply, while it streams and from the history", async () => {
    const source = new SyntheticSource(), todo = source.scene.rows.find((row) => row.kind === "todo")!.id;
    const card = streamOf(async function* () {
      yield talkFrame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-card" });
      yield talkFrame("run.started", session);
      yield talkFrame("message.started", { ...session, message: { id: "a-card", role: "assistant", ref: { kind: "item", id: todo } } });
      yield talkFrame("assistant.completed", { ...session, message_id: "a-card", content: "" });
      yield* bubbleFrames(session, "a-text", "올려 뒀어요.");
      yield talkFrame("run.completed", { ...session, message_id: "a-text" });
      yield talkFrame("done", session);
    });
    const { root, flush } = await open([card], source);
    sendTalk(root, "할 일로 남겨 주세요");
    // The reply shows bubble by bubble as the clock moves.
    for (let step = 0; step < 20; step += 1) await flush(500);
    const rows = [...root.querySelectorAll("ol.talk > li")], own = rows.findIndex((row) => row.textContent?.includes("할 일로 남겨 주세요"));
    expect(rows[own].classList.contains("is-mine")).toBe(true);
    expect(rows[own + 1].classList.contains("talk-card")).toBe(true);
    expect(rows[own + 1].querySelector(`[data-item="${todo}"]`)).toBeTruthy();
    expect(rows[own + 2].textContent).toContain("올려 뒀어요.");

    const kept = keptLines({ agent: "ag-1", session_id: "s", messages: [
      { id: "m_u", role: "user", content: "할 일로 남겨 주세요", timestamp: 100 },
      { id: "m_c", role: "assistant", content: "", timestamp: 101, ref: { kind: "item", id: todo } },
      { id: "m_a", role: "assistant", content: "올려 뒀어요.", timestamp: 102 },
    ] } as unknown as AgentTalkHistory);
    expect(threadOf(kept, 200).map((part) => part.kind).filter((kind) => kind !== "day")).toEqual(["group", "card", "group"]);
  });

  test("routed intake delivery settles cleanly and stays anchored above subsequent reloaded history", async () => {
    class ReloadableSource extends SyntheticSource {
      appendTurn(id: string, userText: string, replyText: string) {
        const at = Date.now() / 1000;
        this.agentTalks.get("ag-1")?.push(
          { id: `u-${id}`, role: "user", content: `[LINA app]\n${userText}`, text: userText, timestamp: at },
          { id: `a-${id}`, role: "assistant", content: replyText, timestamp: at + 1 },
        );
        this.talked("ag-1");
      }
    }
    const source = new ReloadableSource();
    const routed = streamOf(async function* () {
      yield talkFrame("talk.started", {
        agent: "ag-1",
        session_id: session.session_id,
        message_id: "u-routed",
        delivery: "routed",
      });
      yield talkFrame("done", session);
    });
    const { root, box, flush, mine, mineTexts } = await open([routed, answered("next", "Regular reply")], source);
    const mineBefore = mineTexts();
    const repliesBefore = box.queryAllByTestId("talk-reply").length;

    sendTalk(root, "Remind me to renew the office parking pass");
    await flush(3_000);

    expect(mineTexts().at(-1)).toBe("Remind me to renew the office parking pass");
    expect(mine().at(-1)!.getAttribute("data-state")).toBeNull();
    expect(box.queryAllByTestId("talk-reply")).toHaveLength(repliesBefore);
    expect([
      box.queryByTestId("talk-failed"),
      box.queryByTestId("talk-unsent"),
      box.queryByTestId("talk-live"),
      box.queryByTestId("write-error"),
    ]).toEqual([null, null, null, null]);

    // Send a subsequent ordinary chat message and reload history containing only the ordinary turn.
    sendTalk(root, "How is the rollout going?");
    await flush(3_000);
    source.appendTurn("next", "How is the rollout going?", "Regular reply");
    await flush(3_000);

    expect(mineTexts()).toEqual([
      ...mineBefore,
      "Remind me to renew the office parking pass",
      "How is the rollout going?",
    ]);
    const rows = [...root.querySelectorAll("ol.talk > li")];
    const routedRow = rows.findIndex((row) => row.textContent?.includes("Remind me to renew the office parking pass"));
    const nextRow = rows.findIndex((row) => row.textContent?.includes("How is the rollout going?"));
    const replyRow = rows.findIndex((row) => row.textContent?.includes("Regular reply"));
    expect(routedRow).toBeGreaterThanOrEqual(0);
    // Consecutive user bubbles share one `li.is-mine` group, so `mineTexts()` checks their order
    // while `replyRow` confirms the routed message stayed above the subsequent turn's reply.
    expect(nextRow).toBeGreaterThanOrEqual(routedRow);
    expect(replyRow).toBeGreaterThan(nextRow);
  });
});
