import { SETTINGS_ROUTES } from "../../../client/src/data/live";
import { W } from "../../../client/src/words";
import { BellIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { useSettingsEdits } from "../ui/settings-edits";

/** The person's one notification setting, shared by every client. The core sends alerts until it is turned off. */
export function NotificationSwitch() {
  const { store } = useApp(), edits = useSettingsEdits();
  const status = store.status("settings"), failed = !edits.view && (status === "failed" || status === "missing");
  const on = edits.settings().notifications?.enabled ?? true, error = edits.error("notifications");
  const state = failed ? W.readFailed() : !edits.view ? W.loading : on ? W.switchOn : W.switchOff;
  return <button type="button" role="switch" class="profile-row" data-testid="notification-switch" aria-label={W.notifyAll} aria-checked={Boolean(edits.view) && on}
    disabled={!failed && !edits.writable} onClick={() => failed ? void store.invalidate(SETTINGS_ROUTES) : edits.change("notifications", { notifications: { enabled: !on } })}>
    <BellIcon /><span>{W.notifyAll}</span>
    <small class={error || failed ? "is-red" : undefined} role={error ? "alert" : undefined}>{error ?? state}</small>
    <span class="switch" aria-hidden="true" />
  </button>;
}
