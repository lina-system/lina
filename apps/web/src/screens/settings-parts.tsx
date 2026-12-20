import type { ComponentChildren } from "preact";
import { href } from "../router";
import { CheckIcon } from "../ui/icons";
import { Disclosure, ErrorLine, Link, useApp } from "../ui/parts";
import { SEP, W } from "../../../client/src/words";

export const pageHref = (page: string) => href({ name: "setting", page });

export function Group({ title, label, aside, error, testid, children }: { title?: string; label?: string; aside?: string; error?: string; testid?: string; children: ComponentChildren }) {
  return (
    <section class="settings-group" data-testid={testid}>
      {title ? <h2 class="settings-head"><span>{title}</span>{aside ? <span class="sub">{aside}</span> : null}</h2> : null}
      <ul class="rows group-card" aria-label={label ?? title}>{children}</ul>
      <ErrorLine line={error} />
    </section>
  );
}

export const Lines = ({ title, sub }: { title: string; sub?: string | null }) => <span class="lines"><span class="title wrap-line">{title}</span>{sub ? <span class="sub wrap-line">{sub}</span> : null}</span>;

type Row = { title: string; sub?: string | null; lead?: ComponentChildren; value?: string; valueTone?: string; error?: string; to?: string; locked?: boolean; control?: ComponentChildren; testid?: string };
export function SettingRow({ title, sub, lead, value, valueTone, error, to, locked = false, control, testid = "row" }: Row) {
  const { selected } = useApp(), label = [title, sub, value].filter(Boolean).join(SEP);
  const body = <>{lead}<Lines title={title} sub={sub} />{value ? <span class={valueTone ? `settings-value ${valueTone}` : "settings-value one-line"}>{value}</span> : null}</>;
  return (
    <li class={`row settings-row${control ? " has-control" : ""}`} data-testid={testid}>
      {to && !locked ? <Link href={to} label={label} current={selected === to}>{body}{control ? null : <Disclosure />}</Link> : <span class="row-body" aria-label={label}>{body}</span>}
      {control}<ErrorLine line={error} />
    </li>
  );
}

type Toggle = { title: string; label?: string; on: boolean; disabled: boolean; onChange: (on: boolean) => void; error?: string; to?: string; sub?: string };
export function SwitchRow({ title, label = title, on, disabled, onChange, error, to, sub, asText = false }: Toggle & { asText?: boolean }) {
  const state = on ? W.switchOn : W.switchOff;
  const control = disabled ? <span class="settings-value" aria-label={[label, state].join(SEP)}>{state}</span> : (
    <button type="button" role="switch" class={asText ? "text-button" : "settings-switch"} aria-label={label} aria-checked={on} onClick={() => onChange(!on)}>{asText ? state : <span class="switch" aria-hidden="true" />}</button>
  );
  return <SettingRow to={to} title={title} sub={sub} error={error} control={control} />;
}

export function ChoiceRow({ title, detail, tone = "", chosen, disabled, onChoose }: { title: string; detail?: string; tone?: string; chosen: boolean; disabled: boolean; onChoose: () => void }) {
  return (
    <li class="row settings-row" data-testid="choice">
      <button type="button" role="radio" class="row-button settings-choice" aria-checked={chosen} aria-label={[title, detail].filter(Boolean).join(SEP)} disabled={disabled} onClick={() => (chosen ? undefined : onChoose())}>
        <Lines title={title} />{detail ? <span class={`settings-value ${tone}`}>{detail}</span> : null}<span class="settings-check" aria-hidden="true">{chosen ? <CheckIcon /> : null}</span>
      </button>
    </li>
  );
}
