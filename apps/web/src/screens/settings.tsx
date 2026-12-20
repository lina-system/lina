import type { ComponentChildren } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { SETTINGS_HISTORY, type MachineTool, type Settings, type SettingsAuditLine, type SettingsModel, type SettingsPatch, type SettingsRule, type SettingsRunner } from "../../../client/src/api/client";
import { KoreanInput } from "../korean-input";
import {
  ACCESS, agentLine, BUILTIN_RUNNER, capField, capOf, CAP_MAX, CAP_MIN, connectionWord, defaultRunner, devicesOf, EFFORTS, effortOf, effortWord,
  findModel, historyLine, machineToolLine, modelGroups, modelLabel, modelName, modelValue, newRule, parseModel, pickModel,
  quotaWord, RULE_SIZES, ruleLabel, rulesOf, runnerName, runnerOn, runnerTable, warningLines, workKinds, type DeviceRow, type RuleSize,
} from "../../../client/src/model/settings";
import { href, type Route } from "../router";
import { clock, until } from "../../../client/src/time";
import { BackIcon } from "../ui/icons";
import { AgentMark, ErrorLine, Link, useApp, useDismiss } from "../ui/parts";
import { PushCtx, PushRow } from "../ui/push-row";
import { ROLLBACK_KEY, useSettingsEdits } from "../ui/settings-edits";
import { usageWords as U } from "../../../client/src/usage-words";
import { APP_VERSION } from "../version";
import { KIND_TITLE, SEP, W } from "../../../client/src/words";
import { AgentSettingsScreen } from "./agent-settings";
import { DndHours } from "./dnd";
import { ModelUses } from "./model-uses";
import { NodeActions } from "./nodes";
import { OAuthForm } from "./oauth";
import { ChoiceRow, Group, Lines, pageHref, SettingRow, SwitchRow } from "./settings-parts";
import { Connections, SettingsUsage } from "./settings-usage";
import { writeError } from "./write-error";

const WARNINGS_SHOWN = 3, NAMES_SHOWN = 3, DEVICE_LOGIN = "auth.openai.com/codex/device";
const PAGES = { alerts: W.bell, agents: W.agents, models: W.models, usage: U.page, connections: U.connections, devices: W.machine, history: W.history, advanced: W.advanced };
type Page = keyof typeof PAGES;
const INDEX: readonly { title: string; pages: readonly Page[] }[] = [
  { title: W.settingsUse, pages: ["alerts", "agents"] },
  { title: W.settingsData, pages: ["models", "usage", "connections"] },
  { title: W.settingsManage, pages: ["devices", "history", "advanced"] },
];
const PARENT: Readonly<Record<string, Page>> = { "default-runner": "models", fallback: "models", runner: "advanced", device: "devices", agent: "agents" };
const PAGE_TITLE: Readonly<Record<string, string>> = { ...PAGES, "default-runner": W.defaultRunner, fallback: W.fallbackModel, agent: W.agentSettings };
const RUNNER_FIELD_TITLE: Record<string, string> = { model: W.model, effort: W.effort, fallback: W.fallbackModel };

// A node's name may hold a slash, so everything after `device/` is the name.
const pageParts = (page: string): string[] => (page.startsWith("device/") ? ["device", page.slice("device/".length)] : page.split("/"));

