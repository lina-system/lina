import { useEffect, useState } from "preact/hooks";
import { agentFinalOf, FINAL_LIMIT, finalItems, NOTICE_PAGE, noticesBefore, type Notice, type NoticeUnread, type RouteName, type Routes } from "../api/client";
import { WORK_ONLY } from "../../../web/src/mode";
import type { ModelInput } from "../model";
import { nowSeconds, type Source, type WriteResult } from "./source";
import type { StoredCopy, StoredRoute, StoredSnapshot } from "./stored";

type Status = "pending" | "ok" | "missing" | "failed";
/** `asked` is the place in the order of reads of the one that gave this answer. */
interface Entry { data?: unknown; receivedAt?: number; status: Status; asked?: number; }
export type Want = readonly (readonly [RouteName, string?])[];
export type LiveState = "connecting" | "open" | "down";
export const LIST_ROUTES: Want = [["items"], ["items", finalItems()], ["agents"]];
export const AGENT_OPS_ROUTES: ReadonlySet<RouteName> = new Set(["devices", "status", "dnd", "modelUses", "agentUsage", "connections", "settings", "settingsHistory", "settingsModels", "report", "reports", "desk", "automations"]);
export const SLOW_ROUTES: Want = WORK_ONLY ? [] : [["settingsModels"]];
export const SLOW_REFRESH_S = 60;
/** One marking of the opened notice list. The mark takes in every older notice, so the unread ones on older pages are noted before it is sent. */
export interface NoticeRun {
  readonly newest?: Notice;
  /** How many the core called unread when the list was opened, and the ones found so far. */
  readonly count: number; readonly unread: Set<string>;
  /** The cursors of the older pages read, and the last page read. */
  readonly pages: string[]; last: readonly Notice[];
  failed: boolean; noted: boolean;
  /** The ones found are as many as the core counted; another device can mark some before their page is read. */
  whole: boolean;
  missed: boolean;
}
interface NoticeMark extends NoticeUnread { readonly through: Notice; }
/** The page as the core holds it after the mark. The app knows times by the second, so within one second the page's order tells which notice is newer. */
function readThrough(page: Routes["notices"], { through, unread }: NoticeMark): Routes["notices"] {
  const from = page.notices.findIndex((n) => n.id === through.id);
  const notices = page.notices.map((n, i) => (!n.read && (n.at < through.at || (from >= 0 && i >= from)) ? { ...n, read: true } : n));
  return { ...page, notices, unread: Math.max(unread, notices.filter((n) => !n.read).length) };
}
export interface StoreOptions { readonly afterPaint?: () => Promise<void>; readonly stored?: StoredCopy | null; }

const agentList = ([name, id]: Want[number]) => name === "automations" || (name === "items" && id !== undefined && agentFinalOf(id) !== null);
const sameRoute = (a: Want[number], b: Want[number]) => a[0] === b[0] && a[1] === b[1];
const hasRoute = (list: Want, target: Want[number]) => list.some((r) => sameRoute(r, target));
const allowed = (routes: Want) => (WORK_ONLY ? routes.filter(([name]) => !AGENT_OPS_ROUTES.has(name)) : routes);
function distinct(routes: Want): Want {
  const seen = new Set<string>();
  return routes.filter(([name, id]) => { const key = id === undefined ? name : `${name}:${id}`; return !seen.has(key) && Boolean(seen.add(key)); });
}
export function nextPaint(): Promise<void> {
  return new Promise((resolve) => {
    const timer = window.setTimeout(resolve, 100);
    window.requestAnimationFrame(() => window.setTimeout(() => { window.clearTimeout(timer); resolve(); }, 0));
  });
}

export class Store {
  version = 0; refreshes = 0; lastOk: number | null = null; offline = false; live: LiveState = "connecting"; connections = 0; writing = 0;
  boardFailed = false; denied = false; catchingUp = false;
  private readonly entries = new Map<string, Entry>();
  private readonly listeners = new Set<() => void>();
  private wanted: Want = []; private ensured: Want = []; private slowReadAt: number | null = null; private finalLimit = FINAL_LIMIT;
  private shown: ModelInput;
  private readonly afterPaint: () => Promise<void>;
  private firstPaint: () => void = () => {};
  readonly painted: Promise<void> = new Promise((r) => (this.firstPaint = r));
  readonly restored: string | null;
  private readonly stored: StoredCopy | null;
  private cursor: string | null = null;
  private keptAt: { readonly cursor: string; readonly version: number } | null = null;
  private refused = false;
  private readonly talks = new Map<string, number>();
  private readonly runListeners = new Set<(ids?: ReadonlySet<string>) => void>();
  private readonly viewListeners = new Set<(urgent: boolean) => void>();
  private readonly reportEvents = new Map<string, number>();
  private reportResyncs = 0; private talkResyncs = 0; private talkTails = 0;
  private reading: Promise<void> = Promise.resolve();
  private noticeRun: NoticeRun | null = null; private readonly noticeMarks: NoticeMark[] = [];
  private readonly olderNotices = new Map<string, { readonly page: Promise<Routes["notices"] | undefined>; again: boolean }>();
  private asked = 0;

