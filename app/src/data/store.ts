import { useEffect, useState } from "preact/hooks";
import { FINAL_LIMIT, finalItems, type Approval, type ApprovalDecision, type ApprovalResolved, type ItemDetail, type RouteName, type Routes, type WorkCardDetail } from "../api/client";
import { WORK_ONLY } from "../mode";
import type { ModelInput } from "../model";
import { devicesView, itemDetail, recordView, workCardDetail, type RecordView } from "../model/items";
import { nowSeconds, type Source, type WriteResult } from "./source";
import type { StoredCopy, StoredRoute, StoredSnapshot } from "./stored";

type Status = "pending" | "ok" | "missing" | "failed";

interface Entry {
  data?: unknown;
  receivedAt?: number;
  status: Status;
}

export type Want = readonly (readonly [RouteName, string?])[];

/** The routes once each, in order. */
function distinct(routes: Want): Want {
  const seen = new Set<string>();
  return routes.filter(([name, id]) => {
    const key = id === undefined ? name : `${name}:${id}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

/** The change stream: not opened yet, open (the screens are current), or down (they may be stale). */
export type LiveState = "connecting" | "open" | "down";

/**
 * The lists the first refresh reads: the open rows, the final (done) rows and the agents. Every screen's lists are drawn
 * from these through the record adapter (model/items.ts). The final rows are read one page at first; the store reads
 * them as far as the finished group asked (Store.lists).
 */
export const LIST_ROUTES: Want = [["items"], ["items", finalItems()], ["agents"]];

/** Store routes a work-only install must never read: machines, status, settings and reports. */
export const AGENT_OPS_ROUTES: ReadonlySet<RouteName> = new Set(["devices", "modelsState", "checks", "settings", "settingsHistory", "settingsModels", "report", "reports"]);

/**
 * Machines, OCX's models and links, the hub's own checks and the settings' OCX model list change slowly: read on the same
 * refresh trigger, at most once a minute. A work-only build reads none of them.
 */
export const SLOW_ROUTES: Want = WORK_ONLY ? [] : [["devices"], ["modelsState"], ["checks"], ["settingsModels"]];
export const SLOW_REFRESH_S = 60;

/** How many finished cards the work tab shows before its fold. */
export const FINISHED_SHOWN = 5;

export interface StoreOptions {
  /**
   * Resolves once the browser has drawn what the last change showed; reads the open screen does not draw wait for it.
   * The page passes nextPaint; without it they follow the lists at once.
   */
  readonly afterPaint?: () => Promise<void>;
  /** The copy of the store kept on this device (lina-app#194); none for the synthetic scene and tests. */
  readonly stored?: StoredCopy | null;
}

/** The frame after the next one, or a tenth of a second when no frame comes (a hidden tab draws none). */
export function nextPaint(): Promise<void> {
  return new Promise((resolve) => {
    const timer = window.setTimeout(resolve, 100);
    window.requestAnimationFrame(() =>
      window.setTimeout(() => {
        window.clearTimeout(timer);
        resolve();
      }, 0),
    );
  });
}

/**
 * The last answer of every route the screens read. A read that returns 304 keeps the same objects, so the
 * screens keep their rows, selection and scroll; only routes that changed bump the version.
 */
export class Store {
  version = 0;
  /** Finished refreshes; a line that lasts "until the next refresh" remembers the count it was drawn at. */
  refreshes = 0;
  lastOk: number | null = null;
  offline = false;
  live: LiveState = "connecting";
  /** The board's last read failed while the core answered: the stream alone does not make the screens current. */
  boardFailed = false;
  /** The core refused the token (a 401 or 403): it is missing or wrong, and nothing will read until it changes. */
  denied = false;
  private readonly entries = new Map<string, Entry>();
  private readonly listeners = new Set<() => void>();
  /** Approvals the talk stream asked for that no read of the list begun since has answered. */
  private readonly asked = new Map<string, Approval>();
  /** Every approval this page was shown, decided ones too: the history keeps only a decided one's summary. */
  private readonly seen = new Map<string, Approval>();
  private wanted: Want = [];
  /** Routes a screen read once with ensure (a stopped card comments): read again with every read of the lists, so a resync leaves them current. */
  private ensured: Want = [];
  private slowReadAt: number | null = null;
  /**
   * How many final rows the lists read (lina-app#295): one page, and a page more each time the finished group asks. The
   * contract pages them by `limit` alone, so a later page is a larger read, and every read of the lists asks for it.
   */
  private finalLimit = FINAL_LIMIT;
  private shown: ModelInput;
  private readonly afterPaint: () => Promise<void>;
  private firstPaint: () => void = () => {};
  /**
   * The first refresh has landed, its lists on screen: what no screen draws (the change stream, the push key) may start.
   * A store opened from its kept copy says so once the stream has caught up instead, so nothing is read before it.
   */
  readonly painted: Promise<void> = new Promise((resolve) => (this.firstPaint = resolve));
  /**
   * The cursor of the kept copy the store opened from (lina-app#194): the stream resumes there and the routes it names
   * are read, instead of every list. Null: no copy, the first refresh reads them all.
   */
  readonly restored: string | null;
  /** The screens show the kept copy and the stream has not caught up since: the freshness line says how old it is. */
  catchingUp = false;
  private readonly stored: StoredCopy | null;
  /** The last stream cursor whose reads have landed, and what the kept copy was last written with. */
  private cursor: string | null = null;
  private keptAt: { readonly cursor: string; readonly version: number } | null = null;
  /** The core refused the credential since a read last answered: nothing is kept (an open socket may still send). */
  private refused = false;
  /**
   * How many times the stream said a turn was added to each agent's app conversation, and how many resyncs said any
   * may have been (lina-app#205). The conversations are not snapshot routes: the agent's row and open window read them
   * themselves, again whenever this count moves.
   */
  private readonly talks = new Map<string, number>();
  /**
   * How many times the stream said each report changed, and how many resyncs said any may have (lina#263). A Desk sync
   * that replaces only a report's images sends the event and leaves its version, time and body as they were, so the
   * open viewer reads its images again at this count (lina-app#114).
   */
  private readonly reportEvents = new Map<string, number>();
  private reportResyncs = 0;
  private talkResyncs = 0;
  private talkTails = 0;

  constructor(
    readonly source: Source,
    options: StoreOptions = {},
  ) {
    this.afterPaint = options.afterPaint ?? (() => Promise.resolve());
    this.stored = options.stored ?? null;
    const kept = this.stored?.load() ?? null;
    this.restored = kept?.cursor ?? null;
    if (kept) this.restore(kept);
    this.shown = this.read();
  }

  /** The kept copy on screen at once, before anything is read; the stream says what changed since. */
  private restore(kept: StoredSnapshot): void {
    for (const [key, route] of Object.entries(kept.routes)) {
      const name = key.split(":")[0] as RouteName;
      if (WORK_ONLY && AGENT_OPS_ROUTES.has(name)) continue;
      this.entries.set(key, { data: route.data, receivedAt: route.receivedAt, status: "ok" });
      // The copy holds the final rows as far as they were paged: the lists go on reading that far.
      const final = /^items:final:(\d+)$/.exec(key);
      if (final) this.finalLimit = Number(final[1]);
    }
    this.lastOk = this.entries.get("items")?.receivedAt ?? null;
    this.catchingUp = true;
    this.version = 1;
  }

  /**
   * Writes the kept copy at the stream's cursor: the lists, the slow routes and the open screen's routes as last read.
   * Not while the credential is refused, and not again for the same state.
   */
  private keep(): void {
    if (!this.stored || this.refused || this.denied || this.cursor === null) return;
    if (this.keptAt?.cursor === this.cursor && this.keptAt.version === this.version) return;
    // A route whose last read failed still holds older data: a copy written now would carry it as current under a
    // cursor past the change it missed. The earlier copy stays; it is consistent at its own cursor.
    for (const entry of this.entries.values()) if (entry.status === "failed" && entry.data !== undefined) return;
    // A list that never answered would be missing from the copy while the cursor says nothing changed: a page opened from
    // it would not read that list until some event named it. Without every list there is no copy.
    for (const [name, id] of this.lists()) if (this.entries.get(this.key(name, id))?.data === undefined) return;
    const routes: Record<string, StoredRoute> = {};
    for (const [name, id] of [...this.lists(), ...SLOW_ROUTES, ...this.wanted]) {
      // The settings' writes need the ETag of the read that is on screen, which a kept copy does not hold.
      if (name === "settings" || name === "settingsHistory") continue;
      const key = this.key(name, id);
      const entry = this.entries.get(key);
      if (entry?.data === undefined) continue;
      routes[key] = { data: entry.data, receivedAt: entry.receivedAt };
    }
    this.stored.save({ cursor: this.cursor, owner: null, routes });
    this.keptAt = { cursor: this.cursor, version: this.version };
  }

  /** The core refused the credential: the kept copy goes, and nothing is written until a read answers again. */
  private forget(): void {
    this.stored?.clear();
    this.keptAt = null;
    this.refused = true;
  }

  private key(name: RouteName, id?: string): string {
    return id === undefined ? name : `${name}:${id}`;
  }

  /** LIST_ROUTES with the final rows as far as they were paged. */
  private lists(): Want {
    return [["items"], ["items", finalItems(this.finalLimit)], ["agents"]];
  }

  get<N extends RouteName>(name: N, id?: string): Routes[N] | undefined {
    return this.entries.get(this.key(name, id))?.data as Routes[N] | undefined;
  }

  status(name: RouteName, id?: string): Status {
    return this.entries.get(this.key(name, id))?.status ?? "pending";
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** One read of a route. */
  private async load(name: RouteName, id?: string): Promise<boolean> {
    if (WORK_ONLY && AGENT_OPS_ROUTES.has(name)) return false;
    const key = this.key(name, id);
    // A read of the approvals that begins now speaks for what the stream has asked up to here.
    const asked = name === "approvals" ? [...this.asked.keys()] : [];
    const result = await this.source.read(name, id);
    let superseded = false;
    if (result.kind === "data" || result.kind === "unchanged") for (const requestId of asked) superseded = this.asked.delete(requestId) || superseded;
    // What the store holds when the answer lands: another read of the route may have landed meanwhile.
    const before = this.entries.get(key);
    if (result.kind === "data" || result.kind === "unchanged") {
      this.refused = false;
      this.setDenied(false);
    } else if (result.kind === "failed" && result.denied) {
      // A 401 or 403 is the core's own answer: the token is missing or wrong.
      this.credentialRefused();
    }
    // The open rows are the page's one read of the record: their answer says whether the core is reached.
    if (name === "items" && id === undefined) {
      this.offline = result.kind === "failed" && result.offline;
      this.boardFailed = result.kind === "failed";
      if (result.kind === "data" || result.kind === "unchanged") this.lastOk = result.at;
    }
    switch (result.kind) {
      case "data":
        this.entries.set(key, { data: result.data, receivedAt: result.at, status: "ok" });
        return true;
      case "unchanged":
        if (before?.status === "ok") return superseded;
        this.entries.set(key, { ...before, status: before?.data === undefined ? "pending" : "ok" });
        return before?.data !== undefined;
      case "missing":
        this.entries.set(key, { status: "missing" });
        return before?.status !== "missing";
      case "failed":
        this.entries.set(key, { ...before, status: "failed" });
        return before?.status !== "failed";
    }
  }

  private changed(): void {
    this.version += 1;
    this.shown = this.read();
    this.notify();
  }

  /** The pending approvals, of one agent or of all: the core's list, then what the stream asked since. */
  approvals(agent?: string): readonly Approval[] {
    const listed = this.get("approvals")?.approvals ?? [];
    const all = [...listed, ...[...this.asked.values()].filter((each) => !listed.some((other) => other.request_id === each.request_id))];
    for (const each of all) this.seen.set(each.request_id, each);
    return agent === undefined ? all : all.filter((each) => each.agent === agent);
  }

  /** The approval this page was shown whose masked summary a history entry of the agent's keeps. */
  seenApproval(agent: string, summary: string): Approval | undefined {
    return [...this.seen.values()].reverse().find((each) => each.agent === agent && each.action_summary === summary);
  }

  /** The talk stream asked for an approval (`approval.request`). */
  approvalAsked(approval: Approval): void {
    this.asked.set(approval.request_id, approval);
    this.notify();
  }

  /** Sends the person's decision on the content they saw, then reads the list again, taken or refused. */
  async resolveApproval(approval: Approval, decision: ApprovalDecision["decision"]): Promise<WriteResult<ApprovalResolved>> {
    const result = await this.source.resolveApproval(approval.request_id, { content_version: approval.content_version, decision });
    if (result.ok) {
      this.asked.delete(approval.request_id);
      const entry = this.entries.get("approvals");
      const data = entry?.data as Routes["approvals"] | undefined;
      if (data) this.entries.set("approvals", { ...entry!, data: { ...data, approvals: data.approvals.filter((each) => each.request_id !== approval.request_id) } });
      this.changed();
    }
    await this.invalidate([["approvals"]]);
    return result;
  }

  /** The count of changes to an agent's app conversation: a screen that shows it reads it again when this moves. */
  talkChanges(agent: string): number {
    return (this.talks.get(agent) ?? 0) + this.talkResyncs;
  }

  /**
   * What the open conversation reads its history again at: the changes above, and the first tail. The rows' last lines
   * leave the tail out: reading all of them again would double the first screen's history reads (lina-app#162).
   */
  talkWindowChanges(agent: string): number {
    return this.talkChanges(agent) + this.talkTails;
  }

  /** The count of change events for a report, resyncs included: an open report's images are read again when it moves. */
  reportChanges(id: string): number {
    return (this.reportEvents.get(id) ?? 0) + this.reportResyncs;
  }

  /** The stream said these reports changed, or with none, that any may have (a resync). */
  reportsChanged(ids?: readonly string[]): void {
    if (!ids) this.reportResyncs += 1;
    else for (const id of ids) this.reportEvents.set(id, (this.reportEvents.get(id) ?? 0) + 1);
    this.notify();
  }

  /** The first tail came: a turn another device finished after a history was read is in no event, so a window reads again (lina-app#209). */
  talkTailed(): void {
    this.talkTails += 1;
    this.notify();
  }

  /** A turn was added to these agents' app conversations, or with no agents, to any of them (a resync). */
  talkChanged(agents?: readonly string[]): void {
    if (!agents) this.talkResyncs += 1;
    else for (const agent of agents) this.talks.set(agent, (this.talks.get(agent) ?? 0) + 1);
    this.notify();
  }

  /** Redraw without a data change: the stream's state moved. */
  notify(): void {
    for (const listener of this.listeners) listener();
  }

  /** The core refused the token (a 401 or 403 on a read, or the stream turned away at the upgrade): the kept copy goes and nothing reads until it changes. */
  credentialRefused(): void {
    this.forget();
    this.setDenied(true);
  }

  /** The stream opened or the person came back (the tab shown, online again): the next read may ask again. */
  credentialTaken(): void {
    this.setDenied(false);
  }

  /** The person submitted a token. A refusal does not make the slow routes wait out their minute. */
  replaceToken(): void {
    this.slowReadAt = null;
    this.credentialTaken();
  }

  private setDenied(denied: boolean): void {
    if (this.denied === denied) return;
    if (denied) this.forget();
    this.denied = denied;
    this.notify();
  }

  setLive(state: LiveState): void {
    if (this.live === state) return;
    this.live = state;
    this.notify();
  }

  /**
   * Refreshes and invalidations run one at a time, in the order they were asked for: an older read never lands over
   * a newer one, and two reads of one route never race.
   */
  private reading: Promise<void> = Promise.resolve();

  private queue(run: () => Promise<void>): Promise<void> {
    this.reading = this.reading.then(run, run);
    return this.reading;
  }

  /**
   * Reads again only the routes a change touched: list routes always, a detail only when a screen has read it. A card
   * the list names for the first time is not read until a screen opens it (lina-app#100). Unchanged routes answer 304
   * and keep their objects, so rows, selection and scroll stay.
   */
  invalidate(routes: Want): Promise<void> {
    const run = async () => {
      const keys = new Map<string, readonly [RouteName, string?]>();
      for (const [name, id] of WORK_ONLY ? routes.filter(([route]) => !AGENT_OPS_ROUTES.has(route)) : routes) {
        const key = this.key(name, id);
        if (id === undefined || this.entries.has(key)) keys.set(key, [name, id]);
      }
      if (!keys.size) return;
      const changes = await Promise.all([...keys.values()].map(([name, id]) => this.load(name, id)));
      if (changes.some(Boolean)) this.changed();
      else this.notify();
    };
    return this.queue(run);
  }

  /**
   * The stream's message at `cursor` and every read it asked for have landed (lina-app#194): the kept copy is written
   * with that cursor, and what waits on the first paint may start. Queued behind those reads, so the kept cursor is
   * never ahead of the kept routes. The first after opening from the kept copy also reads the slow routes, which no
   * event names, once, as a first refresh does.
   */
  caughtUp(cursor: string): Promise<void> {
    return this.queue(async () => {
      this.cursor = cursor;
      this.keep();
      this.firstPaint();
      if (!this.catchingUp) return;
      this.catchingUp = false;
      const slow = this.slowDue();
      const changes = await Promise.all(slow.map(([name, id]) => this.load(name, id)));
      if (changes.some(Boolean)) this.changed();
      else this.notify();
    });
  }

  /**
   * A list's last read failed and the core has not refused the credential (lina-app#199): reading the failed routes
   * again may fill the screens. The stream reads only what changes, so nothing else would.
   */
  healable(): boolean {
    if (this.refused || this.denied) return false;
    return [...this.lists(), ["approvals"] as const].some(([name, id]) => this.entries.get(this.key(name, id))?.status === "failed") || this.ensuredFailed();
  }

  /** A route read once with ensure (a stopped card's comments) whose last read failed: nothing else reads it again (lina-app#209). */
  ensuredFailed(): boolean {
    return this.ensured.some(([name, id]) => this.entries.get(this.key(name, id))?.status === "failed");
  }

  /**
   * A list whose every read failed (lina-app#199): what it holds is not known, so no screen counts it 0 or calls it
   * empty. With no name, any of the lists.
   */
  unread(name?: RouteName): boolean {
    return this.lists().filter(([list]) => name === undefined || list === name).some(([list, id]) => {
      const entry = this.entries.get(this.key(list, id));
      return entry?.status === "failed" && entry.data === undefined;
    });
  }

  /**
   * Reads again every route whose last read failed (lina-app#199). A read that fails again keeps what the route held,
   * and the kept copy is written only once nothing failed, so a failed read never overwrites it.
   */
  readFailed(): Promise<void> {
    return this.queue(async () => {
      const failed: (readonly [RouteName, string?])[] = [];
      for (const [key, entry] of this.entries) {
        if (entry.status !== "failed") continue;
        const colon = key.indexOf(":");
        failed.push(colon < 0 ? [key as RouteName] : [key.slice(0, colon) as RouteName, key.slice(colon + 1)]);
      }
      if (!failed.length) return;
      const changes = await Promise.all(failed.map(([name, id]) => this.load(name, id)));
      if (changes.some(Boolean)) this.changed();
      else this.notify();
      this.keep();
    });
  }

  /** The slow routes when they are due (at most once a minute), marking them read now. */
  private slowDue(): Want {
    const now = nowSeconds();
    if (this.slowReadAt !== null && now - this.slowReadAt < SLOW_REFRESH_S - 1) return [];
    this.slowReadAt = now;
    return SLOW_ROUTES;
  }

  /** The ids a route was read for (each card's report list), for an event that may touch any of them. */
  readIds(name: RouteName): string[] {
    const prefix = `${name}:`;
    return [...this.entries.keys()].filter((key) => key.startsWith(prefix)).map((key) => key.slice(prefix.length));
  }

  /**
   * One read of every list route, then whatever the open screen wants. The lists are drawn as soon as they answer; an
   * item's own read is made only while a screen shows it.
   */
  refresh(): Promise<void> {
    return this.queue(() => this.readAll());
  }

  /**
   * The lists first, with the slow routes the open screen draws; once they are on screen, the other slow routes and the
   * open screen's own routes (lina-app#186: fifteen reads leaving at once held the first screen back). A route the open
   * screen asked for and is still reading for the first time is not asked again.
   */
  private async readAll(): Promise<void> {
    const slow = this.slowDue();
    const reading = ([name, id]: Want[number]) => this.entries.get(this.key(name, id))?.status === "pending";
    const drawn = ([name, id]: Want[number]) => this.wanted.some(([wanted, wantedId]) => wanted === name && wantedId === id);
    const withLists: Want = WORK_ONLY ? [["approvals"]] : [["settings"], ["approvals"]];
    const firstWave = await Promise.all([...this.lists().map(([name, id]) => this.load(name, id)), ...withLists.map(([name, id]) => this.load(name, id)), ...slow.filter((route) => drawn(route) && !reading(route)).map(([name, id]) => this.load(name, id))]);
    const listed = firstWave.some(Boolean) || this.version === 0;
    if (listed) this.changed();
    const later = slow.filter((route) => !drawn(route) && !reading(route));
    if (later.length) await this.afterPaint();
    // The lists are on screen: what waits on them (the change stream, the push key) starts without waiting for the rest.
    this.firstPaint();
    // A slow route the screen draws was read in the first wave when it was due; it keeps its once-a-minute pace.
    const slowRoute = ([name, id]: Want[number]) => SLOW_ROUTES.some(([slowName, slowId]) => slowName === name && slowId === id);
    const readWithLists = ([name, id]: Want[number]) => withLists.some(([listed, listedId]) => listed === name && listedId === id);
    const reread = distinct([...this.wanted, ...this.ensured]).filter((route) => !reading(route) && !slowRoute(route) && !readWithLists(route));
    const secondWave = await Promise.all([...later, ...reread].map(([name, id]) => this.load(name, id)));
    this.refreshes += 1;
    if (secondWave.some(Boolean)) this.changed();
    else if (!listed) this.notify();
    // Read after the last cursor whose reads landed, so the copy stays at least as new as its cursor.
    this.keep();
  }

  /**
   * One of the owner's writes. After the core takes it, one read brings the record's own state back, so the
   * screen shows what the record says rather than what the tap assumed; `refresh: false` leaves that to the
   * next refresh.
   */
  async write<T>(send: (source: Source) => Promise<WriteResult<T>>, options: { refresh?: boolean } = {}): Promise<WriteResult<T>> {
    const result = await send(this.source);
    if (result.ok && options.refresh !== false) await this.refresh();
    return result;
  }

  /**
   * The final rows as far as they were paged (lina-app#295): the one read of them every reader draws from, since a page
   * more replaces the page before it.
   */
  final(): Routes["items"] | undefined {
    return this.get("items", finalItems(this.finalLimit));
  }

  /**
   * Reads one page more of the final rows (lina-app#295): a read of a larger `limit`. The rows read so far stay on screen
   * until it lands and then give way to it; a failed read leaves them, and the lists, as they were. Resolves whether it
   * was read.
   */
  readMoreFinal(): Promise<boolean> {
    let read = false;
    return this.queue(async () => {
      const limit = this.finalLimit + FINAL_LIMIT;
      const id = finalItems(limit);
      await this.load("items", id);
      if (this.status("items", id) !== "ok") {
        this.entries.delete(this.key("items", id));
        this.notify();
        return;
      }
      this.entries.delete(this.key("items", finalItems(this.finalLimit)));
      this.finalLimit = limit;
      read = true;
      this.changed();
      this.keep();
    }).then(() => read);
  }

  /**
   * Reads routes not read yet without changing what the open screen wants (a report the viewer opens).
   * Read after the last cursor whose reads landed, so the kept copy written then stays at least as new as its cursor.
   */
  ensure(routes: Want): void {
    if (WORK_ONLY) return;
    // Kept for every later read of the lists, so a resync after a missed event reads them again (lina-app#209).
    this.ensured = distinct([...this.ensured, ...routes]);
    const missing = distinct(routes).filter(([name, id]) => !this.entries.has(this.key(name, id)));
    if (!missing.length) return;
    for (const [name, id] of missing) this.entries.set(this.key(name, id), { status: "pending" });
    void Promise.all(missing.map(([name, id]) => this.load(name, id))).then((changes) => {
      if (!changes.some(Boolean)) return;
      this.changed();
      this.keep();
    });
  }

  want(routes: Want): void {
    this.wanted = distinct(WORK_ONLY ? routes.filter(([name]) => !AGENT_OPS_ROUTES.has(name)) : routes);
    const missing = this.wanted.filter(([name, id]) => !this.entries.has(this.key(name, id)));
    if (!missing.length) return;
    // Held as pending while the read is out, so a redraw meanwhile does not ask for it again.
    for (const [name, id] of missing) this.entries.set(this.key(name, id), { status: "pending" });
    void Promise.all(missing.map(([name, id]) => this.load(name, id))).then((changes) => {
      if (changes.some(Boolean)) this.changed();
    });
  }

  /**
   * What the screens draw: the routes as of the last change. A redraw for another reason (the stream opening, a
   * refresh with nothing new) in the middle of a refresh does not draw a half-read store.
   */
  input(): ModelInput {
    return this.shown;
  }

  /** The work record in the version 1 shapes (model/items.ts), as of the last change. */
  record(): RecordView | undefined {
    return this.shown.record;
  }

  /** A work card's page: one task read from the item route, through the adapter. */
  cardDetail(id: string): WorkCardDetail | undefined {
    return this.shown.cardDetails[id];
  }

  /** A goal's or a person's to-do's page: one row read from the item route, through the adapter. */
  itemDetail(id: string): ItemDetail | undefined {
    const item = this.get("item", id);
    if (!item) return undefined;
    const detail = itemDetail(item);
    // A goal's cards are the tasks the record lists under it.
    const goal = this.shown.record?.goals.goals.find((each) => each.id === id);
    return goal ? { ...detail, workCards: goal.workCards.map((card) => card.id) } : detail;
  }

  private read(): ModelInput {
    const open = this.get("items");
    const final = this.final()?.items ?? [];
    const rows = [...(open?.items ?? []), ...final];
    const at = this.entries.get("items")?.receivedAt ?? nowSeconds();
    const record = open ? recordView(rows, this.get("agents")?.agents ?? [], at) : undefined;
    const cardDetails: Record<string, WorkCardDetail> = {};
    for (const [key, entry] of this.entries) {
      const item = key.startsWith("item:") ? (entry.data as Routes["item"] | undefined) : undefined;
      // A task is a card; so is a wait a goal asks (a question the inbox links to as a card). A goal has its own page.
      if (!item || item.kind === "goal") continue;
      const goal = item.goal_id ? record?.goals.goals.find((each) => each.id === item.goal_id) : undefined;
      cardDetails[item.id] = workCardDetail(item, goal?.title ?? null, entry.receivedAt ?? at);
    }
    const devices = this.get("devices");
    const failed: string[] = [];
    for (const [key, entry] of this.entries) {
      if (entry.status !== "failed") continue;
      // A route with an id is a detail, except the settings' history and the final rows, whose ids are what they were read for.
      failed.push(key.startsWith("settingsHistory:") ? "settingsHistory" : key.startsWith("items:final") ? "items" : key.includes(":") ? "detail" : key);
    }
    return {
      record,
      cardsAt: at,
      devices: devices ? devicesView(devices) : undefined,
      modelsState: this.get("modelsState"),
      checks: this.get("checks"),
      cardDetails,
      failed: this.offline ? [] : failed,
      // A full page may not be the last: older final rows may remain (lina-app#295).
      finalMore: final.length >= this.finalLimit,
    };
  }
}

export function useStore(store: Store): number {
  const [tick, setTick] = useState(0);
  useEffect(() => store.subscribe(() => setTick((value) => value + 1)), [store]);
  return store.version * 1_000_000 + tick;
}

export function useClock(intervalMs = 1000): number {
  const [now, setNow] = useState(nowSeconds);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(nowSeconds()), intervalMs);
    return () => window.clearInterval(timer);
  }, [intervalMs]);
  return now;
}
