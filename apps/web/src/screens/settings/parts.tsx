import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";
import { clock } from "../../../../client/src/time";
import { CODE_WORD, LOCALE, W } from "../../../../client/src/words";
import { AlertIcon, CloseIcon, CopyIcon, ErrorIcon, LockIcon } from "../../ui/icons";
import { Link } from "../../ui/parts";
import { HeaderEnd } from "./shell";
import { useSettings } from "./state";

export const Columns = ({ main, aside, slim = false }: { main: ComponentChildren; aside?: ComponentChildren; slim?: boolean }) => (
  <div class={`settings-columns${slim ? " is-slim" : ""}${aside ? "" : " is-single"}`}><div class="settings-column">{main}</div><div class="settings-column">{aside}</div></div>
);

export function Stats({ rows, testid }: { rows: readonly { name: string; value: number; unit: (count: number) => string; note?: string }[]; testid: string }) {
  return (
    <dl class="settings-stats" data-testid={testid}>
      {rows.map(({ name, value, unit, note }) => <div key={name}><dt>{name}</dt><dd><strong>{value.toLocaleString(LOCALE)}</strong> {unit(value)}{note ? <span class="sub">{note}</span> : null}</dd></div>)}
    </dl>
  );
}

export function Facts({ title, rows, testid }: { title: string; rows: readonly (readonly [name: string, value: ComponentChildren, strong?: boolean])[]; testid?: string }) {
  return (
    <section class="settings-group settings-facts" data-testid={testid}>
      <h2 class="settings-facts-title">{title}</h2>
      <dl>{rows.map(([name, value, strong]) => <div key={name} class={strong ? "is-strong" : undefined}><dt>{name}</dt><dd>{value}</dd></div>)}</dl>
    </section>
  );
}

export const EmptyCard = ({ icon, title, testid }: { icon: ComponentChildren; title: string; testid?: string }) => (
  <div class="settings-empty" data-testid={testid}><span class="settings-empty-icon">{icon}</span><strong>{title}</strong></div>
);

/** A copy button that says so for a moment. Without `word` it is the icon alone, named by `label`. */
export function CopyButton({ text, label, word }: { text: string; label: string; word?: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => void navigator.clipboard?.writeText(text).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return <button type="button" class={word ? "settings-plain" : "tool settings-copy"} aria-label={copied ? CODE_WORD.copied : label} title={copied ? CODE_WORD.copied : label} onClick={copy}><CopyIcon />{word ? (copied ? CODE_WORD.copied : word) : null}</button>;
}

export const DialogHead = ({ title, disabled, onClose }: { title: string; disabled?: boolean; onClose: () => void }) => (
  <div class="settings-dialog-head"><h2>{title}</h2><button type="button" class="tool" aria-label={W.close} title={W.close} disabled={disabled} onClick={onClose}><CloseIcon /></button></div>
);

type NoticeProps = { tone: "warning" | "error" | "plain"; title: string; detail?: string; to?: string; action?: string; onAction?: () => void; locked?: boolean; announced?: boolean; onDismiss?: () => void; testid?: string };
export function Notice({ tone, title, detail, to, action, onAction, locked = false, announced = false, onDismiss, testid }: NoticeProps) {
  return (
    <div class={`settings-notice is-${tone}`} role={announced ? "alert" : undefined} data-testid={testid}>
      {locked ? <LockIcon /> : tone === "error" ? <ErrorIcon /> : <AlertIcon />}
      <span class="lines"><strong class="title">{title}</strong>{detail ? <span class="sub">{detail}</span> : null}</span>
      {to && action ? <Link href={to} class="settings-plain">{action}</Link> : null}
      {onAction && action ? <button type="button" class="settings-plain" onClick={onAction}>{action}</button> : null}
      {onDismiss ? <button type="button" class="tool" aria-label={W.close} title={W.close} onClick={onDismiss}><CloseIcon /></button> : null}
    </div>
  );
}

export function ReadOnly() {
  const { edits, locked, wide } = useSettings();
  if (!edits.view || !locked) return null;
  return wide ? <HeaderEnd><span class="settings-pill is-neutral" data-testid="read-only"><LockIcon />{W.settingsReadOnly}</span></HeaderEnd> : <Notice tone="plain" locked title={W.settingsReadOnly} testid="read-only" />;
}

export function StaleNote() {
  const { staleAt } = useSettings();
  return staleAt === null ? null : <p class="settings-note" data-testid="models-stale">{W.modelsDown(clock(staleAt))}</p>;
}
