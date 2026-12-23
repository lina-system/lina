import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { createPortal } from "preact/compat";
import { SETTINGS_HISTORY, type SettingsAuditLine } from "../../../../client/src/api/client";
import { changedValues, historyLine, undoValues, type ChangedValue } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { dateClock } from "../../../../client/src/time";
import { SEP, W } from "../../../../client/src/words";
import { CodeIcon, FileIcon, LaptopIcon, UndoIcon } from "../../ui/icons";
import { ErrorLine, useDismiss } from "../../ui/parts";
import { ROLLBACK_KEY, useSettingsEdits } from "../../ui/settings-edits";
import { Group, Lines, Pill, SettingRow } from "../settings-parts";
import { DialogHead, Notice } from "./parts";
import { useSettings } from "./state";

const BY_ICON: Readonly<Record<string, () => preact.JSX.Element>> = { app: LaptopIcon, cli: CodeIcon, outside: FileIcon, rollback: UndoIcon };

export function ValueChanges({ values, names = [S.before, S.after] }: { values: readonly ChangedValue[]; names?: readonly [before: string, after: string] }) {
  return <ul class="settings-changes">{values.map(({ label, from, to }) => (
    <li key={label}><span class="settings-change-name">{from || to ? <Pill text={S.changed} tone="active" /> : null}<span>{label}</span></span>{from || to ? <span class="settings-change"><del aria-label={`${names[0]} ${from}`}>{from}</del><span aria-hidden="true">→</span><ins aria-label={`${names[1]} ${to}`}>{to}</ins></span> : null}</li>
  ))}</ul>;
}

function HistoryRow({ line }: { line: SettingsAuditLine }) {
  const { settings, models, wide } = useSettings(), { title, sub, at, place } = historyLine(line, settings, models), Icon = BY_ICON[line.by?.kind ?? ""] ?? LaptopIcon;
  if (!wide) return <SettingRow title={title} sub={sub} testid="history-row" />;
  return <li class="row settings-row" data-testid="history-row"><span class="row-body"><span class="settings-lead"><Icon /></span><Lines title={title} /><span class="settings-end"><span>{at}</span><span class="sub">{place}</span></span></span></li>;
}

function Rollback({ last }: { last: SettingsAuditLine | undefined }) {
  const { wide, settings, models } = useSettings(), edits = useSettingsEdits(), [askedFor, setAskedFor] = useState<string>(), asking = askedFor !== undefined && askedFor === last?.rev, row = useRef<HTMLLIElement>(null), question = useRef<HTMLDivElement>(null), asked = useRef(asking);
  // An undo reverts the newest change, so it waits until that is the one shown here.
  const blocked = !last || last.rev !== edits.view?.revision.id || edits.busy || edits.rollingBack, close = () => setAskedFor(undefined), ask = () => setAskedFor(last?.rev);
  useDismiss(asking, close, { preventDefault: true });
  useLayoutEffect(() => {
    if (asked.current !== asking) (asking ? question : row).current?.querySelector<HTMLElement>("[data-focus]")?.focus();
    asked.current = asking;
  }, [asking]);
  const back = last ? undoValues(last.changes, settings, models) : [];
  const body = (
    <div ref={question} class={wide ? "settings-sheet settings-ask" : "row-body settings-ask"} role="alertdialog" aria-modal={wide || undefined} aria-label={W.rollbackQuestion} data-testid="rollback-question">
      {wide ? <DialogHead title={W.rollbackQuestion} onClose={close} /> : null}
      {wide ? last && <span class="sub">{historyLine(last, settings, models).sub}</span> : <Lines title={W.rollbackQuestion} sub={last && historyLine(last, settings, models).sub} />}
      <ValueChanges values={back} />
      <span class="settings-ask-actions">
        <button type="button" class={wide ? "settings-plain" : "text-button"} onClick={close} data-focus data-testid="rollback-cancel">{W.cancel}</button>
        <button type="button" class="settings-save is-danger" disabled={blocked} onClick={() => { close(); void edits.rollback(); }} data-testid="rollback-confirm">{W.undo}</button>
      </span>
    </div>
  );
  return (
    <Group label={W.rollbackOne}>
      <li class={`row settings-row${wide ? " has-control" : ""}`} ref={row} data-testid="rollback-row">
        {wide ? <><span class="row-body"><span class="settings-lead"><UndoIcon /></span><Lines title={W.rollbackOne} sub={last && [S.latest, historyLine(last, settings, models).sub].join(SEP)} /></span>
          {asking ? <Pill text={S.confirming} tone="neutral" /> : <button type="button" class="settings-plain" disabled={blocked} onClick={ask} data-focus data-testid="rollback">{W.undo}</button>}</>
        : asking ? body : <button type="button" class="row-button settings-danger" disabled={blocked} onClick={ask} data-focus data-testid="rollback">
          <Lines title={W.rollbackOne} sub={last && [S.latest, historyLine(last, settings, models).sub].join(SEP)} /></button>}
        <ErrorLine line={edits.error(ROLLBACK_KEY)} />
      </li>
      {asking && wide && createPortal(<><div class="settings-scrim" aria-hidden="true" onClick={close} />{body}</>, document.body)}
    </Group>
  );
}

export function HistoryPage() {
  const { store, locked, settings, models } = useSettings(), lines = store.get("settingsHistory", SETTINGS_HISTORY.all)?.revisions, status = store.status("settingsHistory", SETTINGS_HISTORY.all);
  const last = lines?.[0];
  return (
    <>
      {locked ? null : <Rollback last={last} />}
      {status !== "ok" && status !== "pending" ? <Notice tone="error" announced title={W.readFailed()} action={W.retry} onAction={() => void store.invalidate([["settingsHistory", SETTINGS_HISTORY.all]])} testid="history-failed" /> : null}
      {!lines ? status === "pending" ? <p class="empty">{W.loading}</p> : null : !last ? <p class="empty">{W.empty}</p> : <>
        <Group title={W.changes} testid="settings-history">{lines.map((line) => <HistoryRow key={line.rev} line={line} />)}</Group>
        <section class="settings-group" data-testid="latest-values">
          <h2 class="settings-head"><span>{S.changedAt(dateClock(last.at))}</span></h2>
          <div class="settings-facts"><ValueChanges values={changedValues(last.changes, settings, models)} /></div>
        </section>
      </>}
    </>
  );
}
