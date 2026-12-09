import { createContext } from "preact";
import { useContext, useEffect, useMemo, useState } from "preact/hooks";
import type { Answer } from "../api/client";
import type { Store } from "../data/store";
import type { Source, WriteResult } from "../data/source";
import type { DecisionTarget, Pending } from "../model";
import type { CloseMatch } from "../push";
import { writeError } from "../screens/write-error";
import { W } from "../words";

export const TOAST_MS = 5000;

export const TICK_MS = 2500;

const cardKey = (id: string) => `card:${id}`;

interface Toast {
  readonly id: number;
  readonly text: string;

  readonly onUndo: (() => void) | null;
  readonly onEnd: (() => void) | null;
  readonly timer: ReturnType<typeof setTimeout>;
}

export interface WriteError {
  readonly line: string;
  readonly text?: string;
}

export class Actions {
  private readonly hiddenKeys = new Set<string>();
  private readonly busyKeys = new Set<string>();
  private readonly errors = new Map<string, WriteError>();

  private readonly ticks = new Map<string, ReturnType<typeof setTimeout> | null>();
  private current: Toast | null = null;
  private nextToast = 1;

  version = 0;

  constructor(
    private readonly store: Store,
    private readonly onChange: () => void,
    private readonly timers: { setTimeout: typeof setTimeout; clearTimeout: typeof clearTimeout } = globalThis,

    private readonly closeNotifications: (match: CloseMatch) => void = () => {},
  ) {}

  private notify(): void {
    this.version += 1;
    this.onChange();
  }

  pending(): Pending {
    return { hidden: this.hiddenKeys };
  }

  get toast(): { readonly id: number; readonly text: string; readonly onUndo: (() => void) | null } | null {
    return this.current;
  }

  note(text: string): void {
    this.showToast(text, null);
  }

  busy(key: string): boolean {
    return this.busyKeys.has(key);
  }

  error(key: string): WriteError | undefined {
    return this.errors.get(key);
  }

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

  ticked(id: string): boolean {
    return this.ticks.has(id);
  }

  cardError(id: string): string | undefined {
    return this.errors.get(cardKey(id))?.line;
  }

  cardBusy(id: string): boolean {
    return this.busyKeys.has(cardKey(id));
  }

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

  private async guarded<T>(key: string, run: (source: Source) => Promise<WriteResult<T>>, after: (result: WriteResult<T>) => void): Promise<boolean> {
    if (this.busyKeys.has(key)) return false;
    this.busyKeys.add(key);
    this.errors.delete(key);
    this.notify();
    const result = await this.store.write(run);
    this.busyKeys.delete(key);
    after(result);
    this.notify();
    return result.ok;
  }

  async reopen(id: string): Promise<void> {
    await this.guarded(cardKey(id), (s) => s.reopen(id), (r) => (r.ok ? this.hiddenKeys.delete(`decide:${id}`) : this.errors.set(cardKey(id), { line: writeError("reopen", r) })));
  }

  rename(id: string, title: string): Promise<boolean> {
    return this.guarded(`title:${id}`, (s) => s.rename(id, { title }), (r) => {
      if (!r.ok) this.errors.set(`title:${id}`, { line: (r.code && W.renameRefused[r.code]) || W.renameFailed });
    });
  }

  async choose(id: string, body: Answer): Promise<void> {
    await this.guarded(cardKey(id), (s) => s.answer(id, body), (r) => {
      if (!r.ok) this.errors.set(cardKey(id), { line: writeError("answer", r) });
    });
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
