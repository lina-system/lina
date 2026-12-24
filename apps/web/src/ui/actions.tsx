import { createContext } from "preact";
import { useEffect, useMemo, useState } from "preact/hooks";
import type { Answer } from "../../../client/src/api/client";
import type { Source, WriteResult } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import type { DecisionTarget, Pending } from "../../../client/src/model";
import type { CloseMatch } from "../push";
import { writeError } from "../screens/write-error";
import { W } from "../../../client/src/words";
import { needContext } from "./parts";

export const TOAST_MS = 5000, TICK_MS = 2500;
const cardKey = (id: string) => `card:${id}`;

interface Toast { readonly id: number; readonly text: string; readonly onUndo: (() => void) | null; readonly onEnd: (() => void) | null; readonly timer: ReturnType<typeof setTimeout>; }
export interface WriteError { readonly line: string; readonly text?: string; }

export class Actions {
  private readonly hiddenKeys = new Set<string>();
  private readonly busyKeys = new Set<string>();
  private readonly errors = new Map<string, WriteError>();
  private readonly ticks = new Map<string, ReturnType<typeof setTimeout> | null>();
  private current: Toast | null = null;
  private nextToast = 1;
  private person = 0;
  version = 0;

  constructor(private readonly store: Store, private readonly onChange: () => void,
    private readonly timers: { setTimeout: typeof setTimeout; clearTimeout: typeof clearTimeout } = globalThis,
    private readonly closeNotifications: (match: CloseMatch) => void = () => {}) {}

  private notify() { this.version += 1; this.onChange(); }
  pending(): Pending { return { hidden: this.hiddenKeys }; }
  get toast(): { readonly id: number; readonly text: string; readonly onUndo: (() => void) | null } | null { return this.current; }
  note(text: string) { this.showToast(text, null); }
  busy(key: string) { return this.busyKeys.has(key); }
  error(key: string) { return this.errors.get(key); }
  dismiss(key: string) { if (this.errors.delete(key)) this.notify(); }
  ticked(id: string) { return this.ticks.has(id); }
  cardError(id: string) { return this.errors.get(cardKey(id))?.line; }
  cardBusy(id: string) { return this.busyKeys.has(cardKey(id)); }

  private showToast(text: string, onUndo: (() => void) | null, onEnd: (() => void) | null = null): void {
    this.endToast();
    const id = this.nextToast++;
    const timer = this.timers.setTimeout(() => { if (this.current?.id === id) this.endToast(); }, TOAST_MS);
    this.current = { id, text, onUndo, onEnd, timer };
    this.notify();
  }

  private finishToast(undo: boolean): void {
    const toast = this.current;
    if (!toast) return;
    this.timers.clearTimeout(toast.timer);
    this.current = null;
    (undo ? toast.onUndo : toast.onEnd)?.();
    this.notify();
  }

  endToast() { this.finishToast(false); }
  undoToast() { this.finishToast(true); }

  /** Someone else may sign in next: what still waits to go out is dropped, and no refused words are shown to them (lina#832). */
  forget(): void {
    this.person += 1;
    if (this.current) this.timers.clearTimeout(this.current.timer);
    this.current = null;
    for (const timer of this.ticks.values()) if (timer !== null) this.timers.clearTimeout(timer);
    this.ticks.clear(); this.hiddenKeys.clear(); this.errors.clear();
    this.notify();
  }

  answer(key: string, target: DecisionTarget, body: Answer): void {
    this.hiddenKeys.add(key);
    this.errors.delete(key);
    this.showToast(W.answered, () => { this.hiddenKeys.delete(key); }, () => { void this.sendAnswer(key, target, body); });
  }

  tick(id: string): void {
    const timer = this.ticks.get(id);
    if (timer === null) return;
    if (timer === undefined) { this.errors.delete(cardKey(id)); this.ticks.set(id, this.timers.setTimeout(() => void this.sendTick(id), TICK_MS)); }
    else { this.timers.clearTimeout(timer); this.ticks.delete(id); }
    this.notify();
  }

