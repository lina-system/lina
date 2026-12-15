import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import { SETTINGS_HISTORY, type MachineTool, type Settings, type SettingsAuditLine, type SettingsModel, type SettingsPatch, type SettingsRule, type SettingsRunner } from "../api/client";
import { KoreanInput } from "../korean-input";
import {
  ACCESS, agentLine, BUILTIN_RUNNER, capField, capOf, CAP_MAX, CAP_MIN, connectionWord, defaultRunner, devicesOf, EFFORTS, effortOf, effortWord,
  findModel, historyLine, machineToolLine, modelGroups, modelLabel, modelName, modelValue, newRule, parseModel, pickModel,
  quotaWord, RULE_SIZES, ruleLabel, rulesOf, runnerName, runnerOn, runnerTable, warningLines, workKinds, type DeviceRow, type RuleSize,
} from "../model/settings";
import { back, href, type Route } from "../router";
import { clock, until } from "../time";
import { CheckIcon } from "../ui/icons";
import { Disclosure, ErrorLine, Link, useApp, useDismiss } from "../ui/parts";
import { ROLLBACK_KEY, useSettingsEdits } from "../ui/settings-edits";
import { APP_VERSION } from "../version";
import { KIND_TITLE, SEP, W } from "../words";
import { DndHours } from "./dnd";
import { ModelUses } from "./model-uses";
import { SettingsUsage } from "./settings-usage";
import { OAuthForm } from "./oauth";
import { NodeActions } from "./nodes";
import { writeError } from "./write-error";

const WARNINGS_SHOWN = 3, pageHref = (page: string) => href({ name: "setting", page });
const SETTING_TITLE: Record<string, string> = { oauth: W.mcpLogin, "default-runner": W.defaultRunner, fallback: W.fallbackModel, "rule-new": W.ruleAdd, models: W.models, history: W.allHistory };
const RUNNER_FIELD_TITLE: Record<string, string> = { model: W.model, effort: W.effort, access: W.access, fallback: W.fallbackModel };

// A node's name may hold a slash, so everything after `device/` is the name.
const pageParts = (page: string): string[] => (page.startsWith("device/") ? ["device", page.slice("device/".length)] : page.split("/"));

export function settingTitle(page: string, settings?: Settings): string {
  const [kind, name, field] = pageParts(page);
  if (kind === "runner") return (field && RUNNER_FIELD_TITLE[field]) || (name && settings ? runnerName(name, settings) : W.workModels);
  return kind === "device" ? (name ?? W.machine) : (SETTING_TITLE[kind] ?? W.settings);
}
export function settingParent(page: string): Route {
  const parts = pageParts(page);
  return parts.length > 2 ? { name: "setting", page: parts.slice(0, 2).join("/") } : { name: "settings" };
}
function useSettings() {
  const app = useApp(), edits = useSettingsEdits(), modelsView = app.store.get("settingsModels");
  const errored = modelsView?.errors.length ? modelsView : edits.view?.errors.length ? edits.view : undefined;
  return { ...app, edits, settings: edits.settings(), models: modelsView?.models ?? [], modelsView, staleAt: errored ? errored.at : null, locked: !edits.writable };
}
function showsModels(page: string): boolean {
  const [kind, , field] = page.split("/");
  return kind === "fallback" || kind === "models" || (kind === "runner" && (field === "model" || field === "fallback"));
}
function runnerPatch(settings: Settings, name: string, fields: Partial<Record<keyof SettingsRunner, unknown>>): SettingsPatch {
  const listed = Boolean(settings.worker?.runners?.[name]);
  return { worker: { runners: { [name]: !listed && name === BUILTIN_RUNNER ? { type: BUILTIN_RUNNER, ...fields } : fields } } };
}
function Group({ title, label, head, foot, error, testid, children }: { title?: string; label?: string; head?: ComponentChildren; foot?: string; error?: string; testid?: string; children: ComponentChildren }) {
  return (
    <section class="settings-group" data-testid={testid}>
      {title ? <h2 class="section-head settings-head"><span>{title}</span>{head}</h2> : null}
      <ul class="rows" aria-label={label ?? title}>{children}</ul><ErrorLine line={error} />{foot ? <p class="settings-foot">{foot}</p> : null}
    </section>
  );
}
const Lines = ({ title, sub }: { title: string; sub?: string | null }) => <span class="lines"><span class="title one-line">{title}</span>{sub ? <span class="sub one-line">{sub}</span> : null}</span>;

