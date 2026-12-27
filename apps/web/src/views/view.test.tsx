// lina#25 against the #26 contract v0.1, with its two shared examples as they are (fixtures/views). The core is the
// synthetic one (data/synthetic-views.ts), which keeps the contract's rules (versions, request ids, `can`, conflicts),
// so a test fails when the screen skips one.
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test } from "vitest";
import { SyntheticViews, VIEW_EXAMPLE_DATA, VIEW_EXAMPLES } from "../data/synthetic-views";
import { VIEW_WORD } from "../../../client/src/words";
import type { ViewDefinition, ViewEditResult, ViewRecord } from "../../../client/src/views/view-model";
import { settle } from "../test/helpers";
import { clearViewDrafts, ViewScreen, type ViewHost } from "./view";

afterEach(async () => { await act(async () => cleanup()); });

const { queue: QUEUE, compare: COMPARE } = VIEW_EXAMPLES;
const host = (core: SyntheticViews): ViewHost => ({ open: (id) => core.open(id), edit: (e) => core.edit(e), file: async () => ({ ok: true, kind: "large", size: 1, url: null }) });
const queueCore = () => new SyntheticViews().put(QUEUE);
const compareCore = () => new SyntheticViews().put(COMPARE, VIEW_EXAMPLE_DATA);
/** The comparison with several picks: the same single source, its field a list of items. */
const MANY: ViewDefinition = {
  ...COMPARE,
  sources: { ...COMPARE.sources, pick: { ...(COMPARE.sources.pick as Extract<ViewDefinition["sources"][string], { kind: "records" }>), fields: { chosen: { type: "items", of: "mixes" } } } },
  layout: COMPARE.layout.map((p) => (p.id === "pick" ? { ...p, one: false } : p)),
};
const records = (core: SyntheticViews, id: string, source: string) => (core.data(id, source) as { records: readonly ViewRecord[] }).records;

const states = () => screen.getAllByTestId("view-part").map((el) => `${el.dataset.part}:${el.dataset.state}`);
const part = (id: string) => screen.getAllByTestId("view-part").find((el) => el.dataset.part === id)!;
const chips = (id: string) => within(part(id)).getAllByRole("button").map((b) => `${b.textContent}${b.getAttribute("aria-pressed") === "true" ? "*" : ""}${b.dataset.pending ? "~" : ""}`);
const opened = async (core: SyntheticViews, def: ViewDefinition) => { render(<ViewScreen id={def.id} io={host(core)} />); await screen.findByRole("heading", { name: def.title }); };