  constructor(readonly source: Source, options: StoreOptions = {}) {
    this.afterPaint = options.afterPaint ?? (() => Promise.resolve());
    this.stored = options.stored ?? null;
    const kept = this.stored?.load() ?? null;
    this.restored = kept?.cursor ?? null;
    if (kept) this.restore(kept);
    this.shown = this.read();
  }

  private restore(kept: StoredSnapshot): void {
    for (const [key, route] of Object.entries(kept.routes)) {
      if (WORK_ONLY && AGENT_OPS_ROUTES.has(key.split(":")[0] as RouteName)) continue;
      this.entries.set(key, { data: route.data, receivedAt: route.receivedAt, status: "ok" });
      const final = /^items:final:(\d+)$/.exec(key);
      if (final) this.finalLimit = Number(final[1]);
    }
    this.lastOk = this.entries.get("items")?.receivedAt ?? null; this.catchingUp = true; this.version = 1;
  }

  private keep(): void {
    if (!this.stored || this.refused || this.denied || this.cursor === null) return;
    if (this.keptAt?.cursor === this.cursor && this.keptAt.version === this.version) return;
    for (const entry of this.entries.values()) if (entry.status === "failed" && entry.data !== undefined) return;
    for (const [name, id] of this.lists()) if (this.entries.get(this.key(name, id))?.data === undefined) return;
    const routes: Record<string, StoredRoute> = {};
    for (const [name, id] of [...this.lists(), ["notices"] as const, ...SLOW_ROUTES, ...this.wanted]) {
      // A kept `status` would name the version of a core that may have been updated since.
      if (name === "status" || name === "settings" || name === "settingsHistory" || name === "modelUses" || name === "agentUsage" || name === "connections") continue;
      const key = this.key(name, id), entry = this.entries.get(key);
      if (entry?.data !== undefined) routes[key] = { data: entry.data, receivedAt: entry.receivedAt };
    }
    this.stored.save({ cursor: this.cursor, owner: null, routes });
    this.keptAt = { cursor: this.cursor, version: this.version };
  }

  private forget(): void { this.stored?.clear(); this.keptAt = null; this.refused = true; }
  private key = (name: RouteName, id?: string) => (id === undefined ? name : `${name}:${id}`);
  private lists = (): Want => [["items"], ["items", finalItems(this.finalLimit)], ["agents"]];
  get<N extends RouteName>(name: N, id?: string): Routes[N] | undefined { return this.entries.get(this.key(name, id))?.data as Routes[N] | undefined; }
  status(name: RouteName, id?: string): Status { return this.entries.get(this.key(name, id))?.status ?? "pending"; }
  subscribe(listener: () => void): () => void { this.listeners.add(listener); return () => this.listeners.delete(listener); }
  notify(): void { for (const listener of this.listeners) listener(); }

  private async load(name: RouteName, id?: string): Promise<boolean> {
    if (WORK_ONLY && AGENT_OPS_ROUTES.has(name)) return false;
    const key = this.key(name, id), marked = this.noticeMarks.length, asked = ++this.asked, result = await this.source.read(name, id), before = this.entries.get(key);
    if (result.kind === "data" || result.kind === "unchanged") { this.refused = false; this.setDenied(false); }
    else if (result.kind === "failed" && result.denied) this.credentialRefused();
    if (name === "items" && id === undefined) {
      this.offline = result.kind === "failed" && result.offline; this.boardFailed = result.kind === "failed";
      if (result.kind === "data" || result.kind === "unchanged") this.lastOk = result.at;
    }
    // `readCore` runs beside the queue, so an answer to an older read can arrive last.
    if (name === "status" && (before?.asked ?? 0) > asked) return false;
    switch (result.kind) {
      case "data": {
        // A read can still hold as unread what was marked after it set out, so every marking confirmed since then is applied.
        const data = name === "notices" ? this.noticeMarks.slice(marked).reduce(readThrough, result.data as Routes["notices"]) : result.data;
        this.entries.set(key, { data, receivedAt: result.at, status: "ok", asked });
        return true;
      }
      case "unchanged":
        if (before?.status === "ok") return false;
        this.entries.set(key, { ...before, status: before?.data === undefined ? "pending" : "ok" });
        return before?.data !== undefined;
      case "missing": this.entries.set(key, { status: "missing" }); return before?.status !== "missing";
      case "failed": this.entries.set(key, { ...before, status: "failed" }); return before?.status !== "failed";
    }
  }