export function SettingRow({ title, sub, value, valueTone, error, to, locked = false, disclosure = true, control, testid = "row" }: { title: string; sub?: string | null; value?: string; valueTone?: string; error?: string; to?: string; locked?: boolean; disclosure?: boolean; control?: ComponentChildren; testid?: string }) {
  const { selected } = useApp(), label = [title, sub, value].filter(Boolean).join(SEP);
  const body = <><Lines title={title} sub={sub} />{value ? <span class={valueTone ? `settings-value ${valueTone}` : "settings-value one-line"}>{value}</span> : null}</>;
  return (
    <li class={`row settings-row${control ? " has-control" : ""}`} data-testid={testid}>
      {to && !locked ? <Link href={to} label={label} current={selected === to}>{body}{disclosure ? <Disclosure /> : null}</Link> : <span class="row-body" aria-label={to && !locked ? undefined : label}>{body}</span>}
      {control}<ErrorLine line={error} />
    </li>
  );
}
function Switch({ label, on, disabled, onChange }: { label: string; on: boolean; disabled: boolean; onChange: (on: boolean) => void }) {
  if (disabled) { const state = on ? W.switchOn : W.switchOff; return <span class="settings-value" aria-label={[label, state].join(SEP)}>{state}</span>; }
  return <button type="button" role="switch" class="settings-switch" aria-label={label} aria-checked={on} onClick={() => onChange(!on)}><span class="switch" aria-hidden="true" /></button>;
}
const SwitchRow = ({ title, label, on, disabled, onChange, error, to, sub }: { title: string; label?: string; on: boolean; disabled: boolean; onChange: (on: boolean) => void; error?: string; to?: string; sub?: string }) => (
  <SettingRow to={to} title={title} sub={sub} disclosure={false} error={error} control={<Switch label={label ?? title} on={on} disabled={disabled} onChange={onChange} />} />
);
export function ChoiceRow({ title, detail, tone = "", chosen, disabled, onChoose }: { title: string; detail?: string; tone?: string; chosen: boolean; disabled: boolean; onChoose: () => void }) {
  return (
    <li class="row settings-row" data-testid="choice">
      <button type="button" role="radio" class="row-button settings-choice" aria-checked={chosen} aria-label={[title, detail].filter(Boolean).join(SEP)} disabled={disabled} onClick={() => (chosen ? undefined : onChoose())}>
        <Lines title={title} />{detail ? <span class={`settings-value ${tone}`}>{detail}</span> : null}<span class="settings-check" aria-hidden="true">{chosen ? <CheckIcon /> : null}</span>
      </button>
    </li>
  );
}
function moved(rules: readonly SettingsRule[], index: number, by: number): SettingsRule[] {
  const next = [...rules], [rule] = next.splice(index, 1);
  next.splice(index + by, 0, rule);
  return next;
}

function RulesGroup() {
  const { edits, settings, locked } = useSettings(), editing = edits.editingRules, rules = rulesOf(settings), on = editing && !locked;
  const save = (next: SettingsRule[]) => edits.change("rules", { worker: { routing: next } });
  const head = locked ? null : <button type="button" class="text-button settings-edit" aria-pressed={editing} onClick={() => edits.editRules(!editing)} data-testid="rules-edit">{editing ? W.editDone : W.edit}</button>;
  return (
    <Group title={W.rules} head={head} error={edits.error("rules")} testid="settings-rules">
      {rules.map((rule, index) => {
        const line = W.ruleTo(ruleLabel(rule), runnerName(rule.runner, settings));
        return (
          <li key={rule.name} class="row settings-row has-control" data-testid="rule">
            {on && <button type="button" class="settings-remove" aria-label={W.remove(line)} onClick={() => save(rules.filter((_, at) => at !== index))}><span aria-hidden="true">−</span></button>}
            <span class="row-body" aria-label={line}><Lines title={line} /></span>
            {on && <span class="settings-moves"><button type="button" class="settings-move" aria-label={W.moveUp(line)} disabled={index === 0} onClick={() => save(moved(rules, index, -1))}>↑</button><button type="button" class="settings-move" aria-label={W.moveDown(line)} disabled={index === rules.length - 1} onClick={() => save(moved(rules, index, 1))}>↓</button></span>}
          </li>
        );
      })}
      <SettingRow title={W.ruleTo(W.ruleOther, runnerName(defaultRunner(settings), settings))} testid="rule-other" />
      {on ? <SettingRow to={pageHref("rule-new")} title={W.ruleAdd} testid="rule-add" /> : null}
    </Group>
  );
}

