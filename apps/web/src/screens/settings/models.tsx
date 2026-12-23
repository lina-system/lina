import type { ComponentChildren } from "preact";
import { defaultRunner, effortOf, effortWord, findModel, modelGroups, modelName, parseModel, quotaWord, runnerName, runnerOn, runnerTable, type ModelRef } from "../../../../client/src/model/settings";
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
  const { models, now, staleAt } = useSettings();
  if (!models.length) return <p class="empty">{W.empty}</p>;
  return (
    <Group title={S.remaining} testid="settings-remaining">
      {modelGroups(models).flatMap((group) => [
        <li key={group.service} class="settings-provider">{group.name}</li>,
        ...group.models.map((model) => {
          const quota = quotaWord(model, now, until, staleAt !== null), left = staleAt === null && (model.state === "ok" || model.state === "out_of_quota") ? model.left : null;
          return <li key={`${group.service}/${model.id}`} class="row settings-row" data-testid="choice"><span class="row-body settings-quota">
            <Lines title={modelName(model)} /><span class={`settings-value ${quota.tone}`}>{quota.text}</span>
            {left !== null && <progress class={left < LOW ? "is-low" : undefined} max={100} value={left} aria-label={`${modelName(model)} ${S.remaining}`} />}
          </span></li>;
        }),
      ])}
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
