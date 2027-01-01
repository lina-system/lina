import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { AgentTalkHistory, TodoItem } from "../../client/src/api/client";
import { App } from "./app";
import type { ReadResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import type { RouteName, Routes } from "../../client/src/api/client";
import { approvalOf } from "./fixtures/approvals";
import type { OpenRequest, PushHost } from "./push";
import { W } from "../../client/src/words";
import { openGate, openProfile } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

// A fine pointer, so the write field takes the focus as on a desktop; `wide` picks the split view or the phone stack.
function screen(wide: boolean): void {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("min-width") ? wide : false, media: query, addEventListener() {}, removeEventListener() {} }));
}

const todo = (id: string, agent: string, extra: Partial<TodoItem["todo"]> = {}): TodoItem => ({
  id, kind: "todo", title: "이사 날짜 정하기", state: "not_started", detail: [], since: 1, line: "", agent, doer: null, on_person: true, goal_id: null, task_id: null, conversation_id: null, due: null,
  todo: { answer: null, answered_by: null, answer_source: null, note: null, opened_by: "agent", judgement: false, shown: true, went_ahead: false, endable: false, assignedAgent: null, prepared: null, material: "", options: ["토요일", "일요일"], accepts: { options: extra.options ?? ["토요일", "일요일"], reason: null }, reopen: { allowed: false, reason: "not_reopenable" }, reason: "", recommend: "토요일", ...extra },
});

// The open app has loaded the lists, and the item of the notice is in none of them: only its own read finds it. Its card
// is in its agent's chat, which is not the chat the app opens first.
class Unloaded extends SyntheticSource {
  constructor(readonly hidden: TodoItem) {
    super({ now: Math.floor(Date.now() / 1000) });
    this.scene.rows.push(hidden);
  }
  override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
    const result = await super.read(name, id);
    if (name !== "items" || result.kind !== "data") return result;
    const lists = result.data as Routes["items"];
    return { ...result, data: { ...lists, items: lists.items.filter((each) => each.id !== this.hidden.id) } as Routes[N] };
  }
  override async agentTalkHistory(agent: string): Promise<ReadResult<AgentTalkHistory>> {
    const result = await super.agentTalkHistory(agent);
    if (agent !== this.hidden.agent || result.kind !== "data") return result;
    return { ...result, data: { ...result.data, messages: [...result.data.messages, { id: `card-${this.hidden.id}`, role: "assistant", content: "", timestamp: 1, ref: { kind: "item", id: this.hidden.id } }] } };
  }
}

// Every read answers a moment later, as over a network, so a list can land between a render and its effects.
class Lagging extends SyntheticSource {
  override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
    await new Promise((resolve) => setTimeout(resolve, name === "item" ? 5 : 15));
    return super.read(name, id);
  }
}

// The chat's history answers at once, and the item's own read only when the test lets it: the card is drawn after
// the lines it sits among.
class LateItem extends Unloaded {
  private release: () => void = () => {};
  private readonly held = new Promise<void>((resolve) => (this.release = resolve));
  let(): void { this.release(); }
  override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
    if (name === "item" && id === this.hidden.id) await this.held;
    return super.read(name, id);
  }
}

function host(): PushHost & { open(request: OpenRequest): void } {
  let listener: (request: OpenRequest) => void = () => {};
  return { ios: false, standalone: () => false, permission: () => null, requestPermission: async () => "denied", manager: async () => null, badge: null, close() {}, onOpen: (l) => ((listener = l), () => {}), open: (request) => act(() => listener(request)) as unknown as void };
}

async function openAt(address: string, source: SyntheticSource, wide: boolean, pushHost = host()) {
  screen(wide);
  window.history.replaceState(null, "", `/app/${address}`);
  const store = new Store(source), view = render(<App store={store} pushHost={pushHost} />);
  return Object.assign(view, { store, pushHost });
}

const marked = (view: { container: Element }, id: string) => view.container.querySelector<HTMLElement>(`.agent-talk [data-item="${id}"].is-marked`);
const field = (view: { container: Element }) => view.container.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea");