function DeviceRowView({ row }: { row: DeviceRow }) {
  const { edits, locked } = useSettings();
  if (row.role === "person") return <SettingRow title={row.name} sub={W.statusOnly} />;
  const connection = connectionWord(row), failing = row.tools.filter((r) => r.state === "failing").map((r) => r.name);
  const sub = [connection, failing.length ? W.toolFailing(failing.join(", ")) : ""].filter(Boolean).join(SEP);
  return <SwitchRow to={pageHref(`device/${row.name}`)} title={row.name} label={`${row.name} ${W.turnOn}`} sub={sub} on={row.device.off !== true} disabled={locked} onChange={(on) => edits.change(`device:${row.name}:off`, { devices: { nodes: { [row.name]: { off: on ? null : true } } } })} error={edits.error(`device:${row.name}:off`)} />;
}

function DevicesGroup() {
  const { settings, store } = useSettings(), rows = devicesOf(settings, store.get("devices"));
  const groups = [{ title: W.workMachines, rows: rows.filter((r) => r.role === "work"), testid: "devices-work" }, { title: W.fileMachines, rows: rows.filter((r) => r.role === "files"), testid: "devices-files" }, { title: W.myDevices, rows: rows.filter((r) => r.role === "person"), testid: "devices-mine" }].filter((g) => g.rows.length);
  return (
    <section class="settings-group" data-testid="settings-devices">
      <h2 class="section-head settings-head"><span>{W.machine}</span></h2>
      {groups.length ? groups.map((g) => (
        <div key={g.title} class="settings-subgroup" data-testid={g.testid}><h3 class="settings-subhead">{g.title}</h3><ul class="rows" aria-label={g.title}>{g.rows.map((row) => <DeviceRowView key={row.name} row={row} />)}</ul></div>
      )) : <ul class="rows" aria-label={W.machine}><SettingRow title={W.empty} /></ul>}
    </section>
  );
}

const HistoryRow = ({ line }: { line: SettingsAuditLine }) => { const { settings, models } = useSettings(), { title, who } = historyLine(line, settings, models); return <SettingRow title={title} sub={who} testid="history-row" />; };

export function RollbackSheet() {
  const edits = useSettingsEdits(), open = edits.askingRollback, onClose = () => edits.askRollback(false);
  useDismiss(open, onClose);
  if (!open) return null;
  return (
    <>
      <div class="settings-scrim" aria-hidden="true" onClick={onClose} />
      <div class="settings-sheet" role="dialog" aria-modal="true" aria-label={W.rollbackOne} data-testid="rollback-sheet">
        <p class="settings-sheet-text">{W.rollbackQuestion}</p>
        <button type="button" class="settings-sheet-button is-red" onClick={() => void edits.rollback()} data-testid="rollback-confirm">{W.rollbackConfirm}</button>
        <button type="button" class="settings-sheet-button" onClick={onClose} data-testid="rollback-cancel">{W.cancel}</button>
      </div>
    </>
  );
}

const ThisDeviceGroup = () => {
  const { forgetDevice } = useApp();
  return forgetDevice ? <Group title={W.thisDevice} testid="settings-this-device"><li class="row settings-row"><button type="button" class="row-button settings-danger" onClick={forgetDevice} data-testid="forget-device">{W.forgetDevice}</button></li></Group> : null;
};
function VersionGroup() {
  const { store } = useApp(), core = store.get("status")?.core_version;
  return <Group title={W.versionGroup} testid="version"><SettingRow title={W.appVersion} sub={APP_VERSION} testid="version-app" /><SettingRow title={W.coreVersion} sub={core ?? (store.status("status") === "pending" ? W.loading : W.empty)} testid="version-core" /></Group>;
}
const Pending = () => <p class="empty">{useApp().store.status("settings") === "pending" ? W.loading : W.empty}</p>;

