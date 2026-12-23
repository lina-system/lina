import type { SettingsModel, SettingsRunner } from "../../../../client/src/api/client";
import { ACCESS, defaultRunner, EFFORTS, effortOf, effortWord, findModel, modelLabel, modelName, modelValue, parseModel, pickModel, ruleLabel, rulesOf, runnerName, runnerOn, runnerTable, warningLines } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { SEP, serviceName, W } from "../../../../client/src/words";
import { ChoiceRow, Group, pageHref, SettingRow, SwitchRow } from "../settings-parts";
import { ErrorIcon } from "../../ui/icons";
import { effortLine, ModelList, ModelRadios, PickerBody, useQuota } from "./models";
import { Columns, CopyButton, Facts, Notice } from "./parts";
import { runnerPatch, useSettings } from "./state";

export function AccessRow({ name, runner, title, to }: { name: string; runner: SettingsRunner; title: string; to?: string }) {
  const { edits, settings, locked } = useSettings(), key = `runner:${name}:access`;
  return (
    <SettingRow to={to} title={title} error={edits.error(key)} testid="runner-access" control={
      <select aria-label={`${runnerName(name, settings)} ${W.access}`} value={runner.access ?? ""} disabled={locked} onChange={({ currentTarget }) => edits.change(key, runnerPatch(settings, name, { access: currentTarget.value }))}>
        <option value="" disabled>{W.defaultValue}</option>
        {ACCESS.map((each) => <option key={each} value={each}>{W.accessWord[each]}</option>)}
      </select>
    } />
  );
}

function RunnerFacts({ name, runner, choosing }: { name: string; runner: SettingsRunner; choosing: boolean }) {
  const { settings, models } = useSettings(), ref = parseModel(runner.model, settings), quota = useQuota()(ref), fallback = runner.fallback_model ?? settings.worker?.models?.fallback;
  const rules = rulesOf(settings).flatMap((rule, index) => (rule.runner === name ? [`${index + 1}. ${W.ruleTo(ruleLabel(rule), runnerName(name, settings))}`] : []));
  return <Facts title={choosing ? modelLabel(runner.model, settings, models) : S.usedBy} rows={[
    ...(choosing ? ref ? [[S.provider, serviceName(ref.provider)] as const] : [] : [[W.rules, rules.join(", ") || (name === defaultRunner(settings) ? W.ruleTo(W.ruleOther, runnerName(name, settings)) : W.empty)] as const]),
    ...(quota ? [[S.remaining, quota.text, true] as const] : []),
    ...(choosing ? [[W.effort, effortLine(runner.model, settings)] as const] : []),
    [W.fallbackModel, [fallback ? modelLabel(fallback, settings, models) : W.empty, runner.fallback_model ? S.only(runnerName(name, settings)) : W.defaultValue].join(SEP)],
  ]} />;
}

function RunnerWarning({ name }: { name: string }) {
  const { modelsView, settings } = useSettings(), warning = modelsView?.runners.find((each) => each.name === name)?.warning;
  if (!modelsView || !warning) return null;
  const [title, ...rest] = warningLines({ ...modelsView, warnings: [warning] }, settings)[0].split(SEP);
  return <Notice tone="warning" title={title} detail={rest.join(SEP)} to={pageHref(`runner/${name}/fallback`)} action={S.see(W.fallbackModel)} testid="runner-warning" />;
}

/** The chosen model has nothing left: what runs instead, and one press to the first model that still can. */
function SpentChoice({ runner, onChange }: { runner: SettingsRunner; onChange: (model: SettingsModel) => void }) {
  const { settings, models, modelsView, staleAt, locked } = useSettings(), model = findModel(parseModel(runner.model, settings), models);
  if (staleAt !== null || model?.state !== "out_of_quota") return null;
  const next = models.find((each) => each.state === "ok" && each.left !== null && each.left > 0), fallback = runner.fallback_model ?? settings.worker?.models?.fallback;
  const warning = modelsView?.runners.find((each) => each.model === runner.model)?.warning;
  return <Notice tone="error" title={S.spentChoice(modelName(model))} detail={warning && fallback ? warningLines({ ...modelsView, warnings: [warning] }, settings)[0].split(SEP).slice(1).join(SEP) : undefined}
    action={next && !locked ? S.changeTo(modelName(next)) : undefined} onAction={next && (() => onChange(next))} testid="runner-spent" />;
}

