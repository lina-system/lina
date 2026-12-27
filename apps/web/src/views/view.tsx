// lina#25: one renderer for every view an agent makes. It knows the six kinds of part and nothing about any one kind of
// work. A write shows only after the core confirms it; a refused write keeps what the person typed and shows the latest.
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import type { DeskFile } from "../../../client/src/data/source";
import { previewOf } from "../../../client/src/model/desk";
import { Contents } from "../screens/desk-file";
import { PreviewStatus, readFailure, RetryPreview } from "../screens/desk-media";
import { href, linkClick } from "../router";
import { CheckIcon, PlusIcon } from "../ui/icons";
import type { AccessIO } from "../../../client/src/views/access-model";
import { HEAD_WORD, LIST_WORD } from "../../../client/src/views/view-words";
import { AudioTake, length } from "./view-audio";
import { AgainIcon, AlertIcon, GoneIcon, ListIcon, LockIcon, PauseIcon, UnreadIcon, WaveIcon } from "./view-icons";
import { Sharing, type Agent } from "./view-sharing";
import "../ui/list-filters.css";
import { SEP, VIEW_WORD, W } from "../../../client/src/words";
import {
  choiceShape, confirmed, SINGLE_RECORD, fieldOf, hiddenSources, itemLabel, linkField, optionOf, partState, rowsOf, shown, usable,
  type DeskRef, type EditRefusal, type LayoutPart, type PartState, type Row, type SourceData, type ViewChange, type ViewDefinition, type ViewEdit, type ViewIO, type ViewRead,
} from "../../../client/src/views/view-model";

/** Typed but not saved, per view, part and item, so the same view opened again from a card or the Desk shows it. */
const DRAFTS = new Map<string, Readonly<Record<string, string>>>();
/** The version of the source each draft was begun on. Neither a background refresh nor closing the view may silently
 *  rebase a form the person is still editing: a source changed since then answers it as a conflict. */
const BASES = new Map<string, string>();
export const viewTextUnsaved = () => [...DRAFTS.values()].some((values) => Object.values(values).some((value) => value.trim() && value !== "false"));
/** An edit whose answer was lost, kept whole: sent again it is the same request (id, source, base and change), so the
 *  core writes it once, and a source changed or made again since then answers it as a conflict instead of taking it. */
const PENDING = new Map<string, ViewEdit>();
/** The views open now. A save answered after its own screen closed reads the view again on the one that shows it since. */
const SCREENS = new Set<{ readonly id: string; readonly refresh: () => void }>();
/** The end of a sign-in: the next person gets neither the text nor the answer to an earlier save. */
export const clearViewDrafts = () => { DRAFTS.clear(); BASES.clear(); PENDING.clear(); };
const newRequest = () => globalThis.crypto?.randomUUID?.() ?? `r${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`;

type Notice = Exclude<EditRefusal, "token_refused">;
const NOTICE_WORD: Readonly<Record<Notice, string>> = { // invalid_edit answers a value a field does not take and a file of the view that is broken alike, so it says neither.
  invalid_edit: VIEW_WORD.cannotSave, conflict: VIEW_WORD.conflict, failed: VIEW_WORD.saveFailed, not_allowed: VIEW_WORD.noAccess, unsupported: VIEW_WORD.unsupported, source_missing: VIEW_WORD.gone, unknown_view: VIEW_WORD.gone };
const STATE_WORD: Readonly<Record<"loading" | "no-access" | "missing" | "unsupported", string>> = { loading: W.loading, "no-access": VIEW_WORD.noAccess, missing: VIEW_WORD.gone, unsupported: VIEW_WORD.unsupported };

/** The core's view calls, and the Desk's file read for previews. */
/** `access` and `agents` come with an app that can let agents use a view's files (#26 v0.7). */
export interface ViewHost extends ViewIO {
  file(ref: DeskRef): Promise<DeskFile>;
  /** Who last changed a file and when, as the Desk's tree says; null while the tree is not read. */
  about?(ref: DeskRef): string | null;
  watch?(listener: (urgent: boolean) => void): () => void;
  /** The core refused the token of a read or a save. */
  refused?(): void;
  readonly access?: AccessIO;
  readonly agents?: readonly Agent[];
}
/** Parts that place their label themselves: beside the choice, and with the count over a list. */
const OWN_LABEL: ReadonlySet<string> = new Set(["choice", "collection"]);
/** Parts over the items of `of`: with no items they have nothing to draw, not even their label. */
const OVER_ITEMS: ReadonlySet<string> = new Set(["preview", "choice", "memo"]);
type Filter = { readonly key: string; readonly value: string } | null;

