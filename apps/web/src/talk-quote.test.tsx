import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { TalkRequest } from "../../client/src/api/client";
import { SYNTHETIC_SOURCE, SyntheticSource } from "./data/synthetic-source";
import { openApp, settle, typeText } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
});

const fixture = new SyntheticSource({ now: 0 }).scene.agents.agents;
const [PESK, OTHER] = fixture.map((agent) => agent.id);
const QUESTION = "What is the order?";
const png = (name = "a.png") => new File([new Uint8Array(8)], name, { type: "image/png" });

async function open(source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  const bodies: TalkRequest[] = [], talk = source.agentTalk.bind(source), sources = vi.spyOn(source, "talkSources");
  vi.spyOn(source, "agentTalk").mockImplementation((agent, body, signal) => { bodies.push(body); return talk(agent, body, signal); });
  const view = await openApp(`#/talk/${PESK}`, { source });
  const box = () => within(view.getByTestId("agent-talk")), nameOf = (agent: string) => source.scene.agents.agents.find((each) => each.id === agent)?.name ?? "";
  const field = () => {
    const element = box().getByRole("textbox", { name: box().queryByTestId("talk-quote") ? W.talkQuoteQuestion : W.talkField });
    if (!(element instanceof HTMLTextAreaElement)) throw Error("Missing question field");
    return element;
  };
  const send = () => {
    const element = box().getByRole("button", { name: W.send });
    if (!(element instanceof HTMLButtonElement)) throw Error("Missing send button");
    return element;
  };
  const openPicker = async () => { fireEvent.click(box().getByTestId("talk-quote-open")); await waitFor(() => expect(within(box().getByTestId("talk-quote-picker")).queryByText(W.loading)).toBeNull()); };
  const quote = async () => { await openPicker(); fireEvent.click(box().getByRole("button", { name: W.talkQuoteOption(SYNTHETIC_SOURCE.title, SYNTHETIC_SOURCE.origin) })); };
  const goTo = async (agent: string) => { window.location.hash = `#/talk/${agent}`; await waitFor(() => expect(view.getByTestId("agent-talk").getAttribute("aria-label")).toContain(nameOf(agent))); };
  return { source, bodies, sources, view, box, field, send, openPicker, quote, goTo, nameOf };
}

