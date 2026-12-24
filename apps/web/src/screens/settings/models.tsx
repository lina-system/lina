import type { ComponentChildren } from "preact";
import { defaultRunner, effortOf, effortWord, isAmount, parseModel, runnerName, runnerOn, runnerTable, type QuotaState } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { ago, until } from "../../../../client/src/time";
import { SEP, serviceName, W } from "../../../../client/src/words";
import { ErrorLine } from "../../ui/parts";
import { ChoiceRow, Group, Lines, pageHref, Parts, SettingRow } from "../settings-parts";
import { Columns, Facts } from "./parts";
import { useQuotas, useSettings } from "./state";

export const PickerBody = ({ label, cards, error, children }: { label?: string; cards?: boolean; error?: string; children: ComponentChildren }) => <>{label ? <Group title={cards ? label : undefined} label={label} cards={cards}>{children}</Group> : children}<ErrorLine line={error} /></>;

const LOW = 50;
export function Remaining() {
  const { quotas, listRead, now } = useQuotas();
  const text = (state: QuotaState, own = false) => {
    if (state === "stopped") return W.usedUp;
    if (state === "unknown") return W.quotaUnknown;
    if (state === "none") return S.noUsableAccount;
    if (state === "paused" || state === "reauth") return S.accountState[state];
    const left = isAmount(state) ? state.left : state.last, reset = isAmount(state) && state.resetAt !== null ? until(state.resetAt - now) : null;
    const amount = [!own && state.lowest && S.lowest, left > 0 ? W.quotaLeft(left, reset) : [W.usedUp, reset].filter(Boolean).join(SEP)];
    return [...(isAmount(state) ? [] : [W.quotaUnknown, S.measured(state.readAt === null ? null : ago(now - state.readAt))]), ...amount].filter(Boolean).join(SEP);
  };
  const tone = (state: QuotaState) => (isAmount(state) ? (state.left > 0 ? "" : "is-red") : state === "reauth" || state === "stopped" ? "is-red" : "is-grey");
  return (
    <Group title={S.remaining} testid="settings-remaining">
      {!quotas.length && <SettingRow title={listRead === "ok" ? W.empty : listRead === "pending" ? W.loading : W.readFailed()} />}
      {quotas.map(({ service, name, state, accounts }) => (
        <li key={service} class="row settings-row" data-testid="service-quota"><span class="row-body settings-quota">
          <Lines title={name} /><span class={`settings-value ${tone(state)}`}><Parts parts={text(state).split(SEP)} /></span>
          {isAmount(state) && <progress class={state.left < LOW ? "is-low" : undefined} max={100} value={state.left} aria-label={`${name} ${S.remaining}`} />}
          {accounts.map((account) => <span key={account.number} class="settings-account" data-testid="quota-account"><span>{S.account(account.number)}</span><span class={`settings-value ${tone(account.state)}`}><Parts parts={text(account.state, true).split(SEP)} /></span></span>)}
        </span></li>
      ))}
    </Group>
  );
}

export function DefaultsGroup() {
  const { edits, settings, locked } = useSettings();
  return (
    <Group title={W.defaults} testid="settings-defaults">
      <SettingRow to={pageHref("default-runner")} title={W.defaultRunner} value={runnerName(defaultRunner(settings), settings)} error={edits.error("default-runner")} locked={locked} />
    </Group>
  );
}

export function DefaultRunnerPage() {
  const { edits, settings, locked } = useSettings(), chosen = defaultRunner(settings);
  return (
    <Columns
      main={<PickerBody label={W.defaultRunner} cards error={edits.error("default-runner")}>
        {runnerTable(settings).filter(([, runner]) => runnerOn(runner)).map(([key, runner]) => {
          const ref = parseModel(runner.model, settings);
          return <ChoiceRow key={key} mark="radio" title={runnerName(key, settings)} detail={ref ? serviceName(ref.provider) : undefined} chosen={key === chosen} disabled={locked} onChoose={() => edits.change("default-runner", { worker: { default_runner: key } })} />;
        })}
      </PickerBody>}
      aside={<Facts title={S.current} rows={[[W.defaultRunner, runnerName(chosen, settings), true], [S.reach, S.scope.work]]} />}
    />
  );
}

export const effortLine = (value: string | undefined | null, settings: Parameters<typeof effortOf>[1]) => {
  const effort = effortOf(value, settings);
  return effort ? effortWord(effort) : W.defaultValue;
};
