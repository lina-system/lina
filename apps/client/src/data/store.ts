import { useEffect, useState } from "preact/hooks";
import { agentFinalOf, FINAL_LIMIT, finalItems, NOTICE_PAGE, noticesBefore, type AgentTalkHistory, type Item, type Notice, type NoticeUnread, type RouteName, type Routes } from "../api/client";
import { WORK_ONLY } from "../../../web/src/mode";
import type { ModelInput } from "../model";
import { nowSeconds, type ReadResult, type Source, type WriteResult } from "./source";
import { storedTalk, type StoredCopy, type StoredRoute, type StoredSnapshot, type StoredTalk, type TalkAddress } from "./stored";

type Status = "pending" | "ok" | "missing" | "failed";
/** `asked` is the place in the order of reads of the one that gave this answer. */
interface Entry { data?: unknown; receivedAt?: number; status: Status; asked?: number; offline?: boolean; /** The storage's mark when it was asked for. Another tab's sign-out changes the mark. */ mark?: string | null; }
export type Want = readonly (readonly [RouteName, string?])[];
export type LiveState = "connecting" | "open" | "down";
export const LIST_ROUTES: Want = [["items"], ["items", finalItems()], ["agents"]];
export const AGENT_OPS_ROUTES: ReadonlySet<RouteName> = new Set(["devices", "status", "agentUsage", "connections", "settings", "settingsHistory", "settingsModels", "quota", "report", "reports", "desk", "automations", "pairings"]);
export const SLOW_ROUTES: Want = WORK_ONLY ? [] : [["settingsModels"], ["quota"]];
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
interface NoticeMark extends NoticeUnread { readonly through: Notice; readonly older: Set<string>; }
const noticeCursor = (id?: string) => (id?.startsWith("before:") ? id.slice("before:".length) : undefined);
/** The page as the core holds it after the mark. The app knows times by the second, so within one second the observed page order tells which notice is older. */
function readThrough(page: Routes["notices"], { through, unread, older }: NoticeMark, cursor?: string): Routes["notices"] {
  const allOlder = cursor !== undefined && older.has(cursor);
  const from = page.notices.findIndex((n) => n.id === through.id);
  const notices = page.notices.map((n, i) => {
    const covered = allOlder || n.at < through.at || (from >= 0 && i >= from) || older.has(n.id);
    if (covered) older.add(n.id);
    return !n.read && covered ? { ...n, read: true } : n;
  });
  return { ...page, notices, unread: Math.max(unread, notices.filter((n) => !n.read).length) };
}
export interface StoreOptions { readonly afterPaint?: () => Promise<void>; readonly stored?: StoredCopy | null; }