export function SettingsScreen() {
  const { edits, settings, models, modelsView, staleAt, locked, store } = useSettings();
  if (!edits.view) return <div class="list settings" data-testid="screen-settings"><Pending />{store.status("settings") === "pending" ? null : <ThisDeviceGroup />}<VersionGroup /></div>;
  const fallback = settings.worker?.models?.fallback, asOf = (line: string) => (staleAt === null ? line : [line, W.asOf(clock(staleAt))].join(SEP));
  const warnings = [...(modelsView ? warningLines(modelsView, settings).map(asOf) : []), ...(edits.view.warnings ?? []).map((w) => (w.path ? `${w.path}: ${w.message}` : w.message))];
  const agents = store.get("agents")?.agents ?? [], history = store.get("settingsHistory", SETTINGS_HISTORY.recent)?.revisions ?? [];
  return (
    <div class="list settings" data-testid="screen-settings" data-revision={edits.view.revision.id}>
      {staleAt !== null && <p class="settings-note" data-testid="models-stale">{W.modelsDown(clock(staleAt))}</p>}
      {warnings.length > 0 && (
        <ul class="settings-warnings" data-testid="settings-warnings">
          {warnings.slice(0, WARNINGS_SHOWN).map((line) => <li key={line} class="settings-warning" data-testid="settings-warning">{line}</li>)}
          {warnings.length > WARNINGS_SHOWN && <li class="settings-warning" data-testid="settings-warning-more">{W.more(warnings.length - WARNINGS_SHOWN)}</li>}
        </ul>
      )}
      <DndHours />
      <Group title={W.defaults} testid="settings-defaults">
        <SettingRow to={pageHref("default-runner")} title={W.defaultRunner} value={runnerName(defaultRunner(settings), settings)} error={edits.error("default-runner")} locked={locked} />
        <SettingRow to={pageHref("fallback")} title={W.fallbackModel} value={fallback ? modelLabel(fallback, settings, models) : W.empty} error={edits.error("fallback")} locked={locked} />
      </Group>
      <ModelUses />
      <SettingsUsage />
      <Group title={W.tabWork} testid="settings-work">{workKinds(settings).map(([kind, runner]) => <SettingRow key={kind} title={KIND_TITLE[kind]} value={runner === BUILTIN_RUNNER ? W.wordmark : runnerName(runner, settings)} />)}</Group>
      <Group title={W.agents} testid="settings-agents">{agents.length ? agents.map((a) => <SettingRow key={a.id} title={a.name} sub={agentLine(a, settings, models)} />) : <SettingRow title={W.empty} />}</Group>
      <RulesGroup /><DevicesGroup />
      <Group label={W.mcpLogin}><SettingRow to={pageHref("oauth")} title={W.mcpLogin} /></Group>
      <Group title={W.models} testid="settings-models"><SettingRow to={pageHref("models")} title={W.modelsOn(models.length)} /></Group>
      <Group title={W.history} testid="settings-history">
        {history.slice(0, Number(SETTINGS_HISTORY.recent)).map((line) => <HistoryRow key={line.rev} line={line} />)}
        <SettingRow to={pageHref("history")} title={W.allHistory} testid="history-all" />
        {!locked && <li class="row settings-row" data-testid="rollback-row"><button type="button" class="row-button settings-danger" disabled={edits.rollingBack || edits.view.revision.id === "r0"} onClick={() => edits.askRollback(true)} data-testid="rollback">{W.rollbackOne}</button><ErrorLine line={edits.error(ROLLBACK_KEY)} /></li>}
      </Group>
      <ThisDeviceGroup /><VersionGroup />
    </div>
  );
}

function ModelList({ value, choose, followDefault }: { value?: string | null; choose?: (model: SettingsModel) => void; followDefault?: () => void }) {
  const { settings, models, now, locked, staleAt } = useSettings(), ref = parseModel(value, settings);
  if (!models.length) return <p class="empty">{W.empty}</p>;
  return (
    <>
      {followDefault ? <Group label={W.fallbackModel}><ChoiceRow title={W.followDefault} chosen={!value} disabled={locked} onChoose={followDefault} /></Group> : null}
      {modelGroups(models).map((group) => (
        <Group key={group.service} title={group.name} testid="model-group">
          {group.models.map((model) => {
            const quota = quotaWord(model, now, until, staleAt !== null);
            return choose ? <ChoiceRow key={model.id} title={modelName(model)} detail={quota.text} tone={quota.tone} chosen={ref?.provider === model.provider && ref.id === model.id} disabled={locked} onChoose={() => choose(model)} />
              : <SettingRow key={model.id} title={modelName(model)} value={quota.text} valueTone={quota.tone} testid="choice" />;
          })}
        </Group>
      ))}
    </>
  );
}