describe("views from the #26 examples", () => {
  test("a delayed save receipt preserves another client's row shown by an earlier in-flight refresh", async () => {
    const core = queueCore();
    let refresh = () => {}, finishRead = () => {}, finishSave = () => {};
    const read = new Promise<void>(resolve => { finishRead = resolve; });
    const receipt = new Promise<void>(resolve => { finishSave = resolve; });
    let hold = false;
    const io: ViewHost = {
      ...host(core),
      watch(listener) { refresh = () => listener(true); return () => { hold = false; }; },
      async open(id) {
        if (hold) await read;
        return core.open(id);
      },
      async edit(request) {
        const saved = await core.edit(request);
        core.other(QUEUE.id, "items", { add: { values: { title: "Second device" } } });
        finishRead();
        await receipt;
        return saved;
      },
    };
    render(<ViewScreen id={QUEUE.id} io={io} />);
    const input = await screen.findByLabelText("What to review");
    fireEvent.input(input, { target: { value: "Local" } });
    hold = true;
    refresh();
    fireEvent.click(screen.getByRole("button", { name: VIEW_WORD.add }));
    await screen.findByText("Second device");
    await act(async () => finishSave());
    await waitFor(() => expect(screen.queryByDisplayValue("Local")).toBeNull());
    expect(within(part("queue")).getByText("Local")).toBeTruthy();
    expect(within(part("queue")).getByText("Second device")).toBeTruthy();
  });

  test("an empty review queue and a comparison of three files draw through one renderer", async () => {
    await opened(queueCore(), QUEUE);
    expect(states()).toEqual(["new_item:ready", "by_state:ready", "queue:empty"]);
    cleanup();
    await opened(compareCore(), COMPARE);
    expect(states()).toEqual(["listen:ready", "pick:ready", "memo:ready", "all_notes:ready"]);
  });

  test("an item added to the empty queue shows once the core saved it, over the version shown, and filters by state", async () => {
    const core = queueCore();
    let release!: () => void;
    core.hold = new Promise((r) => { release = r; });
    await opened(core, QUEUE);
    const form = within(part("new_item"));
    fireEvent.input(form.getByLabelText("What to review"), { target: { value: "Contract draft" } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    expect(form.getByRole("button", { name: VIEW_WORD.add }).getAttribute("aria-busy")).toBe("true");
    expect(within(part("queue")).queryByText("Contract draft")).toBeNull();
    await act(async () => { core.hold = null; release(); });
    await waitFor(() => expect(within(part("queue")).getByText("Contract draft")).toBeTruthy());
    expect(core.edits).toHaveLength(1);
    expect(core.edits[0]).toMatchObject({ source: "items", base: "v1:items:0", change: { add: { values: { title: "Contract draft" } } } });
    expect((form.getByLabelText("What to review") as HTMLInputElement).value).toBe("");
    core.other(QUEUE.id, "items", { set: { record: records(core, QUEUE.id, "items")[0].id, values: { state: "reviewed" } } });
    core.other(QUEUE.id, "items", { add: { values: { title: "Lease", state: "waiting" } } });
    cleanup();
    await opened(core, QUEUE);
    expect(within(part("queue")).getAllByRole("row")).toHaveLength(3);
    fireEvent.click(within(part("by_state")).getByRole("button", { name: /^Waiting/ }));
    expect(within(part("queue")).queryByText("Contract draft")).toBeNull();
    expect(within(part("queue")).getByText("Lease")).toBeTruthy();
  });

  test("hidden labels hold everywhere the files show, and the screen names no source, part or path", async () => {
    await opened(compareCore(), COMPARE);
    expect(within(part("listen")).getAllByRole("tab").map((t) => t.textContent)).toEqual(["1", "2", "3"]);
    expect(within(part("all_notes")).getAllByRole("cell")[0].textContent).toBe("2");
    // The third mix is gone (version null): it keeps its place and number, and cannot be opened or picked.
    expect(within(part("listen")).getByRole("tab", { name: "3" }).hasAttribute("disabled")).toBe(true);
    expect(within(part("pick")).getByRole("button", { name: "3" }).hasAttribute("disabled")).toBe(true);
    const text = document.body.textContent ?? "";
    for (const leak of ["mix-a", "mix-b", "mix-c", ".wav", ".json", "mixes", "notes", "view_", "f_b2", "collection", "preview", "memo", "choice"]) expect(text).not.toContain(leak);
  });

  test("a conflict keeps the typed memo and shows the latest; the next save goes over it", async () => {
    const core = compareCore();
    await opened(core, COMPARE);
    fireEvent.click(within(part("listen")).getByRole("tab", { name: "1" }));
    const memo = within(part("memo"));
    expect(memo.getByTestId("view-subject").textContent).toBe("1");
    fireEvent.input(memo.getByLabelText("Comment"), { target: { value: "too bright" } });
    core.other(COMPARE.id, "notes", { add: { values: { item: "f_c3", note: "another hand" } } });
    fireEvent.click(memo.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("memo")).getByRole("alert").textContent).toBe(VIEW_WORD.conflict));
    expect((within(part("memo")).getByLabelText("Comment") as HTMLInputElement).value).toBe("too bright");
    expect(within(part("all_notes")).getByText("another hand")).toBeTruthy();
    fireEvent.click(within(part("memo")).getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("all_notes")).getByText("too bright")).toBeTruthy());
    expect(records(core, COMPARE.id, "notes").map((r) => r.note)).toEqual(["the vocal sits better", "another hand", "too bright"]);
    expect(new Set(core.edits.map((e) => e.request_id)).size).toBe(2);
  });

  test("a save the core refuses as invalid_edit says it cannot be saved, without blaming the value, and keeps the typed text", async () => {
    const core = queueCore();
    const refusing: ViewHost = { ...host(core), edit: async () => ({ ok: false, code: "invalid_edit" }) };
    render(<ViewScreen id={QUEUE.id} io={refusing} />);
    await screen.findByRole("heading", { name: QUEUE.title });
    const form = within(part("new_item"));
    fireEvent.input(form.getByLabelText("What to review"), { target: { value: "Invoice" } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("new_item")).getByRole("alert").textContent).toBe(VIEW_WORD.cannotSave));
    expect((form.getByLabelText("What to review") as HTMLInputElement).value).toBe("Invoice");
    expect(records(core, QUEUE.id, "items")).toHaveLength(0);
    expect(within(part("queue")).queryByText("Invoice")).toBeNull();
  });

  test("text typed while a save is on its way stays after the save, and only what was sent shows as saved", async () => {
    const core = queueCore();
    let release!: () => void;
    core.hold = new Promise((r) => { release = r; });
    await opened(core, QUEUE);
    const form = within(part("new_item")), input = () => form.getByLabelText("What to review") as HTMLInputElement;
    fireEvent.input(input(), { target: { value: "Invoice" } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    fireEvent.input(input(), { target: { value: "Invoice and receipt" } });
    await act(async () => { core.hold = null; release(); });
    await waitFor(() => expect(within(part("queue")).getByText("Invoice")).toBeTruthy());
    expect(input().value).toBe("Invoice and receipt");
    expect(records(core, QUEUE.id, "items").map((r) => r.title)).toEqual(["Invoice"]);
  });

  test("a save written with its answer lost, then another device's add, then sent again without reopening: both show", async () => {
    const core = queueCore();
    core.lose = 1;
    await opened(core, QUEUE);
    const form = within(part("new_item"));
    fireEvent.input(form.getByLabelText("What to review"), { target: { value: "Invoice" } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("new_item")).getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    core.other(QUEUE.id, "items", { add: { values: { title: "Lease", state: "waiting" } } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("queue")).getByText("Invoice")).toBeTruthy());
    await waitFor(() => expect(within(part("queue")).getByText("Lease")).toBeTruthy());
    expect(core.edits).toHaveLength(1);
  });

  test("a save whose answer was lost is sent again with the same request id and written once", async () => {
    const core = queueCore();
    core.lose = 1;
    await opened(core, QUEUE);
    const form = within(part("new_item"));
    fireEvent.input(form.getByLabelText("What to review"), { target: { value: "Invoice" } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("new_item")).getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    expect((form.getByLabelText("What to review") as HTMLInputElement).value).toBe("Invoice");
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("queue")).getByText("Invoice")).toBeTruthy());
    expect(core.edits).toHaveLength(1);
    expect(records(core, QUEUE.id, "items")).toHaveLength(1);
  });

  test("no access, a missing source, an unknown part and a read-only source are told apart", async () => {
    // A part of a newer definition than this app knows: not in the schema the app was built with.
    const odd = { ...COMPARE, layout: [...COMPARE.layout, { id: "wave", kind: "waveform", of: "mixes" }] } as unknown as ViewDefinition;
    await opened(new SyntheticViews().put(odd, { mixes: { state: "denied" }, notes: { state: "missing" } }, { notes: ["read"], pick: ["read"] }), odd);
    expect(states()).toEqual(["listen:no-access", "pick:no-access", "memo:no-access", "all_notes:missing", "wave:unsupported"]);
    cleanup();
    await opened(new SyntheticViews().put(QUEUE, undefined, { items: ["read"] }), QUEUE);
    expect(part("new_item").dataset.state).toBe("read-only");
    expect(within(part("new_item")).queryByRole("button", { name: VIEW_WORD.add })).toBeNull();
  });

  test("typed input survives the view opening again with its parts in another order", async () => {
    await opened(queueCore(), QUEUE);
    fireEvent.input(within(part("new_item")).getByLabelText("Note"), { target: { value: "half done" } });
    cleanup();
    const turned = { ...QUEUE, layout: [...QUEUE.layout].reverse() };
    await opened(new SyntheticViews().put(turned), turned);
    expect(states()[2]).toBe("new_item:ready");
    expect((within(part("new_item")).getByLabelText("Note") as HTMLInputElement).value).toBe("half done");
  });

  const noteField = () => within(part("new_item")).getByLabelText("Note") as HTMLInputElement;
  const typed = async () => { await opened(queueCore(), QUEUE); fireEvent.input(noteField(), { target: { value: "half done" } }); cleanup(); };

  test("typed input is gone for good once its source may no longer be read", async () => {
    await typed();
    const core = queueCore();
    core.revoke(QUEUE.id, "items", []);
    await opened(core, QUEUE);
    expect(states()).toContain("new_item:no-access");
    cleanup();
    await opened(queueCore(), QUEUE);
    expect(noteField().value).toBe("");
  });

  test("typed input stays when its part only turns read-only", async () => {
    await typed();
    await opened(new SyntheticViews().put(QUEUE, undefined, { items: ["read"] }), QUEUE);
    expect([part("new_item").dataset.state, noteField().value]).toEqual(["read-only", "half done"]);
    cleanup();
    await opened(queueCore(), QUEUE);
    expect(noteField().value).toBe("half done");
  });

  test("a save whose answer was lost is not sent again as the same request for the next sign-in", async () => {
    clearViewDrafts();
    const core = queueCore(), sent: string[] = [], io: ViewHost = { ...host(core), edit: (e) => { sent.push(e.request_id); return core.edit(e); } };
    const add = async (count: number) => {
      render(<ViewScreen id={QUEUE.id} io={io} />);
      await screen.findByRole("heading", { name: QUEUE.title });
      fireEvent.input(within(part("new_item")).getByLabelText("What to review"), { target: { value: "Lease" } });
      fireEvent.click(within(part("new_item")).getByRole("button", { name: VIEW_WORD.add }));
      await waitFor(() => expect(sent).toHaveLength(count));
      await act(async () => cleanup());
    };
    core.drop = 2;
    await add(1);
    await add(2);
    expect(sent[1]).toBe(sent[0]);
    clearViewDrafts();
    await add(3);
    expect(sent[2]).not.toBe(sent[0]);
  });

  test("a save of an ended sign-in, answered late, leaves the next one's text over the version it was typed on", async () => {
    clearViewDrafts();
    const core = queueCore(), bases: string[] = [], answers: ((result: ViewEditResult) => void)[] = [];
    const io: ViewHost = { ...host(core), edit: (e) => { bases.push(e.base); return new Promise((resolve) => answers.push(resolve)); } };
    const typeNote = async (value: string) => { render(<ViewScreen id={QUEUE.id} io={io} />); await screen.findByRole("heading", { name: QUEUE.title }); fireEvent.input(noteField(), { target: { value } }); };
    const send = async (count: number) => { fireEvent.click(within(part("new_item")).getByRole("button", { name: VIEW_WORD.add })); await waitFor(() => expect(answers).toHaveLength(count)); };
    await typeNote("before");
    await send(1);
    cleanup();
    clearViewDrafts();
    await typeNote("after");
    cleanup();
    await act(async () => answers[0]({ ok: false, code: "conflict" }));
    core.other(QUEUE.id, "items", { add: { values: { title: "theirs" } } });
    render(<ViewScreen id={QUEUE.id} io={io} />);
    await screen.findByRole("heading", { name: QUEUE.title });
    expect(noteField().value).toBe("after");
    await send(2);
    expect(bases[1]).toBe(bases[0]);
    clearViewDrafts();
  });

  /** A save under way when its screen closes. The view stands open again, and `answer` lets the core take the save. */
  const reopenedDuringSave = async (meanwhile = (_: SyntheticViews) => {}) => {
    clearViewDrafts();
    const core = queueCore(), bases: string[] = [];
    let answer = () => {};
    const gate = new Promise<void>((resolve) => { answer = resolve; });
    const io: ViewHost = { ...host(core), edit: async (e) => { bases.push(e.base); if (bases.length === 1) await gate; return core.edit(e); } };
    const open = async () => { render(<ViewScreen id={QUEUE.id} io={io} />); await screen.findByRole("heading", { name: QUEUE.title }); };
    const add = () => fireEvent.click(within(part("new_item")).getByRole("button", { name: VIEW_WORD.add }));
    await open();
    fireEvent.input(noteField(), { target: { value: "sent" } });
    add();
    await waitFor(() => expect(bases).toHaveLength(1));
    cleanup();
    meanwhile(core);
    await open();
    expect(noteField().value).toBe("sent");
    return { core, bases, add, answer: () => act(async () => { answer(); await settle(); }) };
  };

  test("a save answered after its view was closed and opened again shows its row and empties the field", async () => {
    const { core, answer } = await reopenedDuringSave();
    await answer();
    await waitFor(() => expect(within(part("queue")).getByText("sent")).toBeTruthy());
    expect(noteField().value).toBe("");
    expect(records(core, QUEUE.id, "items")).toHaveLength(1);
  });

  test("a conflict answered to a closed view is shown when the text is sent again, not saved over", async () => {
    const { core, bases, add, answer } = await reopenedDuringSave((views) => views.other(QUEUE.id, "items", { add: { values: { title: "theirs" } } }));
    await answer();
    add();
    expect((await screen.findByTestId("view-notice")).textContent).toBe(VIEW_WORD.conflict);
    expect(noteField().value).toBe("sent");
    expect(bases[1]).toBe(bases[0]);
    expect(records(core, QUEUE.id, "items")).toHaveLength(1);
  });

  test("typed input is gone for good once the view may no longer be opened, and stays when a read only failed", async () => {
    const reopened = async (code: "failed" | "not_allowed" | "unknown_view", testId: string) => {
      render(<ViewScreen id={QUEUE.id} io={{ ...host(queueCore()), open: async () => ({ ok: false, code }) }} />);
      await screen.findByTestId(testId);
      cleanup();
      await opened(queueCore(), QUEUE);
      const { value } = noteField();
      cleanup();
      return value;
    };
    await typed();
    expect(await reopened("failed", "view-unread")).toBe("half done");
    expect(await reopened("not_allowed", "view-gone")).toBe("");
    // The core answers a caller without access as if there were no such view.
    await typed();
    expect(await reopened("unknown_view", "view-gone")).toBe("");
  });

  test("text typed after access returned is saved over the version shown then, not over the one before", async () => {
    const core = queueCore();
    let tell = (_: boolean) => {};
    render(<ViewScreen id={QUEUE.id} io={{ ...host(core), watch: (listener) => { tell = listener; return () => {}; } }} />);
    await screen.findByRole("heading", { name: QUEUE.title });
    const field = () => within(part("new_item")).getByLabelText<HTMLInputElement>("What to review");
    fireEvent.input(field(), { target: { value: "Old" } });
    core.revoke(QUEUE.id, "items", []);
    await act(async () => tell(true));
    await waitFor(() => expect(states()).toContain("new_item:no-access"));
    core.put(QUEUE, { items: { state: "ok", version: "v9", records: [] } });
    await act(async () => tell(true));
    await waitFor(() => expect(field().value).toBe(""));
    fireEvent.input(field(), { target: { value: "New" } });
    fireEvent.click(within(part("new_item")).getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(core.edits.map((edit) => edit.base)).toEqual(["v9"]));
  });
});