/** A window's bar over the view: where it is, and the button that closes it. A phone has its own bar. */
export interface ViewFrame { readonly place: (view: ViewRead | null) => string; readonly close: ComponentChildren }

/** How much the first list or preview holds; nothing when it cannot be read. */
function headLine(def: ViewDefinition, view: ViewRead): string {
  const main = def.layout.find((p: LayoutPart) => p.kind === "preview" || p.kind === "collection") as LayoutPart | undefined, data = view.sources[(main?.kind === "preview" ? main.of : main?.source) ?? ""];
  return [HEAD_WORD.kind, data?.state === "ok" ? (data.files ? HEAD_WORD.files : HEAD_WORD.records)(rowsOf(data).length) : null].filter(Boolean).join(SEP);
}

export function ViewScreen({ id, io, frame }: { id: string; io: ViewHost; frame?: ViewFrame }) {
  const [view, setView] = useState<ViewRead | null>(null), [gone, setGone] = useState<string | null>(null);
  const [unread, setUnread] = useState(false), shownOnce = useRef(false);
  const [filters, setFilters] = useState<Readonly<Record<string, Filter>>>({});
  const [current, setCurrent] = useState<Readonly<Record<string, string>>>({});
  const [notices, setNotices] = useState<Readonly<Record<string, Notice | null>>>({});
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());
  const [, redraw] = useState(0);
  const sequence = useRef(0), reading = useRef(false), here = useRef(false), title = useRef<HTMLHeadingElement>(null);
  /** What was typed goes once the core no longer lets this person read the view, or the sources of one of its parts. */
  const forget = (part?: string) => {
    const under = (key: string) => part === undefined ? key.startsWith(`${id}/`) : key === `${id}/${part}` || key.startsWith(`${id}/${part}/`);
    for (const kept of [DRAFTS, BASES]) for (const key of kept.keys()) if (under(key)) kept.delete(key);
  };
  async function refresh(): Promise<ViewRead | null> {
    // An edit answered after its screen closed asks for nothing: a sign-in may have ended since.
    if (!here.current) return null;
    const ticket = ++sequence.current;
    reading.current = true;
    const result = await io.open(id).catch(() => null);
    if (ticket !== sequence.current) return null;
    reading.current = false;
    if (!result?.ok) {
      const code = result?.code ?? "failed", retry = code === "failed" || code === "token_refused" || (code === "unreadable" && shownOnce.current);
      setUnread(retry);
      if (code === "token_refused") io.refused?.();
      // The core does not tell a refused view from a removed one.
      if (code === "not_allowed" || code === "unknown_view") forget();
      if (!retry) setGone(code === "not_allowed" ? VIEW_WORD.noAccess : VIEW_WORD.gone);
      return null;
    }
    shownOnce.current = true;
    setUnread(false);
    setGone(null);
    for (const part of result.view.definition.layout) if (partState(part, result.view) === "no-access") forget(part.id);
    setView(result.view);
    return result.view;
  }
  /** The retry button leaves with the failure it stood for, so the focus it held goes to the title. */
  async function retry(e: { readonly currentTarget: HTMLElement }) {
    const held = document.activeElement === e.currentTarget;
    if (await refresh() && held && document.activeElement === document.body) title.current?.focus();
  }
  useEffect(() => {
    here.current = true;
    const screen = { id, refresh: () => void refresh() };
    SCREENS.add(screen);
    void refresh();
    let next = 0;
    const stop = io.watch?.(urgent => {
      if (!urgent && (reading.current || Date.now() < next)) return;
      next = Date.now() + 3000;
      void refresh();
    });
    return () => { here.current = false; SCREENS.delete(screen); sequence.current++; stop?.(); };
  }, [id, io]);
  if (gone || !view) {
    const state = !gone && !unread ? <p class="empty">{W.loading}</p> : (
      <div class="view-lost" role="status" data-testid={gone ? undefined : "view-unread"}>
        <span class="view-lost-mark">{!gone ? <UnreadIcon /> : gone === VIEW_WORD.noAccess ? <LockIcon /> : <GoneIcon />}</span>
        <p data-testid={gone ? "view-gone" : undefined}>{gone ?? W.readFailed()}</p>
        {gone ? null : <button type="button" class="view-button" onClick={(e) => void retry(e)}><AgainIcon />{W.retry}</button>}
      </div>
    );
    return frame ? <article class="detail view is-framed"><header class="view-head view-bar"><p class="view-place">{frame.place(null)}</p>{frame.close}</header>{state}</article> : state;
  }
  const def = view.definition, hidden = hiddenSources(def);
  const setData = (name: string, data: SourceData) => setView((v) => (v ? { ...v, sources: { ...v.sources, [name]: data } } : v));
  const draft = (slot: string) => DRAFTS.get(`${id}/${slot}`);
  const setDraft = (slot: string, values: Readonly<Record<string, string>> | null, version?: string) => {
    const key = `${id}/${slot}`;
    if (values) DRAFTS.set(key, values);
    else DRAFTS.delete(key);
    if (!values || !Object.values(values).some(v => v.trim())) BASES.delete(key);
    else if (version !== undefined && !BASES.has(key)) BASES.set(key, version);
    redraw((n) => n + 1);
  };

  async function edit(part: LayoutPart, slot: string, source: string, change: ViewChange, base: SourceData | undefined): Promise<SourceData | null> {
    const pending = `${id}/${slot}`, lost = PENDING.get(pending);
    const again = lost !== undefined && lost.source === source && JSON.stringify(lost.change) === JSON.stringify(change);
    const version = BASES.get(pending) ?? (base?.state === "ok" ? base.version ?? "" : "");
    const request: ViewEdit = again ? lost : { id, source, base: version, request_id: newRequest(), change };
    PENDING.set(pending, request);
    setBusy((b) => new Set(b).add(slot));
    const before = sequence.current, startedDuringRead = reading.current;
    const r = await io.edit(request).catch(() => ({ ok: false as const, code: "failed" as const }));
    const overlapped = startedDuringRead || before !== sequence.current;
    // An answer that comes after a sign-in ended, or after a newer edit was sent, says nothing about what is typed now.
    const latest = PENDING.get(pending) === request;
    if (r.ok || r.code === "conflict") {
      sequence.current++;
      // Nobody saw a conflict answered to a closed screen, so the same text sent again must meet it again.
      if (latest && (r.ok || here.current)) BASES.delete(pending);
    }
    setBusy((b) => { const n = new Set(b); n.delete(slot); return n; });
    if (r.ok) {
      if (latest) PENDING.delete(pending);
      setNotices((n) => ({ ...n, [part.id]: null }));
      if (!here.current) for (const screen of SCREENS) if (screen.id === id) screen.refresh();
      // A request sent again is answered with the source as it is now, which may hold others' writes since: read it.
      if (again || overlapped) return (await refresh())?.sources[source] ?? { state: "ok", version: r.version, records: [] };
      const next = confirmed(base, change, r); setData(source, next); return next;
    }
    // Nothing is known of the view, and an earlier try of the same edit may have reached the core: the text and the request stay.
    if (r.code === "token_refused") {
      if (here.current) io.refused?.();
      return null;
    }
    if (latest && r.code !== "failed") PENDING.delete(pending);
    if (r.code === "conflict" && overlapped) void refresh();
    else if (r.code === "conflict" && r.current) setData(source, { state: "ok", version: r.current.version, records: [...r.current.records] });
    if (r.code === "source_missing") setData(source, { state: "missing" });
    // Access taken back, a source gone: what the screen may still do comes from the core again, the typed values stay.
    if (r.code === "not_allowed" || r.code === "source_missing" || r.code === "unknown_view") void refresh();
    const notice = r.code;
    setNotices((n) => ({ ...n, [part.id]: notice }));
    return null;
  }

  const ctx: Ctx = { io, view, def, hidden, filters, current, busy, draft, setDraft, edit, setFilters, setCurrent };
  return (
    <article class={`detail view${frame ? " is-framed" : ""}`} data-testid="view">
      <header class={`view-head${frame ? " view-bar" : ""}`}>
        {frame ? <p class="view-place">{frame.place(view)}</p> : null}
        <h2 class="view-title" ref={title} tabIndex={-1}>{def.title}</h2>
        {frame ? <p class="view-meta">{headLine(def, view)}</p> : null}
        {io.access && io.agents ? <Sharing def={def} view={view} hidden={hidden} io={io.access} agents={io.agents} /> : null}
        {frame?.close}
      </header>
      <div class="view-body">
        {unread ? <div class="view-banner" role="status" data-testid="view-unread"><AlertIcon /><span>{W.readFailed()}</span><button type="button" class="view-button is-quiet" onClick={(e) => void retry(e)}>{W.retry}</button></div> : null}
        {def.layout.map((part: LayoutPart) => {
          const state = partState(part, view), notice = notices[part.id], drawn = state === "ready" || state === "empty" || state === "read-only";
          if (drawn && OVER_ITEMS.has(part.kind) && !rowsOf(view.sources[part.of ?? ""]).length) return null;
          return (
            <section key={part.id} class={`view-part is-${state}`} data-testid="view-part" data-part={part.id} data-state={state}>
              {part.label && !(drawn && OWN_LABEL.has(part.kind)) ? <h3 class="view-label">{part.label}</h3> : null}
              {drawn ? <Part part={part} state={state} ctx={ctx} /> : <p class="view-state">{STATE_WORD[state]}</p>}
              {notice ? <div class="view-banner" role="alert" data-testid="view-notice"><AlertIcon /><span>{NOTICE_WORD[notice]}</span></div> : null}
            </section>
          );
        })}
        <Originals ctx={{ def, hidden, view }} />
      </div>
    </article>
  );
}