describe("a notice opens the chat at its card (lina#33)", () => {
  const front = new SyntheticSource().scene.agents.agents[0].id, other = new SyntheticSource().scene.agents.agents.at(-1)!.id;

  test("swiping back from a notice in the same chat leaves the chat in place without a menu preview", async () => {
    vi.stubGlobal("innerWidth", 390);
    vi.stubGlobal("navigator", { ...navigator, standalone: true });
    const view = await openAt("#/talk", new SyntheticSource({ layout: true }), false);
    const row = await view.findByTestId("goal-talk-0");
    fireEvent.click(row.querySelector("a")!);
    const chat = await view.findByTestId("agent-talk");
    const screen = chat.closest<HTMLElement>(".stack")!;
    const address = window.location.hash;
    view.pushHost.open({ kind: "ask", target: "l-ask", hash: `${address}?card=l-ask`, tag: "todo:l-ask" });
    await waitFor(() => expect(marked(view, "l-ask")).not.toBeNull());

    const start = { clientX: 12, clientY: 80 }, end = { clientX: 200, clientY: 80 };
    fireEvent.touchStart(document, { touches: [start], changedTouches: [start] });
    fireEvent.touchMove(document, { touches: [end], changedTouches: [end] });
    expect(view.queryByTestId("sidebar")).toBeNull();
    fireEvent.touchEnd(document, { changedTouches: [end] });
    expect(window.location.hash).toContain("card=l-ask");
    window.history.back();
    await waitFor(() => expect(window.location.hash).toBe(address));
    expect(view.getByTestId("agent-talk")).toBe(chat);
    expect(screen.style.translate).toBe("");
    expect(view.queryByTestId("sidebar")).toBeNull();
  });

  for (const wide of [true, false]) {
    for (const [form, address] of [["without its agent", (id: string) => `#/talk?card=${id}`], ["with its agent, as the core sends it", (id: string) => `#/talk/${other}?card=${id}`]] as const) {
      test(`an item the app has not loaded, ${form}: its agent's chat at its card, the field ready (${wide ? "wide" : "phone"})`, async () => {
        expect(other).not.toBe(front);
        const source = new Unloaded(todo("T-unloaded", other)), view = await openAt(address("T-unloaded"), source, wide);
        await waitFor(() => expect(window.location.hash).toBe(`#/talk/${other}?card=T-unloaded`));
        await waitFor(() => expect(marked(view, "T-unloaded")).not.toBeNull());
        expect(view.store.listed().some((each) => each.id === "T-unloaded")).toBe(false);
        expect(field(view)?.disabled).toBe(false);
        // A phone takes no focus for the field: the keyboard would cover the card it opened at.
        if (wide) await waitFor(() => expect(document.activeElement).toBe(field(view)));
      });
    }
  }

  // The browser draws a frame before it runs a render's effects, and the lists can land in between: the address of the
  // card alone must still reach its chat at the card, never the plain chat list (found on the first browser run).
  for (const wide of [true, false]) {
    test(`the card alone, with the lists landing before the frame: the chat at the card (${wide ? "wide" : "phone"})`, async () => {
      vi.stubGlobal("requestAnimationFrame", () => 0);
      const source = new Lagging({ cards: true, now: Math.floor(Date.now() / 1000) }), view = await openAt("#/talk?card=G7", source, wide);
      await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1?card=G7"), { timeout: 3_000 });
      await waitFor(() => expect(marked(view, "G7")).not.toBeNull());
    });
  }

  test("an unloaded item read after the history: once its card is drawn, the chat scrolls to it and marks it", async () => {
    const source = new LateItem(todo("T-late", other)), view = await openAt(`#/talk/${other}?card=T-late`, source, true);
    await waitFor(() => expect(view.container.querySelector(".agent-talk .talk")).not.toBeNull());
    expect(view.container.querySelector('.agent-talk [data-item="T-late"]')).toBeNull();
    const scrolled: string[] = [];
    // jsdom has no scrollIntoView; the chat calls it when present, so the test gives it one to count the scroll.
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value(this: HTMLElement) { if (this.dataset.item) scrolled.push(this.dataset.item); } });
    try {
      await act(async () => source.let());
      await waitFor(() => expect(marked(view, "T-late")).not.toBeNull());
      expect(scrolled).toEqual(["T-late"]);
    } finally { delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView; }
  });

  test("the same notice opened again where the chat already is: it moves back to the card, marks it and readies the field", async () => {
    const at = `#/talk/${other}?card=T-again`, source = new Unloaded(todo("T-again", other)), view = await openAt(at, source, true);
    await waitFor(() => expect(marked(view, "T-again")).not.toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(field(view)));
    // The person reads elsewhere: the mark has played and the focus is gone.
    marked(view, "T-again")!.classList.remove("is-marked");
    field(view)!.blur();
    const scrolled: string[] = [];
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value(this: HTMLElement) { if (this.dataset.item) scrolled.push(this.dataset.item); } });
    try {
      view.pushHost.open({ kind: "ask", target: "T-again", hash: at, tag: "todo:T-again" });
      await waitFor(() => expect(marked(view, "T-again")).not.toBeNull());
      expect(scrolled).toEqual(["T-again"]);
      await waitFor(() => expect(document.activeElement).toBe(field(view)));
      expect(window.location.hash).toBe(at);
    } finally { delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView; }
  });

  test("an open app goes to the address of the notice, and a notice with no item of its own opens the first row of what waits", async () => {
    const source = new Unloaded(todo("T-later", other)), view = await openAt(`#/talk/${front}`, source, true);
    await waitFor(() => expect(field(view)).not.toBeNull());
    view.pushHost.open({ kind: "ask", target: "T-later", hash: `#/talk?card=T-later`, tag: "todo:T-later" });
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${other}?card=T-later`));
    await waitFor(() => expect(marked(view, "T-later")).not.toBeNull());

    view.pushHost.open({ kind: "ask", target: "", hash: "#/todos?at=first", tag: "later-digest:1" });
    await waitFor(() => expect(window.location.hash).toBe("#/todos"));
    const first = view.container.querySelector<HTMLElement>("[data-testid=screen-todos] .todo-row .row-button");
    expect(first).not.toBeNull();
    expect(document.activeElement).toBe(first);
  });

  test("loaded at the first row's address, the list takes it and the address becomes the plain list", async () => {
    const view = await openAt("#/todos?at=first", new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), false);
    await waitFor(() => expect(window.location.hash).toBe("#/todos"));
    expect(document.activeElement).toBe(view.container.querySelector("[data-testid=screen-todos] .todo-row .row-button"));
  });

  test("a floor approval card's notice opens the card, and words typed to it are refused: only its own approve or reject ends it", async () => {
    const approval = todo("AP-1", other, { options: ["approve", "reject"], recommend: "", judgement: true, approval: approvalOf("secret-share") });
    const source = new Unloaded(approval), view = await openAt("#/talk?card=AP-1", source, true);
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/${other}?card=AP-1`));
    await waitFor(() => expect(marked(view, "AP-1")).not.toBeNull());
    const typed = await source.answer("AP-1", { text: "좋아요, 진행하세요" });
    expect(typed).toMatchObject({ ok: false, status: 400, code: "not_an_option" });
    expect(source.scene.rows.find((each) => each.id === "AP-1")).toMatchObject({ state: "not_started", on_person: true });
    expect((await source.answer("AP-1", { option: "approve" })).ok).toBe(true);
    expect(source.scene.rows.find((each) => each.id === "AP-1")).toMatchObject({ state: "done", on_person: false });
  });
});

