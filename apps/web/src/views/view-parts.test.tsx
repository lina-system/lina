// lina#887: how each kind of part looks and behaves, on the synthetic core, for any definition: nothing here names a view.
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test } from "vitest";
import { SyntheticViews, VIEW_EXAMPLE_DATA, VIEW_EXAMPLES } from "../data/synthetic-views";
import { VIEW_WORD, W } from "../../../client/src/words";
import { PLAYER_WORD } from "../../../client/src/views/view-words";
import type { ViewDefinition } from "../../../client/src/views/view-model";
import { AudioTake } from "./view-audio";
import { ViewScreen, type ViewHost } from "./view";

afterEach(async () => { await act(async () => cleanup()); });

const { queue: QUEUE, compare: COMPARE } = VIEW_EXAMPLES;
const host = (core: SyntheticViews, more: Partial<ViewHost> = {}): ViewHost => ({ open: (id) => core.open(id), edit: (e) => core.edit(e), file: async () => ({ ok: true, kind: "large", size: 1, url: null }), ...more });
const part = (id: string) => screen.getAllByTestId("view-part").find((el) => el.dataset.part === id)!;
const labelled = (def: ViewDefinition, id: string, label: string): ViewDefinition => ({ ...def, layout: def.layout.map((p) => (p.id === id ? { ...p, label } : p)) });
const open = async (def: ViewDefinition, io: ViewHost) => { render(<ViewScreen id={def.id} io={io} />); await screen.findByRole("heading", { name: def.title }); };

describe("reading a view", () => {
  test("a refresh that fails keeps the rows and says so apart from an empty list, until a retry reads", async () => {
    const core = new SyntheticViews().put(QUEUE);
    core.other(QUEUE.id, "items", { add: { values: { title: "Lease" } } });
    let refresh = () => {}, offline = false;
    await open(QUEUE, host(core, { open: async (id) => { if (offline) throw new Error("offline"); return core.open(id); }, watch: (listener) => { refresh = () => listener(true); return () => {}; } }));
    offline = true;
    act(() => refresh());
    const said = await screen.findByTestId("view-unread");
    expect(said.textContent).toContain(W.readFailed());
    expect(within(part("queue")).getByText("Lease")).toBeTruthy();
    offline = false;
    core.other(QUEUE.id, "items", { add: { values: { title: "Invoice" } } });
    const retry = within(said).getByRole("button", { name: W.retry });
    retry.focus();
    fireEvent.click(retry);
    await waitFor(() => expect(within(part("queue")).getByText("Invoice")).toBeTruthy());
    expect(screen.queryByTestId("view-unread")).toBeNull();
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("heading", { name: QUEUE.title })));
  });

  test("a first read that fails offers a retry, and a view that is not there does not", async () => {
    const core = new SyntheticViews().put(QUEUE);
    let offline = true;
    render(<ViewScreen id={QUEUE.id} io={host(core, { open: async (id) => { if (offline) throw new Error("offline"); return core.open(id); } })} />);
    const retry = await screen.findByRole("button", { name: W.retry });
    expect(screen.queryByTestId("view-gone")).toBeNull();
    offline = false;
    retry.focus();
    fireEvent.click(retry);
    const title = await screen.findByRole("heading", { name: QUEUE.title });
    await waitFor(() => expect(document.activeElement).toBe(title));
    cleanup();
    render(<ViewScreen id="view_000000000000" io={host(core)} />);
    expect((await screen.findByTestId("view-gone")).textContent).toBe(VIEW_WORD.gone);
    expect(screen.queryByRole("button", { name: W.retry })).toBeNull();
  });

  test("a view the core cannot read does not open, and one already open keeps its rows", async () => {
    const core = new SyntheticViews().put(QUEUE);
    core.other(QUEUE.id, "items", { add: { values: { title: "Lease" } } });
    let refresh = () => {}, broken = true;
    const io = host(core, { open: async (id) => (broken ? { ok: false, code: "unreadable" } : core.open(id)), watch: (listener) => { refresh = () => listener(true); return () => {}; } });
    render(<ViewScreen id={QUEUE.id} io={io} />);
    expect((await screen.findByTestId("view-gone")).textContent).toBe(VIEW_WORD.gone);
    expect(screen.queryByTestId("view-unread")).toBeNull();
    broken = false;
    act(() => refresh());
    await screen.findByRole("heading", { name: QUEUE.title });
    broken = true;
    act(() => refresh());
    await screen.findByTestId("view-unread");
    expect(within(part("queue")).getByText("Lease")).toBeTruthy();
  });

  test("a part keeps the name its definition gives it, also when its source cannot be read", async () => {
    const def = labelled(labelled(COMPARE, "all_notes", "What we heard"), "pick", "Chosen mix");
    await open(def, host(new SyntheticViews().put(def, VIEW_EXAMPLE_DATA)));
    expect(within(part("all_notes")).getByRole("heading").textContent).toBe("What we heard1");
    expect(within(part("pick")).getByRole("group", { name: "Chosen mix" })).toBeTruthy();
    cleanup();
    await open(def, host(new SyntheticViews().put(def, { ...VIEW_EXAMPLE_DATA, notes: { state: "missing" } })));
    expect(part("all_notes").textContent).toBe(`What we heard${VIEW_WORD.gone}`);
  });

  test("a comparison with no files yet draws no player and no choice, and keeps its list", async () => {
    const def = { ...COMPARE, sources: { ...COMPARE.sources, mixes: { kind: "files" as const, files: [] } } };
    await open(def, host(new SyntheticViews().put(def)));
    expect(screen.getAllByTestId("view-part").map((el) => el.dataset.part)).toEqual(["all_notes"]);
  });
});

