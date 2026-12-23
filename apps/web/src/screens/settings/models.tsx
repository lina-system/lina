import type { ComponentChildren } from "preact";
import { defaultRunner, effortOf, effortWord, findModel, parseModel, quotaWord, runnerName, runnerOn, runnerTable, serviceQuotas, type ModelRef, type ServiceQuota } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { until } from "../../../../client/src/time";
import { SEP, serviceName, W } from "../../../../client/src/words";
import { ErrorLine } from "../../ui/parts";
import { ChoiceRow, Group, Lines, pageHref, SettingRow } from "../settings-parts";
import { Columns, Facts } from "./parts";
import { useSettings } from "./state";

export const PickerBody = ({ label, cards, error, children }: { label?: string; cards?: boolean; error?: string; children: ComponentChildren }) => <>{label ? <Group title={cards ? label : undefined} label={label} cards={cards}>{children}</Group> : children}<ErrorLine line={error} /></>;

export function useQuota() {
  const { models, now, staleAt } = useSettings();
  return (ref: ModelRef | null) => {
    const model = findModel(ref, models);
    return model ? quotaWord(model, now, until, staleAt !== null) : null;
  };
}

const LOW = 50;
export function Remaining() {
  const { modelsView, models, now, staleAt, store } = useSettings(), status = store.status("settingsModels"), stale = staleAt !== null || status === "failed";
  const text = ({ limit, several, noAccount }: ServiceQuota) => {
    if (stale) return W.quotaUnknown;
    if (!limit) return noAccount ? W.noAccount : S.noLimit;
    const reset = limit.resetAt === null ? null : until(limit.resetAt - now);
    return [several && S.lowest, limit.state === "out_of_quota" ? [W.usedUp, reset].filter(Boolean).join(SEP) : W.quotaLeft(limit.left!, reset)].filter(Boolean).join(SEP);
  };
  return (
    <Group title={S.remaining} testid="settings-remaining">
      {!models.length && <SettingRow title={modelsView ? W.empty : status === "pending" ? W.loading : W.readFailed()} />}
      {serviceQuotas(models).map((quota) => {
        const { service, name, limit } = quota, left = stale ? null : limit && (limit.left ?? 0), tone = stale || !limit ? "is-grey" : limit.state === "out_of_quota" ? "is-red" : "";
        return <li key={service} class="row settings-row" data-testid="service-quota"><span class="row-body settings-quota">
          <Lines title={name} /><span class={`settings-value ${tone}`}>{text(quota)}</span>
          {left !== null && <progress class={left < LOW ? "is-low" : undefined} max={100} value={left} aria-label={`${name} ${S.remaining}`} />}
        </span></li>;
      })}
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
  const { edits, settings, locked, modelsView, staleAt } = useSettings(), chosen = defaultRunner(settings), quotaOf = useQuota();
  const isOff = (key: string) => staleAt === null && modelsView?.runners.find((each) => each.name === key)?.state === "off";
  return (
    <Columns
      main={<PickerBody label={W.defaultRunner} cards error={edits.error("default-runner")}>
        {runnerTable(settings).filter(([, runner]) => runnerOn(runner)).map(([key, runner]) => {
          const off = isOff(key), ref = parseModel(runner.model, settings), quota = off ? { text: W.switchOff, tone: "is-grey" } : quotaOf(ref);
          return <ChoiceRow key={key} mark="radio" title={runnerName(key, settings)} meta={off ? W.switchOff : ref ? serviceName(ref.provider) : undefined} detail={ref ? [serviceName(ref.provider), quota?.text].filter(Boolean).join(SEP) : undefined} tone={quota?.tone} chosen={key === chosen} disabled={locked || off} onChoose={() => edits.change("default-runner", { worker: { default_runner: key } })} />;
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
