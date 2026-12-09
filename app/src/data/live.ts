import { SETTINGS_HISTORY, type ChangeEvent, type ChangeMessage } from "../api/client";
import type { ChangeSocket } from "./source";
import type { Store, Want } from "./store";

export const BACKOFF_BASE_MS = 1_000;
export const BACKOFF_MAX_MS = 30_000;

export const LIVE_SETTLE_MS = 3_000;

export const HEAL_TRIES = 8;

export function backoffMs(attempt: number, random: () => number): number {
  const cap = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** attempt);
  return Math.round(cap * (0.5 + random() / 2));
}

export const SETTINGS_ROUTES: Want = [["settings"], ["settingsHistory", SETTINGS_HISTORY.recent], ["settingsHistory", SETTINGS_HISTORY.all]];

export const SETTINGS_REVISED: Want = [...SETTINGS_ROUTES, ["settingsModels"]];

export function routesFor(events: readonly ChangeEvent[], store: Pick<Store, "readIds">): Want {
  const routes: (readonly [Parameters<Store["get"]>[0], string?])[] = [];
  for (const event of events) {
    switch (event.source) {
      case "work":

        if (event.kind === "notice") {
          routes.push(["notices"], ...store.readIds("notices").map((id) => ["notices", id] as const));
          break;
        }

        routes.push(["items"], ...store.readIds("items").map((id) => ["items", id] as const), ["item", event.id]);
        if (event.kind === "machine") routes.push(["devices"]);
        break;
      case "settings":
        routes.push(...SETTINGS_REVISED);
        break;

      case "talk":
        routes.push(["agents"]);
        break;
      case "reports":
        routes.push(
          ["report", event.id],
          ...store.readIds("report").filter((key) => key.startsWith(`${event.id}@`)).map((key) => ["report", key] as const),
          ...store.readIds("reports").map((item) => ["reports", item] as const),
        );
        break;
    }
  }
  return routes;
}

export function talkAgents(events: readonly ChangeEvent[]): string[] {
  return [...new Set(events.filter((event) => event.source === "talk").map((event) => event.id))];
}

export interface LiveHost {
  readonly document: Pick<Document, "visibilityState" | "addEventListener" | "removeEventListener">;
  addEventListener(type: "online" | "pageshow", listener: () => void): void;
  removeEventListener(type: "online" | "pageshow", listener: () => void): void;
  setTimeout(handler: () => void, ms: number): number;
  clearTimeout(handle: number): void;
  readonly random: () => number;
}

const browserHost = (): LiveHost => ({
  document,
  addEventListener: (type, listener) => window.addEventListener(type, listener),
  removeEventListener: (type, listener) => window.removeEventListener(type, listener),
  setTimeout: (handler, ms) => window.setTimeout(handler, ms),
  clearTimeout: (handle) => window.clearTimeout(handle),
  random: Math.random,
});

export class Live {
  cursor: string | null = null;
  private socket: ChangeSocket | null = null;
  private timer: number | null = null;

  private settling: number | null = null;
  private attempt = 0;
  private stopped = false;

  private healing: number | null = null;
  private healTries = 0;

  private turnedAway = false;

  constructor(
    private readonly store: Store,
    private readonly host: LiveHost = browserHost(),
  ) {}

  start(): () => void {
    const onVisibility = () => {
      if (this.host.document.visibilityState === "hidden") {
        this.pause();
        return;
      }

      if (this.store.status("settings") !== "pending") void this.store.invalidate(SETTINGS_ROUTES);
      this.resume();
    };
    const onResume = () => this.resume();
    this.host.document.addEventListener("visibilitychange", onVisibility);
    this.host.addEventListener("online", onResume);
    this.host.addEventListener("pageshow", onResume);
    const unsubscribe = this.store.subscribe(() => {
      this.healLater();
      this.reconnectIfTaken();
    });
    if (this.store.restored !== null) {

      this.cursor = this.store.restored;
      if (this.host.document.visibilityState !== "hidden") this.connect();
      void this.store.invalidate([["settings"]]);
    } else {
      void this.store.refresh();

      void this.store.painted.then(() => {
        if (!this.stopped && !this.socket && this.timer === null && this.host.document.visibilityState !== "hidden") this.connect();
      });
    }
    return () => {
      this.stopped = true;
      this.pause();
      unsubscribe();
      this.host.document.removeEventListener("visibilitychange", onVisibility);
      this.host.removeEventListener("online", onResume);
      this.host.removeEventListener("pageshow", onResume);
    };
  }

