import { createContext } from "preact";
import { useMemo, useState } from "preact/hooks";
import { SETTINGS_HISTORY, type Settings, type SettingsChange, type SettingsPatch, type SettingsView, type SettingsWritten } from "../../../client/src/api/client";
import { SETTINGS_REVISED } from "../../../client/src/data/live";
import type { WriteResult } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { diffFields, diffSettings, mergePatch } from "../../../client/src/model/settings";
import { SEP, W } from "../../../client/src/words";
import type { Actions } from "./actions";
import { needContext } from "./parts";

export const ROLLBACK_KEY = "rollback";
export const NOTIFICATIONS_KEY = "notifications";
export const settingsError = (result: Extract<WriteResult<unknown>, { ok: false }>) =>
  result.status === 429 ? W.errTooMany : (result.detail ?? W.writeFailed);

/** A change that builds on the saved value is worked out again whenever that value is read again. */
type Change = SettingsPatch | ((saved: Settings) => SettingsPatch);
interface Edit { readonly id: number; readonly key: string; readonly patch: Change; readonly held?: boolean; readonly form?: boolean; }
const patchOn = (saved: Settings, patch: Change) => (typeof patch === "function" ? patch(saved) : patch);
const withEdits = (saved: Settings, edits: readonly Edit[]) => edits.reduce((s, { patch }) => mergePatch(s, patchOn(s, patch)), saved);

/** Each change as it was sent: worked out on what it built on, not on a copy read later. */
function patchesOn(saved: Settings, edits: readonly Edit[]): SettingsPatch[] {
  let at = saved;
  return edits.map(({ patch }) => { const sent = patchOn(at, patch); at = mergePatch(at, sent); return sent; });
}

/** Why a save was refused, the setting the core named, and the revisions it still speaks of: the one it was sent on and those written here after it. */
interface Refusal { readonly text: string; readonly path?: string; readonly revisions: Set<string>; }

/** Changes that lost to another window's save, kept until the person saves them again or takes what is saved. */
export interface HeldEdits { readonly mine: readonly SettingsChange[]; readonly elsewhere: readonly SettingsChange[]; }

export class SettingsEdits {
  private lost: { readonly edits: readonly Edit[]; readonly before: Settings } | null = null;
  private edits: Edit[] = [];
  private readonly errors = new Map<string, Refusal>();
  private sending: Promise<void> = Promise.resolve();
  private generation = 0;
  private nextId = 1;
  private rolling = false;
  private basis: string | null = null;
  private basisSettings: Settings = {};
  private pending = 0;
  version = 0;

  constructor(private readonly store: Store, private readonly actions: Pick<Actions, "note">, private readonly onChange: () => void) {}

  get view(): SettingsView | undefined { return this.store.get("settings"); }
  get writable() { return this.view?.writable === true; }
  /** A change that lost to another window leaves `edits` before it is offered, so a turn counts until it ends. An undo is a turn too. */
  get busy() { return this.edits.length > 0 || this.pending > 0; }

  get held(): HeldEdits | null {
    const saved = this.view?.settings;
    if (!this.lost || !saved) return null;
    const mine = diffFields(saved, withEdits(saved, this.lost.edits));
    if (mine.length) return { mine, elsewhere: diffSettings(this.lost.before, saved) };
    // Nothing differs any more: kept, it would come back with the next change made elsewhere.
    if (this.store.status("settings") === "ok") this.lost = null;
    return null;
  }
  /** A lost choice that equals the old copy on screen: no banner offers it until the settings are read again. */
  get hidden() { return this.held === null && this.lost !== null; }
  saveHeld(): void {
    if (!this.writable) return;
    const edits = this.lost?.edits ?? [];
    this.dropHeld();
    for (const { key, patch } of edits) this.change(key, patch, { held: true });
  }
  dropHeld(): void { for (const { key } of this.lost?.edits ?? []) this.errors.delete(key); this.lost = null; this.notify(); }

