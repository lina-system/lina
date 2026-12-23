import type { SettingsRunner } from "../../../../client/src/api/client";
import { ACCESS, defaultRunner, EFFORTS, effortOf, effortWord, parseModel, ruleLabel, rulesOf, runnerName, runnerOn, runnerTable, warningLines, withEffort } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { SEP, W } from "../../../../client/src/words";
import { ChoiceRow, Group, pageHref, SettingRow, SwitchRow } from "../settings-parts";
import { ErrorIcon } from "../../ui/icons";
import { effortLine, PickerBody, useQuota } from "./models";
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

function RunnerFacts({ name, runner }: { name: string; runner: SettingsRunner }) {
  const { settings } = useSettings(), quota = useQuota()(parseModel(runner.model, settings));
  const rules = rulesOf(settings).flatMap((rule, index) => (rule.runner === name ? [`${index + 1}. ${W.ruleTo(ruleLabel(rule), runnerName(name, settings))}`] : []));
  return <Facts title={S.usedBy} rows={[
    [W.rules, rules.join(", ") || (name === defaultRunner(settings) ? W.ruleTo(W.ruleOther, runnerName(name, settings)) : W.empty)],
    ...(quota ? [[S.remaining, quota.text, true] as const] : []),
  ]} />;
}

function RunnerWarning({ name }: { name: string }) {
  const { modelsView, settings } = useSettings(), warning = modelsView?.runners.find((each) => each.name === name)?.warning;
  if (!modelsView || !warning) return null;
  const [title, ...rest] = warningLines({ ...modelsView, warnings: [warning] }, settings)[0].split(SEP);
  return <Notice tone="warning" title={title} detail={rest.join(SEP)} testid="runner-warning" />;
}

export function RunnerPage({ name, field }: { name: string; field?: string }) {
  const { edits, settings, locked } = useSettings(), runner = new Map(runnerTable(settings)).get(name);
  if (!runner) return <p class="empty">{W.notFound}</p>;
  const key = (f: string) => `runner:${name}:${f}`;
  const beside = (main: preact.ComponentChildren, alone = false) => <Columns main={<><RunnerWarning name={name} />{main}</>} aside={alone ? undefined : <RunnerFacts name={name} runner={runner} />} />;
  if (!field) {
    const title = runnerName(name, settings), error = edits.error(key("on")), refused = edits.refusedPath(key("on")) === "worker.default_runner" && name === defaultRunner(settings) ? error : undefined;
    return beside(<>
      {refused && <Notice tone="error" title={S.notTurnedOff(title)} detail={S.isDefault} to={pageHref("default-runner")} action={W.defaultRunner} onDismiss={() => edits.dismiss(key("on"))} testid="runner-refused" />}
      <Group title={S.runner} error={refused}>
        {runner.model ? <SwitchRow title={W.turnOn} label={`${title} ${W.turnOn}`} on={runnerOn(runner)} disabled={locked} onChange={(on) => edits.change(key("on"), runnerPatch(settings, name, { on }))} error={refused ? undefined : error} /> : null}
        <SettingRow to={pageHref(`runner/${name}/effort`)} title={W.effort} value={effortLine(runner.model, settings)} error={edits.error(key("effort"))} locked={locked} />
        <AccessRow name={name} runner={runner} title={W.access} />
      </Group>
      {refused && <section class="settings-group settings-card settings-failure" data-testid="runner-failure">
        <span class="settings-empty-icon is-error"><ErrorIcon /></span><span class="lines"><strong class="title">{S.notChanged}</strong><span class="sub wrap-line">{refused}</span></span>
        <CopyButton text={refused} label={S.copyDetail} word={S.copyDetail} />
      </section>}
    </>, Boolean(refused));
  }
  if (field === "effort") {
    const chosen = effortOf(runner.model, settings), choose = (effort: string) => edits.change(key(field), (saved) => withEffort(saved, name, effort));
    return !parseModel(runner.model, settings) ? <p class="empty">{W.empty}</p> : beside(<PickerBody label={W.effort} error={edits.error(key(field))}>{EFFORTS.map((e) => <ChoiceRow key={e} title={effortWord(e)} chosen={e === chosen} disabled={locked} onChoose={() => choose(e)} />)}</PickerBody>);
  }
  return <p class="empty">{W.notFound}</p>;
}
