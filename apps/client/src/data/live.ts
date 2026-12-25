import { SETTINGS_HISTORY, type ChangeEvent, type ChangeMessage } from "../api/client";
import type { ChangeSocket } from "./source";
import type { Store, Want } from "./store";

export const BACKOFF_BASE_MS = 1_000, BACKOFF_MAX_MS = 30_000, LIVE_SETTLE_MS = 3_000, HEAL_TRIES = 8, CONNECT_LIMIT_MS = 30_000;
export const backoffMs = (attempt: number, random: () => number) =>
  Math.round(Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** attempt) * (0.5 + random() / 2));

export const SETTINGS_ROUTES: Want = [["settings"], ["settingsHistory", SETTINGS_HISTORY.recent], ["settingsHistory", SETTINGS_HISTORY.all]];
export const SETTINGS_REVISED: Want = [...SETTINGS_ROUTES, ["settingsModels"], ["quota"]];

export function routesFor(events: readonly ChangeEvent[], store: Pick<Store, "readIds" | "wantedIds">): Want {
  const routes: (readonly [Parameters<Store["get"]>[0], string?])[] = [];
  for (const event of events) {
    if (event.source === "goals") {
      if (event.kind === "preview") routes.push(["previews"]);
      else if (event.kind === "pairing") routes.push(["pairings"]);
      else if (event.kind === "notice") routes.push(["notices"], ...store.readIds("notices").map((id) => ["notices", id] as const));
      else if (event.kind === "routine") routes.push(...store.readIds("automations").map((agent) => ["automations", agent] as const));
      else routes.push(["items"], ...store.readIds("items").map((id) => ["items", id] as const), ["item", event.id], ...(event.kind === "machine" ? ([["devices"]] as const) : []),
        // A run event names the run, not its task: a new attempt reaches an open task's detail only by reading it again.
        ...(event.kind === "run" ? store.wantedIds("item").map((id) => ["item", id] as const) : []));
    } else if (event.source === "settings") routes.push(...SETTINGS_REVISED);
    else if (event.source === "talk" || event.source === "agents") {
      routes.push(["agents"]);
      if (event.source === "agents" && event.kind === "responsibilities") routes.push(...SETTINGS_ROUTES);
    }
    else if (event.source === "reports") {
      routes.push(["report", event.id], ...store.readIds("report").filter((k) => k.startsWith(`${event.id}@`)).map((k) => ["report", k] as const), ...store.readIds("reports").map((item) => ["reports", item] as const));
    }
  }
  return routes;
}

export const talkAgents = (events: readonly ChangeEvent[]) => [...new Set(events.filter((e) => e.source === "talk").map((e) => e.id))];

export interface LiveHost {
  readonly document: Pick<Document, "visibilityState" | "addEventListener" | "removeEventListener">;
  addEventListener(type: "online" | "pageshow", listener: () => void): void;
  removeEventListener(type: "online" | "pageshow", listener: () => void): void;
  setTimeout(handler: () => void, ms: number): number;
  clearTimeout(handle: number): void;
  readonly random: () => number;
}

const browserHost = (): LiveHost => ({
  document, addEventListener: (t, l) => window.addEventListener(t, l), removeEventListener: (t, l) => window.removeEventListener(t, l),
  setTimeout: (h, ms) => window.setTimeout(h, ms), clearTimeout: (h) => window.clearTimeout(h), random: Math.random,
});

export class Live {
  cursor: string | null = null;
  private socket: ChangeSocket | null = null;
  /** The stream that came back after an outage and has had its first to-do read answered. */
  private returned: ChangeSocket | null = null;
  private timer: number | null = null;
  private settling: number | null = null;
  private healing: number | null = null;
  private asking: number | null = null;
  private attempt = 0;
  private stopped = false;
  private healTries = 0;
  private turnedAway = false;
  constructor(private readonly store: Store, private readonly host: LiveHost = browserHost()) {}
  private hidden = () => this.host.document.visibilityState === "hidden";
  private clear(field: "timer" | "settling" | "healing" | "asking") { if (this[field] !== null) this.host.clearTimeout(this[field]!); this[field] = null; }

  start(): () => void {
    const onVisibility = () => { if (this.hidden()) return this.pause(); if (this.store.status("settings") !== "pending") void this.store.invalidate(SETTINGS_ROUTES); this.resume(); };
    const onResume = () => this.resume();
    this.host.document.addEventListener("visibilitychange", onVisibility);
    this.host.addEventListener("online", onResume);
    this.host.addEventListener("pageshow", onResume);
    const unsubscribe = this.store.subscribe(() => { this.healLater(); this.reconnectIfTaken(); this.endOutage(); });
    if (this.store.restored !== null) {
      this.cursor = this.store.restored;
      if (!this.hidden()) { this.wentDown(); this.connect(); }
      void this.store.invalidate([["settings"]]);
    } else {
      void this.store.refresh();
      void this.store.painted.then(() => { if (!this.stopped && !this.socket && this.timer === null && !this.hidden()) this.connect(); });
    }
    return () => {
      this.stopped = true; this.pause(); unsubscribe();
      this.host.document.removeEventListener("visibilitychange", onVisibility);
      this.host.removeEventListener("online", onResume);
      this.host.removeEventListener("pageshow", onResume);
    };
  }

  private pause(): void { this.clear("timer"); this.clear("settling"); this.clear("healing"); this.clear("asking"); this.socket?.close(); this.socket = null; }

