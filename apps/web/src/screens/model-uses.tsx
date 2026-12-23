import { useEffect, useState } from "preact/hooks";
import type { ModelUsesPatch, ModelUsesView } from "../../../client/src/api/client";
import { SETTINGS_REVISED } from "../../../client/src/data/live";
import { EFFORTS, effortWord, modelGroups, modelName, pickModel } from "../../../client/src/model/settings";
import { MODEL_USES as M } from "../../../client/src/model-uses-words";
import { clock } from "../../../client/src/time";
import { SETTINGS_WORD as S } from "../../../client/src/settings-words";
import { useActions } from "../ui/actions";
import { ErrorLine, useApp } from "../ui/parts";
import { settingsError } from "../ui/settings-edits";
import { SEP, W } from "../../../client/src/words";
import { Group, Lines, Pill, SettingRow } from "./settings-parts";
import "./model-uses.css";

type Uses = ModelUsesView["uses"];
type Use = "goal" | keyof Uses["subagent"];
type Choice = NonNullable<Uses["goal"]>;
const rows: readonly Use[] = ["goal", "S", "M", "L"];
type Edit = { model: string; effort: Choice["reasoning_effort"] | undefined };
type Draft = { revision: string; edits: Partial<Record<Use, Edit>> };
const savedIn = (uses: Uses, use: Use) => (use === "goal" ? uses.goal : uses.subagent[use]);

const isSaved = (uses: Uses, use: Use, edit: Edit) => { const saved = savedIn(uses, use); return edit.model === (saved?.model ?? "") && edit.effort === saved?.reasoning_effort; };

/** One write with every use that changed. None while a chosen model has no thinking level yet. */
function patchFor(uses: Uses, { edits }: Draft): ModelUsesPatch | undefined {
  const patch: ModelUsesPatch = {};
  for (const use of rows) {
    const edit = edits[use];
    if (!edit || isSaved(uses, use, edit)) continue;
    if (edit.model && !edit.effort) return;
    const choice = edit.model && edit.effort ? { model: edit.model, reasoning_effort: edit.effort } : null;
    if (use === "goal") patch.goal = choice;
    else patch.subagent = { ...patch.subagent, [use]: choice };
  }
  return Object.keys(patch).length ? patch : undefined;
}