describe("a list and its form", () => {
  test("an empty list leads to the form for its source, and adding with nothing typed sends nothing", async () => {
    const core = new SyntheticViews().put(QUEUE);
    await open(QUEUE, host(core));
    const first = within(part("new_item")).getByLabelText("What to review");
    fireEvent.click(within(part("queue")).getByRole("button"));
    expect(document.activeElement).toBe(first);
    first.blur();
    fireEvent.click(within(part("new_item")).getByRole("button", { name: VIEW_WORD.add }));
    expect(document.activeElement).toBe(first);
    expect(core.edits).toHaveLength(0);
  });

  test("an empty list a person may not add to offers no form", async () => {
    await open(QUEUE, host(new SyntheticViews().put(QUEUE, undefined, { items: ["read"] })));
    expect(within(part("queue")).queryByRole("button")).toBeNull();
  });

  test("a filter that hides every row names the state and is undone from the list", async () => {
    const core = new SyntheticViews().put(QUEUE);
    core.other(QUEUE.id, "items", { add: { values: { title: "Lease", state: "waiting" } } });
    await open(QUEUE, host(core));
    fireEvent.click(within(part("by_state")).getByRole("button", { name: /^Reviewed/ }));
    expect(within(part("queue")).getByText(/^Reviewed /)).toBeTruthy();
    const undo = within(part("queue")).getByRole("button", { name: VIEW_WORD.all });
    undo.focus();
    fireEvent.click(undo);
    expect(within(part("queue")).getByText("Lease")).toBeTruthy();
    expect(document.activeElement).toBe(within(part("by_state")).getByRole("button", { pressed: true }));
  });

  test("a column sorts up, then down, then back to the order kept, and writes nothing", async () => {
    const core = new SyntheticViews().put(QUEUE);
    for (const title of ["Lease 2", "Lease 10", "Lease 1"]) core.other(QUEUE.id, "items", { add: { values: { title } } });
    await open(QUEUE, host(core));
    const list = within(part("queue")), press = () => fireEvent.click(list.getByRole("button", { name: /^Item/ })), order = () => list.getAllByRole("row").slice(1).map((r) => within(r).getAllByRole("cell")[0].textContent);
    press();
    expect(order()).toEqual(["Lease 1", "Lease 2", "Lease 10"]);
    expect(list.getAllByRole("columnheader")[0].getAttribute("aria-sort")).toBe("ascending");
    press();
    expect(order()).toEqual(["Lease 10", "Lease 2", "Lease 1"]);
    press();
    expect(order()).toEqual(["Lease 2", "Lease 10", "Lease 1"]);
    expect(list.getAllByRole("columnheader")[0].hasAttribute("aria-sort")).toBe(false);
    expect(core.edits).toHaveLength(0);
  });

  test("a number column sorts by value, below zero and after the point too, with a missing number first", async () => {
    const items = QUEUE.sources.items as Extract<ViewDefinition["sources"][string], { kind: "records" }>;
    const def: ViewDefinition = { ...QUEUE, sources: { items: { ...items, fields: { ...items.fields, amount: { type: "number" } } } }, layout: QUEUE.layout.map((p) => (p.id === "queue" ? { ...p, fields: [{ key: "amount", label: "Amount" }] } : p)) };
    const core = new SyntheticViews().put(def);
    for (const amount of [3, -10, undefined, -5, 0, 1.5, 1.25]) core.other(def.id, "items", { add: { values: { title: "Lease", ...(amount === undefined ? {} : { amount }) } } });
    await open(def, host(core));
    const list = within(part("queue")), press = () => fireEvent.click(list.getByRole("button", { name: /^Amount/ })), order = () => list.getAllByRole("cell").map((c) => c.textContent);
    press();
    expect(order()).toEqual(["", "-10", "-5", "0", "1.25", "1.5", "3"]);
    press();
    expect(order()).toEqual(["3", "1.5", "1.25", "0", "-5", "-10", ""]);
  });
});