  settings(): Settings { return withEdits(this.view?.settings ?? {}, this.edits); }
  /** A change made elsewhere is a newer state, so an older refusal says nothing about it. */
  private refusal(key: string) { const refusal = this.errors.get(key); return refusal && this.view && refusal.revisions.has(this.view.revision.id) ? refusal : undefined; }
  error(key: string) { return this.refusal(key)?.text; }
  /** The setting the core named when it refused the value itself, as in `worker.default_runner: …`. */
  refusedPath(key: string) { return this.refusal(key)?.path; }
  saving(key: string) { return this.edits.some((e) => e.key === key); }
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
    this.rolling = true; this.errors.delete(ROLLBACK_KEY);
    const turn = this.inTurn(ROLLBACK_KEY, (rev) => this.store.write((s) => s.rollbackSettings(rev), { refresh: false }), () => { this.basisSettings = this.view?.settings ?? {}; });
    this.notify();
    return turn.then(() => { this.rolling = false; });
  }

  private inTurn(key: string, send: (revision: string) => Promise<WriteResult<SettingsWritten>>, sent: () => void): Promise<void> {
    if (this.pending++ === 0) { this.basis = this.view?.revision.id ?? null; this.basisSettings = this.view?.settings ?? {}; }
    const generation = this.generation;
    const run = async () => {
      try {
        if (generation !== this.generation) return;
        const revision = this.basis;
        if (revision === null || this.view?.revision.id !== revision) await this.stale();
        else await this.settle(key, revision, await send(revision), sent);
      } finally { this.pending -= 1; this.notify(); }
    };
    return (this.sending = this.sending.then(run, run));
  }

  private async settle(key: string, revision: string, result: WriteResult<SettingsWritten>, sent: () => void): Promise<void> {
    if (result.ok) {
      const written = this.basis = result.data.revision.id;
      for (const { revisions } of this.errors.values()) if (revisions.has(revision)) revisions.add(written);
      await this.store.invalidate(SETTINGS_REVISED); sent();
    }
    else if (result.status === 412) await this.stale();
    else {
      const asked = this.edits, patches = patchesOn(this.basisSettings, asked), revisions = new Set([revision]);
      let text = settingsError(result);
      const behind = asked.map((e) => e.key).filter((each) => each !== key);
      for (const each of behind) this.errors.set(each, { text: W.writeFailed, revisions });
      this.errors.set(key, { text, path: result.status === 422 ? result.detail?.split(":")[0] : undefined, revisions });
      if (!(await this.refused())) return;
      // The state read since then shows whether the choices are saved, and the history whether a rollback landed.
      const now = this.view?.settings ?? {}, holds = (sent: readonly SettingsPatch[]) => diffSettings(now, sent.reduce<Settings>((s, patch) => mergePatch(s, patch), now)).length === 0, held = holds(patches);
      for (const each of behind) if (holds(patches.filter((_, at) => asked[at].key === each))) this.errors.delete(each);
      if (key === ROLLBACK_KEY && (result.status === 0 || result.status === 504)) {
        const landed = this.rolledBack(revision);
        if (landed) { for (const each of [key, ...behind]) this.errors.delete(each); if (!held) this.actions.note(text); return; }
        if (landed === null) this.errors.set(key, { text: text = held ? W.rollbackUnknown : [W.rollbackUnknown, text].join(SEP), revisions });
      }
      // A newer state already hides the reason, so it is said once instead, unless that state holds every choice.
      if (!(held && key !== ROLLBACK_KEY) && this.view && this.view.revision.id !== revision) this.actions.note(text);
    }
  }

  /** Whether the write that followed `revision` was a rollback; null when what was read does not say. */
  private rolledBack(revision: string): boolean | null {
    const next = this.store.get("settingsHistory", SETTINGS_HISTORY.all)?.revisions.find(({ base }) => base === revision);
    if (next) return Boolean(next.rollback_of);
    return this.store.status("settings") === "ok" && this.view?.revision.id === revision ? false : null;
  }

  /** Kept choices were already offered once, so the ones this refusal leaves unsaved are offered again. False as in `dropQueued`. */
  private async refused(): Promise<boolean> {
    const kept = this.edits.filter((edit, at) => edit.held && !this.edits.slice(at + 1).some((later) => later.key === edit.key)), before = this.basisSettings;
    if (!(await this.dropQueued())) return false;
    // Nor is a kept choice offered in place of a newer one for the same field, made while it was sent or while the settings were read again.
    const edits = kept.filter(({ key }) => !this.edits.some((each) => each.key === key));
    if (edits.length) this.lost = { edits, before };
    return true;
  }

  /** False when `forget` ran during the read: what was lost then belongs to the person who left. */
  private async dropQueued(): Promise<boolean> { const generation = this.generation += 1; this.edits = []; await this.store.invalidate(SETTINGS_REVISED); return generation === this.generation; }
  private async stale(): Promise<void> {
    // The profile menu shows no kept change, so its switch goes back to the saved value, and the note says why.
    const kept = this.edits.filter(({ key, form }) => !form && key !== NOTIFICATIONS_KEY), forms = this.edits.filter(({ form }) => form);
    const before = this.basisSettings;
    if (!(await this.dropQueued())) return;
    const read = this.view?.revision.id;
    if (read) for (const { key } of forms) this.errors.set(key, { text: W.settingsStale, revisions: new Set([read]) });
    // Shown only once the saved copy is read again: saving it earlier would lose to the same revision a second time.
    // A newer choice for the same field, made during that read, takes the place of the lost one. What was offered
    // before is taken from now, so a change discarded during the read stays discarded.
    const edits = [...(this.lost?.edits ?? []), ...kept].filter(({ key }) => !this.edits.some((each) => each.key === key));
    this.lost = edits.length ? { edits, before: this.lost?.before ?? before } : null;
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