export function ModelUses() {
  const { store, wide } = useApp(), actions = useActions();
  const settings = store.get("settings"), view = store.get("modelUses"), models = store.get("settingsModels");
  const [draft, setDraft] = useState<Draft>();
  const [saving, setSaving] = useState<false | "draft" | "mine">(false);
  const [error, setError] = useState<string>();
  useEffect(() => { store.ensure([["modelUses"]]); }, [store]);

  const status = store.status("modelUses"), gateway = store.status("settingsModels");
  const connected = gateway === "ok" && models?.errors.length === 0, gatewayWord = connected ? W.connected : gateway === "pending" ? W.connecting : W.readFailed();
  const groups = modelGroups(models?.models ?? []);
  const revision = settings?.revision.id;
  const locked = !settings?.writable || !view?.writable || store.status("settings") !== "ok" || status !== "ok" || !!saving;
  // A save moves the revision itself before its draft goes: while it runs, the state it began in stands.
  const conflict = saving ? saving === "mine" : !!draft && draft.revision !== revision;
  const patch = view && draft && patchFor(view.uses, draft);
  const unchecked = !connected && rows.some((use) => draft?.edits[use]?.model);

  const settled = conflict && !saving && status === "ok" && !!view && rows.every((use) => !draft?.edits[use] || isSaved(view.uses, use, draft.edits[use]));
  useEffect(() => { if (settled) drop(); }, [settled]);

  function edit(use: Use, next: Edit) {
    setDraft({ revision: draft?.revision ?? revision ?? "", edits: { ...draft?.edits, [use]: next } });
    setError(undefined);
  }

  function drop() {
    setDraft(undefined);
    setError(undefined);
  }

  async function save() {
    if (locked || !revision || !patch) return;
    setSaving(conflict ? "mine" : "draft");
    const result = await store.write((source) => source.patchModelUses(patch, revision), { refresh: false });
    if (result.ok) {
      await store.invalidate(SETTINGS_REVISED);
      drop();
    } else if (result.status === 412) {
      // The draft keeps the revision it started from, so the refreshed one shows it as a conflict.
      await store.invalidate(SETTINGS_REVISED);
      setError(undefined);
      actions.note(W.settingsStale);
    } else setError(settingsError(result));
    setSaving(false);
  }

  function row(uses: Uses, use: Use) {
    const title = use === "goal" ? W.goal : `${M.subagent} ${use}`;
    const saved = savedIn(uses, use), edited = draft?.edits[use];
    const current = edited ?? { model: saved?.model ?? "", effort: saved?.reasoning_effort };
    const disabled = locked || conflict;
    const listed = models?.models.some((model) => pickModel(model) === current.model);
    const inherit = use === "goal" ? M.agentDefault : M.parent;
    return (
      <li key={use} class="row settings-row" data-testid={`model-use-${use}`}>
        <div class="settings-form model-use-fields">
          <label>{wide ? <span class="model-use-name"><span class={use === "goal" ? "settings-lead is-goal" : "settings-lead"} aria-hidden="true">{title[0]}</span><Lines title={title} sub={current.model ? undefined : inherit} /></span> : title}<select aria-label={`${title} ${W.model}`} value={current.model} disabled={disabled || (!connected && !saved)}
            onChange={({ currentTarget }) => edit(use, { model: currentTarget.value, effort: currentTarget.value ? current.effort : undefined })}>
            <option value="">{inherit}</option>
            {current.model && !listed && <option value={current.model}>{current.model}</option>}
            {groups.map((group) => <optgroup key={group.service} label={group.name} disabled={!connected}>
              {group.models.map((model) => <option key={model.id} value={pickModel(model)}>{modelName(model)}</option>)}
            </optgroup>)}
          </select></label>
          <label>{W.effort}<select aria-label={`${title} ${W.effort}`} value={current.effort ?? ""} disabled={disabled || !current.model || !connected}
            onChange={({ currentTarget }) => edit(use, { ...current, effort: EFFORTS.find((value) => value === currentTarget.value) })}>
            <option disabled value="">{current.model ? W.effort : W.defaultValue}</option>
            {EFFORTS.map((value) => <option key={value} value={value}>{effortWord(value)}</option>)}
          </select></label>
        </div>
        <ErrorLine line={edited && conflict ? [M.conflict, saved?.model ?? inherit, saved && effortWord(saved.reasoning_effort)].filter(Boolean).join(SEP) : undefined} />
      </li>
    );
  }

  return (
      <Group title={M.title} testid="model-uses" aside={wide ? <span class="settings-gateway" data-testid="model-gateway">{M.gateway} <Pill text={gatewayWord} tone={connected ? "done" : gateway === "pending" ? "neutral" : "failed"} /></span> : undefined}>
        {wide ? null : <SettingRow title={M.gateway} value={gatewayWord} testid="model-gateway" />}
        {view && rows.map((use) => row(view.uses, use))}
        {view && <li>
          <div class="model-use-actions">
            <button type="button" class="settings-save" disabled={locked || !patch || unchecked} onClick={save} data-testid={conflict ? "model-uses-save-mine" : undefined}>{conflict ? S.keepMine : W.save}</button>
            {draft && <button type="button" class="text-button" disabled={!!saving} onClick={drop} data-testid={conflict ? "model-uses-use-saved" : undefined}>{conflict ? S.useSaved : W.undo}</button>}
          </div>
          <ErrorLine line={error} />
        </li>}
        {status !== "ok" && <SettingRow title={status === "pending" ? W.loading : [W.readFailed(), view && W.asOf(clock(view.at))].filter(Boolean).join(SEP)}
          control={status !== "pending" && <button type="button" class="text-button" onClick={() => store.invalidate([["modelUses"]])}>{W.retry}</button>} />}
      </Group>
  );
}

export function EmbeddingModel() {
  const view = useApp().store.get("modelUses");
  return view ? <Group title={M.embedding}><SettingRow title={S.embedding} value={view.uses.embedding.model} testid="model-use-embedding" /></Group> : null;
}