  private changed(): void { this.version += 1; this.shown = this.read(); this.notify(); }
  talkChanges = (agent: string) => (this.talks.get(agent) ?? 0) + this.talkResyncs;
  talkWindowChanges = (agent: string) => this.talkChanges(agent) + this.talkTails;
  reportChanges = (id: string) => (this.reportEvents.get(id) ?? 0) + this.reportResyncs;
  watchRun(run: string, read: () => void): () => void {
    const listener = (ids?: ReadonlySet<string>) => { if (!ids || ids.has(run)) read(); };
    this.runListeners.add(listener);
    return () => this.runListeners.delete(listener);
  }
  runsChanged(ids?: ReadonlySet<string>): void { for (const listener of this.runListeners) listener(ids); }
  watchView(listener: (urgent: boolean) => void): () => void {
    this.viewListeners.add(listener);
    return () => this.viewListeners.delete(listener);
  }
  refreshViews(urgent: boolean): void { for (const listener of this.viewListeners) listener(urgent); }
  talkTailed(): void { this.talkTails += 1; this.notify(); }
  reportsChanged(ids?: readonly string[]): void { if (!ids) this.reportResyncs += 1; else for (const id of ids) this.reportEvents.set(id, (this.reportEvents.get(id) ?? 0) + 1); this.notify(); }
  talkChanged(agents?: readonly string[]): void { if (!agents) this.talkResyncs += 1; else for (const a of agents) this.talks.set(a, (this.talks.get(a) ?? 0) + 1); this.notify(); }
  credentialRefused(): void { this.forget(); this.setDenied(true); }
  credentialTaken(): void { this.setDenied(false); }
  replaceToken(): void { this.slowReadAt = null; this.credentialTaken(); }
  private setDenied(denied: boolean): void { if (this.denied === denied) return; if (denied) this.forget(); this.denied = denied; this.notify(); }
  /** A connection that is back before `live` turned down leaves it open, so each one is counted too. */
  setLive(state: LiveState): void {
    if (state === "open") this.connections += 1; else if (this.live === state) return;
    this.live = state; this.notify();
  }
  private queue(run: () => Promise<void>): Promise<void> { this.reading = this.reading.then(run, run); return this.reading; }

  private async fetchRoutes(routes: Want, notifyWhenUnchanged = true, keepAfter = false): Promise<boolean> {
    if (!routes.length) return false;
    const changed = (await Promise.all(routes.map(([n, id]) => this.load(n, id)))).some(Boolean);
    if (changed) this.changed(); else if (notifyWhenUnchanged) this.notify();
    if (keepAfter) this.keep();
    return changed;
  }

  invalidate(routes: Want): Promise<void> {
    return this.queue(async () => {
      const keys = new Map<string, readonly [RouteName, string?]>();
      for (const route of allowed(routes)) {
        if (agentList(route) && !hasRoute(this.wanted, route)) continue;
        const [name, id] = route, key = this.key(name, id);
        if (id === undefined || this.entries.has(key)) keys.set(key, route);
      }
      await this.fetchRoutes([...keys.values()]);
    });
  }

  /**
   * The version of the core on the other end of a stream that has just opened. It waits for the first paint only and
   * holds no other read back. A failure keeps what is known: no screen but the settings shows this route. A refresh
   * that follows reads the route itself while a screen shows it. True when the read failed and is to be asked again.
   */
  async readCore(refreshing: boolean): Promise<boolean> {
    if (refreshing && hasRoute(this.wanted, ["status"])) return false;
    await this.painted;
    const asked = ++this.asked, result = await this.source.read("status"), before = this.entries.get("status");
    if ((before?.asked ?? 0) > asked) return false;
    if (result.kind === "data") this.entries.set("status", { data: result.data, receivedAt: result.at, status: "ok", asked });
    else if (result.kind === "unchanged" && before?.status === "failed" && before.data !== undefined) this.entries.set("status", { ...before, status: "ok" });
    else return result.kind === "failed" && !result.denied;
    this.changed();
    return false;
  }