  private reconnectIfTaken(): void {
    if (!this.turnedAway || this.store.denied || this.stopped || this.socket || this.timer !== null || this.hidden()) return;
    this.turnedAway = false; this.attempt = 0; this.connect();
  }

  private resume(): void {
    if (this.stopped || this.hidden()) return;
    if (this.socket) return this.healNow();
    this.turnedAway = false; this.store.credentialTaken(); this.clear("timer"); this.attempt = 0; this.wentDown(); this.connect();
  }

  private healLater(): void {
    if (!this.store.healable()) { this.healTries = 0; this.clear("healing"); return; }
    // With no socket the reconnect reads the failed lists again. A socket that outlived the network brings no reconnect, so those reads go on until one lands.
    if (this.stopped || this.healing !== null || (this.store.offline ? !this.socket : this.healTries >= HEAL_TRIES) || this.hidden()) return;
    this.healing = this.host.setTimeout(() => { this.healing = null; void this.store.readFailed(); }, backoffMs(this.healTries++, this.host.random));
  }

  private healNow(): void {
    if (this.stopped || this.hidden() || !this.store.healable()) return;
    this.clear("healing"); this.healTries = 0; void this.store.readFailed();
  }

  /**
   * Its tries are its own: a version that cannot be read must not use up those of the lists. Like theirs, they do not
   * run out offline. What counts is the state when the read was sent, as it can fail after the network is back.
   */
  private askCore(refreshing: boolean, tries = 0): void {
    const socket = this.socket, offline = this.store.offline;
    void this.store.readCore(refreshing).then((failed) => {
      if (!failed || this.socket !== socket || (tries >= HEAL_TRIES && !offline)) return;
      this.asking = this.host.setTimeout(() => { this.asking = null; if (!this.store.denied) this.askCore(false, tries + 1); }, backoffMs(tries, this.host.random));
    });
  }

  private wentDown(): void {
    // A first connection has nothing to lose yet, unless a kept copy is already on screen.
    if (this.settling === null && (this.store.live === "open" || this.store.catchingUp)) this.settling = this.host.setTimeout(() => { this.settling = null; this.store.setLive("down"); }, LIVE_SETTLE_MS);
  }

  // An outage ends when the to-dos can be read again, not when the stream opens: a network that is still failing is the same outage.
  private endOutage(): void { if (this.returned !== null && this.returned === this.socket && !this.store.offline) { this.returned = null; this.store.setLive("open"); } }

  private connect(): void {
    const since = this.cursor;
    let first = true;
    const socket = this.store.source.changes(since, {
      message: (message) => {
        if (this.socket !== socket) return;
        const opened = first, lost = first && this.store.live === "down";
        if (first) { first = false; this.attempt = 0; this.store.credentialTaken(); this.clear("settling"); if (!lost) this.store.setLive("open"); }
        this.receive(message, since === null && this.cursor === null, opened);
        if (lost) void this.store.invalidate([["items"]]).then(() => { if (this.socket === socket) { this.returned = socket; this.endOutage(); } });
      },
      closed: (refused) => {
        if (this.socket !== socket) return;
        this.socket = null; this.clear("asking"); this.wentDown();
        if (!refused) return this.retry();
        this.turnedAway = true; this.store.credentialRefused();
      },
    });
    this.socket = socket;
    this.host.setTimeout(() => {
      if (!first || this.socket !== socket) return;
      socket.close(); this.socket = null; this.wentDown(); this.retry();
    }, CONNECT_LIMIT_MS);
  }

  private receive(message: ChangeMessage, fromTail: boolean, opened: boolean): void {
    this.cursor = message.cursor;
    // Desk writes have no event of their own. Even an idle batch can follow a save.
    this.store.refreshViews(opened || "resync" in message);
    if (opened || "resync" in message) this.store.talksDoubted();
    if (opened || "resync" in message || message.events.some((e) => e.source === "outgoing")) this.store.outgoingChanged();
    if ("resync" in message) { this.store.talkChanged(); this.store.reportsChanged(); }
    else if (fromTail || opened) this.store.talkTailed();
    if (opened || "resync" in message) this.store.runsChanged();
    else {
      const runs = new Set(message.events.filter((e) => e.source === "goals" && e.kind === "run").map((e) => e.id));
      if (runs.size) this.store.runsChanged(runs);
    }
    const refreshing = "resync" in message || fromTail;
    // The core may have been replaced while the stream was down.
    if (opened) this.askCore(refreshing);
    if (refreshing) void this.store.refresh();
    else {
      const routes = routesFor(message.events, this.store), agents = talkAgents(message.events);
      const reports = [...new Set(message.events.filter((e) => e.source === "reports").map((e) => e.id))];
      if (routes.length) void this.store.invalidate(routes);
      if (agents.length) { if (!opened) this.store.talksDoubted(agents); this.store.talkChanged(agents); }
      if (reports.length) this.store.reportsChanged(reports);
      if (opened) { this.healNow(); void this.store.invalidate([["pairings"]]); }
    }
    void this.store.caughtUp(message.cursor);
  }

  private retry(): void {
    if (this.stopped || this.hidden()) return;
    this.timer = this.host.setTimeout(() => { this.timer = null; this.connect(); }, backoffMs(this.attempt++, this.host.random));
  }
}

export const startLive = (store: Store, host?: LiveHost) => new Live(store, host).start();