export function settingTitle(page: string, settings?: Settings, names?: ReadonlyMap<string, string>): string {
  const [kind, name, field] = pageParts(page);
  if (kind === "agent") return names?.get(name) || W.agentSettings;
  if (kind === "runner") return (field && RUNNER_FIELD_TITLE[field]) || (name && settings ? runnerName(name, settings) : W.workModels);
  return kind === "device" ? (name ?? W.machine) : (PAGE_TITLE[kind] ?? W.settings);
}
export function settingParent(page: string): Route {
  const parts = pageParts(page);
  if (parts.length > 2) return { name: "setting", page: parts.slice(0, 2).join("/") };
  return Object.hasOwn(PARENT, parts[0]) ? { name: "setting", page: PARENT[parts[0]] } : { name: "settings" };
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

const some = (names: readonly string[]) => [names.slice(0, NAMES_SHOWN).join(", "), names.length > NAMES_SHOWN && W.more(names.length - NAMES_SHOWN)].filter(Boolean).join(" ") || W.empty;

function useSummary(): Partial<Record<Page, string>> {
  const { edits, settings, models, store } = useSettings(), push = useContext(PushCtx);
  const dnd = store.get("dnd"), total = store.get("agentUsage")?.total, agents = store.get("agents")?.agents, last = store.get("settingsHistory", SETTINGS_HISTORY.recent)?.revisions[0];
  const connections = store.status("connections") === "ok" ? store.get("connections")?.connections : undefined;
  const common: Partial<Record<Page, string>> = {
    alerts: [push && push.state !== "loading" && `${W.pushRow} ${push.state === "on" ? W.switchOn : W.switchOff}`, dnd && (dnd.daily_start ? `${W.dnd} ${dnd.daily_start}~${dnd.daily_end}` : W.dndNoHours)].filter(Boolean).join(SEP),
    agents: agents && some(agents.map((a) => a.name)),
    usage: total && [`${U.today} ${total.today.toLocaleString("ko-KR")}`, `${U.month} ${total.month.toLocaleString("ko-KR")}`].join(SEP),
    connections: connections && some(connections.map((c) => c.name)),
  };
  if (!edits.view) return common;
  const fallback = settings.worker?.models?.fallback;
  return {
    ...common,
    models: [runnerName(defaultRunner(settings), settings), fallback && `${W.fallbackModel} ${modelLabel(fallback, settings, models)}`].filter(Boolean).join(SEP),
    devices: some(devicesOf(settings, store.get("devices")).map((d) => d.name)),
    history: last && historyLine(last, settings, models).title,
    advanced: W.ruleCount(rulesOf(settings).length),
  };
}

export function SettingsScreen() {
  const { edits, settings, modelsView, staleAt } = useSettings(), summary = useSummary(), asOf = (line: string) => (staleAt === null ? line : [line, W.asOf(clock(staleAt))].join(SEP));
  const warnings = edits.view ? [...(modelsView ? warningLines(modelsView, settings).map(asOf) : []), ...(edits.view.warnings ?? []).map((w) => (w.path ? `${w.path}: ${w.message}` : w.message))] : [];
  return (
    <div class="list settings settings-index" data-testid="screen-settings" data-revision={edits.view?.revision.id}>
      <StaleNote />
      {warnings.length > 0 && (
        <ul class="settings-warnings" data-testid="settings-warnings">
          {warnings.slice(0, WARNINGS_SHOWN).map((line) => <li key={line} class="settings-warning" data-testid="settings-warning">
            {line.split(SEP).map((part, index) => <span key={index}>{index ? SEP + part : part}</span>)}
          </li>)}
          {warnings.length > WARNINGS_SHOWN && <li class="settings-warning" data-testid="settings-warning-more">{W.more(warnings.length - WARNINGS_SHOWN)}</li>}
        </ul>
      )}
      <div class="settings-groups">
        {INDEX.map(({ title, pages }) => <Group key={title} title={title}>{pages.map((page) => <SettingRow key={page} to={pageHref(page)} title={PAGES[page]} sub={summary[page]} testid={`index-${page}`} />)}</Group>)}
      </div>
    </div>
  );
}

function AgentsPage() {
  const { settings, models, store } = useSettings(), agents = store.get("agents")?.agents ?? [];
  if (!agents.length) return <p class="empty">{W.empty}</p>;
  return <Group label={W.agents} testid="settings-agents">{agents.map((a) => <SettingRow key={a.id} to={pageHref(`agent/${a.id}`)} lead={<AgentMark id={a.id} />} title={a.name} sub={agentLine(a, settings, models)} />)}</Group>;
}

function ModelsPage() {
  const { edits, settings, models, locked } = useSettings(), fallback = settings.worker?.models?.fallback;
  return (
    <>
      <Group title={W.defaults} testid="settings-defaults">
        <SettingRow to={pageHref("default-runner")} title={W.defaultRunner} value={runnerName(defaultRunner(settings), settings)} error={edits.error("default-runner")} locked={locked} />
        <SettingRow to={pageHref("fallback")} title={W.fallbackModel} value={fallback ? modelLabel(fallback, settings, models) : W.empty} error={edits.error("fallback")} locked={locked} />
      </Group>
      <ModelUses />
      <ModelList />
    </>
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

function DeviceRowView({ row }: { row: DeviceRow }) {
  const { edits, locked } = useSettings();
  if (row.role === "person") return <SettingRow title={row.name} sub={W.statusOnly} />;
  const connection = connectionWord(row), failing = row.tools.filter((r) => r.state === "failing").map((r) => r.name);
  const sub = [connection, failing.length ? W.toolFailing(failing.join(", ")) : ""].filter(Boolean).join(SEP);
  return <SwitchRow to={pageHref(`device/${row.name}`)} title={row.name} label={`${row.name} ${W.turnOn}`} sub={sub} on={row.device.off !== true} disabled={locked} onChange={(on) => edits.change(`device:${row.name}:off`, { devices: { nodes: { [row.name]: { off: on ? null : true } } } })} error={edits.error(`device:${row.name}:off`)} />;
}

function DevicesPage() {
  const { settings, store } = useSettings(), rows = devicesOf(settings, store.get("devices"));
  const groups = [{ title: W.workMachines, role: "work", testid: "devices-work" }, { title: W.fileMachines, role: "files", testid: "devices-files" }, { title: W.myDevices, role: "person", testid: "devices-mine" }];
  return (
    <>
      {rows.length ? groups.map(({ title, role, testid }) => {
        const own = rows.filter((r) => r.role === role);
        return own.length ? <Group key={role} title={title} testid={testid}>{own.map((row) => <DeviceRowView key={row.name} row={row} />)}</Group> : null;
      }) : <p class="empty">{W.empty}</p>}
      <ThisDeviceGroup />
    </>
  );
}

const ThisDeviceGroup = () => {
  const { forgetDevice } = useApp();
  return forgetDevice ? <Group title={W.thisDevice} testid="settings-this-device"><li class="row settings-row"><button type="button" class="row-button settings-danger" onClick={forgetDevice} data-testid="forget-device"><Lines title={W.forgetDevice} /></button></li></Group> : null;
};

const HistoryRow = ({ line }: { line: SettingsAuditLine }) => { const { settings, models } = useSettings(), { title, sub } = historyLine(line, settings, models); return <SettingRow title={title} sub={sub} testid="history-row" />; };

function Rollback() {
  const edits = useSettingsEdits(), [asking, setAsking] = useState(false), row = useRef<HTMLLIElement>(null), asked = useRef(asking);
  const close = () => setAsking(false);
  useDismiss(asking, close);
  useLayoutEffect(() => {
    if (asked.current !== asking) row.current?.querySelector<HTMLElement>("[data-focus]")?.focus();
    asked.current = asking;
  }, [asking]);
  return (
    <Group label={W.rollbackOne}>
      <li class="row settings-row" ref={row} data-testid="rollback-row">
        {asking ? (
          <div class="row-body" role="alertdialog" aria-label={W.rollbackQuestion} data-testid="rollback-question">
            <Lines title={W.rollbackQuestion} />
            <button type="button" class="text-button settings-danger" onClick={() => { close(); void edits.rollback(); }} data-testid="rollback-confirm">{W.undo}</button>
            <button type="button" class="text-button" onClick={close} data-focus data-testid="rollback-cancel">{W.cancel}</button>
          </div>
        ) : <button type="button" class="row-button settings-danger" disabled={edits.rollingBack || edits.view?.revision.id === "r0"} onClick={() => setAsking(true)} data-focus data-testid="rollback"><Lines title={W.rollbackOne} /></button>}
        <ErrorLine line={edits.error(ROLLBACK_KEY)} />
      </li>
    </Group>
  );
}

function HistoryPage() {
  const { store, locked } = useSettings(), lines = store.get("settingsHistory", SETTINGS_HISTORY.all)?.revisions;
  return (
    <>
      {locked ? null : <Rollback />}
      {!lines ? <Pending /> : !lines.length ? <p class="empty">{W.empty}</p> : <Group title={W.changes} testid="settings-history">{lines.map((line) => <HistoryRow key={line.rev} line={line} />)}</Group>}
    </>
  );
}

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
        <SettingRow title={W.ruleTo(W.ruleOther, runnerName(defaultRunner(settings), settings))} testid="rule-other" />
      </Group>
      {locked ? null : <RuleForm onAdd={(label, size, runner) => save([...rules, newRule(label, size, runner, rules)])} />}
    </>
  );
}

function RuleForm({ onAdd }: { onAdd: (label: string, size: RuleSize | null, runner: string) => void }) {
  const { settings } = useSettings(), [label, setLabel] = useState(""), [size, setSize] = useState<RuleSize | null>(null), [runner, setRunner] = useState(defaultRunner(settings)), text = label.trim();
  return (
    <form class="settings-form" aria-label={W.ruleAdd} data-testid="rule-form" onSubmit={(event) => { event.preventDefault(); if (!text) return; onAdd(text, size, runner); setLabel(""); setSize(null); }}>
      <KoreanInput label={W.ruleLabel} value={label} onValue={setLabel} />
      <label>{W.ruleSize}<select value={size ?? ""} onChange={({ currentTarget }) => setSize(RULE_SIZES.find((each) => each === currentTarget.value) ?? null)}><option value="">{W.anySize}</option>{RULE_SIZES.map((each) => <option key={each} value={each}>{each}</option>)}</select></label>
      <label>{W.workModels}<select value={runner} onChange={({ currentTarget }) => setRunner(currentTarget.value)}>{runnerTable(settings).map(([name]) => <option key={name} value={name}>{runnerName(name, settings)}</option>)}</select></label>
      <button type="submit" class="settings-save" disabled={!text} data-testid="rule-save">{W.add}</button>
    </form>
  );
}

function AccessRow({ name, runner, title, to }: { name: string; runner: SettingsRunner; title: string; to?: string }) {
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

function VersionGroup() {
  const { store } = useApp(), core = store.get("status")?.core_version;
  return <Group title={W.versionGroup} testid="version"><SettingRow title={W.appVersion} sub={APP_VERSION} testid="version-app" /><SettingRow title={W.coreVersion} sub={core ?? (store.status("status") === "pending" ? W.loading : W.empty)} testid="version-core" /></Group>;
}

function AdvancedPage() {
  const { settings } = useSettings();
  return (
    <>
      <Group title={W.tabWork} testid="settings-work">{workKinds(settings).map(([kind, runner]) => <SettingRow key={kind} title={KIND_TITLE[kind]} value={runner === BUILTIN_RUNNER ? W.wordmark : runnerName(runner, settings)} />)}</Group>
      <RulesGroup />
      <Group title={W.access} testid="settings-access">{runnerTable(settings).map(([name, runner]) => <AccessRow key={name} name={name} runner={runner} title={runnerName(name, settings)} to={pageHref(`runner/${name}`)} />)}</Group>
      <VersionGroup />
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
    const opens = (f: string, title: string, value: string) => <SettingRow to={pageHref(`runner/${name}/${f}`)} title={title} value={value} error={edits.error(key(f))} locked={locked} />;
    return (
      <Group label={runnerName(name, settings)}>
        {runner.model ? <SwitchRow title={W.turnOn} label={`${runnerName(name, settings)} ${W.turnOn}`} on={runnerOn(runner)} disabled={locked} onChange={(on) => edits.change(key("on"), runnerPatch(settings, name, { on }))} error={edits.error(key("on"))} /> : null}
        {opens("model", W.model, modelLabel(runner.model, settings, models))}
        {opens("effort", W.effort, effort ? effortWord(effort) : W.defaultValue)}
        <AccessRow name={name} runner={runner} title={W.access} />
        {opens("fallback", W.fallbackModel, runner.fallback_model ? modelLabel(runner.fallback_model, settings, models) : W.followDefault)}
      </Group>
    );
  }
  const error = edits.error(key(field));
  if (field === "model") return <PickerBody error={error}><ModelList value={runner.model} choose={(m) => save({ model: pickModel(m) })} /></PickerBody>;
  if (field === "fallback") return <PickerBody error={error}><ModelList value={runner.fallback_model} choose={(m) => save({ fallback_model: modelValue(m, null) })} followDefault={() => save({ fallback_model: null })} /></PickerBody>;
  if (field === "effort") {
    const model = findModel(parseModel(runner.model, settings), models), chosen = effortOf(runner.model, settings);
    return !model ? <p class="empty">{W.empty}</p> : <PickerBody label={W.effort} error={error}>{EFFORTS.map((e) => <ChoiceRow key={e} title={effortWord(e)} chosen={e === chosen} disabled={locked} onChoose={() => save({ model: modelValue(model, e) })} />)}</PickerBody>;
  }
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
  return code ? (
    <li class="row settings-row"><div class="row-body">
      <span class="lines"><strong class="title">{code}</strong><a class="sub" href={`https://${DEVICE_LOGIN}`} target="_blank" rel="noopener noreferrer">{DEVICE_LOGIN}</a></span>
      <span class="settings-value">{W.deviceHint}</span>
    </div></li>
  ) : null;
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
  const flag = (f: "off" | "no_repo" | "fast", title: string, on: boolean, patch: (next: boolean) => SettingsPatch) => <SwitchRow asText title={title} on={on} disabled={locked} onChange={(next) => save(f, patch(next))} error={edits.error(key(f))} />;
  const cap = capOf(row), capK = capField(row.role);
  return (
    <>
      <Group title={W.assignment}>
        {flag("off", W.takesWork, device.off !== true, (on) => ({ off: on ? null : true }))}
        <li class="row settings-row has-control" data-testid="row">
          <span class="row-body"><span class="lines"><span class="title">{W.concurrency} <strong data-testid="stepper-value">{cap}</strong></span></span></span>
          <span class="settings-controls" role="group" aria-label={W.concurrency}><button type="button" class="text-button" aria-label={W.fewer(W.concurrency)} disabled={locked || cap <= CAP_MIN} onClick={() => save(capK, { [capK]: cap - 1 })}>−</button><button type="button" class="text-button" aria-label={W.moreOf(W.concurrency)} disabled={locked || cap >= CAP_MAX} onClick={() => save(capK, { [capK]: cap + 1 })}>+</button></span>
          <ErrorLine line={edits.error(key(capK))} />
        </li>
        {flag("no_repo", W.repoWork, device.no_repo !== true, (on) => ({ no_repo: on ? null : true }))}
        {flag("fast", W.fastMachine, device.fast === true, (on) => ({ fast: on ? true : null }))}
      </Group>
      {row.tools.length ? <Group title={W.tools}>{row.tools.map((tool) => <MachineToolRow key={`${name}/${tool.name}`} machine={name} tool={tool} />)}</Group> : null}
    </>
  );
}

const Pending = () => <p class="empty">{useApp().store.status("settings") === "pending" ? W.loading : W.empty}</p>;

function SettingPageBody({ page }: { page: string }) {
  const { edits, settings, store, locked } = useSettings(), [kind, name, field] = pageParts(page);
  switch (kind) {
    case "alerts": return <><section class="settings-group"><PushRow /></section><DndHours /></>;
    case "agents": return <AgentsPage />;
    case "agent": return name ? <AgentSettingsScreen key={name} agent={name} /> : null;
    case "models": return <ModelsPage />;
    case "default-runner": return <PickerBody label={W.defaultRunner} error={edits.error(kind)}>{runnerTable(settings).filter(([, r]) => runnerOn(r)).map(([n]) => <ChoiceRow key={n} title={runnerName(n, settings)} chosen={n === defaultRunner(settings)} disabled={locked} onChoose={() => edits.change(kind, { worker: { default_runner: n } })} />)}</PickerBody>;
    case "fallback": return <PickerBody error={edits.error(kind)}><ModelList value={settings.worker?.models?.fallback} choose={(m) => edits.change(kind, { worker: { models: { fallback: pickModel(m) } } })} /></PickerBody>;
    case "usage": return <SettingsUsage />;
    case "connections": return <><Connections /><section class="settings-group"><h2 class="settings-head">{W.mcpLogin}</h2><OAuthForm source={store.source} agents={store.get("agents")?.agents ?? []} /></section></>;
    case "devices": return <DevicesPage />;
    case "device": return name ? <DevicePage name={name} /> : null;
    case "history": return <HistoryPage />;
    case "advanced": return <AdvancedPage />;
    case "runner": return name ? <RunnerPage name={name} field={field} /> : null;
    default: return <p class="empty">{W.notFound}</p>;
  }
}

export function SettingPage({ page }: { page: string }) {
  const { edits, model, settings, store, selected, wide } = useSettings(), parent = settingParent(page), [kind] = pageParts(page);
  return (
    <article class={`detail settings settings-page${kind === "device" ? " node-page" : ""}`} data-testid={kind === "device" ? "device-page" : "setting-page"} data-page={page} data-revision={edits.view?.revision.id}>
      {wide && kind !== "device" && parent.name === "setting" && <Link href={href(parent)} class="crumb settings-crumb"><BackIcon />{settingTitle(parent.page, settings)}</Link>}
      <header class="detail-head" hidden={!wide || kind !== "device"}><h1 class="detail-title">{settingTitle(page, settings, model.names)}</h1></header>
      {showsModels(page) && <StaleNote />}
      {edits.view ? <SettingPageBody key={selected} page={page} /> : <><Pending />{kind === "devices" && store.status("settings") !== "pending" ? <ThisDeviceGroup /> : null}{kind === "advanced" ? <VersionGroup /> : null}</>}
    </article>
  );
}
function StaleNote() { const { staleAt } = useSettings(); return staleAt === null ? null : <p class="settings-note" data-testid="models-stale">{W.modelsDown(clock(staleAt))}</p>; }