describe("a form field that points to files", () => {
  test("one file and several are chosen by name, a file that is gone is not offered, and the save sends their ids", async () => {
    const notes = COMPARE.sources.notes as Extract<ViewDefinition["sources"][string], { kind: "records" }>;
    const def: ViewDefinition = {
      ...COMPARE,
      sources: { ...COMPARE.sources, notes: { ...notes, fields: { ...notes.fields, against: { type: "items", of: "mixes" } } } },
      layout: [...COMPARE.layout.map((p) => (p.id === "listen" ? { ...p, labels: "shown" as const } : p)), { id: "new_note", kind: "input", source: "notes", fields: [{ key: "item", label: "Mix" }, { key: "against", label: "Against" }] }],
    };
    const core = new SyntheticViews().put(def, VIEW_EXAMPLE_DATA);
    await open(def, host(core));
    const form = within(part("new_note")), mix = form.getByRole<HTMLSelectElement>("combobox", { name: "Mix" }), against = within(form.getByRole("group", { name: "Against" }));
    expect([...mix.options].map((o) => [o.textContent, o.disabled])).toEqual([["", false], ["mix-a", false], ["mix-b", false], ["mix-c", true]]);
    fireEvent.change(mix, { target: { value: "f_a1" } });
    for (const name of ["mix-a", "mix-b"]) fireEvent.click(against.getByRole("checkbox", { name }));
    fireEvent.click(against.getByRole("checkbox", { name: "mix-a" }));
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(core.edits).toHaveLength(1));
    expect(core.edits[0].change).toEqual({ add: { values: { item: "f_a1", against: ["f_b2"] } } });
  });

  test("a view that hides its files' names offers them by number", async () => {
    const notes = COMPARE.sources.notes as Extract<ViewDefinition["sources"][string], { kind: "records" }>;
    const def: ViewDefinition = {
      ...COMPARE,
      sources: { ...COMPARE.sources, notes: { ...notes, fields: { ...notes.fields, against: { type: "items", of: "mixes" } } } },
      layout: [...COMPARE.layout, { id: "new_note", kind: "input", source: "notes", fields: [{ key: "item", label: "Mix" }, { key: "against", label: "Against" }] }],
    };
    await open(def, host(new SyntheticViews().put(def, VIEW_EXAMPLE_DATA)));
    const form = within(part("new_note"));
    expect([...form.getByRole<HTMLSelectElement>("combobox", { name: "Mix" }).options].map((o) => o.textContent)).toEqual(["", "1", "2", "3"]);
    expect(within(form.getByRole("group", { name: "Against" })).getAllByRole("checkbox").map((box) => box.closest("label")!.textContent)).toEqual(["1", "2", "3"]);
  });
});

