import type { Settings, SettingsPatch, SettingsRunner } from "../../../../client/src/api/client";
import { BUILTIN_RUNNER } from "../../../../client/src/model/settings";
import { useApp } from "../../ui/parts";
import { useSettingsEdits } from "../../ui/settings-edits";

export function useSettings() {
  const app = useApp(), edits = useSettingsEdits(), modelsView = app.store.get("settingsModels");
  const errored = modelsView?.errors.length ? modelsView : edits.view?.errors.length ? edits.view : undefined;
  return { ...app, edits, settings: edits.settings(), models: modelsView?.models ?? [], modelsView, staleAt: errored ? errored.at : null, locked: !edits.writable };
}

export function runnerPatch(settings: Settings, name: string, fields: Partial<Record<keyof SettingsRunner, unknown>>): SettingsPatch {
  const listed = Boolean(settings.worker?.runners?.[name]);
  return { worker: { runners: { [name]: !listed && name === BUILTIN_RUNNER ? { type: BUILTIN_RUNNER, ...fields } : fields } } };
}