describe("a choice is one value of the one record, moved by one set", () => {
  test("a pick saved after its view was closed leaves a newer pick marked", async () => {
    clearViewDrafts();
    const core = new SyntheticViews().put(COMPARE);
    let answer = () => {}, sent = 0;
    const gate = new Promise<void>((resolve) => { answer = resolve; });
    const io: ViewHost = { ...host(core), edit: async (e) => { sent += 1; if (sent > 1) throw new Error("request lost"); await gate; return core.edit(e); } };
    const pick = async (name: string) => { render(<ViewScreen id={COMPARE.id} io={io} />); await screen.findByRole("heading", { name: COMPARE.title }); fireEvent.click(within(part("pick")).getByRole("button", { name })); };
    await pick("1");
    cleanup();
    await pick("2");
    await waitFor(() => expect(chips("pick")).toEqual(["1", "2~", "3"]));
    await act(async () => answer());
    await waitFor(() => expect(chips("pick")).toEqual(["1*~", "2~", "3"]));
    clearViewDrafts();
  });

  test("the first pick and a move are each one set on the one record, shown once confirmed", async () => {
    const core = new SyntheticViews().put(COMPARE);
    await opened(core, COMPARE);
    expect(chips("pick")).toEqual(["1", "2", "3"]);
    fireEvent.click(within(part("pick")).getByRole("button", { name: "2" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1", "2*", "3"]));
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1*", "2", "3"]));
    expect(core.edits.map((e) => e.change)).toEqual([{ set: { record: "one", values: { chosen: "f_b2" } } }, { set: { record: "one", values: { chosen: "f_a1" } } }]);
    expect(records(core, COMPARE.id, "pick")).toEqual([{ id: "one", chosen: "f_a1" }]);
  });

  test("a move whose answer was lost keeps the saved pick and the attempt, and is sent again once", async () => {
    const core = compareCore();
    await opened(core, COMPARE);
    expect(chips("pick")).toEqual(["1", "2*", "3"]);
    core.lose = 1;
    let release!: () => void;
    core.hold = new Promise((r) => { release = r; });
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    expect(chips("pick")).toEqual(["1~", "2*~", "3"]);
    await act(async () => { core.hold = null; release(); });
    await waitFor(() => expect(within(part("pick")).getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    expect(chips("pick")).toEqual(["1~", "2*~", "3"]);
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1*", "2", "3"]));
    expect(core.edits).toHaveLength(1);
    expect(core.edits[0]).toMatchObject({ source: "pick", base: "v1:pick:0", change: { set: { record: "one", values: { chosen: "f_a1" } } } });
    expect(records(core, COMPARE.id, "pick")).toEqual([{ id: "one", chosen: "f_a1" }]);
  });

  test("a move that met another device's move keeps the attempt over the latest pick, and goes over it when sent again", async () => {
    const core = compareCore();
    await opened(core, COMPARE);
    core.other(COMPARE.id, "pick", { set: { record: "one", values: { chosen: "f_c3" } } });
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(within(part("pick")).getByRole("alert").textContent).toBe(VIEW_WORD.conflict));
    expect(chips("pick")).toEqual(["1~", "2", "3*~"]);
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1*", "2", "3"]));
    expect(core.edits.map((e) => e.base)).toEqual(["v1:pick:0", "v1:pick:1"]);
    expect(new Set(core.edits.map((e) => e.request_id)).size).toBe(2);
  });

  test("a pick lost on the way, its source then made again: sent again as it was, it meets the new file as a conflict", async () => {
    const core = compareCore();
    await opened(core, COMPARE);
    core.drop = 1;
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(within(part("pick")).getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    core.recreate(COMPARE.id, "pick", [{ id: "one", chosen: "f_c3" }]);
    await act(async () => cleanup());
    await opened(core, COMPARE);
    expect(chips("pick")).toEqual(["1~", "2", "3*~"]);
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(within(part("pick")).getByRole("alert").textContent).toBe(VIEW_WORD.conflict));
    expect(core.edits).toHaveLength(1);
    expect(core.edits[0]).toMatchObject({ base: "v1:pick:0", change: { set: { record: "one", values: { chosen: "f_a1" } } } });
    expect(records(core, COMPARE.id, "pick")).toEqual([{ id: "one", chosen: "f_c3" }]);
    expect(chips("pick")).toEqual(["1~", "2", "3*~"]);
    // Only a new tap, over what the new file holds, moves it.
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1*", "2", "3"]));
    expect(core.edits[1].base).toMatch(/^v2:pick:/);
    expect(core.edits[1].request_id).not.toBe(core.edits[0].request_id);
  });

  test("a pick written but its answer lost, then moved by another device: sent again, the screen shows what the core has", async () => {
    const core = compareCore();
    await opened(core, COMPARE);
    core.lose = 1;
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(within(part("pick")).getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    core.other(COMPARE.id, "pick", { set: { record: "one", values: { chosen: "f_c3" } } });
    await act(async () => cleanup());
    await opened(core, COMPARE);
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1", "2", "3*"]));
    expect(within(part("pick")).queryByRole("alert")).toBeNull();
    expect(core.edits).toHaveLength(1);
  });

  test("access taken back after a lost save: sent again it is refused, the part turns read-only, the typed text stays", async () => {
    const core = queueCore();
    await opened(core, QUEUE);
    core.drop = 1;
    const form = () => within(part("new_item"));
    fireEvent.input(form().getByLabelText("What to review"), { target: { value: "Invoice" } });
    fireEvent.click(form().getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(form().getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    core.revoke(QUEUE.id, "items", ["read"]);
    fireEvent.click(form().getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(states()).toContain("new_item:read-only"));
    expect(form().getByRole("alert").textContent).toBe(VIEW_WORD.noAccess);
    expect((form().getByLabelText("What to review") as HTMLInputElement).value).toBe("Invoice");
    expect(form().queryByRole("button", { name: VIEW_WORD.add })).toBeNull();
    expect(records(core, QUEUE.id, "items")).toHaveLength(0);
  });

  test("of several picks, a lost one is sent again as it was by a tap on its marked item, and written once", async () => {
    const core = new SyntheticViews().put(MANY);
    await opened(core, MANY);
    core.lose = 1;
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(within(part("pick")).getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    expect(chips("pick")).toEqual(["1~", "2", "3"]);
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1*", "2", "3"]));
    expect(within(part("pick")).queryByRole("alert")).toBeNull();
    expect(core.edits).toHaveLength(1);
    expect(records(core, MANY.id, "pick")).toEqual([{ id: "one", chosen: ["f_a1"] }]);
  });

  test("several picks are one list, changed by one set each time", async () => {
    const core = new SyntheticViews().put(MANY);
    await opened(core, MANY);
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1*", "2", "3"]));
    fireEvent.click(within(part("pick")).getByRole("button", { name: "2" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1*", "2*", "3"]));
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(chips("pick")).toEqual(["1", "2*", "3"]));
    expect(core.edits.map((e) => (e.change as unknown as { set: { values: { chosen: unknown } } }).set.values.chosen)).toEqual([["f_a1"], ["f_a1", "f_b2"], ["f_b2"]]);
  });

  test("a choice not kept in a single source is not drawn and writes nothing", async () => {
    const loose = { ...COMPARE, layout: COMPARE.layout.map((p) => (p.id === "pick" ? { ...p, source: "notes", key: "item" } : p)) };
    const core = new SyntheticViews().put(loose);
    await opened(core, loose);
    expect(part("pick").dataset.state).toBe("unsupported");
    expect(core.edits).toHaveLength(0);
  });
});
