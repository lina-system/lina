import { createContext } from "preact";
import { useMemo, useState } from "preact/hooks";
import type { DndState, DndStatus, Settings, SettingsChange, SettingsPatch, SettingsView, SettingsWritten } from "../../../client/src/api/client";
import { SETTINGS_REVISED } from "../../../client/src/data/live";
import type { WriteResult } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { diffFields, diffSettings, mergePatch } from "../../../client/src/model/settings";
import { W } from "../../../client/src/words";
import type { Actions } from "./actions";
import { needContext } from "./parts";

export const ROLLBACK_KEY = "rollback";
export const settingsError = (result: Extract<WriteResult<unknown>, { ok: false }>) =>
  result.status === 429 ? W.errTooMany : (result.detail ?? W.writeFailed);

/** A change that builds on the saved value is worked out again whenever that value is read again. */
type Change = SettingsPatch | ((saved: Settings) => SettingsPatch);
interface Edit { readonly id: number; readonly key: string; readonly patch: Change; readonly held?: boolean; readonly form?: boolean; }
const patchOn = (saved: Settings, patch: Change) => (typeof patch === "function" ? patch(saved) : patch);
const withEdits = (saved: Settings, edits: readonly Edit[]) => edits.reduce((s, { patch }) => mergePatch(s, patchOn(s, patch)), saved);

/** Changes that lost to another window's save, kept until the person saves them again or takes what is saved. */
export interface HeldEdits { readonly mine: readonly SettingsChange[]; readonly elsewhere: readonly SettingsChange[]; }

export class SettingsEdits {
  private lost: { readonly edits: readonly Edit[]; readonly before: Settings } | null = null;
  private edits: Edit[] = [];
  private readonly errors = new Map<string, { readonly line: string; readonly path?: string }>();
  private sending: Promise<void> = Promise.resolve();
  private generation = 0;
  private nextId = 1;
  private rolling = false;
  private savingDnd = false;
  private basis: string | null = null;
  private basisSettings: Settings = {};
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
        this.errors.set("dnd", { line: error });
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
  get busy() { return this.edits.length > 0; }
  /** Longer than `busy`: until the settings are read again, a next save would lose to the same revision. */
  get saving() { return this.pending > 0; }
  get rollingBack() { return this.rolling; }

  get held(): HeldEdits | null {
    const saved = this.view?.settings;
    if (!this.lost || !saved) return null;
    const mine = diffFields(saved, withEdits(saved, this.lost.edits));
    if (mine.length) return { mine, elsewhere: diffSettings(this.lost.before, saved) };
    // Nothing differs any more: kept, it would come back with the next change made elsewhere.
    if (this.store.status("settings") === "ok") this.lost = null;
    return null;
  }
  saveHeld(): void {
    if (!this.writable) return;
    const edits = this.lost?.edits ?? [];
    this.dropHeld();
    for (const { key, patch } of edits) this.change(key, patch, { held: true });
  }
  dropHeld(): void { this.lost = null; this.notify(); }

  settings(): Settings { return withEdits(this.view?.settings ?? {}, this.edits); }
  error(key: string) { return this.errors.get(key)?.line; }
  /** The setting the core named when it refused the value itself, as in `worker.default_runner: …`. */
  refusedPath(key: string) { return this.errors.get(key)?.path; }
  dismiss(key: string): void { this.errors.delete(key); this.notify(); }

  /** A `form` keeps its own text, so a change of it that loses to another save is told there and not offered beside the saved value. */
  change(key: string, patch: Change, { held = false, form = false } = {}): void {
    if (!this.writable) return;
    const edit: Edit = { id: this.nextId++, key, patch, held, form };
    if (this.lost) { const edits = this.lost.edits.filter((each) => each.key !== key); this.lost = edits.length ? { ...this.lost, edits } : null; }
    this.edits.push(edit); this.errors.delete(key); this.notify();
    void this.inTurn(key, (rev) => this.store.write((s) => s.patchSettings(patchOn(this.view?.settings ?? {}, patch), rev), { refresh: false }), () => {
      this.edits = this.edits.filter((e) => e.id !== edit.id);
      this.basisSettings = mergePatch(this.basisSettings, patchOn(this.basisSettings, patch));
    });
  }