type Ctx = {
  io: ViewHost; view: ViewRead; def: ViewDefinition; hidden: ReadonlySet<string>;
  filters: Readonly<Record<string, Filter>>; current: Readonly<Record<string, string>>; busy: ReadonlySet<string>;
  draft: (slot: string) => Readonly<Record<string, string>> | undefined; setDraft: (slot: string, values: Readonly<Record<string, string>> | null, version?: string) => void;
  edit: (part: LayoutPart, slot: string, source: string, change: ViewChange, base: SourceData | undefined) => Promise<SourceData | null>;
  setFilters: (f: (was: Readonly<Record<string, Filter>>) => Readonly<Record<string, Filter>>) => void;
  setCurrent: (f: (was: Readonly<Record<string, string>>) => Readonly<Record<string, string>>) => void;
};

function Part({ part, state, ctx }: { part: LayoutPart; state: PartState; ctx: Ctx }) {
  const readOnly = state === "read-only";
  switch (part.kind) {
    case "collection": return <Collection part={part} ctx={ctx} />;
    case "input": return <Fields part={part} source={part.source ?? ""} slot={part.id} readOnly={readOnly} ctx={ctx} />;
    case "choice": return <Choice part={part} readOnly={readOnly} ctx={ctx} />;
    case "preview": return <Preview part={part} ctx={ctx} />;
    case "memo": return <Memo part={part} readOnly={readOnly} ctx={ctx} />;
    case "status": return <Status part={part} ctx={ctx} />;
    default: return null;
  }
}