  caughtUp(cursor: string): Promise<void> {
    return this.queue(async () => {
      this.cursor = cursor; this.keep(); this.firstPaint();
      if (!this.catchingUp) return;
      this.catchingUp = false;
      await this.fetchRoutes([...this.slowDue(), ...(this.entries.has("notices") ? [] : ([["notices"]] as const))]);
    });
  }

  healable(): boolean {
    if (this.refused || this.denied) return false;
    return [...this.lists(), ["notices"] as const].some(([n, id]) => this.entries.get(this.key(n, id))?.status === "failed") || this.ensuredFailed();
  }
  ensuredFailed = () => this.ensured.some(([n, id]) => this.entries.get(this.key(n, id))?.status === "failed");
  unread(name?: RouteName): boolean {
    return this.lists().filter(([l]) => name === undefined || l === name).some(([l, id]) => { const e = this.entries.get(this.key(l, id)); return e?.status === "failed" && e.data === undefined; });
  }
  readFailed(): Promise<void> {
    return this.queue(async () => {
      const failed: (readonly [RouteName, string?])[] = [];
      for (const [key, entry] of this.entries) if (entry.status === "failed") { const colon = key.indexOf(":"); failed.push(colon < 0 ? [key as RouteName] : [key.slice(0, colon) as RouteName, key.slice(colon + 1)]); }
      await this.fetchRoutes(failed, true, true);
    });
  }

  private slowDue(): Want { const now = nowSeconds(); if (this.slowReadAt !== null && now - this.slowReadAt < SLOW_REFRESH_S - 1) return []; this.slowReadAt = now; return SLOW_ROUTES; }
  /** The ids of the routes of this name that a screen shows now. */
  wantedIds = (name: RouteName) => this.wanted.flatMap(([n, id]) => (n === name && id !== undefined ? [id] : []));
  readIds = (name: RouteName) => [...this.entries.keys()].filter((k) => k.startsWith(`${name}:`)).map((k) => k.slice(name.length + 1));
  refresh = () => this.queue(() => this.readAll());

  private async readAll(): Promise<void> {
    const slow = this.slowDue(), isPending = (r: Want[number]) => this.entries.get(this.key(r[0], r[1]))?.status === "pending";
    const withLists: Want = WORK_ONLY ? [["notices"]] : [["settings"], ["notices"]];
    const firstWave = await Promise.all([...this.lists(), ...withLists, ...slow.filter((r) => hasRoute(this.wanted, r) && !isPending(r))].map(([n, id]) => this.load(n, id)));
    const listed = firstWave.some(Boolean) || this.version === 0;
    if (listed) this.changed();
    const later = slow.filter((r) => !hasRoute(this.wanted, r) && !isPending(r));
    if (later.length) await this.afterPaint();
    this.firstPaint();
    const reread = distinct([...this.wanted, ...this.ensured]).filter((r) => !isPending(r) && !hasRoute(SLOW_ROUTES, r) && !hasRoute(withLists, r));
    const secondWave = await Promise.all([...later, ...reread].map(([n, id]) => this.load(n, id)));
    this.refreshes += 1;
    if (secondWave.some(Boolean)) this.changed(); else if (!listed) this.notify();
    this.keep();
  }

  async write<T>(send: (source: Source) => Promise<WriteResult<T>>, options: { refresh?: boolean } = {}): Promise<WriteResult<T>> {
    let result: WriteResult<T>;
    this.writing += 1;
    try { result = await send(this.source); } finally { this.writing -= 1; }
    if (result.ok && options.refresh !== false) await this.refresh();
    return result;
  }
  final = () => this.get("items", finalItems(this.finalLimit));

  readMoreFinal(): Promise<boolean> {
    let read = false;
    return this.queue(async () => {
      const limit = this.finalLimit + FINAL_LIMIT, id = finalItems(limit);
      await this.load("items", id);
      if (this.status("items", id) !== "ok") { this.entries.delete(this.key("items", id)); this.notify(); return; }
      this.entries.delete(this.key("items", finalItems(this.finalLimit))); this.finalLimit = limit; read = true;
      this.changed(); this.keep();
    }).then(() => read);
  }
  readOlderNotices(before: string): Promise<Routes["notices"] | undefined> {
    const id = noticesBefore(before), going = this.olderNotices.get(id);
    if (going) return going.page;
    const load = async (): Promise<Routes["notices"] | undefined> => {
      await this.queue(() => this.load("notices", id).then(() => undefined));
      if (this.status("notices", id) === "ok") return this.get("notices", id);
      if (!read.again) return undefined;
      read.again = false;
      return load();
    };
    const read = { page: load().finally(() => this.olderNotices.delete(id)), again: false };
    this.olderNotices.set(id, read);
    return read.page;
  }
  /** A retry pressed while an older page is being read joins that read, so if it fails the page is read once more. */
  retryOlderNotices(): void { for (const read of this.olderNotices.values()) read.again = true; }