describe("a row of the notice list opens its chat card", () => {
  const other = new SyntheticSource().scene.agents.agents.at(-1)!.id;
  const arrive = (source: SyntheticSource, item: string, id: string) => source.noticeArrives({ id, agent: other, kind: "word", sentence, data: null, item_id: item, at: Math.floor(Date.now() / 1000) });
  const choose = async (view: Awaited<ReturnType<typeof openAt>>) => {
    fireEvent.click(await within(openProfile(view)).findByTestId("bell"));
    const row = () => view.queryAllByTestId("notice").find((each) => each.querySelector("[data-testid=notice-line]")?.textContent === sentence);
    await waitFor(() => expect(row()).toBeDefined());
    fireEvent.click(row()!.querySelector("a")!);
  };
  const sentence = "승인이 필요해요", home = () => "#/me";

  for (const wide of [true, false]) {
    test(`an approval notice of an item the app has not loaded: read, its chat at the card, the approval unanswered (${wide ? "wide" : "phone"})`, async () => {
      const approval = todo("AP-2", other, { options: ["approve", "reject"], recommend: "", judgement: true, approval: approvalOf("secret-share") });
      const source = new Unloaded(approval), view = await openAt(home(), source, wide);
      arrive(source, "AP-2", "6f1d2c3a-0000-4000-8000-0000000000a2");
      await choose(view);
      await waitFor(() => expect(window.location.hash).toBe(`#/talk/${other}?card=AP-2`));
      await waitFor(() => expect(marked(view, "AP-2")).not.toBeNull());
      expect(view.queryByTestId("profile-menu")).toBeNull();
      expect(source.scene.notices.find((n) => n.id === "6f1d2c3a-0000-4000-8000-0000000000a2")?.read).toBe(true);
      expect(source.scene.rows.find((each) => each.id === "AP-2")).toMatchObject({ state: "not_started", on_person: true });
      window.history.back();
      await waitFor(() => expect(window.location.hash).toBe(home()));
    });
  }

  test("a notice of a removed item says so in the chat list and opens nothing", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), view = await openAt(home(), source, true);
    arrive(source, "GONE-1", "6f1d2c3a-0000-4000-8000-0000000000a3");
    await choose(view);
    expect((await view.findByTestId("toast")).textContent).toBe(W.noticeGone);
    expect(window.location.hash).toBe("#/talk");
    expect(view.container.querySelector(".agent-talk .is-marked")).toBeNull();
  });
});

