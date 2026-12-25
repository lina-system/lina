import type { Settings, SettingsPatch, SettingsRunner } from "../../../../client/src/api/client";
import { BUILTIN_RUNNER, serviceQuotas } from "../../../../client/src/model/settings";
import { useApp } from "../../ui/parts";
import { useSettingsEdits } from "../../ui/settings-edits";

export function useSettings() {
  const app = useApp(), edits = useSettingsEdits(), modelsView = app.store.get("settingsModels");
  const errored = modelsView?.errors.length ? modelsView : edits.view?.errors.length ? edits.view : undefined;
  // The core answers without a model when it could not read the gateway, which is a failed read and no empty list.
  const modelsRead = modelsView?.errors.length ? "failed" : app.store.status("settingsModels");
  return { ...app, edits, settings: edits.settings(), models: modelsView?.models ?? [], modelsRead, staleAt: errored ? errored.at : null, locked: !edits.writable };
}

/** The services of the accounts page and its line on the index. `now` is the core's clock, for the device's can be hours off: it counts only the time since the answer. `listRead` says why there is none, and only two good reads say that there is no service. */
export function useQuotas() {
  const { store, models, modelsRead, now: device } = useSettings(), view = store.get("quota");
  const now = view ? view.at + Math.max(0, device - (store.receivedAt("quota") ?? device)) : device;
  const quotaRead = view && (view.errors.length || !view.quota) ? "failed" : store.status("quota");
  return { quotas: serviceQuotas(view, quotaRead === "ok", modelsRead === "ok" ? models : [], now), listRead: quotaRead === "ok" ? modelsRead : quotaRead, now };
}

export function runnerPatch(settings: Settings, name: string, fields: Partial<Record<keyof SettingsRunner, unknown>>): SettingsPatch {
  const listed = Boolean(settings.worker?.runners?.[name]);
  return { worker: { runners: { [name]: !listed && name === BUILTIN_RUNNER ? { type: BUILTIN_RUNNER, ...fields } : fields } } };
}

/** The time by the core's clock, which gives a node's times. This device's own clock may be wrong. */
export function useCoreNow() {
  const { now, store } = useSettings(), at = store.get("devices")?.at, readAt = store.receivedAt("devices");
  return at === undefined || readAt === undefined ? now : at + Math.max(0, now - readAt);
}
