import { useId, useLayoutEffect, useRef, useState } from "preact/hooks";
import { SETTINGS_ROUTES } from "../../../client/src/data/live";
import { W } from "../../../client/src/words";
import { BellIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { NOTIFICATIONS_KEY, useSettingsEdits } from "../ui/settings-edits";

/** The person's one notification setting, shared by every client. The core sends alerts until it is turned off. */
export function NotificationSwitch() {
  const { store } = useApp(), edits = useSettingsEdits(), toggle = useRef<HTMLButtonElement>(null), retry = useRef<HTMLButtonElement>(null), asked = useRef(false);
  // Only the copy that was pressed announces, until the focus leaves it (WebKit gives a pressed button none, so the press does): a copy that opens later, or shows again behind a closed menu, stays quiet.
  // A press waits for its answer wherever the focus goes meanwhile, and a refusal is then said until the focus moves again.
  const [pressed, setPressed] = useState(false), reasonId = useId();
  const status = store.status("settings"), on = edits.settings().notifications?.enabled ?? true, error = edits.error(NOTIFICATIONS_KEY);
  // While a choice is being saved, and after a refusal, the last value read still stands, so a press sends the next choice.
  const failed = (status === "failed" || status === "missing") && !(edits.view && (error || edits.saving(NOTIFICATIONS_KEY))), known = !failed && Boolean(edits.view);
  const reason = error ?? (failed ? W.readFailed() : null);
  const waiting = edits.saving(NOTIFICATIONS_KEY);
  useLayoutEffect(() => {
    if (!pressed) return;
    if (!reason) { if (!waiting) setPressed(false); return; }
    const moved = (event: FocusEvent) => { if (event.target !== toggle.current) setPressed(false); };
    document.addEventListener("focusin", moved);
    return () => document.removeEventListener("focusin", moved);
  }, [pressed, reason, waiting]);
  // The keyboard stays on this setting when the switch is disabled under it and when the retry it stood on goes away.
  useLayoutEffect(() => {
    if (failed) { if (document.activeElement === toggle.current) retry.current?.focus({ preventScroll: true }); return; }
    // WebKit leaves the focus of a pointer press on the dialog. A control the person has moved to keeps it.
    const stands = document.activeElement;
    if (asked.current && (stands === document.body || stands === toggle.current?.closest("dialog"))) toggle.current?.focus({ preventScroll: true });
    asked.current = false;
  }, [failed]);
  return <>
    {/* A switch without a value is announced as off, so an unknown setting is a plain disabled button. */}
    <button ref={toggle} type="button" role={known ? "switch" : undefined} class="profile-row" data-testid="notification-switch" aria-label={W.notifyAll} aria-checked={known ? on : undefined} aria-describedby={reason ? reasonId : undefined}
      disabled={!known || !edits.writable} onBlur={() => { if (reason) setPressed(false); }} onClick={(event) => { event.currentTarget.focus({ preventScroll: true }); setPressed(true); edits.change(NOTIFICATIONS_KEY, { notifications: { enabled: !on } }); }}>
      <BellIcon /><span>{W.notifyAll}</span>{failed ? null : <small>{!known ? W.loading : on ? W.switchOn : W.switchOff}</small>}
      <span class={known ? "switch" : "switch is-unknown"} aria-hidden="true" />
    </button>
    {reason && <div class="profile-reason"><small id={reasonId} class="is-red" role={pressed ? "alert" : undefined}>{reason}</small>
      {failed && <button ref={retry} type="button" class="text-button" aria-describedby={reasonId} onFocus={() => { asked.current = true; }} onClick={() => { asked.current = true; void store.invalidate(SETTINGS_ROUTES); }}>{W.retry}</button>}</div>}
  </>;
}