describe("audio takes", () => {
  test("takes are listed with who changed them when names show, and a view that hides names lists nothing", async () => {
    const shown = { ...COMPARE, layout: COMPARE.layout.map((p) => (p.id === "listen" ? { ...p, labels: "shown" as const } : p)) };
    const about = () => "Alpha · yesterday";
    await open(shown, host(new SyntheticViews().put(shown, VIEW_EXAMPLE_DATA), { about }));
    const rows = within(part("listen")).getAllByRole("listitem");
    expect(rows.map((r) => r.textContent)).toEqual(["1mix-aAlpha · yesterday", "2mix-bAlpha · yesterday", `3mix-c${VIEW_WORD.gone}`]);
    fireEvent.click(within(rows[1]).getByRole("button"));
    expect(within(part("listen")).getByRole("tab", { name: "mix-b" }).getAttribute("aria-selected")).toBe("true");
    cleanup();
    await open(COMPARE, host(new SyntheticViews().put(COMPARE, VIEW_EXAMPLE_DATA), { about, file: async () => ({ ok: true, kind: "large", size: 1, url: "https://core.example/take.wav" }) }));
    fireEvent.click(within(part("listen")).getByRole("tab", { name: "1" }));
    await screen.findByTestId("view-player");
    expect(within(part("listen")).queryByRole("list")).toBeNull();
    expect(document.body.textContent).not.toContain("Alpha");
  });

  test("the player shows what the media element reports, and seeks and changes speed on it", async () => {
    render(<AudioTake content="https://core.example/take.wav" name="Take" about={null} />);
    const audio = document.querySelector("audio")!;
    expect(screen.getByTestId("view-player-left").textContent).toBe("");
    Object.defineProperty(audio, "duration", { value: 214, configurable: true });
    fireEvent(audio, new Event("loadedmetadata"));
    expect(screen.getByTestId("view-player-left").textContent).toBe("-3:34");
    fireEvent.input(screen.getByRole("slider"), { target: { value: "72" } });
    fireEvent(audio, new Event("seeked"));
    expect(audio.currentTime).toBe(72);
    expect(screen.getByTestId("view-player-at").textContent).toBe("1:12");
    fireEvent.click(screen.getByRole("button", { name: PLAYER_WORD.back }));
    expect(audio.currentTime).toBe(57);
    fireEvent.click(screen.getByRole("button", { name: PLAYER_WORD.rate(1) }));
    expect(audio.playbackRate).toBe(1.25);
  });

  test("a take that reports its place after another was chosen raises nothing", () => {
    const raised: unknown[] = [], hear = (e: ErrorEvent) => { e.preventDefault(); raised.push(e.error); };
    window.addEventListener("error", hear);
    const { unmount } = render(<AudioTake content="https://core.example/take.wav" name="Take" about={null} />);
    const audio = document.querySelector("audio")!;
    unmount();
    audio.dispatchEvent(new Event("timeupdate"));
    window.removeEventListener("error", hear);
    expect(raised).toEqual([]);
  });

  test("a take that cannot be played says so and offers no controls", async () => {
    render(<AudioTake content="https://core.example/take.wav" name="Take" about={null} />);
    fireEvent(document.querySelector("audio")!, new Event("error"));
    await waitFor(() => expect(screen.getByTestId("view-player").textContent).toContain(W.readFailed()));
    expect(screen.queryByRole("slider")).toBeNull();
    expect(screen.queryByRole("button", { name: PLAYER_WORD.play })).toBeNull();
  });
});
