// lina#25 against the #26 contract v0.1, with its two shared examples as they are (fixtures/views). The core here is a
// double of the contract's rules (versions, request ids, `can`, conflicts), so a test fails when the screen skips one.
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test } from "vitest";
import compareJson from "../fixtures/views/view-compare-three-files.json";
import queueJson from "../fixtures/views/view-empty-review-queue.json";
import { VIEW_WORD } from "../words";
import type { Action, SourceData, ViewChange, ViewDefinition, ViewEdit, ViewEditResult, ViewFile, ViewRead, ViewRecord } from "./view-model";
import { ViewScreen, type ViewHost } from "./view";

afterEach(async () => { await act(async () => cleanup()); });

const queueDef = queueJson as unknown as ViewDefinition, compareDef = compareJson as unknown as ViewDefinition;
const ALL: readonly ("read" | Action)[] = ["read", "add", "set", "remove"];

/** The core's side of the contract, kept in memory: one version per source, one result per request id. */
class Core implements ViewHost {
  readonly edits: ViewEdit[] = [];
  readonly answered = new Map<string, ViewEditResult>();
  data: Record<string, SourceData>;
  can: Record<string, readonly ("read" | Action)[]>;
  lose = 0;
  hold: Promise<void> | null = null;
  constructor(public definition: ViewDefinition, data: Record<string, SourceData>, can?: Record<string, readonly ("read" | Action)[]>) {
    this.data = data;
    this.can = can ?? Object.fromEntries(Object.entries(definition.sources).map(([k, s]) => [k, s.kind === "files" ? ["read"] : ALL]));
  }
  private n = 0;
  async open() { return { ok: true as const, view: { definition: this.definition, version: "v1:def", sources: this.data, can: { revise: false, sources: this.can } } satisfies ViewRead }; }
  async file() { return { ok: true as const, kind: "large" as const, size: 1, url: null }; }
  other(source: string, change: ViewChange) { this.apply(source, change); }
  private apply(source: string, change: ViewChange): ViewRecord | undefined {
    const now = this.data[source], records = now?.state === "ok" ? [...(now.records ?? [])] : [];
    let saved: ViewRecord | undefined;
    if ("add" in change) { saved = { id: `r_${++this.n}`, ...change.add.values }; records.push(saved); }
    else if ("set" in change) { const at = records.findIndex((r) => r.id === change.set.record); saved = { ...records[at], ...change.set.values }; records[at] = saved; }
    else records.splice(records.findIndex((r) => r.id === change.remove.record), 1);
    this.data = { ...this.data, [source]: { state: "ok", version: `v1:${source}:${++this.n}`, records } };
    return saved;
  }
  async edit(e: ViewEdit): Promise<ViewEditResult> {
    if (this.hold) await this.hold;
    const first = this.answered.get(e.request_id);
    if (first) return first;
    this.edits.push(e);
    const now = this.data[e.source], verb = Object.keys(e.change)[0] as Action;
    let r: ViewEditResult;
    if (!now || now.state === "missing") r = { ok: false, code: "source_missing", source: e.source };
    else if (now.state === "denied" || !this.can[e.source]?.includes(verb)) r = { ok: false, code: "not_allowed", source: e.source };
    else if ((now.version ?? null) !== e.base) r = { ok: false, code: "conflict", source: e.source, current: { version: now.version ?? null, records: now.records ?? [] } };
    else { const record = this.apply(e.source, e.change); const after = this.data[e.source] as { version: string }; r = { ok: true, version: after.version, ...(record ? { record } : {}) }; }
    this.answered.set(e.request_id, r);
    if (this.lose > 0) { this.lose -= 1; throw new Error("answer lost"); }
    return r;
  }
}

const mixes: readonly ViewFile[] = (compareDef.sources.mixes as { files: readonly ViewFile[] }).files;
const queueCore = () => new Core(queueDef, { items: { state: "ok", version: "v1:items:0", records: [] } });
const compareCore = (data: Partial<Record<string, SourceData>> = {}, can?: Record<string, readonly ("read" | Action)[]>) => new Core(compareDef, {
  mixes: { state: "ok", files: mixes },
  notes: { state: "ok", version: "v1:c3e8", records: [{ id: "r_4be19c", item: "f_b2", at: "1:12", note: "the vocal sits better", picked: true }] },
  ...data,
} as Record<string, SourceData>, can);

