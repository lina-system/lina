import { useEffect } from "preact/hooks";
import type { DndState, DndStatus } from "../../../client/src/api/client";
import { clock } from "../../../client/src/time";
import { QuietIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { useSettingsEdits } from "../ui/settings-edits";
import { W } from "../../../client/src/words";

function useDnd() {
  const { store } = useApp();
  const edits = useSettingsEdits();
  useEffect(() => {
    if (store.catchingUp) return;
    if (store.status("dnd") === "pending") store.ensure([["dnd"]]);
    else void store.invalidate([["dnd"]]);
  }, [store, store.catchingUp]);
  const status = store.status("dnd");
  return { edits, store, value: status === "ok" ? store.get("dnd") : undefined, failed: status === "failed" || status === "missing" };
}

function toggle(current: DndStatus, enabled: boolean): DndState | null {
  if (current.active === enabled) return null;
  const { daily_start, daily_end, zone } = current;
  return { enabled, daily_start, daily_end, zone,
    override_until_next_window: enabled || !daily_start ? undefined : current.ends_at ?? current.override_until_next_window };
}

function nextDndRead(until?: string) {
  const now = Date.now(), nextMinute = 60000 - now % 60000;
  if (!until) return nextMinute;
  const firstSecondAfterExpiry = Date.parse(until) + 1000;
  return Math.min(nextMinute, Math.max(1000, firstSecondAfterExpiry - now));
}

/** The state the core holds, read again when its timed end or the next minute passes, so the profile button's mark follows it. */
export function useDndStatus() {
  const dnd = useDnd(), { store, value } = dnd;
  useEffect(() => {
    if (!value || (!value.daily_start && !value.until)) return;
    const timer = window.setTimeout(() => void store.invalidate([["dnd"]]), nextDndRead(value.until));
    return () => window.clearTimeout(timer);
  }, [store, value]);
  return { ...dnd, end: value?.active && value.ends_at && (!value.enabled || value.until) ? clock(Date.parse(value.ends_at) / 1000) : null };
}

export function DndSwitch({ dnd: { store, edits, value, failed, end } }: { dnd: ReturnType<typeof useDndStatus> }) {
  const state = failed ? W.retry : !value ? W.loading : !value.active ? W.dndOff : end ? W.dndTime(end) : W.dndOn;
  return <button type="button" role="switch" class="profile-row" data-testid="dnd-toggle" aria-label={`${W.dnd} ${state}`} aria-checked={value?.active === true}
    disabled={edits.dndBusy || (!failed && !value)} onClick={() => failed ? void store.invalidate([["dnd"]]) : value && void edits.changeDnd((current) => toggle(current, !value.active))}>
    <QuietIcon /><span>{W.dnd}</span>
    {failed ? <small class="is-red">{W.readFailed()}</small> : end ? <small>{W.dndTime(end)}</small> : null}
    <span class="switch" aria-hidden="true" />
  </button>;
}
