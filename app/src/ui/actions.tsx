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
    const flush = () => actions.endToast();
    window.addEventListener("pagehide", flush);
    return () => window.removeEventListener("pagehide", flush);
  }, [actions]);
  return actions;
}