  sendTicks(): void {
    for (const [id, timer] of this.ticks) if (timer !== null) { this.timers.clearTimeout(timer); void this.sendTick(id); }
  }

  private async sendTick(id: string): Promise<void> {
    this.ticks.set(id, null);
    const result = await this.store.write((s) => s.answer(id, { text: "" }));
    this.ticks.delete(id);
    if (!result.ok) this.errors.set(cardKey(id), { line: writeError("answer", result) });
    this.notify();
  }

  private async guarded<T>(key: string, run: (source: Source) => Promise<WriteResult<T>>, after: (result: WriteResult<T>) => void): Promise<boolean> {
    if (this.busyKeys.has(key)) return false;
    this.busyKeys.add(key); this.errors.delete(key); this.notify();
    const result = await this.store.write(run);
    this.busyKeys.delete(key); after(result); this.notify();
    return result.ok;
  }

  async reopen(id: string) { await this.guarded(cardKey(id), (s) => s.reopen(id), (r) => (r.ok ? this.hiddenKeys.delete(`decide:${id}`) : this.errors.set(cardKey(id), { line: writeError("reopen", r) }))); }
  async takeOver(id: string) { await this.branch(id, (s) => s.takeOver(id)); }
  async handBack(id: string, head: string) { await this.branch(id, (s) => s.handBack(id, head)); }
  private async branch(id: string, write: (s: Source) => Promise<WriteResult<unknown>>) { await this.guarded(cardKey(id), write, (r) => { if (!r.ok) this.errors.set(cardKey(id), { line: writeError("branch", r) }); }); }
  rename(id: string, title: string): Promise<boolean> { return this.guarded(`title:${id}`, (s) => s.rename(id, { title }), (r) => { if (!r.ok) this.errors.set(`title:${id}`, { line: (r.code && W.renameRefused[r.code]) || W.renameFailed }); }); }
  /** The run's preview address, or null with the reason kept under `preview:<run>`. */
  async openPreview(run: string): Promise<string | null> {
    let address: string | null = null;
    await this.guarded(`preview:${run}`, (s) => s.openPreview(run), (r) => { if (r.ok) address = r.data.address; else this.errors.set(`preview:${run}`, { line: r.status === 404 ? W.previewClosed : W.writeFailed }); });
    return address;
  }
  checkTogether(ids: readonly string[]): Promise<boolean> { return this.guarded(CHECK_TOGETHER, (s) => s.check(ids), (r) => { if (!r.ok) this.errors.set(CHECK_TOGETHER, { line: writeError("answer", r) }); }); }
  async choose(id: string, body: Answer) { await this.guarded(cardKey(id), (s) => s.answer(id, body), (r) => { if (!r.ok) this.errors.set(cardKey(id), { line: writeError("answer", r) }); }); }

  private async sendAnswer(key: string, target: DecisionTarget, body: Answer): Promise<void> {
    const person = this.person;
    this.busyKeys.add(key);
    const result = await this.store.write((s) => s.answer(target.id, body));
    this.busyKeys.delete(key);
    if (person !== this.person) return this.notify();
    if (result.ok) this.closeNotifications({ tags: [`blocked:${target.id}`], prefixes: [`ask:${target.id}:`, `question:${target.id}:`] });
    else { this.hiddenKeys.delete(key); this.errors.set(key, { line: writeError("answer", result), text: "text" in body ? body.text : "option" in body ? body.option : undefined }); }
    this.notify();
  }
}

export const CHECK_TOGETHER = "check:evidence";
export const ActionsCtx = createContext<Actions | null>(null);
export const useActions = () => needContext(ActionsCtx, "useActions");
export function useActionsFor(store: Store, closeNotifications?: (match: CloseMatch) => void): Actions {
  const [, setTick] = useState(0);
  const actions = useMemo(() => new Actions(store, () => setTick((v) => v + 1), globalThis, closeNotifications), [store]);
  useEffect(() => { const flush = () => { actions.endToast(); actions.sendTicks(); }; window.addEventListener("pagehide", flush); return () => window.removeEventListener("pagehide", flush); }, [actions]);
  return actions;
}