const label = (ctx: Ctx, source: string, row: Row) => itemLabel(ctx.def, ctx.hidden, source, row.id, ctx.view.sources[source]);

type Sort = { readonly key: string; readonly by: 1 | -1 } | null;

function Collection({ part, ctx }: { part: LayoutPart; ctx: Ctx }) {
  const [sort, setSort] = useState<Sort>(null);
  const source = part.source ?? "", rows = rowsOf(ctx.view.sources[source]), cols = (part.fields ?? []).filter((f) => !part.hide?.includes(f.key)), filter = ctx.filters[part.id];
  const visible = filter ? rows.filter((r) => r.values[filter.key] === filter.value) : [...rows];
  if (!visible.length) return <Nothing part={part} filter={rows.length ? filter : null} ctx={ctx} />;
  const text = (r: Row, key: string) => shown(ctx.def, ctx.hidden, fieldOf(ctx.def, source, key), r.values[key], ctx.view.sources);
  const cell = (r: Row, key: string) => (fieldOf(ctx.def, source, key)?.type === "bool" ? (r.values[key] === true ? <CheckIcon /> : null) : text(r, key));
  if (sort) {
    const { key, by } = sort, type = fieldOf(ctx.def, source, key)?.type;
    const amount = (r: Row) => Number(r.values[key] ?? -Infinity); // Two rows without a number differ by NaN, which is no difference.
    visible.sort((a, b) => by * (type === "bool" ? Number(a.values[key] === true) - Number(b.values[key] === true) : type === "number" ? amount(a) - amount(b) || 0 : text(a, key).localeCompare(text(b, key), "ko", { numeric: true })));
  }
  const numeric = new Set(cols.filter((c) => { const shownHere = visible.map((r) => text(r, c.key)).filter(Boolean); return shownHere.length > 0 && shownHere.every((v) => /^-?\d+(\.\d+)?$/.test(v)); }).map((c) => c.key));
  const next = (key: string): Sort => (sort?.key !== key ? { key, by: 1 } : sort.by === 1 ? { key, by: -1 } : null);
  return (
    <>
      {part.label ? <h3 class="view-label">{part.label}<span>{visible.length}</span></h3> : null}
      <div class="md-table view-table"><table>
        <thead><tr>{cols.map((c) => {
          const by = sort?.key === c.key ? sort.by : null;
          return <th key={c.key} class={numeric.has(c.key) ? "is-number" : undefined} aria-sort={by === null ? undefined : by === 1 ? "ascending" : "descending"}><button type="button" onClick={() => setSort(next(c.key))}>{c.label}{by === null ? null : <span aria-hidden="true">{by === 1 ? "↑" : "↓"}</span>}</button></th>;
        })}</tr></thead>
        <tbody>{visible.map((r) => <tr key={r.id}>{cols.map((c) => <td key={c.key} class={numeric.has(c.key) ? "is-number" : undefined}>{cell(r, c.key)}</td>)}</tr>)}</tbody>
      </table></div>
    </>
  );
}

