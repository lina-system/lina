import { createContext } from "preact";
import { useContext, useEffect, useMemo, useState } from "preact/hooks";
import type { Answer } from "../api/client";
import type { Store } from "../data/store";
import type { DecisionTarget, Pending } from "../model";
import type { CloseMatch } from "../push";
import { writeError } from "../screens/write-error";
import { W } from "../words";

/** How long a toast stays, and how long an answer waits before it is sent. */
export const TOAST_MS = 5000;

/** How long a card's tick shows before its answer is sent: a second tap in that time takes it back (lina-app#293). */
export const TICK_MS = 2500;

/** The key a card's write and its one-line error go under. */
const cardKey = (id: string) => `card:${id}`;

interface Toast {
  readonly id: number;
  readonly text: string;
  /** Null for a toast that only says what happened. */
  readonly onUndo: (() => void) | null;
  readonly onEnd: (() => void) | null;
  readonly timer: ReturnType<typeof setTimeout>;
}

export interface WriteError {
  readonly line: string;
  readonly text?: string;
}

/**
 * The owner's answers and what the screen shows while they run: rows hidden behind a pending answer, the one-line
 * errors and the toast. Every effect here is undone when the core refuses, so the screen falls back to the record's
 * own state.
 */
export class Actions {
  private readonly hiddenKeys = new Set<string>();
  private readonly busyKeys = new Set<string>();
  private readonly errors = new Map<string, WriteError>();
  /** The to-dos whose tick shows, by id: the timer before the answer goes, null while it is out. */
  private readonly ticks = new Map<string, ReturnType<typeof setTimeout> | null>();
  private current: Toast | null = null;
  private nextToast = 1;
  /** Bumped on every change, so the model is rebuilt with what the writes in flight change. */
  version = 0;

  constructor(
    private readonly store: Store,
    private readonly onChange: () => void,
    private readonly timers: { setTimeout: typeof setTimeout; clearTimeout: typeof clearTimeout } = globalThis,
    /** Closes this device's push notifications at once; the core's `close` push clears the other devices. */
    private readonly closeNotifications: (match: CloseMatch) => void = () => {},
  ) {}

  private notify(): void {
    this.version += 1;
    this.onChange();
  }

  /** The model's view of the writes in flight: rows hidden for an answer's toast. */
  pending(): Pending {
    return { hidden: this.hiddenKeys };
  }

  get toast(): { readonly id: number; readonly text: string; readonly onUndo: (() => void) | null } | null {
    return this.current;
  }

  /** A toast that says what happened and offers nothing to take back. */
  note(text: string): void {
    this.showToast(text, null);
  }

  busy(key: string): boolean {
    return this.busyKeys.has(key);
  }

  error(key: string): WriteError | undefined {
    return this.errors.get(key);
  }

  /** Drops a refused write's line: what it was about was left. */
  dismiss(key: string): void {
    if (this.errors.delete(key)) this.notify();
  }

  private showToast(text: string, onUndo: (() => void) | null, onEnd: (() => void) | null = null): void {
    this.endToast();
    const id = this.nextToast++;
    const timer = this.timers.setTimeout(() => {
      if (this.current?.id === id) this.endToast();
    }, TOAST_MS);
    this.current = { id, text, onUndo, onEnd, timer };
    this.notify();
  }

  /** The toast ran out (or another replaced it, or the page is going): what it held back goes ahead now. */
  endToast(): void {
    const toast = this.current;
    if (!toast) return;
    this.timers.clearTimeout(toast.timer);
    this.current = null;
    toast.onEnd?.();
    this.notify();
  }

  undoToast(): void {
    const toast = this.current;
    if (!toast) return;
    this.timers.clearTimeout(toast.timer);
    this.current = null;
    toast.onUndo?.();
    this.notify();
  }

  /** The row leaves at once; the answer is sent only when the toast ends, so 되돌리기 in the toast sends nothing. */
  answer(key: string, target: DecisionTarget, body: Answer): void {
    this.hiddenKeys.add(key);
    this.errors.delete(key);
    this.showToast(
      W.answered,
      () => {
        this.hiddenKeys.delete(key);
      },
      () => {
        void this.sendAnswer(key, target, body);
      },
    );
  }

  /** Whether a to-do's tick shows: from the tap until the answer is sent and the record says it is done. */
  ticked(id: string): boolean {
    return this.ticks.has(id);
  }

  /** The card's one-line error from its last refused write. */
  cardError(id: string): string | undefined {
    return this.errors.get(cardKey(id))?.line;
  }