  rollback(): Promise<void> {
    if (!this.writable || this.rolling) return Promise.resolve();
    this.rolling = true; this.errors.delete(ROLLBACK_KEY); this.notify();
    return this.inTurn(ROLLBACK_KEY, (rev) => this.store.write((s) => s.rollbackSettings(rev), { refresh: false }), () => { this.basisSettings = this.view?.settings ?? {}; }).then(() => {
      this.rolling = false; this.notify();
    });
  }

  private inTurn(key: string, send: (revision: string) => Promise<WriteResult<SettingsWritten>>, sent: () => void): Promise<void> {
    if (this.pending++ === 0) { this.basis = this.view?.revision.id ?? null; this.basisSettings = this.view?.settings ?? {}; }
    const generation = this.generation;
    const run = async () => {
      try {
        if (generation !== this.generation) return;
        const revision = this.basis;
        if (revision === null || this.view?.revision.id !== revision) await this.stale();
        else await this.settle(key, await send(revision), sent);
      } finally { this.pending -= 1; this.notify(); }
    };
    return (this.sending = this.sending.then(run, run));
  }

  private async settle(key: string, result: WriteResult<SettingsWritten>, sent: () => void): Promise<void> {
    if (result.ok) { this.basis = result.data.revision.id; await this.store.invalidate(SETTINGS_REVISED); sent(); }
    else if (result.status === 412) await this.stale();
    else { this.errors.set(key, { line: settingsError(result), path: result.status === 422 ? result.detail?.split(":")[0] : undefined }); await this.refused(); }
  }

  /** Kept choices were already offered once, so the ones this refusal leaves unsaved are offered again. */
  private async refused(): Promise<void> {
    const kept = this.edits.filter((edit, at) => edit.held && !this.edits.slice(at + 1).some((later) => later.key === edit.key)), before = this.basisSettings;
    await this.dropQueued();
    // Nor is a kept choice offered in place of a newer one for the same field, made while it was sent or while the settings were read again.
    const edits = kept.filter(({ key }) => !this.edits.some((each) => each.key === key));
    if (edits.length) this.lost = { edits, before };
  }

  private async dropQueued(): Promise<void> { this.generation += 1; this.edits = []; await this.store.invalidate(SETTINGS_REVISED); }
  private async stale(): Promise<void> {
    const forms = this.edits.filter(({ form }) => form);
    const offered = this.edits.filter(({ form }) => !form);
    const lost = offered.length ? { edits: [...(this.lost?.edits ?? []), ...offered], before: this.lost?.before ?? this.basisSettings } : this.lost;
    await this.dropQueued();
    for (const { key } of forms) this.errors.set(key, { line: W.settingsStale });
    // Shown only once the saved copy is read again: saving it earlier would lose to the same revision a second time.
    // A newer choice for the same field, made during that read, takes the place of the lost one.
    const edits = lost?.edits.filter(({ key }) => !this.edits.some((each) => each.key === key)) ?? [];
    this.lost = lost && edits.length ? { ...lost, edits } : null;
    this.actions.note(W.settingsStale);
  }
  /** Drops the changes still queued or lost to another save: they belong to the person who made them (lina#832). */
  forget(): void { this.generation += 1; this.edits = []; this.lost = null; this.errors.clear(); this.notify(); }
  private notify(): void { this.version += 1; this.onChange(); }
}

export const SettingsCtx = createContext<SettingsEdits | null>(null);
export const useSettingsEdits = () => needContext(SettingsCtx, "useSettingsEdits");
export function useSettingsEditsFor(store: Store, actions: Pick<Actions, "note">): SettingsEdits {
  const [, setTick] = useState(0);
  return useMemo(() => new SettingsEdits(store, actions, () => setTick((v) => v + 1)), [store, actions]);
}
