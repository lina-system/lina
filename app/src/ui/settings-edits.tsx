import { createContext } from "preact";
import { useMemo, useState } from "preact/hooks";
import type { DndState, DndStatus, Settings, SettingsPatch, SettingsView, SettingsWritten } from "../api/client";
import { SETTINGS_REVISED } from "../data/live";
import type { WriteResult } from "../data/source";
import type { Store } from "../data/store";
import { mergePatch } from "../model/settings";
import { W } from "../words";
import type { Actions } from "./actions";
import { needContext } from "./parts";

export const ROLLBACK_KEY = "rollback";
export const settingsError = (result: Extract<WriteResult<unknown>, { ok: false }>) =>
  result.status === 429 ? W.errTooMany : (result.detail ?? W.writeFailed);

interface Edit { readonly id: number; readonly key: string; readonly patch: SettingsPatch; }

export class SettingsEdits {
  private edits: Edit[] = [];
  private readonly errors = new Map<string, string>();
  private sending: Promise<void> = Promise.resolve();
  private generation = 0;
  private nextId = 1;
  private rolling = false;
  private savingDnd = false;
  private asking = false;
  private editing = false;
  private basis: string | null = null;
  private pending = 0;
  version = 0;

  constructor(private readonly store: Store, private readonly actions: Pick<Actions, "note">, private readonly onChange: () => void) {}

  get view(): SettingsView | undefined { return this.store.get("settings"); }
  get writable() { return this.view?.writable === true; }
  get dndBusy() { return this.savingDnd; }
  async changeDnd(change: (current: DndStatus) => DndState | null): Promise<boolean> {
    if (this.savingDnd) return false;
    this.savingDnd = true;
    this.errors.delete("dnd");
    this.notify();
    try {
      await this.store.invalidate([["dnd"]]);
      const current = this.store.get("dnd");
      if (!current || this.store.status("dnd") !== "ok") return false;
      const next = change(current);
      if (!next) {
        this.actions.note(W.settingsStale);
        return false;
      }
      const result = await this.store.write((source) => source.putDnd(next), { refresh: false });
      if (!result.ok) {
        const error = result.detail || W.saveFailed;
        this.errors.set("dnd", error);
        this.actions.note(error);
        return false;
      }
      await this.store.invalidate([["dnd"], ["settings"]]);
      return this.store.status("dnd") === "ok";
    } finally {
      this.savingDnd = false;
      this.notify();
    }
  }
  get rollingBack() { return this.rolling; }
  get askingRollback() { return this.asking; }
  get editingRules() { return this.editing && this.writable; }

  askRollback(asking: boolean): void { this.asking = asking && this.writable && !this.rolling; this.notify(); }
  editRules(editing: boolean): void { if (this.editing !== editing) { this.editing = editing; this.notify(); } }
  settings(): Settings { return this.edits.reduce<Settings>((s, e) => mergePatch(s, e.patch), this.view?.settings ?? {}); }
  error(key: string) { return this.errors.get(key); }

  change(key: string, patch: SettingsPatch): void {
    if (!this.writable) return;
    const edit: Edit = { id: this.nextId++, key, patch };
    this.edits.push(edit); this.errors.delete(key); this.notify();
    void this.inTurn(key, (rev) => this.store.write((s) => s.patchSettings(patch, rev), { refresh: false }), () => {
      this.edits = this.edits.filter((e) => e.id !== edit.id);
    });
  }

  rollback(): Promise<void> {
    this.asking = false;
    if (!this.writable || this.rolling) return Promise.resolve();
    this.rolling = true; this.errors.delete(ROLLBACK_KEY); this.notify();
    return this.inTurn(ROLLBACK_KEY, (rev) => this.store.write((s) => s.rollbackSettings(rev), { refresh: false }), () => {}).then(() => {
      this.rolling = false; this.notify();
    });
  }

  private inTurn(key: string, send: (revision: string) => Promise<WriteResult<SettingsWritten>>, sent: () => void): Promise<void> {
    if (this.pending++ === 0) this.basis = this.view?.revision.id ?? null;
    const generation = this.generation;
    const run = async () => {
      try {
        if (generation !== this.generation) return;
        const revision = this.basis;
        if (revision === null || this.view?.revision.id !== revision) await this.stale();
        else await this.settle(key, await send(revision), sent);
        this.notify();
      } finally { this.pending -= 1; }
    };
    return (this.sending = this.sending.then(run, run));
  }

  private async settle(key: string, result: WriteResult<SettingsWritten>, sent: () => void): Promise<void> {
    if (result.ok) { this.basis = result.data.revision.id; await this.store.invalidate(SETTINGS_REVISED); sent(); }
    else if (result.status === 412) await this.stale();
    else { this.errors.set(key, settingsError(result)); await this.dropQueued(); }
  }

  private async dropQueued(): Promise<void> { this.generation += 1; this.edits = []; await this.store.invalidate(SETTINGS_REVISED); }
  private async stale(): Promise<void> { await this.dropQueued(); this.actions.note(W.settingsStale); }
  private notify(): void { this.version += 1; this.onChange(); }
}

export const SettingsCtx = createContext<SettingsEdits | null>(null);
export const useSettingsEdits = () => needContext(SettingsCtx, "useSettingsEdits");
export function useSettingsEditsFor(store: Store, actions: Pick<Actions, "note">): SettingsEdits {
  const [, setTick] = useState(0);
  return useMemo(() => new SettingsEdits(store, actions, () => setTick((v) => v + 1)), [store, actions]);
}