export function RunnerPage({ name, field }: { name: string; field?: string }) {
  const { edits, settings, models, locked } = useSettings(), runner = new Map(runnerTable(settings)).get(name);
  if (!runner) return <p class="empty">{W.notFound}</p>;
  const key = (f: string) => `runner:${name}:${f}`, save = (fields: Partial<Record<keyof SettingsRunner, unknown>>) => edits.change(key(field!), runnerPatch(settings, name, fields));
  const choosing = field === "model", choose = (m: SettingsModel) => save({ model: pickModel(m) });
  const beside = (main: preact.ComponentChildren, alone = false) => <Columns main={<>{choosing ? <SpentChoice runner={runner} onChange={choose} /> : <RunnerWarning name={name} />}{main}</>} aside={alone ? undefined : <RunnerFacts name={name} runner={runner} choosing={choosing} />} />;
  if (!field) {
    const opens = (f: string, title: string, value: string) => <SettingRow to={pageHref(`runner/${name}/${f}`)} title={title} value={value} error={edits.error(key(f))} locked={locked} />;
    const title = runnerName(name, settings), error = edits.error(key("on")), refused = edits.refusedPath(key("on")) === "worker.default_runner" && name === defaultRunner(settings) ? error : undefined;
    return beside(<>
      {refused && <Notice tone="error" title={S.notTurnedOff(title)} detail={S.isDefault} to={pageHref("default-runner")} action={W.defaultRunner} onDismiss={() => edits.dismiss(key("on"))} testid="runner-refused" />}
      <Group title={S.runner} error={refused}>
        {runner.model ? <SwitchRow title={W.turnOn} label={`${title} ${W.turnOn}`} on={runnerOn(runner)} disabled={locked} onChange={(on) => edits.change(key("on"), runnerPatch(settings, name, { on }))} error={refused ? undefined : error} /> : null}
        {opens("model", W.model, modelLabel(runner.model, settings, models))}
        {opens("effort", W.effort, effortLine(runner.model, settings))}
        <AccessRow name={name} runner={runner} title={W.access} />
        {opens("fallback", W.fallbackModel, runner.fallback_model ? modelLabel(runner.fallback_model, settings, models) : W.followDefault)}
      </Group>
      {refused && <section class="settings-group settings-card settings-failure" data-testid="runner-failure">
        <span class="settings-empty-icon is-error"><ErrorIcon /></span><span class="lines"><strong class="title">{S.notChanged}</strong><span class="sub wrap-line">{refused}</span></span>
        <CopyButton text={refused} label={S.copyDetail} word={S.copyDetail} />
      </section>}
    </>, Boolean(refused));
  }
  const error = edits.error(key(field));
  if (field === "model") return beside(<PickerBody error={error}><ModelRadios value={runner.model} choose={choose} /></PickerBody>);
  if (field === "fallback") return beside(<PickerBody error={error}><ModelList value={runner.fallback_model} choose={(m) => save({ fallback_model: modelValue(m, null) })} followDefault={() => save({ fallback_model: null })} /></PickerBody>);
  if (field === "effort") {
    const model = findModel(parseModel(runner.model, settings), models), chosen = effortOf(runner.model, settings);
    return !model ? <p class="empty">{W.empty}</p> : beside(<PickerBody label={W.effort} error={error}>{EFFORTS.map((e) => <ChoiceRow key={e} title={effortWord(e)} chosen={e === chosen} disabled={locked} onChoose={() => save({ model: modelValue(model, e) })} />)}</PickerBody>);
  }
  return <p class="empty">{W.notFound}</p>;
}