  /** Whether a card's option or rest answer is out. */
  cardBusy(id: string): boolean {
    return this.busyKeys.has(cardKey(id));
  }

  /** A tap on a to-do's checkbox: the tick shows at once and its answer goes TICK_MS later; a tap before then takes it back. */
  tick(id: string): void {
    const timer = this.ticks.get(id);
    if (timer === null) return;
    if (timer === undefined) {
      this.errors.delete(cardKey(id));
      this.ticks.set(id, this.timers.setTimeout(() => void this.sendTick(id), TICK_MS));
    } else {
      this.timers.clearTimeout(timer);
      this.ticks.delete(id);
    }
    this.notify();
  }

  /** The page is going: a tick still in its pause is sent now, as a held answer is (endToast). */
  sendTicks(): void {
    for (const [id, timer] of this.ticks) {
      if (timer === null) continue;
      this.timers.clearTimeout(timer);
      void this.sendTick(id);
    }
  }

  private async sendTick(id: string): Promise<void> {
    this.ticks.set(id, null);
    const result = await this.store.write((source) => source.answer(id, { text: "" }));
    this.ticks.delete(id);
    if (!result.ok) this.errors.set(cardKey(id), { line: writeError("answer", result) });
    this.notify();
  }

  /** A tap on the mark of a to-do the person ended: sent at once; a refusal is the card's one-line error and the row stays. */
  async reopen(id: string): Promise<void> {
    const key = cardKey(id);
    if (this.busyKeys.has(key)) return;
    this.busyKeys.add(key);
    this.errors.delete(key);
    this.notify();
    const result = await this.store.write((source) => source.reopen(id));
    this.busyKeys.delete(key);
    if (!result.ok) this.errors.set(key, { line: writeError("reopen", result) });
    // The detail's answer to it stood in for the box until now; it is open again, so its controls come back.
    else this.hiddenKeys.delete(`decide:${id}`);
    this.notify();
  }

  /** A goal's new title: a refusal is the app's line for the core's code under `title:<id>`. Resolves whether it was written. */
  async rename(id: string, title: string): Promise<boolean> {
    const key = `title:${id}`;
    if (this.busyKeys.has(key)) return false;
    this.busyKeys.add(key);
    this.errors.delete(key);
    this.notify();
    const result = await this.store.write((source) => source.rename(id, { title }));
    this.busyKeys.delete(key);
    if (!result.ok) this.errors.set(key, { line: (result.code && W.renameRefused[result.code]) || W.renameFailed });
    this.notify();
    return result.ok;
  }

  /** A tile's option or the rest control on a card: sent at once; a refusal is the card's one-line error. */
  async choose(id: string, body: Answer): Promise<void> {
    const key = cardKey(id);
    if (this.busyKeys.has(key)) return;
    this.busyKeys.add(key);
    this.errors.delete(key);
    this.notify();
    const result = await this.store.write((source) => source.answer(id, body));
    this.busyKeys.delete(key);
    if (!result.ok) this.errors.set(key, { line: writeError("answer", result) });
    this.notify();
  }

  private async sendAnswer(key: string, target: DecisionTarget, body: Answer): Promise<void> {
    this.busyKeys.add(key);
    const result = await this.store.write((source) => source.answer(target.id, body));
    this.busyKeys.delete(key);
    if (!result.ok) {
      this.hiddenKeys.delete(key);
      this.errors.set(key, { line: writeError("answer", result), text: "text" in body ? body.text : "option" in body ? body.option : undefined });
    } else this.closeNotifications({ tags: [`blocked:${target.id}`], prefixes: [`ask:${target.id}:`, `question:${target.id}:`] });
    this.notify();
  }
}

export const ActionsCtx = createContext<Actions | null>(null);

export function useActions(): Actions {
  const value = useContext(ActionsCtx);
  if (!value) throw new Error("useActions outside the app shell");
  return value;
}

export function useActionsFor(store: Store, closeNotifications?: (match: CloseMatch) => void): Actions {
  const [, setTick] = useState(0);
  const actions = useMemo(() => new Actions(store, () => setTick((value) => value + 1), globalThis, closeNotifications), [store]);
  useEffect(() => {
    const flush = () => {
      actions.endToast();
      actions.sendTicks();
    };
    window.addEventListener("pagehide", flush);
    return () => window.removeEventListener("pagehide", flush);
  }, [actions]);
  return actions;
}