async function draftReply() {
  const agent = new SyntheticSource().scene.agents.agents[0].id;
  const a = todo("notice-a", agent, { clarification: true }), source = new Unloaded(a);
  const post = source.talk.bind(source), ordinary = vi.spyOn(source, "agentTalk"), reply = vi.spyOn(source, "talk");
  const view = await openAt("#/talk/" + agent + "?card=" + a.id, source, true);
  await waitFor(() => expect(marked(view, a.id)).not.toBeNull());
  fireEvent.input(field(view)!, { target: { value: "2" } });
  const send = () => fireEvent.click(view.container.querySelector(".agent-talk-form .talk-send")!);
  return { a, agent, source, ordinary, reply, view, send, post };
}

test("a draft for A shows its recorded answer, keeps its words for a new choice and leaves the new question open", async () => {
  const { a, agent, source, ordinary, reply, view, send } = await draftReply();
  const b = { ...todo("notice-b", agent, { clarification: true }), title: "출발 날짜 정하기" };
  source.scene.rows.push(b);
  await act(async () => { await source.answer(a.id, { text: "다음 주 월요일" }); });
  const history = await source.agentTalkHistory(agent);
  if (history.kind !== "data") throw Error("missing chat");
  vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ ...history, data: { ...history.data, messages: [...history.data.messages, { id: "second", role: "assistant", content: "", timestamp: 2, ref: { kind: "item", id: b.id } }] } });
  await act(async () => { await view.store.refresh(); view.store.talkChanged([agent]); });
  const second = () => view.container.querySelector('.agent-talk [data-item="notice-b"]');
  await waitFor(() => expect(second()).not.toBeNull());
  send();
  await waitFor(() => expect(reply).toHaveBeenCalledWith(a.id, expect.objectContaining({ parts: [{ type: "text", text: "2" }] })));
  await waitFor(() => expect([...view.container.querySelectorAll('.agent-talk-form [role="status"]')].map((line) => line.textContent).join()).toContain("다음 주 월요일"));
  expect(ordinary).not.toHaveBeenCalled();
  expect(second()?.classList.contains("is-question")).toBe(true);
  expect(field(view)?.value).toBe("2");
  fireEvent.keyDown(field(view)!, { key: "Enter" });
  expect(ordinary).not.toHaveBeenCalled();
  fireEvent.click(view.getByRole("button", { name: W.chooseOrdinaryChat })); send();
  await waitFor(() => expect(ordinary).toHaveBeenCalledTimes(1));
  expect(reply).toHaveBeenCalledTimes(1);
});

test("words for a question that closed stand on their own line when a newer draft is in the field", async () => {
  const { a, source, ordinary, reply, view, send, post } = await draftReply(), gate = openGate();
  reply.mockImplementation(async (...args) => { await gate.promise; return post(...args); });
  await act(async () => { await source.answer(a.id, { text: "다음 주 월요일" }); });
  send();
  fireEvent.input(field(view)!, { target: { value: "새 글" } });
  await act(async () => gate.open());
  await waitFor(() => expect(view.getByTestId("talk-unsent").closest("[data-testid=talk-mine]")?.textContent).toContain("2"));
  expect(field(view)?.value).toBe("새 글");
  expect(ordinary).not.toHaveBeenCalled();
});

test("a collision and a lost response keep the same question and reuse the accepted id", async () => {
  const { a, source, ordinary, reply, view, send, post } = await draftReply();
  const answers = vi.spyOn(source, "answer");
  reply.mockResolvedValueOnce({ ok: false, status: 409, code: "id_in_use" }).mockImplementationOnce(async (id, body) => {
    const accepted = await post(id, body);
    expect(accepted.ok).toBe(true);
    return { ok: false, status: 0, code: null };
  });
  send();
  fireEvent.click(await view.findByTestId("talk-resend"));
  await waitFor(() => expect(reply).toHaveBeenCalledTimes(3));
  expect(answers).toHaveBeenCalledTimes(1);
  expect(answers).toHaveBeenCalledWith(a.id, { option: "일요일" });
  expect(reply.mock.calls.map(([id]) => id)).toEqual([a.id, a.id, a.id]);
  const ids = reply.mock.calls.map(([, body]) => body.id);
  expect(ids[1]).toBeTruthy(); expect(ids[1]).not.toBe(ids[0]); expect(ids[2]).toBe(ids[1]);
  expect(ordinary).not.toHaveBeenCalled();
  fireEvent.input(field(view)!, { target: { value: "Hello" } }); send();
  await waitFor(() => expect(ordinary).toHaveBeenCalledTimes(1));
});