/** Read only while a screen shows it, and again each time one opens. */
const onlyShown = ([name, id]: Want[number]) => name === "automations" || name === "pairings" || (name === "items" && id !== undefined && agentFinalOf(id) !== null);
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
  version = 0; refreshes = 0; outgoingChanges = 0; lastOk: number | null = null; offlineSince: number | null = null; live: LiveState = "connecting"; connections = 0; writing = 0;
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
  private keptAt: { readonly cursor: string; readonly version: number; readonly mark: string | null } | null = null;
  private refused = false;
  /** The last read asked before the token was refused or given up: an answer to it or an older one proves nothing about the next token. */
  private refusedAt = 0;
  /** Counts the news that kept conversations may be out of date, for all of them and for one agent's. A read that began before the news keeps nothing. */
  private talkNews = 0; private allTalksNews = 0; private readonly agentTalksNews = new Map<string, number>();
  /** Conversations to read again, with the news that asks for it, those being read, with the news their newest read has seen, and those kept since the last news. */
  private readonly talksDue = new Map<TalkAddress, number>(); private readonly talksReading = new Map<TalkAddress, number>(); private readonly talksKept = new Set<TalkAddress>();
  private readingTalks = false;
  private readonly talks = new Map<string, number>();
  private readonly runListeners = new Set<(ids?: ReadonlySet<string>) => void>();
  private readonly viewListeners = new Set<(urgent: boolean) => void>();
  private readonly reportCards = new Set<readonly ["report", string]>();
  private readonly reportReads = new Map<string, { asked: number; change: number }>();
  private readonly reportEvents = new Map<string, number>();
  private reportResyncs = 0; private talkResyncs = 0; private talkTails = 0;
  private reading: Promise<void> = Promise.resolve();
  private noticeRun: NoticeRun | null = null; private readonly noticeMarks: NoticeMark[] = [];
  private readonly noticeAfter = new Map<string, Set<string>>();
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

  get offline(): boolean { return this.offlineSince !== null; }

  private restore(kept: StoredSnapshot): void {
    const mark = this.stored?.mark() ?? null;
    for (const [key, route] of Object.entries(kept.routes)) {
      if (WORK_ONLY && AGENT_OPS_ROUTES.has(key.split(":")[0] as RouteName)) continue;
      this.entries.set(key, { data: route.data, receivedAt: route.receivedAt, status: "ok", mark });
      if (key === "notices") this.noteNoticeOrder((route.data as Routes["notices"]).notices);
      const final = /^items:final:(\d+)$/.exec(key);
      if (final) this.finalLimit = Number(final[1]);
    }
    this.lastOk = this.entries.get("items")?.receivedAt ?? null; this.catchingUp = true; this.version = 1;
  }

  private keep(): void {
    if (!this.stored || this.refused || this.denied || this.cursor === null) return;
    const mark = this.stored.mark();
    if (this.keptAt?.cursor === this.cursor && this.keptAt.version === this.version && this.keptAt.mark === mark) return;
    for (const entry of this.entries.values()) if (entry.status === "failed" && entry.data !== undefined) return;
    for (const [name, id] of this.lists()) { const entry = this.entries.get(this.key(name, id)); if (entry?.data === undefined || entry.mark !== mark) return; }
    const routes: Record<string, StoredRoute> = {};
    for (const [name, id] of [...this.lists(), ["notices"] as const, ...this.wanted]) {
      // A kept `status` would name the version of a core that may have been updated since, a kept `quota` an account's id and plan, and kept `settingsModels` would say that a service is used up which has reset since.
      if (name === "status" || name === "settings" || name === "settingsHistory" || name === "settingsModels" || name === "agentUsage" || name === "connections" || name === "quota") continue;
      const key = this.key(name, id), entry = this.entries.get(key);
      if (entry?.data !== undefined && entry.mark === mark) routes[key] = { data: entry.data, receivedAt: entry.receivedAt };
    }
    this.stored.save({ cursor: this.cursor, owner: null, routes });
    this.keptAt = { cursor: this.cursor, version: this.version, mark };
  }

  private forget(): void { this.stored?.clear(); this.keptAt = null; this.refused = true; this.refusedAt = this.asked; this.allTalksNews = ++this.talkNews; this.talksDue.clear(); this.talksKept.clear(); this.noticeAfter.clear(); }
  /** Nothing read before the next sign-in is kept on this device, also when its answer arrives late. */
  signOut(): void { this.forget(); }
  /** Drops the saved copy whoever saved it: someone else signs in here. */
  dropCopy(): void { this.stored?.clear(true); this.keptAt = null; }

  talkCopy = (address: TalkAddress): StoredTalk | undefined => this.stored?.loadTalks()[address];

  async readTalk(address: TalkAddress): Promise<ReadResult<AgentTalkHistory>> {
    const begun = this.talkNews, mark = this.stored?.mark(), id = address.slice(address.indexOf(":") + 1);
    this.talksReading.set(address, begun);
    const result = await (address.startsWith("goal:") ? this.source.itemTalkHistory(id) : this.source.agentTalkHistory(id));
    if (this.talksReading.get(address) === begun) this.talksReading.delete(address);
    if (result.kind === "failed" && result.denied) this.forget();
    // Without an answer a conversation that is due stays due until the core is reached again.
    else if (this.stored && !(result.kind === "failed" && result.offline)) this.keepTalk(this.stored, address, result, begun, mark === this.stored.mark());
    return result;
  }

  private keepTalk(stored: StoredCopy, address: TalkAddress, result: ReadResult<AgentTalkHistory>, begun: number, signedIn: boolean): void {
    const agent = result.kind === "data" ? result.data.agent : "", news = Math.max(this.allTalksNews, this.agentTalksNews.get(agent) ?? 0);
    // A copy can also have been dropped for room.
    const kept = this.talksKept.has(address) && this.talkCopy(address) !== undefined;
    if (news > begun || !signedIn) {
      if (!this.refused && !kept) this.talksAgain([address]);
      return;
    }
    this.talksDue.delete(address);
    // A running reply is read many times a second, and its end is news.
    if (result.kind === "data" && kept && result.data.messages.some((m) => m.state === "running")) return;
    const { [address]: _before, ...talks } = stored.loadTalks();
    const keeps = result.kind === "data" && result.data.messages.length > 0;
    if (keeps) this.talksKept.add(address); else this.talksKept.delete(address);
    stored.saveTalks(keeps ? { ...talks, [address]: storedTalk(result.data, result.at) } : talks);
  }

  /**
   * A message can be forgotten while this device is away, and nothing says so on return. Each time the core is reached,
   * and when a conversation of these agents changes, its copy goes first and is read again.
   */
  talksDoubted(agents?: readonly string[]): void {
    if (!this.stored) return;
    this.talkNews += 1;
    if (agents) for (const agent of agents) this.agentTalksNews.set(agent, this.talkNews); else this.allTalksNews = this.talkNews;
    const kept = Object.entries(this.stored.loadTalks()) as [TalkAddress, StoredTalk][];
    const doubted = kept.filter(([, talk]) => !agents || agents.includes(talk.history.agent));
    if (doubted.length) this.stored.saveTalks(Object.fromEntries(kept.filter((each) => !doubted.includes(each))));
    for (const [address] of doubted) this.talksKept.delete(address);
    // A read under way may still fail with the old connection, so what was due before is due anew.
    this.talksAgain([...doubted.map(([address]) => address), ...(agents ? [] : this.talksDue.keys())]);
  }

  private talksAgain(addresses: readonly TalkAddress[]): void {
    for (const address of addresses) this.talksDue.set(address, this.talkNews);
    if (this.talksDue.size && !this.readingTalks) void this.readTalksAgain();
  }

  private async readTalksAgain(): Promise<void> {
    this.readingTalks = true;
    await this.afterPaint();
    // An open conversation reads itself on the same news, and its answer settles this one.
    const next = () => [...this.talksDue].find(([address, news]) => (this.talksReading.get(address) ?? -1) < news)?.[0];
    for (let address = next(); address !== undefined; address = next()) {
      const begun = this.talkNews, result = await this.readTalk(address);
      // News since means that the core was reached again, and only the old connection failed.
      if (result.kind === "failed" && result.offline && begun === this.talkNews) break;
    }
    this.readingTalks = false;
  }

  private key = (name: RouteName, id?: string) => (id === undefined ? name : `${name}:${id}`);
  private lists = (): Want => [["items"], ["items", finalItems(this.finalLimit)], ["agents"]];
  get<N extends RouteName>(name: N, id?: string): Routes[N] | undefined { return this.entries.get(this.key(name, id))?.data as Routes[N] | undefined; }
  receivedAt(name: RouteName, id?: string): number | undefined { return this.entries.get(this.key(name, id))?.receivedAt; }
  status(name: RouteName, id?: string): Status { return this.entries.get(this.key(name, id))?.status ?? "pending"; }
  /** Its last read never reached the core. */
  unreached(name: RouteName, id?: string): boolean { const entry = this.entries.get(this.key(name, id)); return entry?.status === "failed" && entry.offline === true; }
  subscribe(listener: () => void): () => void { this.listeners.add(listener); return () => this.listeners.delete(listener); }
  notify(): void { for (const listener of this.listeners) listener(); }

  private async load(name: RouteName, id?: string): Promise<boolean> {
    if (WORK_ONLY && AGENT_OPS_ROUTES.has(name)) return false;
    const key = this.key(name, id), marked = this.noticeMarks.length, asked = ++this.asked, mark = this.stored?.mark() ?? null;
    if (name === "report" && id) {
      this.reportReads.set(id, { asked, change: this.reportChanges(id) });
      const entry = this.entries.get(key);
      if (entry?.status === "failed") this.entries.set(key, { ...entry, status: "pending" });
    }
    const result = await this.source.read(name, id), before = this.entries.get(key);
    if (name === "report" && id && this.reportReads.get(id)?.asked !== asked) return false;
    if (result.kind === "data" || result.kind === "unchanged") { if (asked > this.refusedAt) { this.refused = false; this.setDenied(false); } }
    else if (result.kind === "failed" && result.denied) this.credentialRefused();
    if (name === "items" && id === undefined) {
      this.offlineSince = result.kind === "failed" && result.offline ? (this.offlineSince ?? result.at) : null; this.boardFailed = result.kind === "failed";
      if (result.kind === "data" || result.kind === "unchanged") this.lastOk = result.at;
    }
    // `readCore` runs beside the queue, and `loadMissing` can overlap a refresh of the first notice page, so an answer to an older read must not replace a newer one.
    if ((name === "status" || (name === "notices" && id === undefined)) && (before?.asked ?? 0) > asked) return false;
    switch (result.kind) {
      case "data": {
        // A read can still hold as unread what was marked after it set out, so every marking confirmed since then is applied.
        const data = name === "notices" ? (() => {
          const page = result.data as Routes["notices"], cursor = noticeCursor(id);
          this.noteNoticeOrder(page.notices, cursor);
          // A burst can replace the whole first page; link its tail to the newest known notice it pushed off.
          const prevPage = before?.data as Routes["notices"] | undefined;
          if (id === undefined && prevPage && page.notices.length === NOTICE_PAGE) {
            const ids = new Set(page.notices.map((n) => n.id));
            const prev = prevPage.notices.find((n) => !ids.has(n.id));
            const last = page.notices[page.notices.length - 1];
            if (prev && prev.at <= last.at) this.linkNotice(last.id, prev.id);
          }
          return this.noticeMarks.slice(marked).reduce((cur, mark) => readThrough(cur, mark, cursor), page);
        })() : result.data;
        this.entries.set(key, { data, receivedAt: result.at, status: "ok", asked, mark });
        return true;
      }
      case "unchanged":
        // The core leaves the reading's time out of its ETag, and a node's silence is judged by that time.
        if (name === "devices" && before?.data !== undefined) {
          const held = before.data as Routes["devices"], passed = Math.max(0, result.at - (before.receivedAt ?? result.at));
          this.entries.set(key, { data: { ...held, at: held.at + passed }, receivedAt: result.at, status: "ok", mark });
          return true;
        }
        // Of the other lists only the to-dos are shown with the time they were last confirmed. The quota counts from the answer that brought its own time.
        this.entries.set(key, { ...before, receivedAt: name === "items" ? result.at : before?.receivedAt, status: before?.data === undefined ? "pending" : "ok", mark });
        return before?.status !== "ok" && before?.data !== undefined;
      case "missing": this.entries.set(key, { status: "missing" }); return before?.status !== "missing";
      case "failed": this.entries.set(key, { ...before, status: "failed", offline: result.offline }); return before?.status !== "failed";
    }
  }

  private changed(): void { this.version += 1; this.shown = this.read(); this.notify(); }
  talkChanges = (agent: string) => (this.talks.get(agent) ?? 0) + this.talkResyncs;
  talkWindowChanges = (agent: string) => this.talkChanges(agent) + this.talkTails;
  reportChanges = (id: string) => (this.reportEvents.get(id) ?? 0) + this.reportResyncs;
  /** A card and its viewer share a read. Only the cards still in view follow changes. */
  watchReportCard(id: string): () => void {
    if (WORK_ONLY) return () => {};
    const route = ["report", id] as const;
    this.reportCards.add(route);
    this.loadMissing([route], true);
    return () => { this.reportCards.delete(route); };
  }
  private reportDue(id: string): boolean {
    return (this.reportReads.get(id)?.change ?? 0) !== this.reportChanges(id);
  }
  // A card or click can already have started a fresh read while a refresh waited.
  private reportReadSince([name, id]: Want[number], since: number): boolean {
    return name === "report" && id !== undefined && (this.reportReads.get(id)?.asked ?? 0) > since && !this.reportDue(id) && this.status(name, id) !== "failed";
  }
  private hiddenReport(route: Want[number]): boolean {
    return route[0] === "report" && !route[1]?.includes("@") && !hasRoute(this.wanted, route) && !hasRoute([...this.reportCards], route);
  }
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
  /** The core's notification record may have changed with no data change: it sent some, or the stream missed events. */
  outgoingChanged(): void { this.outgoingChanges += 1; this.notify(); }
  talkTailed(): void { this.talkTails += 1; this.notify(); }
  reportsChanged(ids?: readonly string[]): void { if (!ids) this.reportResyncs += 1; else for (const id of ids) this.reportEvents.set(id, (this.reportEvents.get(id) ?? 0) + 1); this.notify(); }
  talkChanged(agents?: readonly string[]): void { if (!agents) this.talkResyncs += 1; else for (const a of agents) this.talks.set(a, (this.talks.get(a) ?? 0) + 1); this.notify(); }
  credentialRefused(): void { this.forget(); this.setDenied(true); }
  credentialTaken(): void { this.setDenied(false); }
  /**
   * What could not be read with the old token says nothing about the new one: it counts as not read yet, and what the
   * screen wants is asked for again.
   */
  replaceToken(): void {
    this.keptAt = null; this.slowReadAt = null;
    for (const [key, entry] of this.entries) if (entry.status === "failed" && entry.data === undefined) this.entries.delete(key);
    this.wanted = [];
    this.credentialTaken();
  }
  private setDenied(denied: boolean): void { if (this.denied === denied) return; if (denied) this.forget(); this.denied = denied; this.notify(); }
  /** A connection that is back before `live` turned down leaves it open, so each one is counted too. */
  setLive(state: LiveState): void {
    if (state === "open") this.connections += 1; else if (this.live === state) return;
    this.live = state; this.notify();
  }
  private queue(run: () => Promise<void>): Promise<void> { this.reading = this.reading.then(run, run); return this.reading; }

  /**
   * Brings an item no screen shows up to date after `lists` were read. The core marks an item seen when it is read by
   * id (lina#177), so its row is taken from those lists, which hold the same data, and it is read only when none does.
   */
  private async loadBehind(id: string, lists: Want): Promise<boolean> {
    const read = lists.map(([n, of]) => this.entries.get(this.key(n, of))).filter((e) => e?.status === "ok");
    for (const list of read) {
      const row = (list!.data as Routes["items"]).items.find((each) => each.id === id);
      if (!row) continue;
      const key = this.key("item", id), before = this.entries.get(key);
      this.entries.set(key, { data: row, receivedAt: list!.receivedAt, status: "ok", mark: list!.mark });
      return before?.data !== row;
    }
    return this.load("item", id);
  }
  private isBehind = (route: Want[number]) => route[0] === "item" && !hasRoute(this.wanted, route);

  private async fetchRoutes(routes: Want, notifyWhenUnchanged = true, keepAfter = false): Promise<boolean> {
    if (!routes.length) return false;
    const lists = routes.filter(([n]) => n === "items"), behind = lists.length ? routes.filter(this.isBehind) : [];
    const read = await Promise.all(routes.filter((r) => !behind.includes(r)).map(([n, id]) => this.load(n, id)));
    if (behind.length) read.push(...(await Promise.all(behind.map(([, id]) => this.loadBehind(id!, lists)))));
    const changed = read.some(Boolean);
    if (changed) this.changed(); else if (notifyWhenUnchanged) this.notify();
    if (keepAfter) this.keep();
    return changed;
  }

  invalidate(routes: Want): Promise<void> {
    const started = this.asked;
    return this.queue(async () => {
      const keys = new Map<string, readonly [RouteName, string?]>();
      for (const route of allowed(routes)) {
        if (this.hiddenReport(route) || this.reportReadSince(route, started) || (onlyShown(route) && !hasRoute(this.wanted, route))) continue;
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
    // A pairing is announced once, so a read of it that failed is not made up for by a later event.
    const visible = this.wanted.filter(([name]) => name === "pairings" || name === "report");
    return [...this.lists(), ["notices"] as const, ...visible].some(([n, id]) => this.entries.get(this.key(n, id))?.status === "failed") || this.ensuredFailed();
  }
  ensuredFailed = () => [...this.ensured, ...this.reportCards].some(([n, id]) => this.entries.get(this.key(n, id))?.status === "failed");
  unread(name?: RouteName): boolean {
    return this.lists().filter(([l]) => name === undefined || l === name).some(([l, id]) => { const e = this.entries.get(this.key(l, id)); return e?.status === "failed" && e.data === undefined; });
  }
  readFailed(): Promise<void> {
    return this.queue(async () => {
      const failed: (readonly [RouteName, string?])[] = [];
      for (const [key, entry] of this.entries) if (entry.status === "failed") { const colon = key.indexOf(":"); failed.push(colon < 0 ? [key as RouteName] : [key.slice(0, colon) as RouteName, key.slice(colon + 1)]); }
      await this.fetchRoutes(failed.filter((route) => !this.hiddenReport(route)), true, true);
    });
  }

  private slowDue(): Want { const now = nowSeconds(); if (this.slowReadAt !== null && now - this.slowReadAt < SLOW_REFRESH_S - 1) return []; this.slowReadAt = now; return SLOW_ROUTES; }
  /** The ids of the routes of this name that a screen shows now. */
  wantedIds = (name: RouteName) => this.wanted.flatMap(([n, id]) => (n === name && id !== undefined ? [id] : []));
  readIds = (name: RouteName) => [...this.entries.keys()].filter((k) => k.startsWith(`${name}:`)).map((k) => k.slice(name.length + 1));
  refresh = () => {
    const started = this.asked;
    return this.queue(() => this.readAll(started));
  };

  private async readAll(started: number): Promise<void> {
    const slow = this.slowDue(), isPending = (r: Want[number]) => this.entries.get(this.key(r[0], r[1]))?.status === "pending";
    const withLists: Want = WORK_ONLY ? [["notices"]] : [["settings"], ["notices"]];
    const firstWave = await Promise.all([...this.lists(), ...withLists, ...slow.filter((r) => hasRoute(this.wanted, r) && !isPending(r))].map(([n, id]) => this.load(n, id)));
    const listed = firstWave.some(Boolean) || this.version === 0;
    if (listed) this.changed();
    const later = slow.filter((r) => !hasRoute(this.wanted, r) && !isPending(r));
    if (later.length) await this.afterPaint();
    this.firstPaint();
    const cards = [...this.reportCards].filter(([, id]) => this.reportDue(id) || this.status("report", id) === "failed");
    const reread = distinct([...this.wanted, ...this.ensured, ...cards]).filter((r) => {
      if (r[0] === "report" && r[1] && this.reportDue(r[1])) return true;
      return !this.reportReadSince(r, started) && !isPending(r) && !hasRoute(SLOW_ROUTES, r) && !hasRoute(withLists, r);
    });
    const itemLists = this.lists().filter(([n]) => n === "items");
    const secondWave = await Promise.all([...later, ...reread].map((r) => (this.isBehind(r) ? this.loadBehind(r[1]!, itemLists) : this.load(r[0], r[1]))));
    this.refreshes += 1;
    if (secondWave.some(Boolean)) this.changed(); else if (!listed) this.notify();
    this.keep();
  }

  /** Counts a write that answers in a form of its own. A page is not reloaded for a new build while `writing` is above zero. */
  async whileWriting<T>(send: () => Promise<T>): Promise<T> {
    this.writing += 1;
    try { return await send(); } finally { this.writing -= 1; }
  }
  async write<T>(send: (source: Source) => Promise<WriteResult<T>>, options: { refresh?: boolean } = {}): Promise<WriteResult<T>> {
    const result = await this.whileWriting(() => send(this.source));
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

  private linkNotice(newer: string, older: string): void {
    if (newer === older) return;
    let next = this.noticeAfter.get(newer);
    if (next?.has(older) || this.olderFrom(older).has(newer)) return;
    if (!next) this.noticeAfter.set(newer, (next = new Set()));
    next.add(older);
  }
  private noteNoticeOrder(notices: readonly Notice[], cursor?: string): void {
    if (cursor && notices.length) this.linkNotice(cursor, notices[0].id);
    for (let i = 0; i + 1 < notices.length; i += 1) this.linkNotice(notices[i].id, notices[i + 1].id);
  }
  private olderFrom(id: string): Set<string> {
    const older = new Set([id]);
    for (const cur of older) for (const next of this.noticeAfter.get(cur) ?? []) older.add(next);
    return older;
  }

  /** Marks every notice up to this one read. What the app holds follows as soon as the core confirms it, without waiting for the change stream. */
  async markNoticesRead(through: Notice): Promise<WriteResult<NoticeUnread>> {
    const result = await this.source.markNoticesRead(through.id);
    if (!result.ok) return result;
    const mark: NoticeMark = { through, unread: result.data.unread, older: this.olderFrom(through.id) };
    this.noticeMarks.push(mark);
    let before: number;
    do {
      before = mark.older.size;
      for (const [key, entry] of this.entries) {
        if ((key !== "notices" && !key.startsWith("notices:")) || entry.data === undefined) continue;
        const cursor = key.startsWith("notices:") ? noticeCursor(key.slice("notices:".length)) : undefined;
        this.entries.set(key, { ...entry, data: readThrough(entry.data as Routes["notices"], mark, cursor) });
      }
    } while (mark.older.size > before);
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

  private loadMissing(routes: Want, keepAfter: boolean, previous: Want = []): void {
    const missing = routes.filter((route) => {
      const [name, id] = route, entry = this.entries.get(this.key(name, id));
      if (!entry) return true;
      if (name !== "report" || !id) return false;
      // Healing skips hidden cards. Retry on entry, but never on every render of a failed viewer.
      return this.reportDue(id) || (entry.status === "failed" && !this.denied && !hasRoute(previous, route));
    });
    if (!missing.length) return;
    for (const [n, id] of missing) this.entries.set(this.key(n, id), { ...this.entries.get(this.key(n, id)), status: "pending" });
    void this.fetchRoutes(missing, false, keepAfter);
  }
  ensure(routes: Want): void { if (WORK_ONLY) return; this.ensured = distinct([...this.ensured, ...routes]); this.loadMissing(distinct(routes), true); }
  want(routes: Want): void {
    const previous = this.wanted;
    this.wanted = distinct(allowed(routes));
    // An item opened again is read again: the read is what drops its waiting notifications in the core (lina#177).
    const entering = this.wanted.filter((route) =>
      (onlyShown(route) || ((route[0] === "agentUsage" || route[0] === "item") && this.entries.has(this.key(...route)))) && !hasRoute(previous, route));
    this.loadMissing(this.wanted.filter((route) => !onlyShown(route)), false, previous);
    if (entering.length) void this.queue(async () => { await this.fetchRoutes(entering); });
  }
  input = () => this.shown;
  listed = () => [...(this.get("items")?.items ?? []), ...(this.final()?.items ?? [])];
  /** Every item this device holds: the listed ones and those read by their address, each once and as `item` gives it. */
  known = (): Item[] => {
    const read = [...this.entries].flatMap(([key, { data }]) => (key.startsWith("item:") && data ? [data as Item] : []));
    return [...new Map([...this.listed(), ...read].map((each) => [each.id, each])).values()];
  };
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