  private pause(): void {
    this.clearTimer();
    this.clearSettling();
    this.clearHealing();
    this.socket?.close();
    this.socket = null;
  }

  private reconnectIfTaken(): void {
    if (!this.turnedAway || this.store.denied || this.stopped || this.socket || this.timer !== null || this.host.document.visibilityState === "hidden") return;
    this.turnedAway = false;
    this.attempt = 0;
    this.connect();
  }

  private resume(): void {
    if (this.stopped || this.host.document.visibilityState === "hidden") return;
    if (this.socket) {
      this.healNow();
      return;
    }
    this.turnedAway = false;
    this.store.credentialTaken();
    this.clearTimer();
    this.attempt = 0;
    this.wentDown();
    this.connect();
  }

  private clearTimer(): void {
    if (this.timer !== null) this.host.clearTimeout(this.timer);
    this.timer = null;
  }

  private clearSettling(): void {
    if (this.settling !== null) this.host.clearTimeout(this.settling);
    this.settling = null;
  }

  private clearHealing(): void {
    if (this.healing !== null) this.host.clearTimeout(this.healing);
    this.healing = null;
  }

  private healLater(): void {
    if (!this.store.healable()) {
      this.healTries = 0;
      this.clearHealing();
      return;
    }
    if (this.stopped || this.healing !== null || this.healTries >= HEAL_TRIES || this.store.offline || this.host.document.visibilityState === "hidden") return;
    const wait = backoffMs(this.healTries, this.host.random);
    this.healTries += 1;
    this.healing = this.host.setTimeout(() => {
      this.healing = null;
      void this.store.readFailed();
    }, wait);
  }

  private healNow(): void {
    if (this.stopped || this.host.document.visibilityState === "hidden" || !this.store.healable()) return;
    this.clearHealing();
    this.healTries = 0;
    void this.store.readFailed();
  }

  private wentDown(): void {
    if (this.settling !== null || this.store.live !== "open") return;
    this.settling = this.host.setTimeout(() => {
      this.settling = null;
      this.store.setLive("down");
    }, LIVE_SETTLE_MS);
  }

  private connect(): void {
    const since = this.cursor;
    let first = true;
    const socket = this.store.source.changes(since, {
      message: (message) => {
        if (this.socket !== socket) return;
        const opened = first;
        if (first) {
          first = false;
          this.attempt = 0;
          this.store.credentialTaken();
          this.clearSettling();
          this.store.setLive("open");
        }
        this.receive(message, since === null && this.cursor === null, opened);
      },
      closed: (refused) => {
        if (this.socket !== socket) return;
        this.socket = null;
        this.wentDown();
        if (!refused) {
          this.retry();
          return;
        }

        this.turnedAway = true;
        this.store.credentialRefused();
      },
    });
    this.socket = socket;
  }

  private receive(message: ChangeMessage, fromTail: boolean, opened: boolean): void {
    this.cursor = message.cursor;

    if ("resync" in message) {
      this.store.talkChanged();
      this.store.reportsChanged();
    }
    else if (fromTail || opened) this.store.talkTailed();
    if ("resync" in message || fromTail) void this.store.refresh();
    else {
      const routes = routesFor(message.events, this.store);
      if (routes.length) void this.store.invalidate(routes);
      const agents = talkAgents(message.events);
      if (agents.length) this.store.talkChanged(agents);
      const reports = [...new Set(message.events.filter((event) => event.source === "reports").map((event) => event.id))];
      if (reports.length) this.store.reportsChanged(reports);

      if (opened) this.healNow();
    }

    void this.store.caughtUp(message.cursor);
  }

  private retry(): void {
    if (this.stopped || this.host.document.visibilityState === "hidden") return;
    const wait = backoffMs(this.attempt, this.host.random);
    this.attempt += 1;
    this.timer = this.host.setTimeout(() => {
      this.timer = null;
      this.connect();
    }, wait);
  }
}

export function startLive(store: Store, host?: LiveHost): () => void {
  return new Live(store, host).start();
}
