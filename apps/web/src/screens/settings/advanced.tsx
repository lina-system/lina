import { useState } from "preact/hooks";
import type { SettingsRule } from "../../../../client/src/api/client";
import { BUILTIN_RUNNER, defaultRunner, newRule, RULE_SIZES, ruleLabel, rulesOf, runnerName, runnerTable, workKinds, type RuleSize } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { CODE_WORD, KIND_TITLE, W } from "../../../../client/src/words";
import { KoreanInput } from "../../korean-input";
import { useApp } from "../../ui/parts";
import { APP_VERSION } from "../../version";
import { Group, pageHref, SettingRow } from "../settings-parts";
import { DefaultsGroup, Remaining } from "./models";
import { Columns, CopyButton, Facts } from "./parts";
import { AccessRow } from "./runner";
import { useSettings } from "./state";

function RulesGroup() {
  const { edits, settings, locked } = useSettings(), rules = rulesOf(settings);
  const save = (next: readonly SettingsRule[]) => edits.change("rules", { worker: { routing: [...next] } });
  const raised = (index: number) => [...rules.slice(0, index - 1), rules[index], rules[index - 1], ...rules.slice(index + 1)];
  return (
    <>
      <Group title={W.rules} error={edits.error("rules")} testid="settings-rules">
        {rules.map((rule, index) => {
          const line = W.ruleTo(ruleLabel(rule), runnerName(rule.runner, settings));
          return (
            <SettingRow key={rule.name} title={`${index + 1}. ${line}`} testid="rule" control={locked ? undefined : (
              <span class="settings-controls">
                {index ? <button type="button" class="text-button" aria-label={W.moveUp(line)} onClick={() => save(raised(index))}>{W.up}</button> : null}
                <button type="button" class="text-button" aria-label={W.remove(line)} onClick={() => save(rules.filter((each) => each !== rule))}>{W.delete}</button>
              </span>
            )} />
          );
        })}
        <SettingRow title={W.ruleTo(W.ruleOther, runnerName(defaultRunner(settings), settings))} sub={W.defaultRunner} testid="rule-other" />
      </Group>
      {locked ? null : <RuleForm onAdd={(label, size, runner) => save([...rules, newRule(label, size, runner, rules)])} />}
    </>
  );
}

function RuleForm({ onAdd }: { onAdd: (label: string, size: RuleSize | null, runner: string) => void }) {
  const { settings } = useSettings(), [label, setLabel] = useState(""), [size, setSize] = useState<RuleSize | null>(null), [runner, setRunner] = useState(defaultRunner(settings)), text = label.trim();
  return (
    <section class="settings-group"><h2 class="settings-head"><span>{W.ruleAdd}</span></h2>
    <form class="settings-form settings-rule-form" aria-label={W.ruleAdd} data-testid="rule-form" onSubmit={(event) => { event.preventDefault(); if (!text) return; onAdd(text, size, runner); setLabel(""); setSize(null); }}>
      <KoreanInput label={W.ruleLabel} value={label} onValue={setLabel} placeholder={S.example.label} />
      <label>{W.ruleSize}<select value={size ?? ""} onChange={({ currentTarget }) => setSize(RULE_SIZES.find((each) => each === currentTarget.value) ?? null)}><option value="">{W.anySize}</option>{RULE_SIZES.map((each) => <option key={each} value={each}>{each}</option>)}</select></label>
      <label>{W.workModels}<select value={runner} onChange={({ currentTarget }) => setRunner(currentTarget.value)}>{runnerTable(settings).map(([name]) => <option key={name} value={name}>{runnerName(name, settings)}</option>)}</select></label>
      <button type="submit" class="settings-plain" disabled={!text} data-testid="rule-save">{W.ruleAdd}</button>
    </form></section>
  );
}

export function VersionGroup() {
  const { store } = useApp(), core = store.get("status")?.core_version;
  const row = (name: string, version: string | undefined, testid: string) => [name, <span class="settings-version" data-testid={testid}>{version ?? (store.status("status") === "pending" ? W.loading : W.empty)}{version ? <CopyButton text={version} label={`${name} ${CODE_WORD.copy}`} /> : null}</span>] as const;
  return <Facts title={W.versionGroup} testid="version" rows={[row(W.appVersion, APP_VERSION, "version-app"), row(W.coreVersion, core, "version-core")]} />;
}

export function AdvancedPage() {
  const { settings } = useSettings();
  return (
    <Columns
      main={<>
        <Group title={W.tabWork} testid="settings-work">{workKinds(settings).map(([kind, runner]) => <SettingRow key={kind} title={KIND_TITLE[kind]} value={runner === BUILTIN_RUNNER ? W.wordmark : runnerName(runner, settings)} />)}</Group>
        <RulesGroup />
        <DefaultsGroup />
      </>}
      aside={<>
        <Group title={W.access} testid="settings-access">{runnerTable(settings).map(([name, runner]) => <AccessRow key={name} name={name} runner={runner} title={runnerName(name, settings)} to={pageHref(`runner/${name}`)} />)}</Group>
        <Remaining />
        <VersionGroup />
      </>}
    />
  );
}