/** A list with nothing to show: what is absent, and the way on. A filter that hides every row is undone here; an empty
 *  source points to the view's own form for it, when the person may add. */
function Nothing({ part, filter, ctx }: { part: LayoutPart; filter: Filter; ctx: Ctx }) {
  const source = part.source ?? "", name = filter ? shown(ctx.def, ctx.hidden, fieldOf(ctx.def, source, filter.key), filter.value) : part.label || undefined;
  const form = ctx.def.layout.find((p: LayoutPart) => p.kind === "input" && p.source === source && partState(p, ctx.view) === "ready") as LayoutPart | undefined, first = form?.fields?.[0];
  const tabs = ctx.def.layout.find((p: LayoutPart) => p.kind === "status" && p.filter && p.of === part.id);
  const drawn = (e: MouseEvent, id: string | undefined) => [...((e.currentTarget as HTMLElement).closest(".view")?.querySelectorAll<HTMLElement>("[data-part]") ?? [])].find((el) => el.dataset.part === id);
  // The button leaves with the empty list, so its focus goes to the tab it stands for: the first, which shows every row.
  const showAll = (e: MouseEvent) => { drawn(e, tabs?.id)?.querySelector("button")?.focus(); ctx.setFilters((f) => ({ ...f, [part.id]: null })); };
  return (
    <div class="view-empty">
      <span class="view-empty-mark"><ListIcon /></span>
      <p>{LIST_WORD.lacking(filter && name ? LIST_WORD.matching(name) : name)}</p>
      {filter ? <button type="button" class="view-button is-quiet" onClick={showAll}>{VIEW_WORD.all}</button>
        : first ? <button type="button" class="view-button is-quiet" onClick={(e) => focusFirst(drawn(e, form?.id))}><PlusIcon />{W.act(first.label, VIEW_WORD.add)}</button> : null}
    </div>
  );
}
const focusFirst = (within: HTMLElement | undefined) => within?.querySelector<HTMLElement>("input:enabled, select:enabled")?.focus();