describe("quoting a saved web source in an ordinary chat", () => {
  test("nothing is read until the person opens the picker, and each opening reads again", async () => {
    const { sources, box, openPicker } = await open();
    expect(sources).not.toHaveBeenCalled();
    expect(box().getByRole("button", { name: W.talkQuoteOpen })).toBeTruthy();
    await openPicker();
    expect(sources).toHaveBeenCalledTimes(1);
    expect(box().getAllByTestId("talk-quote-option")).toHaveLength(1);
    fireEvent.click(box().getByTestId("talk-quote-open"));
    expect(box().queryByTestId("talk-quote-picker")).toBeNull();
    await openPicker();
    expect(sources).toHaveBeenCalledTimes(2);
  });

  test("an agent without saved sources has an empty picker, not a missing button", async () => {
    const { goTo, box, openPicker } = await open();
    await goTo(OTHER);
    await openPicker();
    expect(box().getByTestId("talk-quote-none").textContent).toBe(W.talkQuoteNone);
  });

  test("choosing a source shows the named recipient, the excerpt and an editable question apart, and sends nothing", async () => {
    const { bodies, box, field, send, quote, nameOf } = await open();
    await quote();
    const card = box().getByRole("group", { name: W.talkQuoteTo(nameOf(PESK)) });
    expect(within(card).getByTestId("talk-quote-title").textContent).toBe(SYNTHETIC_SOURCE.title);
    expect(within(card).getByTestId("talk-quote-origin").textContent).toBe("https://example.test/articles/release-checklist");
    expect(within(card).getByTestId("talk-quote-excerpt").textContent).toBe(SYNTHETIC_SOURCE.excerpt);
    expect(field().value).toBe("");
    expect(card.contains(field())).toBe(false);
    expect(send().disabled).toBe(true);
    await act(async () => { await settle(); });
    expect(bodies).toHaveLength(0);
  });

  test("an explicit send posts the question with the source's reference alone", async () => {
    const { bodies, box, field, send, quote } = await open();
    await quote();
    typeText(field(), QUESTION);
    expect(send().disabled).toBe(false);
    fireEvent.click(send());
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0].parts).toEqual([{ type: "text", text: QUESTION }]);
    expect(bodies[0].source_quote).toBe(SYNTHETIC_SOURCE.reference);
    expect(JSON.stringify(bodies[0])).not.toMatch(/example\.test|Release checklist|Freeze the notes/);
    await waitFor(() => expect(box().queryByTestId("talk-quote")).toBeNull());
    expect(field().value).toBe("");
    await waitFor(() => expect(box().getAllByTestId("talk-mine").map((each) => each.textContent)).toContain(QUESTION));
  });

  test("a plain send carries no source_quote", async () => {
    const { bodies, field, send } = await open();
    typeText(field(), "그냥 말");
    fireEvent.click(send());
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).not.toHaveProperty("source_quote");
  });

  test("a question never takes the picture or text of an earlier draft", async () => {
    const { box, field, quote, send, bodies } = await open();
    typeText(field(), "먼저 쓰던 말");
    fireEvent.change(box().getByTestId("talk-picker"), { target: { files: [png()] } });
    await waitFor(() => expect(box().getAllByTestId("attach-picture")).toHaveLength(1));
    await quote();
    expect(field().value).toBe("");
    typeText(field(), QUESTION);
    fireEvent.click(box().getByTestId("talk-quote-cancel"));
    expect(box().queryByTestId("talk-quote")).toBeNull();
    expect(field().value).toBe("먼저 쓰던 말");
    expect(box().getAllByTestId("attach-picture")).toHaveLength(1);

    await quote();
    typeText(field(), QUESTION);
    fireEvent.click(box().getByTestId("talk-quote-remove"));
    expect(box().queryByTestId("talk-quote")).toBeNull();
    expect(field().value).toBe(QUESTION);
    expect(box().queryByTestId("attach-picture")).toBeNull();
    await quote();
    fireEvent.click(send());
    await waitFor(() => expect(bodies[0]?.parts).toEqual([{ type: "text", text: QUESTION }]));
    expect(field().value).toBe("먼저 쓰던 말");
    expect(box().getAllByTestId("attach-picture")).toHaveLength(1);
  });

  test("switching chats keeps each draft apart: the quote stays with its agent and another chat's plain draft is not lost", async () => {
    const { box, field, quote, goTo } = await open();
    await quote();
    typeText(field(), QUESTION);
    await goTo(OTHER);
    expect(box().queryByTestId("talk-quote")).toBeNull();
    expect(field().value).toBe("");
    typeText(field(), "다른 대화의 말");
    await goTo(PESK);
    expect(box().getByTestId("talk-quote-title").textContent).toBe(SYNTHETIC_SOURCE.title);
    expect(field().value).toBe(QUESTION);
    await goTo(OTHER);
    expect(box().queryByTestId("talk-quote")).toBeNull();
    expect(field().value).toBe("다른 대화의 말");
  });

  test("a source revoked after the preview sends nothing, keeps the question editable and cannot be sent until it is removed", async () => {
    const { source, bodies, box, field, send, quote } = await open();
    typeText(field(), "Previous draft");
    await quote();
    typeText(field(), QUESTION);
    source.revokeSource(PESK, SYNTHETIC_SOURCE.reference);
    fireEvent.click(send());
    await waitFor(() => expect(box().getByTestId("talk-quote-gone").textContent).toBe(W.talkQuoteGone));
    expect(bodies).toHaveLength(1);
    expect((source.agentTalks.get(PESK) ?? []).some((each) => each.text === QUESTION)).toBe(false);
    expect(box().queryByTestId("talk-quote-excerpt")).toBeNull();
    expect(field().value).toBe(QUESTION);
    expect(send().disabled).toBe(true);
    typeText(field(), `${QUESTION}, 부탁해요`);
    expect(field().value).toBe(`${QUESTION}, 부탁해요`);

    fireEvent.click(box().getByTestId("talk-quote-remove"));
    expect(field().value).toBe(`${QUESTION}, 부탁해요`);
    expect(send().disabled).toBe(false);
  });

  test("a question refused after its quote was removed comes back with its picture, and the earlier draft is one cancel away", async () => {
    const { source, box, field, send, quote } = await open();
    typeText(field(), "먼저 쓰던 말");
    await quote();
    typeText(field(), QUESTION);
    fireEvent.change(box().getByTestId("talk-picker"), { target: { files: [png()] } });
    await waitFor(() => expect(box().getAllByTestId("attach-picture")).toHaveLength(1));
    fireEvent.click(box().getByTestId("talk-quote-remove"));
    vi.mocked(source.agentTalk).mockResolvedValueOnce({ ok: false, status: 413, code: "too_long", message: "" });
    fireEvent.click(send());
    await waitFor(() => expect(box().getByText(W.talkTooLong)).toBeTruthy());
    expect(field().value).toBe(QUESTION);
    expect(box().getAllByTestId("attach-picture")).toHaveLength(1);
    expect(send().disabled).toBe(false);
    fireEvent.click(box().getByRole("button", { name: W.cancel }));
    expect(field().value).toBe("먼저 쓰던 말");
    expect(box().queryByTestId("attach-picture")).toBeNull();
  });

  test("a response that never arrives leaves the message unsent, and sending again posts the same body", async () => {
    const { bodies, box, field, send, quote } = await open(new SyntheticSource({ now: Math.floor(Date.now() / 1000), talk: "lost" }));
    await quote();
    typeText(field(), QUESTION);
    fireEvent.click(send());
    await waitFor(() => expect(box().getByTestId("talk-unsent")).toBeTruthy());
    fireEvent.click(box().getByRole("button", { name: W.talkResend }));
    await waitFor(() => expect(bodies).toHaveLength(2));
    expect(bodies[1]).toEqual(bodies[0]);
    expect(bodies[1].source_quote).toBe(SYNTHETIC_SOURCE.reference);
  });

  test("a masked excerpt shows as the core sent it, and a send carries its reference, never its text", async () => {
    const masked = "Invoice INV-2026-0412, due 2026-12-31.\nTotal 1,250,000 KRW, pay by 2026-12-24 17:00.\nSupplier portal sign-in, OTP: «redacted-secret»\n구매 포털 인증번호 «redacted-secret» (5분 안에 입력)";
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    vi.spyOn(source, "talkSources").mockResolvedValue({ kind: "data", data: [{ ...SYNTHETIC_SOURCE, excerpt: masked }], at: 0 });
    const { bodies, box, field, send, quote } = await open(source);
    await quote();
    expect(box().getByTestId("talk-quote-excerpt").textContent).toBe(masked);
    typeText(field(), QUESTION);
    fireEvent.click(send());
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ parts: [{ type: "text", text: QUESTION }], after_this: false, id: bodies[0].id, source_quote: SYNTHETIC_SOURCE.reference });
  });
});