const PickerBody = ({ label, error, children }: { label?: string; error?: string; children: ComponentChildren }) => <>{label ? <Group label={label}>{children}</Group> : children}<ErrorLine line={error} /></>;

function RunnerPage({ name, field }: { name: string; field?: string }) {
  const { edits, settings, models, locked } = useSettings(), runner = new Map(runnerTable(settings)).get(name);
  if (!runner) return <p class="empty">{W.notFound}</p>;
  const key = (f: string) => `runner:${name}:${f}`, save = (fields: Partial<Record<keyof SettingsRunner, unknown>>) => edits.change(key(field!), runnerPatch(settings, name, fields));
  if (!field) {
    const effort = effortOf(runner.model, settings);
    const rows: readonly [string, string, string][] = [["model", W.model, modelLabel(runner.model, settings, models)], ["effort", W.effort, effort ? effortWord(effort) : W.defaultValue], ["access", W.access, runner.access ? W.accessWord[runner.access] : W.defaultValue], ["fallback", W.fallbackModel, runner.fallback_model ? modelLabel(runner.fallback_model, settings, models) : W.followDefault]];
    return (
      <>
        {runner.model ? <Group label={runnerName(name, settings)}><SwitchRow title={W.turnOn} label={`${runnerName(name, settings)} ${W.turnOn}`} on={runnerOn(runner)} disabled={locked} onChange={(on) => edits.change(key("on"), runnerPatch(settings, name, { on }))} error={edits.error(key("on"))} /></Group> : null}
        <Group label={W.model}>{rows.map(([f, title, value]) => <SettingRow key={f} to={pageHref(`runner/${name}/${f}`)} title={title} value={value} error={edits.error(key(f))} locked={locked} />)}</Group>
      </>
    );
  }
  const error = edits.error(key(field));
  if (field === "model") return <PickerBody error={error}><ModelList value={runner.model} choose={(m) => save({ model: pickModel(m) })} /></PickerBody>;
  if (field === "fallback") return <PickerBody error={error}><ModelList value={runner.fallback_model} choose={(m) => save({ fallback_model: modelValue(m, null) })} followDefault={() => save({ fallback_model: null })} /></PickerBody>;
  if (field === "effort") {
    const model = findModel(parseModel(runner.model, settings), models), chosen = effortOf(runner.model, settings);
    return !model ? <p class="empty">{W.empty}</p> : <PickerBody label={W.effort} error={error}>{EFFORTS.map((e) => <ChoiceRow key={e} title={effortWord(e)} chosen={e === chosen} disabled={locked} onChoose={() => save({ model: modelValue(model, e) })} />)}</PickerBody>;
  }
  if (field === "access") return <PickerBody label={W.access} error={error}>{ACCESS.map((a) => <ChoiceRow key={a} title={W.accessWord[a]} chosen={runner.access === a} disabled={locked} onChoose={() => save({ access: a })} />)}</PickerBody>;
  return <p class="empty">{W.notFound}</p>;
}

function DevicePrompt({ machine, ask }: { machine: string; ask: string }) {
  const { store } = useApp(), [code, setCode] = useState<string>();
  useEffect(() => {
    const controller = new AbortController();
    let timer: number, hide: number;
    const read = async () => {
      const result = await store.source.codexPrompt(machine, ask, controller.signal);
      if (controller.signal.aborted) return;
      window.clearTimeout(hide);
      setCode(result.kind === "data" ? result.data.code ?? undefined : undefined);
      if (result.kind === "data" || (result.kind === "failed" && (result.offline || result.retryable))) {
        hide = window.setTimeout(() => setCode(undefined), 5000);
        timer = window.setTimeout(read, 2000);
      }
    };
    void read();
    return () => { controller.abort(); window.clearTimeout(timer); window.clearTimeout(hide); };
  }, [store, machine, ask]);
  return code ? <li class="row settings-row"><div class="row-body"><div><strong>{code}</strong><p>{W.deviceHint}</p></div></div></li> : null;
}