function Status({ part, ctx }: { part: LayoutPart; ctx: Ctx }) {
  const source = part.source ?? "", key = part.key ?? "", field = fieldOf(ctx.def, source, key), rows = rowsOf(ctx.view.sources[source]), target = part.of ?? "";
  const values = field?.options?.map(optionOf) ?? [...new Set(rows.map((r) => r.values[key]).filter((v): v is string => typeof v === "string"))].map((v) => ({ value: v, label: v }));
  const count = (v: string) => rows.filter((r) => r.values[key] === v).length;
  if (!part.filter) return <p class="sub view-status">{values.map((o) => `${o.label} ${count(o.value)}`).join(SEP)}</p>;
  const now = ctx.filters[target]?.value ?? null;
  return (
    <div class="underline-tabs view-filter" role="group" aria-label={part.label}>
      {[{ value: null, label: VIEW_WORD.all }, ...values].map((o) => (
        <button key={o.value ?? ""} type="button" aria-pressed={now === o.value} onClick={() => ctx.setFilters((f) => ({ ...f, [target]: o.value === null ? null : { key, value: o.value } }))}>
          {o.label} <span class="view-count">{o.value === null ? rows.length : count(o.value)}</span>
        </button>
      ))}
    </div>
  );
}

function Choice({ part, readOnly, ctx }: { part: LayoutPart; readOnly: boolean; ctx: Ctx }) {
  // The whole choice is one value of the one record of a single source: one set moves it, and the saved choice stays
  // until the core confirms the next one. A refused or lost attempt stays marked and is sent again on a tap.
  const of = part.of ?? "", into = part.source ?? "", key = part.key ?? "", one = choiceShape(ctx.def, part) === "one", items = rowsOf(ctx.view.sources[of]);
  const stored = rowsOf(ctx.view.sources[into]).find((r) => r.id === SINGLE_RECORD)?.values[key];
  const saved: readonly string[] = one ? (typeof stored === "string" ? [stored] : []) : Array.isArray(stored) ? stored.map(String) : [];
  const held = ctx.draft(part.id)?.chosen, attempt: readonly string[] | null = held === undefined ? null : held ? held.split("\n") : [];
  const send = async (next: readonly string[]) => {
    ctx.setDraft(part.id, { chosen: next.join("\n") });
    const value = one ? next[0] ?? null : next, sent = ctx.draft(part.id);
    if (await ctx.edit(part, part.id, into, { set: { record: SINGLE_RECORD, values: { [key]: value } } }, ctx.view.sources[into]) && ctx.draft(part.id) === sent) ctx.setDraft(part.id, null);
  };
  const tap = (item: string) => {
    ctx.setCurrent((c) => ({ ...c, [of]: item }));
    // Of several picks, a tap on a marked item sends the held attempt again as it was; a tap on another changes it.
    const marked = attempt !== null && attempt.includes(item) !== saved.includes(item), from = attempt ?? saved;
    const next = one ? [item] : marked ? from : from.includes(item) ? from.filter((x) => x !== item) : [...from, item];
    if (attempt === null && next.length === saved.length && next.every((x) => saved.includes(x))) return;
    void send(next);
  };
  return (
    <div class="view-chips" role="group" aria-label={part.label}>
      {part.label ? <span class="view-chips-label" aria-hidden="true">{part.label}</span> : null}
      {items.map((it) => {
        const on = saved.includes(it.id), waiting = attempt !== null && attempt.includes(it.id) !== on;
        return (
          <button key={it.id} type="button" class={`view-chip${waiting ? " is-pending" : ""}`} aria-pressed={on} data-pending={waiting || undefined} aria-busy={ctx.busy.has(part.id) || undefined}
            disabled={readOnly || it.file?.version === null || ctx.busy.has(part.id)} onClick={() => tap(it.id)}>{on ? <CheckIcon /> : null}{label(ctx, of, it)}</button>
        );
      })}
    </div>
  );
}