describe("a saved page and a quoted goal share the one field", () => {
  test("quoting a goal drops the saved page and hides its button, and the question goes to the goal alone", async () => {
    const source = new SyntheticSource({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const view = await openApp("#/talk/ag-1", { source }), talk = within(view.getByTestId("agent-talk"));
    fireEvent.click(talk.getByTestId("talk-quote-open"));
    fireEvent.click(await talk.findByRole("button", { name: W.talkQuoteOption(SYNTHETIC_SOURCE.title, SYNTHETIC_SOURCE.origin) }));
    typeText(talk.getByRole("textbox", { name: W.talkQuoteQuestion }), QUESTION);
    fireEvent.click(await talk.findByRole("button", { name: "릴리스 노트 정리 인용" }));
    await waitFor(() => expect(talk.getByTestId("talk-target")).toBeTruthy());
    expect(talk.queryByTestId("talk-quote")).toBeNull();
    expect(talk.queryByTestId("talk-quote-open")).toBeNull();
    expect((talk.getByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement).value).toBe(QUESTION);
    fireEvent.click(talk.getByRole("button", { name: W.send }));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect(item.mock.calls[0][0]).toBe("G1");
    expect(item.mock.calls[0][1].parts).toEqual([{ type: "text", text: QUESTION }]);
    expect(item.mock.calls[0][1]).not.toHaveProperty("source_quote");
    expect(agent).not.toHaveBeenCalled();
    await waitFor(() => expect(talk.getByTestId("talk-quote-open")).toBeTruthy());
  });

  test("a question to a goal refused after a page was quoted comes back with its picture and its goal, and the earlier draft returns once the goal is cleared", async () => {
    const source = new SyntheticSource({ todoList: true });
    const item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 413, code: "too_long", message: "" });
    const view = await openApp("#/talk/ag-1", { source }), talk = within(view.getByTestId("agent-talk"));
    const field = () => talk.getByRole("textbox", { name: talk.queryByTestId("talk-quote") ? W.talkQuoteQuestion : W.talkField }) as HTMLTextAreaElement;
    typeText(field(), "먼저 쓰던 말");
    fireEvent.click(talk.getByTestId("talk-quote-open"));
    fireEvent.click(await talk.findByRole("button", { name: W.talkQuoteOption(SYNTHETIC_SOURCE.title, SYNTHETIC_SOURCE.origin) }));
    typeText(field(), QUESTION);
    fireEvent.change(talk.getByTestId("talk-picker"), { target: { files: [png()] } });
    await waitFor(() => expect(talk.getAllByTestId("attach-picture")).toHaveLength(1));
    fireEvent.click(await talk.findByRole("button", { name: "릴리스 노트 정리 인용" }));
    await waitFor(() => expect(talk.getByTestId("talk-target")).toBeTruthy());
    fireEvent.click(talk.getByRole("button", { name: W.send }));
    await waitFor(() => expect(talk.getByText(W.talkTooLong)).toBeTruthy());
    expect(item).toHaveBeenCalledTimes(1);
    expect(field().value).toBe(QUESTION);
    expect(talk.getAllByTestId("attach-picture")).toHaveLength(1);
    expect(talk.getByTestId("talk-target").textContent).toContain("릴리스 노트 정리");
    expect(talk.queryByRole("button", { name: W.cancel })).toBeNull();
    fireEvent.click(talk.getByRole("button", { name: W.clearTalkTarget }));
    fireEvent.click(await talk.findByRole("button", { name: W.cancel }));
    expect(field().value).toBe("먼저 쓰던 말");
    expect(talk.queryByTestId("attach-picture")).toBeNull();
  });

  test("a quoted question refused after a goal was chosen meanwhile comes back with its page and drops the goal", async () => {
    const source = new SyntheticSource({ todoList: true });
    let answer: (result: Awaited<ReturnType<typeof source.agentTalk>>) => void = () => {};
    const agent = vi.spyOn(source, "agentTalk").mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
    const item = vi.spyOn(source, "talk");
    const view = await openApp("#/talk/ag-1", { source }), talk = within(view.getByTestId("agent-talk"));
    const field = () => talk.getByRole("textbox", { name: talk.queryByTestId("talk-quote") ? W.talkQuoteQuestion : W.talkField }) as HTMLTextAreaElement;
    fireEvent.click(talk.getByTestId("talk-quote-open"));
    fireEvent.click(await talk.findByRole("button", { name: W.talkQuoteOption(SYNTHETIC_SOURCE.title, SYNTHETIC_SOURCE.origin) }));
    typeText(field(), QUESTION);
    fireEvent.click(talk.getByRole("button", { name: W.send }));
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    fireEvent.click(await talk.findByRole("button", { name: "릴리스 노트 정리 인용" }));
    await waitFor(() => expect(talk.getByTestId("talk-target")).toBeTruthy());
    await act(async () => answer({ ok: false, status: 422, code: "source_unavailable", message: "" }));
    await waitFor(() => expect(talk.getByTestId("talk-quote-gone").textContent).toBe(W.talkQuoteGone));
    expect(talk.queryByTestId("talk-target")).toBeNull();
    expect(field().value).toBe(QUESTION);
    expect(talk.getByTestId("talk-quote-remove")).toBeTruthy();
    expect(talk.getByTestId("talk-quote-cancel")).toBeTruthy();
    expect((talk.getByRole("button", { name: W.send }) as HTMLButtonElement).disabled).toBe(true);
    expect(item).not.toHaveBeenCalled();
  });
});