function MachineToolRow({ machine, tool }: { machine: string; tool: MachineTool }) {
  const { store, now, locked } = useSettings(), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const [initiated, setInitiated] = useState<string>();
  const ask = tool.signingIn && tool.signInRequest;
  const startDevice = async () => {
    setBusy(true);
    setError(undefined);
    const result = await store.write(source => source.startCodexDevice(machine));
    if (result.ok) setInitiated(result.data.ask);
    else setError(writeError("signIn", result));
    setBusy(false);
  };
  const label = ask ? W.cancelLogin : tool.signingIn ? W.loginRequested : W.signIn;
  const submit = async () => {
    setBusy(true);
    setError(undefined);
    const result = ask
      ? await store.write(source => source.cancelDeviceSignIn(machine, ask))
      : await store.write(source => source.signInDevice(machine, tool.name));
    if (!result.ok) setError(writeError("signIn", result));
    setBusy(false);
  };
  return <><SettingRow title={tool.name} sub={machineToolLine(tool, now)} error={error} testid="machine-tool" control={
    <button type="button" class="text-button" aria-label={`${tool.name} ${label}`} disabled={locked || busy || (!ask && (tool.signingIn || tool.missing))} onClick={() => void submit()}>{label}</button>
  } />
    {tool.name === "codex" && !tool.signingIn && !tool.missing && <SettingRow title={W.noBrowser} control={
      <button type="button" class="text-button" aria-label={`${tool.name} ${W.deviceLogin}`} disabled={locked || busy} onClick={() => void startDevice()}>{W.deviceLogin}</button>
    } />}
    {ask && ask === initiated && !locked && !busy && <DevicePrompt key={ask} machine={machine} ask={ask} />}
  </>;
}

function DevicePage({ name }: { name: string }) {
  const { settings, store, locked } = useSettings(), devices = store.get("devices"), row = devicesOf(settings, devices).find((e) => e.name === name), node = devices?.nodes.find((e) => e.name === name);
  if (row?.role === "person") return <Group label={name}><SettingRow title={name} sub={W.statusOnly} /></Group>;
  if (!row && !node) return <p class="empty">{W.notFound}</p>;
  // A renewed node turns pending: the actions keep their place so the new code's sheet stays open.
  return <>{row ? <MachineSettings row={row} /> : <Group label={name}><SettingRow title={name} sub={W.nodeWaiting} /></Group>}{node ? <NodeActions node={node} locked={locked} /> : null}</>;
}

function MachineSettings({ row }: { row: DeviceRow }) {
  const { edits, locked } = useSettings(), name = row.name;
  const key = (f: string) => `device:${name}:${f}`, save = (f: string, fields: SettingsPatch) => edits.change(key(f), { devices: { nodes: { [name]: fields } } }), device = row.device;
  const sw = (f: "off" | "no_repo" | "fast", title: string, on: boolean, patch: (next: boolean) => SettingsPatch, label?: string) => <SwitchRow title={title} label={label} on={on} disabled={locked} onChange={(next) => save(f, patch(next))} error={edits.error(key(f))} />;
  const cap = capOf(row), capK = capField(row.role);
  return (
    <>
      <Group label={name}>{sw("off", W.turnOn, device.off !== true, (on) => ({ off: on ? null : true }), `${name} ${W.turnOn}`)}</Group>
      <Group label={W.machine}>
        <li class="row settings-row has-control" data-testid="row">
          <span class="row-body"><Lines title={W.concurrency} /><span class="settings-value" data-testid="stepper-value">{cap}</span></span>
          <span class="stepper" role="group" aria-label={W.concurrency}><button type="button" aria-label={W.fewer(W.concurrency)} disabled={locked || cap <= CAP_MIN} onClick={() => save(capK, { [capK]: cap - 1 })}>−</button><button type="button" aria-label={W.moreOf(W.concurrency)} disabled={locked || cap >= CAP_MAX} onClick={() => save(capK, { [capK]: cap + 1 })}>+</button></span>
          <ErrorLine line={edits.error(key(capK))} />
        </li>
      </Group>
      <Group label={W.repoWork}>{sw("no_repo", W.repoWork, device.no_repo !== true, (on) => ({ no_repo: on ? null : true }))}{sw("fast", W.fastMachine, device.fast === true, (on) => ({ fast: on ? true : null }))}</Group>
      {row.tools.length ? <Group>{row.tools.map((tool) => <MachineToolRow key={`${name}/${tool.name}`} machine={name} tool={tool} />)}</Group> : null}
    </>
  );
}