function Fields({ part, source, slot, readOnly, ctx, extra }: { part: LayoutPart; source: string; slot: string; readOnly: boolean; ctx: Ctx; extra?: Readonly<Record<string, unknown>> }) {
  const fields = part.fields ?? [];
  // A pick outlives its file: only the files the form still offers count as chosen, so it sends what it shows.
  const offered = (key: string, value: string) => {
    const f = fieldOf(ctx.def, source, key);
    if (f?.type !== "item" && f?.type !== "items") return value;
    const ids = rowsOf(ctx.view.sources[f.of ?? ""]).filter(usable).map((it) => it.id);
    return value.split("\n").filter((id) => ids.includes(id)).join("\n");
  };
  const values: Record<string, string> = Object.fromEntries(Object.entries(ctx.draft(slot) ?? {}).map(([key, value]) => [key, offered(key, value)]));
  const submit = async (e: Event) => {
    e.preventDefault();
    if (!Object.values(values).some((v) => v.trim())) return focusFirst(e.currentTarget as HTMLFormElement);
    const typed: Record<string, unknown> = {};
    for (const { key } of fields) { const f = fieldOf(ctx.def, source, key), v = values[key]; if (v === undefined || v === "") continue; typed[key] = f?.type === "number" ? Number(v) : f?.type === "bool" ? v === "true" : f?.type === "items" ? v.split("\n") : v; }
    // What was typed while the save was on its way was not sent: only the values sent are cleared once saved.
    const sent = ctx.draft(slot);
    if (await ctx.edit(part, slot, source, { add: { values: { ...extra, ...typed } } }, ctx.view.sources[source]) && ctx.draft(slot) === sent) ctx.setDraft(slot, null);
  };
  return (
    <form class="view-input" onSubmit={(e) => void submit(e)}>
      {fields.map(({ key, label: name }) => {
        const f = fieldOf(ctx.def, source, key), set = (v: string) => ctx.setDraft(slot, { ...values, [key]: v }, ctx.view.sources[source]?.version), value = values[key] ?? "";
        const of = f?.of ?? "", read = ctx.view.sources[of]?.state, files = rowsOf(ctx.view.sources[of]), lost = read === "ok" ? null : STATE_WORD[read === "missing" ? "missing" : "no-access"], picked = value ? value.split("\n") : [];
        if (f?.type === "items") return (
          <fieldset key={key} class="view-field view-files" disabled={readOnly}><legend>{name}</legend>
            {lost ? <span class="sub">{lost}</span> : null}
            {files.map((it) => <label key={it.id}><input type="checkbox" name={key} value={it.id} checked={picked.includes(it.id)} disabled={!usable(it)} onChange={(e) => set((e.currentTarget.checked ? [...picked, it.id] : picked.filter((id) => id !== it.id)).join("\n"))} />{label(ctx, of, it)}</label>)}
          </fieldset>
        );
        return (
          <label key={key} class="view-field"><span>{name}</span>
            {f?.type === "choice" ? <select name={key} value={value} disabled={readOnly} onChange={(e) => set(e.currentTarget.value)}><option value="" />{f.options?.map(optionOf).map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}</select>
              : f?.type === "item" ? <select name={key} value={value} disabled={readOnly || lost !== null} onChange={(e) => set(e.currentTarget.value)}><option value="">{lost}</option>{files.map((it) => <option key={it.id} value={it.id} disabled={!usable(it)}>{label(ctx, of, it)}</option>)}</select>
              : f?.type === "bool" ? <input type="checkbox" name={key} checked={value === "true"} disabled={readOnly} onChange={(e) => set(String(e.currentTarget.checked))} />
              : f?.type === "number" ? <input type="number" name={key} value={value} disabled={readOnly} onInput={(e) => set(e.currentTarget.value)} />
              : f?.type === "date" ? <input type="date" name={key} value={value} disabled={readOnly} onInput={(e) => set(e.currentTarget.value)} />
              : <input type="text" name={key} value={value} disabled={readOnly} onInput={(e) => set(e.currentTarget.value)} />}
          </label>
        );
      })}
      {readOnly ? null : <button type="submit" class="view-button" disabled={ctx.busy.has(slot)} aria-busy={ctx.busy.has(slot) || undefined}><PlusIcon />{VIEW_WORD.add}</button>}
    </form>
  );
}

function Memo({ part, readOnly, ctx }: { part: LayoutPart; readOnly: boolean; ctx: Ctx }) {
  const of = part.of ?? "", into = part.source ?? "", link = linkField(ctx.def, into, of), items = rowsOf(ctx.view.sources[of]);
  const item = ctx.current[of] ?? (items.length === 1 ? items[0].id : null), row = items.find((i) => i.id === item);
  if (!link) return <p class="view-state">{VIEW_WORD.unsupported}</p>;
  if (!row) return null;
  return (
    <div class="view-memo">
      <p class="view-subject" data-testid="view-subject">{label(ctx, of, row)}</p>
      <Fields part={part} source={into} slot={`${part.id}/${row.id}`} readOnly={readOnly} ctx={ctx} extra={{ [link]: row.id }} />
    </div>
  );
}

const fileName = (file: DeskRef) => file.path.slice(file.path.lastIndexOf("/") + 1);
type Heard = { readonly duration: number | null; readonly playing: boolean };

