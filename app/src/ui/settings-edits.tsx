import { createContext } from "preact";
import { useContext, useMemo, useState } from "preact/hooks";
import type { Settings, SettingsPatch, SettingsView, SettingsWritten } from "../api/client";
import { SETTINGS_REVISED } from "../data/live";
import type { WriteResult } from "../data/source";
import type { Store } from "../data/store";
import { mergePatch } from "../model/settings";
import { W } from "../words";
import type { Actions } from "./actions";

export const ROLLBACK_KEY = "rollback";

export function settingsError(result: Extract<WriteResult<unknown>, { ok: false }>): string {
  if (result.status === 429) return W.errTooMany;
  return result.detail ?? W.writeFailed;
}

interface Edit {
  readonly id: number;
  readonly key: string;
  readonly patch: SettingsPatch;
}

export class SettingsEdits {
  private edits: Edit[] = [];
  private readonly errors = new Map<string, string>();
  private sending: Promise<void> = Promise.resolve();
  private generation = 0;
  private nextId = 1;
  private rolling = false;
  private asking = false;
  private editing = false;

  private basis: string | null = null;
  private pending = 0;
  version = 0;

  constructor(
    private readonly store: Store,
    private readonly actions: Pick<Actions, "note">,
    private readonly onChange: () => void,
  ) {}

  get view(): SettingsView | undefined { return this.store.get("settings"); }
  get writable(): boolean { return this.view?.writable === true; }
  get rollingBack(): boolean { return this.rolling; }
  get askingRollback(): boolean { return this.asking; }
  get editingRules(): boolean { return this.editing && this.writable; }

  askRollback(asking: boolean): void {
    this.asking = asking && this.writable && !this.rolling;
    this.notify();
  }

  editRules(editing: boolean): void {
    if (this.editing === editing) return;
    this.editing = editing;
    this.notify();
  }

  settings(): Settings {
    return this.edits.reduce<Settings>((settings, edit) => mergePatch(settings, edit.patch), this.view?.settings ?? {});
  }

  error(key: string): string | undefined {
    return this.errors.get(key);
  }

  change(key: string, patch: SettingsPatch): void {
    if (!this.writable) return;
    const edit: Edit = { id: this.nextId++, key, patch };
    this.edits.push(edit);
    this.errors.delete(key);
    this.notify();
    const send = (revision: string) => this.store.write((source) => source.patchSettings(patch, revision), { refresh: false });
    void this.inTurn(key, send, () => {
      this.edits = this.edits.filter((each) => each.id !== edit.id);
    });
  }

  rollback(): Promise<void> {
    this.asking = false;
    if (!this.writable || this.rolling) return Promise.resolve();
    this.rolling = true;
    this.errors.delete(ROLLBACK_KEY);
    this.notify();
    return this.inTurn(ROLLBACK_KEY, (revision) => this.store.write((source) => source.rollbackSettings(revision), { refresh: false }), () => {}).then(() => {
      this.rolling = false;
      this.notify();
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
      } finally {
        this.pending -= 1;
      }
    };
    this.sending = this.sending.then(run, run);
    return this.sending;
  }

  private async settle(key: string, result: WriteResult<SettingsWritten>, sent: () => void): Promise<void> {
    if (result.ok) {
      this.basis = result.data.revision.id;
      await this.store.invalidate(SETTINGS_REVISED);
      sent();
    } else if (result.status === 412) {
      await this.stale();
    } else {
      this.errors.set(key, settingsError(result));
      await this.dropQueued();
    }
  }

  private async dropQueued(): Promise<void> {
    this.generation += 1;
    this.edits = [];
    await this.store.invalidate(SETTINGS_REVISED);
  }

  private async stale(): Promise<void> {
    await this.dropQueued();
    this.actions.note(W.settingsStale);
  }

  private notify(): void {
    this.version += 1;
    this.onChange();
  }
}

export const SettingsCtx = createContext<SettingsEdits | null>(null);

export function useSettingsEdits(): SettingsEdits {
  const value = useContext(SettingsCtx);
  if (!value) throw new Error("useSettingsEdits outside the app shell");
  return value;
}

export function useSettingsEditsFor(store: Store, actions: Pick<Actions, "note">): SettingsEdits {
  const [, setTick] = useState(0);
  return useMemo(() => new SettingsEdits(store, actions, () => setTick((value) => value + 1)), [store, actions]);
}