function RuleNewPage() {
  const { edits, settings, locked } = useSettings(), [label, setLabel] = useState(""), [size, setSize] = useState<RuleSize | null>(null), [runner, setRunner] = useState(defaultRunner(settings));
  const rules = rulesOf(settings), text = label.trim();
  return (
    <fieldset class="settings-fieldset" disabled={locked}>
      <Group label={W.ruleLabel}><li class="row settings-row settings-field"><KoreanInput label={W.ruleLabel} value={label} onValue={setLabel} inline disabled={locked} /></li></Group>
      <section class="settings-group"><h2 class="section-head settings-head"><span>{W.ruleSize}</span></h2><div class="filter settings-sizes" role="group" aria-label={W.ruleSize}>{RULE_SIZES.map((each) => <button key={each} type="button" class="choice" aria-pressed={size === each} disabled={locked} onClick={() => setSize(size === each ? null : each)}>{each}</button>)}</div></section>
      <Group title={W.workModels}>{runnerTable(settings).map(([name]) => <ChoiceRow key={name} title={runnerName(name, settings)} chosen={runner === name} disabled={locked} onChoose={() => setRunner(name)} />)}</Group>
      <div class="settings-actions"><button type="button" class="text-button" disabled={locked || !text} onClick={() => { edits.change("rules", { worker: { routing: [...rules, newRule(text, size, runner, rules)] } }); back(); }} data-testid="rule-save">{W.add}</button></div>
    </fieldset>
  );
}

function SettingPageBody({ page }: { page: string }) {
  const { edits, settings, store, locked } = useSettings(), [kind, name, field] = pageParts(page);
  if (kind === "oauth") return <OAuthForm source={store.source} agents={store.get("agents")?.agents ?? []} />;
  if (kind === "default-runner") {
    const chosen = defaultRunner(settings);
    return <PickerBody label={W.defaultRunner} error={edits.error("default-runner")}>{runnerTable(settings).filter(([, r]) => runnerOn(r)).map(([n]) => <ChoiceRow key={n} title={runnerName(n, settings)} chosen={n === chosen} disabled={locked} onChoose={() => edits.change("default-runner", { worker: { default_runner: n } })} />)}</PickerBody>;
  }
  if (kind === "fallback") return <PickerBody error={edits.error("fallback")}><ModelList value={settings.worker?.models?.fallback} choose={(m) => edits.change("fallback", { worker: { models: { fallback: pickModel(m) } } })} /></PickerBody>;
  if (kind === "runner") return name ? <RunnerPage name={name} field={field} /> : null;
  if (kind === "device") return name ? <DevicePage name={name} /> : null;
  if (kind === "rule-new") return <RuleNewPage />;
  if (kind === "models") return <ModelList />;
  if (kind === "history") { const lines = store.get("settingsHistory", SETTINGS_HISTORY.all)?.revisions; return !lines ? <Pending /> : !lines.length ? <p class="empty">{W.empty}</p> : <Group label={W.allHistory}>{lines.map((line) => <HistoryRow key={line.rev} line={line} />)}</Group>; }
  return <p class="empty">{W.notFound}</p>;
}

export function SettingPage({ page }: { page: string }) {
  const { edits, settings, wide, selected } = useSettings(), parent = settingParent(page);
  return (
    <article class="detail settings settings-page" data-testid="setting-page" data-page={page}>
      {wide && parent.name === "setting" && <Link href={href(parent)} class="crumb settings-crumb">{`‹ ${settingTitle(parent.page, settings)}`}</Link>}
      <header class="detail-head"><h1 class="detail-title">{settingTitle(page, settings)}</h1></header>
      {showsModels(page) && <StaleNote />}
      {edits.view ? <SettingPageBody key={selected} page={page} /> : <Pending />}
    </article>
  );
}
function StaleNote() { const { staleAt } = useSettings(); return staleAt === null ? null : <p class="settings-note" data-testid="models-stale">{W.modelsDown(clock(staleAt))}</p>; }
