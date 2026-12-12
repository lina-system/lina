// The core's side of the views contract (#26 v0.1), kept in memory for the synthetic source and the app's tests: one
// version per source, `base` checked on every edit, one answer per request id, access only from `can`. It starts from
// the two shared examples as they are (fixtures/views), so the app and the core are checked against the same documents.
import compareJson from "../fixtures/views/view-compare-three-files.json" with { type: "json" };
import queueJson from "../fixtures/views/view-empty-review-queue.json" with { type: "json" };
import type { Action, SourceData, ViewChange, ViewDefinition, ViewEdit, ViewEditResult, ViewFile, ViewOpen, ViewRecord, ViewSummary } from "../views/view-model";

export const VIEW_EXAMPLES = { queue: queueJson as unknown as ViewDefinition, compare: compareJson as unknown as ViewDefinition } as const;
type Can = Record<string, readonly ("read" | Action)[]>;
/** The comparison's data as the contract's GET example answers it (calls.json): one pick, one note, the third mix gone. */
export const VIEW_EXAMPLE_DATA: Record<string, SourceData> = {
  mixes: { state: "ok", files: (VIEW_EXAMPLES.compare.sources.mixes as { files: readonly ViewFile[] }).files.map((f) => (f.id === "f_c3" ? { ...f, state: "missing" as const } : f)) },
  pick: { state: "ok", version: "v1:pick:0", records: [{ id: "one", chosen: "f_b2" }] },
  notes: { state: "ok", version: "v1:notes:0", records: [{ id: "r_4be19c", item: "f_b2", at: "1:12", note: "the vocal sits better" }] },
};
const ALL: readonly ("read" | Action)[] = ["read", "add", "set", "remove"];

export class SyntheticViews {
  readonly edits: ViewEdit[] = [];
  private readonly answered = new Map<string, ViewEditResult>();
  private readonly kept = new Map<string, { definition: ViewDefinition; data: Record<string, SourceData>; can: Can }>();
  private n = 0;
  /** How many of the next answers are lost on the way back, after the core has written. */
  lose = 0;
  /** Edits wait on this before the core looks at them. */
  hold: Promise<void> | null = null;

  put(definition: ViewDefinition, data?: Record<string, SourceData>, can?: Can): this {
    const start = Object.fromEntries(Object.entries(definition.sources).map(([name, s]): [string, SourceData] => [name, s.kind === "files" ? { state: "ok", files: s.files as readonly ViewFile[] } : { state: "ok", version: `v1:${name}:0`, records: s.single ? [{ id: "one" }] : [] }]));
    this.kept.set(definition.id, { definition, data: { ...start, ...data }, can: can ?? Object.fromEntries(Object.keys(definition.sources).map((k) => [k, definition.sources[k].kind === "files" ? ["read"] : ALL])) });
    return this;
  }

  data(id: string, source: string): SourceData | undefined { return this.kept.get(id)?.data[source]; }

  list(): readonly ViewSummary[] {
    return [...this.kept.values()].map(({ definition: d }) => ({ id: d.id, title: d.title, owner: d.owner ?? "", goal: d.goal ?? null, version: "v1:def" }));
  }

  async open(id: string): Promise<ViewOpen> {
    const v = this.kept.get(id);
    return v ? { ok: true, view: { definition: v.definition, version: "v1:def", sources: v.data, can: { revise: false, sources: v.can } } } : { ok: false, code: "unknown_view" };
  }

  /** A write by someone else: another device, another agent. */
  other(id: string, source: string, change: ViewChange): ViewRecord | undefined { return this.apply(id, source, change); }

  private apply(id: string, source: string, change: ViewChange): ViewRecord | undefined {
    const v = this.kept.get(id)!, now = v.data[source], records = now?.state === "ok" ? [...(now.records ?? [])] : [];
    let saved: ViewRecord | undefined;
    if ("add" in change) { saved = { id: `r_${(this.n += 1)}`, ...change.add.values }; records.push(saved); }
    else if ("set" in change) { const at = records.findIndex((r) => r.id === change.set.record); saved = { ...records[at], ...change.set.values }; records[at] = saved; }
    else records.splice(records.findIndex((r) => r.id === change.remove.record), 1);
    v.data = { ...v.data, [source]: { state: "ok", version: `v1:${source}:${(this.n += 1)}`, records } };
    return saved;
  }

  async edit(e: ViewEdit): Promise<ViewEditResult> {
    if (this.hold) await this.hold;
    const first = this.answered.get(e.request_id);
    if (first) return first;
    this.edits.push(e);
    const v = this.kept.get(e.id), verb = Object.keys(e.change)[0] as Action;
    let r: ViewEditResult;
    if (!v) r = { ok: false, code: "unknown_view" };
    else {
      const now = v.data[e.source];
      if (!now || now.state === "missing") r = { ok: false, code: "source_missing", source: e.source };
      else if (now.state === "denied" || !v.can[e.source]?.includes(verb) || !v.definition.actions?.[e.source]?.includes(verb)) r = { ok: false, code: "not_allowed", source: e.source };
      else if ((now.version ?? null) !== e.base) r = { ok: false, code: "conflict", source: e.source, current: { version: now.version ?? null, records: now.records ?? [] } };
      else { const record = this.apply(e.id, e.source, e.change), after = v.data[e.source] as { version: string }; r = { ok: true, version: after.version, ...(record ? { record } : {}) }; }
    }
    this.answered.set(e.request_id, r);
    if (this.lose > 0) { this.lose -= 1; throw new Error("answer lost"); }
    return r;
  }
}
