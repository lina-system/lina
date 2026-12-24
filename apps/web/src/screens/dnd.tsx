import { useEffect, useState } from "preact/hooks";
import type { DndState, DndStatus } from "../../../client/src/api/client";
import { clock } from "../../../client/src/time";
import { QuietIcon } from "../ui/icons";
import { ErrorLine, useApp } from "../ui/parts";
import { useSettingsEdits } from "../ui/settings-edits";
import { W } from "../../../client/src/words";
import "./dnd.css";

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

export function DndHours() {
  const { edits, store, value, failed } = useDnd();
  const [draft, setDraft] = useState<{ start: string; end: string; base: DndStatus } | null>(null);
  const hours = draft ?? { start: value?.daily_start ?? "", end: value?.daily_end ?? "" };
  const busy = edits.dndBusy || !edits.writable || store.status("settings") !== "ok";
  const save = async (start: string, end: string) => {
    const base = draft?.base ?? value;
    const ok = await edits.changeDnd((latest) => {
      if (!base || base.daily_start !== latest.daily_start || base.daily_end !== latest.daily_end || base.zone !== latest.zone) return null;
      return { enabled: latest.enabled, until: latest.until, zone: latest.zone,
        daily_start: start || undefined, daily_end: end || undefined,
        override_until_next_window: start ? latest.override_until_next_window : undefined };
    });
    if (ok) setDraft(null);
  };
  return <section class="settings-group" data-testid="settings-dnd">
    <h2 class="settings-head"><span>{W.dnd}</span><span class="sub">{value?.zone ?? store.get("agentUsage")?.zone}</span></h2>
    {failed ? <p class="settings-note" role="alert">{W.readFailed()} <button class="text-button" onClick={() => void store.invalidate([["dnd"]])}>{W.retry}</button></p> : null}
    <form class="settings-form dnd-hours" onSubmit={(event) => { event.preventDefault(); void save(hours.start, hours.end); }}>
      {(["start", "end"] as const).map((key) => <label key={key}>{key === "start" ? W.dndStart : W.dndEnd}
        <input type="time" required value={hours[key]} data-saved={key === "start" ? value?.daily_start : value?.daily_end} disabled={!value || busy} onInput={(event) => value && setDraft({ ...hours, base: draft?.base ?? value, [key]: event.currentTarget.value })} />
      </label>)}
      <span class="settings-controls">
        <button type="submit" class="settings-save" disabled={!value || busy || !draft || !hours.start || !hours.end || hours.start === hours.end}>{W.save}</button>
        {draft && <button type="button" class="text-button" disabled={busy} onClick={() => setDraft(null)}>{W.cancel}</button>}
        {!draft && value?.daily_start && <button type="button" class="text-button" disabled={busy} onClick={() => void save("", "")}>{W.dndClear}</button>}
      </span>
    </form>
    <ErrorLine line={edits.error("dnd")} />
  </section>;
}