function Preview({ part, ctx }: { part: LayoutPart; ctx: Ctx }) {
  const of = part.of ?? "", items = rowsOf(ctx.view.sources[of]), now = ctx.current[of] ?? null, row = items.find((i) => i.id === now), hidden = ctx.hidden.has(of);
  const [heard, setHeard] = useState<Readonly<Record<string, Heard>>>({});
  const pick = (id: string) => ctx.setCurrent((c) => ({ ...c, [of]: id }));
  const about = (it: Row) => (hidden || !it.file ? null : ctx.io.about?.(it.file) ?? null);
  const file = row?.file ? <FileShown key={row.id} file={row.file} name={label(ctx, of, row)} about={about(row)} io={ctx.io} onRead={(h) => setHeard((all) => ({ ...all, [row.id]: h }))} /> : null;
  // Rows say who made a take and when, which a view that hides its files' names must not.
  const listed = !hidden && items.length > 0 && items.every((it) => it.file && previewOf(fileName(it.file)) === "audio");
  return (
    <div class="view-preview">
      <div class="view-tabs" role="tablist" aria-label={part.label}>{items.map((it) => <button key={it.id} type="button" role="tab" class="view-tab" aria-selected={it.id === now} disabled={it.file?.version === null} onClick={() => pick(it.id)}>{label(ctx, of, it)}</button>)}</div>
      {listed ? (
        <div class="view-takes">
          <ol>{items.map((it, i) => {
            const known = heard[it.id], gone = it.file?.version === null, sub = gone ? VIEW_WORD.gone : about(it);
            return (
              <li key={it.id}><button type="button" class="view-take" aria-current={it.id === now ? "true" : undefined} disabled={gone} onClick={() => pick(it.id)}>
                <span class="view-take-mark">{it.id !== now ? i + 1 : known?.playing ? <WaveIcon /> : <PauseIcon />}</span>
                <span class="view-take-name"><span>{label(ctx, of, it)}</span>{sub ? <small>{sub}</small> : null}</span>
                {known?.duration ? <span class="view-take-time">{length(known.duration)}</span> : null}
              </button></li>
            );
          })}</ol>
          {file}
        </div>
      ) : file}
    </div>
  );
}

function FileShown({ file, name, about, io, onRead }: { file: DeskRef; name: string; about: string | null; io: ViewHost; onRead: (now: Heard) => void }) {
  const [got, setGot] = useState<DeskFile | null>(null), [attempt, setAttempt] = useState(0), kind = previewOf(fileName(file));
  useEffect(() => { let live = true; setGot(null); void io.file(file).then((f) => live && setGot(f), () => live && setGot({ ok: false, status: 0 })); return () => { live = false; }; }, [file.repo, file.path, attempt]);
  const content = got?.ok ? (got.kind === "bytes" ? got.blob : got.url) : null;
  return (
    <RetryPreview.Provider value={() => setAttempt((n) => n + 1)}>
      {!got ? <PreviewStatus state="loading" /> : !got.ok ? <PreviewStatus state={readFailure(got)} />
        : !kind ? <p class="empty">{W.unsupportedPreview}</p> : content === null ? <PreviewStatus state="no-url" />
        : kind === "audio" ? <AudioTake content={content} name={name} about={about} onRead={onRead} /> : <Contents preview={kind} name={name} content={content} size={got.size} />}
    </RetryPreview.Provider>
  );
}

/** The Desk files a view reads, to open as they are. Files whose names the view hides are left out, or this would name them. */
function Originals({ ctx }: { ctx: Pick<Ctx, "def" | "hidden" | "view"> }) {
  const files = Object.entries(ctx.def.sources).flatMap(([name, s]) => (s.kind === "files" && !ctx.hidden.has(name) ? rowsOf(ctx.view.sources[name]).filter((r) => r.file && r.file.version !== null) : []));
  if (!files.length) return null;
  return (
    <details class="view-originals" data-testid="view-originals">
      <summary>{VIEW_WORD.originals}</summary>
      <ul class="rows">{files.map((r) => <li key={r.id} class="row"><a href={href({ name: "file", repo: r.file!.repo, path: r.file!.path })} onClick={linkClick}>{r.file!.path.slice(r.file!.path.lastIndexOf("/") + 1)}</a></li>)}</ul>
    </details>
  );
}
