import { useEffect, useState } from "preact/hooks";
import { FINAL_LIMIT, finalItems, noticesBefore, type Item, type RouteName, type Routes } from "../api/client";
import { WORK_ONLY } from "../mode";
import type { ModelInput } from "../model";
import { nowSeconds, type Source, type WriteResult } from "./source";
import type { StoredCopy, StoredRoute, StoredSnapshot } from "./stored";

type Status = "pending" | "ok" | "missing" | "failed";

interface Entry {
  data?: unknown;
  receivedAt?: number;
  status: Status;
}

export type Want = readonly (readonly [RouteName, string?])[];

function distinct(routes: Want): Want {
  const seen = new Set<string>();
  return routes.filter(([name, id]) => {
    const key = id === undefined ? name : `${name}:${id}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

export type LiveState = "connecting" | "open" | "down";

export const LIST_ROUTES: Want = [["items"], ["items", finalItems()], ["agents"]];

export const AGENT_OPS_ROUTES: ReadonlySet<RouteName> = new Set(["devices", "status", "settings", "settingsHistory", "settingsModels", "report", "reports", "desk"]);

export const SLOW_ROUTES: Want = WORK_ONLY ? [] : [["settingsModels"]];
export const SLOW_REFRESH_S = 60;

export interface StoreOptions {

  readonly afterPaint?: () => Promise<void>;

  readonly stored?: StoredCopy | null;
}

export function nextPaint(): Promise<void> {
  return new Promise((resolve) => {
    const timer = window.setTimeout(resolve, 100);
    window.requestAnimationFrame(() => window.setTimeout(() => { window.clearTimeout(timer); resolve(); }, 0));
  });
}

export class Store {
  version = 0;

  refreshes = 0;
  lastOk: number | null = null;
  offline = false;
  live: LiveState = "connecting";

  boardFailed = false;

  denied = false;
  private readonly entries = new Map<string, Entry>();
  private readonly listeners = new Set<() => void>();
  private wanted: Want = [];

  private ensured: Want = [];
  private slowReadAt: number | null = null;

  private finalLimit = FINAL_LIMIT;
  private shown: ModelInput;
  private readonly afterPaint: () => Promise<void>;
  private firstPaint: () => void = () => {};

  readonly painted: Promise<void> = new Promise((resolve) => (this.firstPaint = resolve));

  readonly restored: string | null;

  catchingUp = false;
  private readonly stored: StoredCopy | null;

  private cursor: string | null = null;
  private keptAt: { readonly cursor: string; readonly version: number } | null = null;

  private refused = false;

  private readonly talks = new Map<string, number>();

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

  private restore(kept: StoredSnapshot): void {
    for (const [key, route] of Object.entries(kept.routes)) {
      const name = key.split(":")[0] as RouteName;
      if (WORK_ONLY && AGENT_OPS_ROUTES.has(name)) continue;
      this.entries.set(key, { data: route.data, receivedAt: route.receivedAt, status: "ok" });

      const final = /^items:final:(\d+)$/.exec(key);
      if (final) this.finalLimit = Number(final[1]);
    }
    this.lastOk = this.entries.get("items")?.receivedAt ?? null;
    this.catchingUp = true;
    this.version = 1;
  }

  private keep(): void {
    if (!this.stored || this.refused || this.denied || this.cursor === null) return;
    if (this.keptAt?.cursor === this.cursor && this.keptAt.version === this.version) return;

    for (const entry of this.entries.values()) if (entry.status === "failed" && entry.data !== undefined) return;

    for (const [name, id] of this.lists()) if (this.entries.get(this.key(name, id))?.data === undefined) return;
    const routes: Record<string, StoredRoute> = {};

    for (const [name, id] of [...this.lists(), ["notices"] as const, ...SLOW_ROUTES, ...this.wanted]) {

      if (name === "settings" || name === "settingsHistory") continue;
      const key = this.key(name, id);
      const entry = this.entries.get(key);
      if (entry?.data === undefined) continue;
      routes[key] = { data: entry.data, receivedAt: entry.receivedAt };
    }
    this.stored.save({ cursor: this.cursor, owner: null, routes });
    this.keptAt = { cursor: this.cursor, version: this.version };
  }

  private forget(): void {
    this.stored?.clear();
    this.keptAt = null;
    this.refused = true;
  }

  private key(name: RouteName, id?: string): string {
    return id === undefined ? name : `${name}:${id}`;
  }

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

  private async load(name: RouteName, id?: string): Promise<boolean> {
    if (WORK_ONLY && AGENT_OPS_ROUTES.has(name)) return false;
    const key = this.key(name, id);
    const result = await this.source.read(name, id);

    const before = this.entries.get(key);
    if (result.kind === "data" || result.kind === "unchanged") {
      this.refused = false;
      this.setDenied(false);
    } else if (result.kind === "failed" && result.denied) {

      this.credentialRefused();
    }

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
        if (before?.status === "ok") return false;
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

  talkChanges(agent: string): number {
    return (this.talks.get(agent) ?? 0) + this.talkResyncs;
  }

  talkWindowChanges(agent: string): number {
    return this.talkChanges(agent) + this.talkTails;
  }

  reportChanges(id: string): number {
    return (this.reportEvents.get(id) ?? 0) + this.reportResyncs;
  }

  reportsChanged(ids?: readonly string[]): void {
    if (!ids) this.reportResyncs += 1;
    else for (const id of ids) this.reportEvents.set(id, (this.reportEvents.get(id) ?? 0) + 1);
    this.notify();
  }

  talkTailed(): void {
    this.talkTails += 1;
    this.notify();
  }

  talkChanged(agents?: readonly string[]): void {
    if (!agents) this.talkResyncs += 1;
    else for (const agent of agents) this.talks.set(agent, (this.talks.get(agent) ?? 0) + 1);
    this.notify();
  }

  notify(): void {
    for (const listener of this.listeners) listener();
  }

  credentialRefused(): void {
    this.forget();
    this.setDenied(true);
  }

  credentialTaken(): void {
    this.setDenied(false);
  }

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

  private reading: Promise<void> = Promise.resolve();

  private queue(run: () => Promise<void>): Promise<void> {
    this.reading = this.reading.then(run, run);
    return this.reading;
  }

  private async fetchRoutes(routes: Want, notifyWhenUnchanged = true, keepAfter = false): Promise<boolean> {
    if (!routes.length) return false;
    const changes = await Promise.all(routes.map(([name, id]) => this.load(name, id)));
    const changed = changes.some(Boolean);
    if (changed) this.changed();
    else if (notifyWhenUnchanged) this.notify();
    if (keepAfter) this.keep();
    return changed;
  }

  invalidate(routes: Want): Promise<void> {
    return this.queue(async () => {
      const keys = new Map<string, readonly [RouteName, string?]>();
      for (const [name, id] of WORK_ONLY ? routes.filter(([route]) => !AGENT_OPS_ROUTES.has(route)) : routes) {
        const key = this.key(name, id);
        if (id === undefined || this.entries.has(key)) keys.set(key, [name, id]);
      }
      await this.fetchRoutes([...keys.values()]);
    });
  }

  caughtUp(cursor: string): Promise<void> {
    return this.queue(async () => {
      this.cursor = cursor;
      this.keep();
      this.firstPaint();
      if (!this.catchingUp) return;
      this.catchingUp = false;
      const unread: Want = this.entries.has("notices") ? [] : [["notices"]];
      await this.fetchRoutes([...this.slowDue(), ...unread]);
    });
  }

  healable(): boolean {
    if (this.refused || this.denied) return false;
    return [...this.lists(), ["notices"] as const].some(([name, id]) => this.entries.get(this.key(name, id))?.status === "failed") || this.ensuredFailed();
  }

  ensuredFailed(): boolean {
    return this.ensured.some(([name, id]) => this.entries.get(this.key(name, id))?.status === "failed");
  }

  unread(name?: RouteName): boolean {
    return this.lists().filter(([list]) => name === undefined || list === name).some(([list, id]) => {
      const entry = this.entries.get(this.key(list, id));
      return entry?.status === "failed" && entry.data === undefined;
    });
  }

  readFailed(): Promise<void> {
    return this.queue(async () => {
      const failed: (readonly [RouteName, string?])[] = [];
      for (const [key, entry] of this.entries) {
        if (entry.status !== "failed") continue;
        const colon = key.indexOf(":");
        failed.push(colon < 0 ? [key as RouteName] : [key.slice(0, colon) as RouteName, key.slice(colon + 1)]);
      }
      await this.fetchRoutes(failed, true, true);
    });
  }

  private slowDue(): Want {
    const now = nowSeconds();
    if (this.slowReadAt !== null && now - this.slowReadAt < SLOW_REFRESH_S - 1) return [];
    this.slowReadAt = now;
    return SLOW_ROUTES;
  }

  readIds(name: RouteName): string[] {
    const prefix = `${name}:`;
    return [...this.entries.keys()].filter((key) => key.startsWith(prefix)).map((key) => key.slice(prefix.length));
  }

  refresh(): Promise<void> {
    return this.queue(() => this.readAll());
  }

  private async readAll(): Promise<void> {
    const slow = this.slowDue();
    const reading = ([name, id]: Want[number]) => this.entries.get(this.key(name, id))?.status === "pending";
    const drawn = ([name, id]: Want[number]) => this.wanted.some(([wanted, wantedId]) => wanted === name && wantedId === id);
    const withLists: Want = WORK_ONLY ? [["notices"]] : [["settings"], ["notices"]];
    const firstWave = await Promise.all([...this.lists().map(([name, id]) => this.load(name, id)), ...withLists.map(([name, id]) => this.load(name, id)), ...slow.filter((route) => drawn(route) && !reading(route)).map(([name, id]) => this.load(name, id))]);
    const listed = firstWave.some(Boolean) || this.version === 0;
    if (listed) this.changed();
    const later = slow.filter((route) => !drawn(route) && !reading(route));
    if (later.length) await this.afterPaint();

    this.firstPaint();

    const slowRoute = ([name, id]: Want[number]) => SLOW_ROUTES.some(([slowName, slowId]) => slowName === name && slowId === id);
    const readWithLists = ([name, id]: Want[number]) => withLists.some(([listed, listedId]) => listed === name && listedId === id);
    const reread = distinct([...this.wanted, ...this.ensured]).filter((route) => !reading(route) && !slowRoute(route) && !readWithLists(route));
    const secondWave = await Promise.all([...later, ...reread].map(([name, id]) => this.load(name, id)));
    this.refreshes += 1;
    if (secondWave.some(Boolean)) this.changed();
    else if (!listed) this.notify();

    this.keep();
  }

  async write<T>(send: (source: Source) => Promise<WriteResult<T>>, options: { refresh?: boolean } = {}): Promise<WriteResult<T>> {
    const result = await send(this.source);
    if (result.ok && options.refresh !== false) await this.refresh();
    return result;
  }

  final(): Routes["items"] | undefined {
    return this.get("items", finalItems(this.finalLimit));
  }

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

  readOlderNotices(before: string): Promise<Routes["notices"] | undefined> {
    const id = noticesBefore(before);
    return this.queue(() => this.load("notices", id).then(() => undefined)).then(() => this.get("notices", id));
  }

  ensure(routes: Want): void {
    if (WORK_ONLY) return;
    this.ensured = distinct([...this.ensured, ...routes]);
    const missing = distinct(routes).filter(([name, id]) => !this.entries.has(this.key(name, id)));
    if (!missing.length) return;
    for (const [name, id] of missing) this.entries.set(this.key(name, id), { status: "pending" });
    void this.fetchRoutes(missing, false, true);
  }

  want(routes: Want): void {
    this.wanted = distinct(WORK_ONLY ? routes.filter(([name]) => !AGENT_OPS_ROUTES.has(name)) : routes);
    const missing = this.wanted.filter(([name, id]) => !this.entries.has(this.key(name, id)));
    if (!missing.length) return;
    for (const [name, id] of missing) this.entries.set(this.key(name, id), { status: "pending" });
    void this.fetchRoutes(missing, false, false);
  }

  input(): ModelInput {
    return this.shown;
  }

  item(id: string): Item | undefined {
    return this.get("item", id) ?? this.shown.items?.find((each) => each.id === id);
  }

  private read(): ModelInput {
    const open = this.get("items");
    const final = this.final()?.items ?? [];
    const merged = [...new Map([...(open?.items ?? []), ...final].map((row) => [row.id, row])).values()];
    const at = this.entries.get("items")?.receivedAt ?? nowSeconds();
    const failed: string[] = [];
    for (const [key, entry] of this.entries) {
      if (entry.status !== "failed") continue;

      failed.push(key.startsWith("settingsHistory:") ? "settingsHistory" : key.startsWith("items:final") ? "items" : key.includes(":") ? "detail" : key);
    }
    return {
      items: open ? merged : undefined,
      agents: this.get("agents")?.agents ?? [],
      cardsAt: at,
      failed: this.offline ? [] : failed,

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
