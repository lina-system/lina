import { useEffect, useState } from "preact/hooks";
import type { ModelUsesPatch, ModelUsesView } from "../api/client";
import { SETTINGS_REVISED } from "../data/live";
import { effortWord, modelGroups, modelName, pickModel } from "../model/settings";
import { MODEL_USES as M } from "../model-uses-words";
import { clock } from "../time";
import { useActions } from "../ui/actions";
import { ErrorLine, useApp } from "../ui/parts";
import { settingsError } from "../ui/settings-edits";
import { SEP, W } from "../words";
import "./model-uses.css";

type Uses = ModelUsesView["uses"];
type Use = "goal" | keyof Uses["subagent"];
type Choice = NonNullable<Uses["goal"]>;
const rows: readonly Use[] = ["goal", "S", "M", "L"];
const efforts: readonly Choice["reasoning_effort"][] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
type Draft = { use: Use; revision: string; model: string; effort: Choice["reasoning_effort"] | undefined };

function patchFor({ use, model, effort }: Draft): ModelUsesPatch | undefined {
  if (model && !effort) return;
  const choice = model && effort ? { model, reasoning_effort: effort } : null;
  return use === "goal" ? { goal: choice } : { subagent: { [use]: choice } };
}

export function ModelUses() {
  const { store } = useApp(), actions = useActions();
  const settings = store.get("settings"), view = store.get("modelUses"), models = store.get("settingsModels");
  const [draft, setDraft] = useState<Draft>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  useEffect(() => { store.ensure([["modelUses"]]); }, [store]);

  const status = store.status("modelUses"), gateway = store.status("settingsModels");
  const connected = gateway === "ok" && models?.errors.length === 0;
  const groups = modelGroups(models?.models ?? []);
  const revision = settings?.revision.id;
  const locked = !settings?.writable || !view?.writable || store.status("settings") !== "ok" || status !== "ok" || saving;
  const conflict = draft && draft.revision !== revision;
  const patch = draft && patchFor(draft);
  const edit = (next?: Draft) => { setDraft(next); setError(undefined); };

  async function save() {
    if (locked || conflict || !draft || !patch) return;
    setSaving(true);
    const result = await store.write((source) => source.patchModelUses(patch, draft.revision), { refresh: false });
    if (result.ok || result.status === 412) {
      await store.invalidate(SETTINGS_REVISED);
      edit();
      if (!result.ok) actions.note(W.settingsStale);
    } else setError(settingsError(result));
    setSaving(false);
  }

  function row(uses: Uses, use: Use) {
    const title = use === "goal" ? W.goal : `${M.subagent} ${use}`;
    const saved = use === "goal" ? uses.goal : uses.subagent[use];
    const active = draft?.use === use ? draft : undefined;
    const current = active ?? { use, revision: revision ?? "", model: saved?.model ?? "", effort: saved?.reasoning_effort };
    const disabled = locked || !!conflict || (!!draft && !active);
    const listed = models?.models.some((model) => pickModel(model) === current.model);
    const inherit = use === "goal" ? M.agentDefault : M.parent;
    return (
      <li key={use} class="row settings-row" data-testid={`model-use-${use}`}>
        <div class="model-use-fields">
          <span>{title}</span>
          <select aria-label={`${title} ${W.model}`} value={current.model} disabled={disabled || (!connected && !saved)}
            onChange={({ currentTarget }) => edit({ ...current, model: currentTarget.value, effort: currentTarget.value ? current.effort : undefined })}>
            <option value="">{inherit}</option>
            {current.model && !listed && <option value={current.model}>{current.model}</option>}
            {groups.map((group) => <optgroup key={group.service} label={group.name} disabled={!connected}>
              {group.models.map((model) => <option key={model.id} value={pickModel(model)}>{modelName(model)}</option>)}
            </optgroup>)}
          </select>
          <select aria-label={`${title} ${W.effort}`} value={current.effort ?? ""} disabled={disabled || !current.model || !connected}
            onChange={({ currentTarget }) => edit({ ...current, effort: efforts.find((value) => value === currentTarget.value) })}>
            <option disabled value="">{current.model ? W.effort : W.defaultValue}</option>
            {efforts.map((value) => <option key={value} value={value}>{value === "max" ? M.max : effortWord(value)}</option>)}
          </select>
        </div>
        {active && <>
          <div class="model-use-actions">
            <button type="button" class="text-button" disabled={saving} onClick={() => edit()}>{W.cancel}</button>
            <button type="button" class="text-button" disabled={locked || conflict || !patch || (!!current.model && !connected)} onClick={save}>{W.save}</button>
          </div>
          <ErrorLine line={conflict && !saving ? [M.conflict, saved?.model ?? inherit, saved && effortWord(saved.reasoning_effort)].filter(Boolean).join(SEP) : error} />
        </>}
      </li>
    );
  }

  return (
    <section class="settings-group model-uses" aria-label={M.title}>
      <h2 class="section-head settings-head"><span>{M.title}</span></h2>
      <ul class="rows" aria-label={M.title}>
        <li class="row settings-row" data-testid="model-gateway"><span class="row-body">
          <span class="lines">{M.gateway}</span>
          <span class="settings-value">{connected ? W.connected : gateway === "pending" ? W.connecting : W.readFailed()}</span>
        </span></li>
        {view && <>
          {rows.map((use) => row(view.uses, use))}
          <li class="row settings-row" data-testid="model-use-embedding"><span class="row-body">
            <span class="lines">{M.embedding}</span><span class="settings-value model-use-name">{view.uses.embedding.model}</span>
          </span></li>
        </>}
        {status !== "ok" && <li class="row settings-row"><span class="row-body">
          <span class="lines">{status === "pending" ? W.loading : [W.readFailed(), view && W.asOf(clock(view.at))].filter(Boolean).join(SEP)}</span>
          {status !== "pending" && <button type="button" class="text-button" onClick={() => store.invalidate([["modelUses"]])}>{W.retry}</button>}
        </span></li>}
      </ul>
    </section>
  );
}
