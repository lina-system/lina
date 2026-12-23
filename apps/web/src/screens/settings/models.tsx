import type { ComponentChildren } from "preact";
import type { SettingsModel } from "../../../../client/src/api/client";
import { defaultRunner, effortOf, effortWord, findModel, modelGroups, modelLabel, modelName, parseModel, pickModel, quotaWord, runnerName, runnerOn, runnerTable, type ModelRef } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { until } from "../../../../client/src/time";
import { SEP, serviceName, W } from "../../../../client/src/words";
import { ErrorLine } from "../../ui/parts";
import { EmbeddingModel, ModelUses } from "../model-uses";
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

export function ModelList({ value, choose, followDefault }: { value?: string | null; choose: (model: SettingsModel) => void; followDefault?: () => void }) {
  const { settings, models, now, locked, staleAt } = useSettings(), ref = parseModel(value, settings);
  if (!models.length) return <p class="empty">{W.empty}</p>;
  return (
    <>
      {followDefault ? <Group label={W.fallbackModel}><ChoiceRow title={W.followDefault} chosen={!value} disabled={locked} onChoose={followDefault} /></Group> : null}
      {modelGroups(models).map((group) => (
        <Group key={group.service} title={group.name} testid="model-group">
          {group.models.map((model) => {
            const quota = quotaWord(model, now, until, staleAt !== null);
            const spent = staleAt === null && model.state === "out_of_quota";
            return <ChoiceRow key={model.id} title={modelName(model)} detail={quota.text} tone={spent ? "" : quota.tone} pill={spent ? { text: quota.text, tone: "failed" } : undefined} chosen={ref?.provider === model.provider && ref.id === model.id} disabled={locked} onChoose={() => choose(model)} />;
          })}
        </Group>
      ))}
    </>
  );
}

/** One list of every model, each with its provider: the model a runner uses. */
export function ModelRadios({ value, choose }: { value?: string | null; choose: (model: SettingsModel) => void }) {
  const { settings, models, now, locked, staleAt } = useSettings(), ref = parseModel(value, settings);
  if (!models.length) return <p class="empty">{W.empty}</p>;
  return <Group titled title={W.model} testid="model-group">{models.map((model) => {
    const quota = quotaWord(model, now, until, staleAt !== null);
    return <ChoiceRow key={`${model.provider}/${model.id}`} mark="radio" title={modelName(model)} detail={[serviceName(model.provider), quota.text].join(SEP)} tone={quota.tone} chosen={ref?.provider === model.provider && ref.id === model.id} disabled={locked} onChoose={() => choose(model)} />;
  })}</Group>;
}

const LOW = 50;
function Remaining() {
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

export function ModelsPage() {
  const { edits, settings, models, locked, wide } = useSettings(), fallback = settings.worker?.models?.fallback;
  return (
    <>
      <Columns
        main={<><Group title={W.defaults} testid="settings-defaults">
          <SettingRow to={pageHref("default-runner")} title={W.defaultRunner} value={runnerName(defaultRunner(settings), settings)} error={edits.error("default-runner")} locked={locked} />
          <SettingRow to={pageHref("fallback")} title={W.fallbackModel} value={fallback ? modelLabel(fallback, settings, models) : W.empty} error={edits.error("fallback")} locked={locked} />
        </Group>{wide && <EmbeddingModel />}</>}
        aside={<Remaining />}
      />
      <ModelUses />
      {!wide && <EmbeddingModel />}
    </>
  );
}

function useDefaults() {
  const { settings, models } = useSettings(), chosen = defaultRunner(settings), fallback = settings.worker?.models?.fallback;
  return { chosen, name: runnerName(chosen, settings), fallback, fallbackName: fallback ? modelLabel(fallback, settings, models) : W.empty };
}

export function DefaultRunnerPage() {
  const { edits, settings, locked, modelsView, staleAt } = useSettings(), { chosen, name, fallbackName } = useDefaults(), quotaOf = useQuota();
  const isOff = (key: string) => staleAt === null && modelsView?.runners.find((each) => each.name === key)?.state === "off";
  return (
    <Columns
      main={<PickerBody label={W.defaultRunner} cards error={edits.error("default-runner")}>
        {runnerTable(settings).filter(([, runner]) => runnerOn(runner)).map(([key, runner]) => {
          const off = isOff(key), ref = parseModel(runner.model, settings), quota = off ? { text: W.switchOff, tone: "is-grey" } : quotaOf(ref);
          return <ChoiceRow key={key} mark="radio" title={runnerName(key, settings)} meta={off ? W.switchOff : ref ? serviceName(ref.provider) : undefined} detail={ref ? [serviceName(ref.provider), quota?.text].filter(Boolean).join(SEP) : undefined} tone={quota?.tone} chosen={key === chosen} disabled={locked || off} onChoose={() => edits.change("default-runner", { worker: { default_runner: key } })} />;
        })}
      </PickerBody>}
      aside={<Facts title={S.current} rows={[[W.defaultRunner, name, true], [W.fallbackModel, fallbackName], [S.reach, S.scope.work]]} />}
    />
  );
}

export function FallbackPage() {
  const { edits } = useSettings(), { name, fallback, fallbackName } = useDefaults();
  return (
    <Columns
      main={<PickerBody error={edits.error("fallback")}><ModelList value={fallback} choose={(model) => edits.change("fallback", { worker: { models: { fallback: pickModel(model) } } })} /></PickerBody>}
      aside={<Facts title={S.order} rows={[[`1. ${W.defaultRunner}`, name], [`2. ${W.fallbackModel}`, fallbackName, true], [S.reach, S.scope.work]]} />}
    />
  );
}

export const effortLine = (value: string | undefined | null, settings: Parameters<typeof effortOf>[1]) => {
  const effort = effortOf(value, settings);
  return effort ? effortWord(effort) : W.defaultValue;
};