  /** Marks every notice up to this one read. What the app holds follows as soon as the core confirms it, without waiting for the change stream. */
  async markNoticesRead(through: Notice): Promise<WriteResult<NoticeUnread>> {
    const result = await this.source.markNoticesRead(through.id);
    if (!result.ok) return result;
    const mark = { through, unread: result.data.unread };
    this.noticeMarks.push(mark);
    for (const [key, entry] of this.entries) if ((key === "notices" || key.startsWith("notices:")) && entry.data !== undefined) this.entries.set(key, { ...entry, data: readThrough(entry.data as Routes["notices"], mark) });
    this.changed();
    return result;
  }

  /** Marks the notices of the opened list. An opening, a retry or a scroll while a marking is going joins it; `failed` goes on from the page it could not read. */
  openNotices(failed?: NoticeRun): NoticeRun {
    if (this.noticeRun) return this.noticeRun;
    const list = this.get("notices"), notices = list?.notices ?? [];
    const run = failed ?? { newest: notices[0], count: list?.unread ?? 0, unread: new Set(notices.filter((n) => !n.read).map((n) => n.id)), pages: [], last: notices, failed: false, noted: false, whole: false, missed: false };
    this.noticeRun = run;
    void this.markOpened(run).finally(() => { this.noticeRun = null; });
    return run;
  }

  private async markOpened(run: NoticeRun): Promise<void> {
    while (run.unread.size < run.count && run.last.length === NOTICE_PAGE) {
      const cursor = run.last[run.last.length - 1].id, page = await this.readOlderNotices(cursor);
      run.failed = !page;
      if (!page) return this.notify();
      run.pages.push(cursor); run.last = page.notices;
      for (const n of page.notices) if (!n.read) run.unread.add(n.id);
      this.notify();
    }
    run.noted = true; run.whole = run.unread.size >= run.count;
    this.notify();
    if (!run.newest || (await this.markNoticesRead(run.newest)).ok) return;
    run.missed = true; this.notify();
  }

  private loadMissing(routes: Want, keepAfter: boolean): void {
    const missing = routes.filter(([n, id]) => !this.entries.has(this.key(n, id)));
    if (!missing.length) return;
    for (const [n, id] of missing) this.entries.set(this.key(n, id), { status: "pending" });
    void this.fetchRoutes(missing, false, keepAfter);
  }
  ensure(routes: Want): void { if (WORK_ONLY) return; this.ensured = distinct([...this.ensured, ...routes]); this.loadMissing(distinct(routes), true); }
  want(routes: Want): void {
    const previous = this.wanted;
    this.wanted = distinct(allowed(routes));
    const entering = this.wanted.filter((route) =>
      (agentList(route) || (route[0] === "agentUsage" && this.entries.has("agentUsage"))) && !hasRoute(previous, route));
    this.loadMissing(this.wanted.filter((route) => !agentList(route)), false);
    if (entering.length) void this.queue(async () => { await this.fetchRoutes(entering); });
  }
  input = () => this.shown;
  listed = () => [...(this.get("items")?.items ?? []), ...(this.final()?.items ?? [])];
  item = (id: string) => this.get("item", id) ?? this.shown.items?.find((e) => e.id === id);

  private read(): ModelInput {
    const open = this.get("items"), final = this.final()?.items ?? [], merged = [...new Map(this.listed().map((r) => [r.id, r])).values()];
    const at = this.entries.get("items")?.receivedAt ?? nowSeconds(), failed: string[] = [];
    for (const [key, entry] of this.entries) if (entry.status === "failed") failed.push(key.startsWith("settingsHistory:") ? "settingsHistory" : key.startsWith("items:final") ? "items" : key.includes(":") ? "detail" : key);
    return { items: open ? merged : undefined, agents: this.get("agents")?.agents ?? [], cardsAt: at, failed: this.offline ? [] : failed, finalMore: final.length >= this.finalLimit };
  }
}

export function useStore(store: Store): number {
  const [tick, setTick] = useState(0);
  useEffect(() => store.subscribe(() => setTick((v) => v + 1)), [store]);
  return store.version * 1_000_000 + tick;
}
export function useClock(intervalMs = 1000): number {
  const [now, setNow] = useState(nowSeconds);
  useEffect(() => { const timer = window.setInterval(() => setNow(nowSeconds()), intervalMs); return () => window.clearInterval(timer); }, [intervalMs]);
  return now;
}