const states = () => screen.getAllByTestId("view-part").map((el) => `${el.dataset.part}:${el.dataset.state}`);
const part = (id: string) => screen.getAllByTestId("view-part").find((el) => el.dataset.part === id)!;
const pressed = (id: string) => within(part(id)).getAllByRole("button").filter((b) => b.getAttribute("aria-pressed") === "true").map((b) => b.textContent);

describe("views from the #26 examples", () => {
  test("an empty review queue and a comparison of three files draw through one renderer", async () => {
    const one = render(<ViewScreen id="view_7c2e91a04b6d" io={queueCore()} />);
    await screen.findByRole("heading", { name: "Review queue" });
    expect(states()).toEqual(["new_item:ready", "by_state:ready", "queue:empty"]);
    one.unmount();
    render(<ViewScreen id="view_3f9a1c20b7de" io={compareCore()} />);
    await screen.findByRole("heading", { name: "Mix comparison" });
    expect(states()).toEqual(["listen:ready", "pick:ready", "memo:ready", "all_notes:ready"]);
  });

  test("an item added to the empty queue shows once the core saved it, over the version shown, and filters by state", async () => {
    const core = queueCore();
    let release!: () => void;
    core.hold = new Promise((r) => { release = r; });
    render(<ViewScreen id="view_7c2e91a04b6d" io={core} />);
    await screen.findByRole("heading", { name: "Review queue" });
    const form = within(part("new_item"));
    fireEvent.input(await form.findByLabelText("What to review"), { target: { value: "Contract draft" } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    expect(within(part("new_item")).getByRole("button", { name: VIEW_WORD.add }).getAttribute("aria-busy")).toBe("true");
    expect(within(part("queue")).queryByText("Contract draft")).toBeNull();
    await act(async () => { core.hold = null; release(); });
    await waitFor(() => expect(within(part("queue")).getByText("Contract draft")).toBeTruthy());
    expect(core.edits).toHaveLength(1);
    expect(core.edits[0]).toMatchObject({ source: "items", base: "v1:items:0", change: { add: { values: { title: "Contract draft" } } } });
    expect((form.getByLabelText("What to review") as HTMLInputElement).value).toBe("");
    core.other("items", { set: { record: "r_1", values: { state: "reviewed" } } });
    core.other("items", { add: { values: { title: "Lease", state: "waiting" } } });
    cleanup();
    render(<ViewScreen id="view_7c2e91a04b6d" io={core} />);
    await waitFor(() => expect(within(part("queue")).getAllByRole("row")).toHaveLength(3));
    fireEvent.click(within(part("by_state")).getByRole("button", { name: /^Waiting/ }));
    expect(within(part("queue")).queryByText("Contract draft")).toBeNull();
    expect(within(part("queue")).getByText("Lease")).toBeTruthy();
  });

  test("hidden labels hold everywhere the files show, and the screen names no source, part or path", async () => {
    render(<ViewScreen id="view_3f9a1c20b7de" io={compareCore()} />);
    await screen.findByRole("heading", { name: "Mix comparison" });
    expect(within(part("listen")).getAllByRole("button").map((b) => b.textContent)).toEqual(["1", "2", "3"]);
    expect(within(part("all_notes")).getAllByRole("cell")[0].textContent).toBe("2");
    const text = document.body.textContent ?? "";
    for (const leak of ["mix-a", "mix-b", "mix-c", ".wav", ".json", "mixes", "notes", "view_", "f_b2", "collection", "preview", "memo", "choice"]) expect(text).not.toContain(leak);
  });

  test("picking one mix moves the pick, each change confirmed by the core", async () => {
    const core = compareCore();
    render(<ViewScreen id="view_3f9a1c20b7de" io={core} />);
    await waitFor(() => expect(pressed("pick")).toEqual(["2"]));
    fireEvent.click(within(part("pick")).getByRole("button", { name: "1" }));
    await waitFor(() => expect(pressed("pick")).toEqual(["1"]));
    expect(core.edits.map((e) => e.change)).toEqual([{ set: { record: "r_4be19c", values: { picked: false } } }, { add: { values: { item: "f_a1", picked: true } } }]);
    expect(core.edits[1].base).not.toBe(core.edits[0].base);
  });

  test("a conflict keeps the typed memo and shows the latest; the next save goes over it", async () => {
    const core = compareCore();
    render(<ViewScreen id="view_3f9a1c20b7de" io={core} />);
    await screen.findByRole("heading", { name: "Mix comparison" });
    fireEvent.click(within(part("listen")).getByRole("button", { name: "1" }));
    const memo = within(part("memo"));
    expect(memo.getByTestId("view-subject").textContent).toBe("1");
    fireEvent.input(memo.getByLabelText("Comment"), { target: { value: "too bright" } });
    core.other("notes", { add: { values: { item: "f_c3", note: "another hand" } } });
    fireEvent.click(memo.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("memo")).getByRole("alert").textContent).toBe(VIEW_WORD.conflict));
    expect((within(part("memo")).getByLabelText("Comment") as HTMLInputElement).value).toBe("too bright");
    expect(within(part("all_notes")).getByText("another hand")).toBeTruthy();
    fireEvent.click(within(part("memo")).getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("all_notes")).getByText("too bright")).toBeTruthy());
    const notes = core.data.notes as unknown as { records: ViewRecord[] };
    expect(notes.records.map((r) => r.note)).toEqual(["the vocal sits better", "another hand", "too bright"]);
    expect(new Set(core.edits.map((e) => e.request_id)).size).toBe(2);
  });

  test("a save whose answer was lost is sent again with the same request id and written once", async () => {
    const core = queueCore();
    core.lose = 1;
    render(<ViewScreen id="view_7c2e91a04b6d" io={core} />);
    await screen.findByRole("heading", { name: "Review queue" });
    const form = within(part("new_item"));
    fireEvent.input(await form.findByLabelText("What to review"), { target: { value: "Invoice" } });
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("new_item")).getByRole("alert").textContent).toBe(VIEW_WORD.saveFailed));
    expect((form.getByLabelText("What to review") as HTMLInputElement).value).toBe("Invoice");
    fireEvent.click(form.getByRole("button", { name: VIEW_WORD.add }));
    await waitFor(() => expect(within(part("queue")).getByText("Invoice")).toBeTruthy());
    expect(core.edits).toHaveLength(1);
    expect((core.data.items as unknown as { records: ViewRecord[] }).records).toHaveLength(1);
  });

  test("no access, a missing source, an unknown part and a read-only source are told apart", async () => {
    const odd = { ...compareDef, layout: [...compareDef.layout, { id: "wave", kind: "waveform", of: "mixes" }] };
    const core = new Core(odd, { mixes: { state: "denied" }, notes: { state: "missing" } }, { notes: ["read"] });
    render(<ViewScreen id="view_3f9a1c20b7de" io={core} />);
    await screen.findByRole("heading", { name: "Mix comparison" });
    expect(states()).toEqual(["listen:no-access", "pick:no-access", "memo:no-access", "all_notes:missing", "wave:unsupported"]);
    cleanup();
    render(<ViewScreen id="view_7c2e91a04b6d" io={new Core(queueDef, { items: { state: "ok", version: "v1:x", records: [] } }, { items: ["read"] })} />);
    await screen.findByRole("heading", { name: "Review queue" });
    expect(part("new_item").dataset.state).toBe("read-only");
    expect(within(part("new_item")).queryByRole("button", { name: VIEW_WORD.add })).toBeNull();
  });

  test("typed input survives the view opening again with its parts in another order", async () => {
    render(<ViewScreen id="view_7c2e91a04b6d" io={queueCore()} />);
    await screen.findByRole("heading", { name: "Review queue" });
    fireEvent.input(await within(part("new_item")).findByLabelText("Note"), { target: { value: "half done" } });
    cleanup();
    render(<ViewScreen id="view_7c2e91a04b6d" io={new Core({ ...queueDef, layout: [...queueDef.layout].reverse() }, { items: { state: "ok", version: "v1:items:0", records: [] } })} />);
    await screen.findByRole("heading", { name: "Review queue" });
    expect(states()[2]).toBe("new_item:ready");
    expect((within(part("new_item")).getByLabelText("Note") as HTMLInputElement).value).toBe("half done");
  });
});
