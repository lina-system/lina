import { Fragment, type ComponentChildren } from "preact";
import { href } from "../router";
import { CheckIcon, LockIcon } from "../ui/icons";
import { Disclosure, ErrorLine, Link, useApp } from "../ui/parts";
import { SEP, W } from "../../../client/src/words";

export const pageHref = (page: string) => href({ name: "setting", page });

type Tone = "done" | "active" | "waiting" | "failed" | "neutral";
export interface PillState { readonly text: string; readonly tone: Tone; }
export const Pill = ({ text, tone, testid }: PillState & { testid?: string }) => <span class={`settings-pill is-${tone}`} data-testid={testid}>{text}</span>;

export function Group({ title, label, aside, error, testid, cards = false, titled = false, children }: { title?: string; label?: string; aside?: ComponentChildren; error?: string; testid?: string; cards?: boolean; titled?: boolean; children: ComponentChildren }) {
  return (
    <section class={titled ? "settings-group is-titled" : "settings-group"} data-testid={testid}>
      {title ? <h2 class="settings-head"><span>{title}</span>{aside ? <span class="sub">{aside}</span> : null}</h2> : null}
      <ul class={cards ? "rows group-card is-cards" : "rows group-card"} aria-label={label ?? title}>{children}</ul>
      <ErrorLine line={error} />
    </section>
  );
}

/** Several facts in one line: it breaks between them, never inside one that fits. */
type Sub = string | readonly string[] | null;
const Parts = ({ parts }: { parts: readonly string[] }) => <>{parts.map((part, index) => <Fragment key={index}>{index ? " " : null}<span class="whole">{index < parts.length - 1 ? part + SEP.trimEnd() : part}</span></Fragment>)}</>;
export const Lines = ({ title, sub }: { title: string; sub?: Sub }) => <span class="lines"><span class="title wrap-line">{title}</span>{sub?.length ? <span class="sub wrap-line">{typeof sub === "string" ? sub : <Parts parts={sub} />}</span> : null}</span>;

type Row = { title: string; sub?: Sub; lead?: ComponentChildren; value?: string; valueTone?: string; pill?: PillState; error?: string; to?: string; locked?: boolean; readOnly?: boolean; control?: ComponentChildren; testid?: string };
/** `locked` closes the way in. `readOnly` keeps it open and marks that nothing behind it can be changed here. */
export function SettingRow({ title, sub, lead, value, valueTone, pill, error, to, locked = false, readOnly = false, control, testid = "row" }: Row) {
  const { selected } = useApp(), label = [title, sub, value, pill?.text].flat().filter(Boolean).join(SEP);
  const body = <>{lead}<Lines title={title} sub={sub} />{value ? <span class={valueTone ? `settings-value ${valueTone}` : "settings-value one-line"}>{value}</span> : null}{pill ? <Pill {...pill} /> : null}</>;
  return (
    <li class={`row settings-row${control ? " has-control" : ""}${readOnly ? " is-read-only" : ""}`} data-testid={testid}>
      {to && !locked ? <Link href={to} label={label} current={selected === to}>{body}{control ? null : readOnly ? <span class="disclosure"><LockIcon /></span> : <Disclosure />}</Link> : <span class="row-body" aria-label={label}>{body}</span>}
      {control}<ErrorLine line={error} />
    </li>
  );
}

type Toggle = { title: string; label?: string; on: boolean; disabled: boolean; onChange: (on: boolean) => void; error?: string; to?: string; sub?: string; lead?: ComponentChildren };
export function SwitchRow({ title, label = title, on, disabled, onChange, error, to, sub, lead }: Toggle) {
  const state = on ? W.switchOn : W.switchOff;
  const control = disabled ? <span class="settings-value" aria-label={[label, state].join(SEP)}>{state}</span> : (
    <button type="button" role="switch" class="settings-switch" aria-label={label} aria-checked={on} onClick={() => onChange(!on)}><span class="switch" aria-hidden="true" /></button>
  );
  return <SettingRow to={to} lead={lead} title={title} sub={sub} error={error} control={control} />;
}

type Choice = { title: string; meta?: string; detail?: string; tone?: string; mark?: "check" | "radio"; chosen: boolean; disabled: boolean; onChoose: () => void };
export function ChoiceRow({ title, meta, detail, tone = "", mark = "check", chosen, disabled, onChoose }: Choice) {
  return (
    <li class="row settings-row" data-testid="choice">
      <button type="button" role="radio" class="row-button settings-choice" aria-checked={chosen} aria-label={[title, detail].filter(Boolean).join(SEP)} disabled={disabled} onClick={() => (chosen ? undefined : onChoose())}>
        {mark === "radio" ? <span class="settings-radio" aria-hidden="true" /> : null}
        <span class="lines"><span class="title wrap-line">{title}</span>{detail ? <span class={`settings-value ${tone}`}>{detail}</span> : null}</span>
        {meta ? <span class="settings-meta" aria-hidden="true">{meta}</span> : null}
        {mark === "check" ? <span class="settings-check" aria-hidden="true">{chosen ? <CheckIcon /> : null}</span> : null}
      </button>
    </li>
  );
}
