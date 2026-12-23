import levels from "../../../../contracts/models/efforts.json" with { type: "json" };
import type { Effort } from "../api/client";
import type { AgentCard, MachineTool, ModelUsesView, NodeInvite, NodesView, RecordNode, Settings, SettingsAuditLine, SettingsChange, SettingsDevice, SettingsModel, SettingsModels, SettingsRule, SettingsRunner } from "../api/client";
import { ago, dateClock } from "../time";
import { MODEL_USES } from "../model-uses-words";
import { SETTINGS_WORD } from "../settings-words";
import { serviceName, SEP, W } from "../words";

export const BUILTIN_RUNNER = "lina-engine", CAP_MIN = 1, CAP_MAX = 16, RULE_SIZES = ["S", "M", "L"] as const, ACCESS = ["read-only", "workspace-write", "full"] as const;
export type RuleSize = (typeof RULE_SIZES)[number];
const CONNECTED_WITHIN = 10 * 60, RULE_NAME = /^[A-Za-z0-9][A-Za-z0-9_-]{0,40}$/;

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

export function mergePatch<T>(target: T, patch: unknown): T {
  if (!isObject(patch)) return structuredClone(patch) as T;
  const result: Record<string, unknown> = isObject(target) ? { ...target } : {};
  for (const [key, value] of Object.entries(patch)) if (value === null) delete result[key]; else result[key] = mergePatch(result[key], value);
  return result as T;
}

function diffEntries(before: unknown, after: unknown, path = "", perField = false): SettingsChange[] {
  const filled = (value: unknown) => perField && isObject(value) && Object.keys(value).length > 0;
  if ((isObject(before) && isObject(after)) || filled(before) || filled(after)) {
    const a = isObject(before) ? before : {}, b = isObject(after) ? after : {};
    return [...new Set([...Object.keys(a), ...Object.keys(b)])].flatMap((k) => diffEntries(a[k], b[k], path ? `${path}.${k}` : k, perField));
  }
  return JSON.stringify(before) === JSON.stringify(after) ? [] : [{ path, from: before ?? null, to: after ?? null }];
}

export const diffSettings = (before: unknown, after: unknown, path = ""): SettingsChange[] => diffEntries(before, after, path);
export const diffFields = (before: unknown, after: unknown): SettingsChange[] => diffEntries(before, after, "", true);

export function runnerTable(settings: Settings): [string, SettingsRunner][] {
  const table = new Map<string, SettingsRunner>([[BUILTIN_RUNNER, { type: BUILTIN_RUNNER }]]);
  for (const [name, runner] of Object.entries(settings.worker?.runners ?? {})) table.set(name, runner);
  return [...table];
}

export function runnerName(name: string, settings: Settings): string {
  const row = runnerTable(settings).find(([key]) => key === name);
  return !row ? W.workModels : row[1].model ? modelLabel(row[1].model, settings, []) : W.ownModel;
}

export const defaultRunner = (settings: Settings) => settings.worker?.default_runner || BUILTIN_RUNNER;

// New work that names an outside coding app starts on the engine instead (goals::node_tools::for_new_work).
const OUTSIDE_APPS: readonly string[] = ["claude", "codex", "cursor", "antigravity"];
export const WORK_KINDS = ["code", "research", "docs", "device"] as const;
export const startsOn = (runner: string) => (OUTSIDE_APPS.includes(runner) ? BUILTIN_RUNNER : runner);
export const workKinds = (settings: Settings) => WORK_KINDS.map((kind) => [kind, startsOn(defaultRunner(settings))] as const);
export const runnerOn = (runner: SettingsRunner | undefined) => runner?.on !== false;

export type DeviceRole = "work" | "files" | "person";
export interface DeviceRow { readonly name: string; readonly device: SettingsDevice; readonly role: DeviceRole; readonly connected: boolean | null; readonly running: number; readonly tools: readonly MachineTool[]; }

export const hasReport = (node: RecordNode) => node.joined && node.reported;

export function devicesOf(settings: Settings, machines: NodesView | undefined): DeviceRow[] {
  const listed = settings.devices?.nodes ?? {}, read = machines?.nodes ?? [], at = machines?.at ?? 0;
  const seen = (name: string): Pick<DeviceRow, "connected" | "running" | "tools"> => {
    const m = read.find((e) => e.name === name && hasReport(e));
    return m ? { connected: m.seenAt !== null && at - m.seenAt <= CONNECTED_WITHIN, running: m.running, tools: m.tools } : { connected: null, running: 0, tools: [] };
  };
  const work = read.filter(hasReport).map((m) => m.name).filter((n) => (listed[n]?.role ?? "work") === "work").map((name): DeviceRow => ({ name, device: listed[name] ?? {}, role: "work", ...seen(name) }));
  const rest = Object.entries(listed).filter(([, d]) => d.role === "files" || d.role === "person").map(([name, d]): DeviceRow => ({ name, device: d, role: d.role === "person" ? "person" : "files", ...seen(name) }));
  return [...work, ...rest];
}

export const connectionWord = (row: DeviceRow) => (row.connected === null ? "" : row.connected ? W.connected : W.offline);
const toolProof = (tool: MachineTool) => W.toolFailed(tool.name, tool.failure ? W.failureWord[tool.failure.kind] : W.toolState[tool.state]);
export const nodeLine = (row: DeviceRow) => [connectionWord(row), ...row.tools.filter((r) => r.state === "failing").map(toolProof)].filter(Boolean).join(SEP);
const contactAge = (seenAt: number, now: number) => ago(Math.max(0, now - seenAt));
export const lastSeen = (node: RecordNode, now: number) => (node.seenAt === null ? null : SETTINGS_WORD.lastSeen(contactAge(node.seenAt, now)));
export const nodeStatus = (row: DeviceRow | undefined, node: RecordNode, now: number) => [(row && nodeLine(row)) || W.nodeWaiting, lastSeen(node, now)].filter(Boolean).join(SEP);
/** A node's facts arrive together in its first report. */
export const hasFacts = (node: RecordNode) => node.os !== null;
/** When a node that is not connected now was last measured. The contact time belongs to the capacity report; without one, the other facts can be newer than it says. */
export const lastValue = (row: DeviceRow | undefined, node: RecordNode, now: number) => (row?.connected || !hasFacts(node) ? null : node.seenAt === null ? SETTINGS_WORD.lastValueUndated : SETTINGS_WORD.lastValue(contactAge(node.seenAt, now)));
export const toolAccess = (node: RecordNode) => (node.tools.length ? node.tools.map(toolProof).join(SEP) : W.toolMissing);
export const gib = (mib: number) => Number((mib / 1024).toFixed(1));
/** Rounded down, so that too little space never reads as the 16 GB that would be enough. */
export const freeGib = (mib: number) => Math.floor((mib / 1024) * 10) / 10;
// The core's WORKSPACE_MIB: a node with less free space gets no work. A failed measurement arrives as zero.
const WORKSPACE_MIB = 16 * 1024;
export const lacksSpace = (live: NonNullable<RecordNode["live"]>) => live.disk_mib !== undefined && live.disk_mib < WORKSPACE_MIB;
export const joinCommand = (origin: string, invite: NodeInvite) => `lina-node join ${origin} ${invite.code}`;
export const nodeMeasure = (node: RecordNode) => [node.os && W.osWord[node.os], node.arch, node.cpus !== null && W.cpuCount(node.cpus), node.memory !== null && W.memoryGb(Math.round(node.memory / 1024)), W.gpuCount(node.gpus.length)].filter(Boolean).join(SEP);

function signInOutcome({ signIn, signInChecked, signingIn, signInRequest }: MachineTool) {
  if (signingIn) return signInRequest ? W.loginRequested : null;
  switch (signIn) {
    case "signed_in": return signInChecked === true ? W.loggedIn : W.loginUnverified;
    case "unverified": return W.loginUnverified;
    case "signed_out": return W.signedOut;
    case "check_failed": return W.loginCheckFailed;
    case "cancelled": return W.loginCancelled;
    case "failed": return W.loginFailed;
    case "expired": return W.loginExpired;
    default: return null;
  }
}

export const machineToolLine = (tool: MachineTool, now: number) => {
  const { state, failure } = tool;
  const health = tool.missing ? W.toolMissing : failure ? [W.failureWord[failure.kind], ago(Math.max(0, now - failure.since))].join(SEP) : W.toolState[state];
  const outcome = signInOutcome(tool);
  return outcome ? [health, outcome].join(SEP) : health;
};
export const capField = (role: DeviceRole): "cap" | "named_cap" => (role === "work" ? "cap" : "named_cap");
export const capOf = (row: DeviceRow) => (row.role === "work" ? row.device.cap : (row.device.named_cap ?? row.device.cap)) ?? CAP_MIN;

const isEffort = (word: string): word is Effort => Object.hasOwn(W.effortWord, word);
export const EFFORTS = levels.filter(isEffort);
const canonical = (word: string | undefined) => word === "off" ? "none" : word ?? null;
export interface ModelRef { readonly provider: string; readonly id: string; readonly effort: string | null; }

export function parseModel(value: string | undefined | null, settings: Settings): ModelRef | null {
  if (!value) return null;
  const alias = Object.entries(settings.worker?.models?.aliases ?? {}).find(([n]) => n.toLowerCase() === value.trim().toLowerCase())?.[1];
  if (alias) return alias.provider && alias.id ? { provider: alias.provider, id: alias.id, effort: canonical(alias.thinking) } : null;
  const trimmed = value.trim(), slash = trimmed.indexOf("/");
  if (slash <= 0) return null;
  const colon = trimmed.lastIndexOf(":");
  const suffix = colon > slash ? canonical(trimmed.slice(colon + 1)) : null;
  const effort = suffix && isEffort(suffix) ? suffix : null;
  const id = trimmed.slice(slash + 1, effort ? colon : undefined);
  return id ? { provider: trimmed.slice(0, slash), id, effort } : null;
}

export const modelValue = (model: Pick<SettingsModel, "provider" | "id">, effort: string | null) => `${model.provider}/${model.id}${effort ? `:${effort}` : ""}`;
export const findModel = (ref: ModelRef | null, models: readonly SettingsModel[]) => (ref ? models.find((m) => m.provider === ref.provider && m.id === ref.id) : undefined);
export const modelName = (model: SettingsModel) => model.id;
export const modelLabel = (value: string | undefined | null, settings: Settings, models: readonly SettingsModel[]) => {
  if (!value) return W.defaultValue;
  const ref = parseModel(value, settings), model = findModel(ref, models);
  return model ? model.id : (ref?.id ?? value);
};

export function warningLines(view: SettingsModels, settings: Settings): string[] {
  const checks = [...view.runners, ...view.modes, view.fallback];
  const values = [...new Set(checks.flatMap((c) => [c.model, c.fallback]).filter((v): v is string => Boolean(v)))].sort((a, b) => b.length - a.length);
  const runnerOf = new Map(view.runners.flatMap((c) => (c.warning ? [[c.warning, c.name] as const] : [])));
  const named = (line: string) => { const r = runnerOf.get(line); return r && line.startsWith(r) ? `${runnerName(r, settings)}${line.slice(r.length)}` : line; };
  return view.warnings.map((line) => values.reduce((text, v) => text.split(v).join(modelLabel(v, settings, view.models)), named(line)));
}

export const effortOf = (value: string | undefined | null, settings: Settings) => parseModel(value, settings)?.effort ?? null;
export const effortWord = (effort: string) => isEffort(effort) ? W.effortWord[effort] : effort;
export const agentLine = (agent: Pick<AgentCard, "model" | "reasoning_effort">, settings: Settings, models: readonly SettingsModel[]) =>
  !agent.model ? SETTINGS_WORD.noModel : [modelLabel(agent.model, settings, models), agent.reasoning_effort ? effortWord(agent.reasoning_effort) : ""].filter(Boolean).join(SEP);
export interface AppliedModel { readonly use: "talk" | "goal"; readonly value: string; readonly source: "agent" | "uses" | null; }
// The core serves no agent without a model, so a goal choice gives it nothing to run on (docs/core/model-uses.md).
export function appliedModels(agent: Pick<AgentCard, "model" | "reasoning_effort">, uses: ModelUsesView["uses"] | undefined, settings: Settings, models: readonly SettingsModel[]): AppliedModel[] {
  const own = agentLine(agent, settings, models), goal = uses?.goal;
  if (!agent.model) return (["talk", "goal"] as const).map((use) => ({ use, value: own, source: null }));
  return [{ use: "talk", value: own, source: "agent" }, goal ? { use: "goal", value: agentLine(goal, settings, models), source: "uses" } : { use: "goal", value: own, source: "agent" }];
}
export const pickModel = (model: SettingsModel) => modelValue(model, null);

export function quotaWord(model: SettingsModel, now: number, until: (seconds: number) => string, stale = false): { text: string; tone: "" | "is-red" | "is-grey" } {
  if (stale || (model.state !== "out_of_quota" && model.state !== "no_account" && (model.state !== "ok" || model.left === null))) {
    return { text: model.state === "out_of_quota" && !stale ? W.usedUp : W.quotaUnknown, tone: "is-grey" };
  }
  if (model.state === "out_of_quota") return { text: W.usedUp, tone: "is-red" };
  if (model.state === "no_account") return { text: W.noAccount, tone: "is-grey" };
  return { text: W.quotaLeft(model.left!, model.resetAt === null ? null : until(model.resetAt - now)), tone: "" };
}

export function modelGroups(models: readonly SettingsModel[]): { service: string; name: string; models: SettingsModel[] }[] {
  const groups = new Map<string, SettingsModel[]>();
  for (const m of models) groups.set(m.provider, [...(groups.get(m.provider) ?? []), m]);
  return [...groups].map(([service, list]) => ({ service, name: serviceName(service), models: list }));
}

export const rulesOf = (settings: Settings) => settings.worker?.routing ?? [];

export function ruleLabel(rule: SettingsRule): string {
  const labels = rule.when?.runner_label ? [rule.when.runner_label] : (rule.when?.labels_any ?? []), sizes = rule.when?.size ?? [];
  return [labels.length ? labels.join(", ") : rule.name, sizes.length ? sizes.join("/") : null].filter(Boolean).join(SEP);
}

export function newRuleName(label: string, rules: readonly SettingsRule[]): string {
  const taken = new Set(rules.map((r) => r.name));
  if (RULE_NAME.test(label) && !taken.has(label)) return label;
  let i = rules.length + 1;
  while (taken.has(`rule-${i}`)) i += 1;
  return `rule-${i}`;
}

export const newRule = (label: string, size: RuleSize | null, runner: string, rules: readonly SettingsRule[]): SettingsRule =>
  ({ name: newRuleName(label, rules), when: { labels_any: [label], ...(size ? { size: [size] } : {}) }, runner });

const onOff = (on: unknown) => (on === false ? W.turnedOff : W.turnedOn);
const isEntry = (parts: readonly string[]) =>
  (parts.length === 3 && ((parts[0] === "devices" && parts[1] === "nodes") || (parts[0] === "worker" && parts[1] === "runners"))) ||
  (parts.length === 4 && parts[0] === "worker" && parts[1] === "models" && parts[2] === "aliases");

function ruleWords(from: unknown, to: unknown, settings: Settings): string[] {
  const before = Array.isArray(from) ? (from as SettingsRule[]) : [], after = Array.isArray(to) ? (to as SettingsRule[]) : [];
  const was = new Map(before.map((r) => [r.name, r])), is = new Set(after.map((r) => r.name));
  const words = [
    ...after.filter((r) => !was.has(r.name)).map((r) => W.added(W.rule(ruleLabel(r)))),
    ...before.filter((r) => !is.has(r.name)).map((r) => W.remove(W.rule(ruleLabel(r)))),
    ...after.filter((r) => was.has(r.name) && JSON.stringify(was.get(r.name)) !== JSON.stringify(r)).map((r) => W.ruleTo(ruleLabel(r), runnerName(r.runner, settings))),
  ];
  const kept = (rules: SettingsRule[], other: Set<string>) => rules.map((r) => r.name).filter((n) => other.has(n));
  if (!words.length && kept(before, is).join("\n") !== kept(after, new Set(was.keys())).join("\n")) words.push(W.ruleOrder);
  return words;
}

function changeWords(change: SettingsChange, settings: Settings, models: readonly SettingsModel[]): string[] {
  const parts = change.path.split("."), to = change.to;
  const model = (v: unknown) => (typeof v === "string" ? modelLabel(v, settings, models) : W.followDefault);
  const num = (v: unknown) => (typeof v === "number" ? v : W.defaultValue);
  if (isEntry(parts)) {
    const name = parts.at(-1) ?? change.path;
    const thing = parts[2] === "aliases" ? W.alias(name) : parts[1] === "runners" ? runnerName(name, settings) : name;
    return [to === null ? W.remove(thing) : change.from === null ? W.added(thing) : thing];
  }
  if (change.path === "worker.routing") return ruleWords(change.from, to, settings);
  if (change.path === "worker.default_runner") return [`${W.defaultRunner} ${typeof to === "string" ? runnerName(to, settings) : W.defaultValue}`];
  if (change.path === "worker.models.fallback") return [`${W.fallbackModel} ${model(to)}`];
  if (parts[0] === "worker" && parts[1] === "models" && parts[2] === "defaults" && parts[3]) return [`${W.modeDefault(parts[3])} ${W.model} ${model(to)}`];
  if (parts[0] === "worker" && parts[1] === "models" && parts[2] === "aliases" && parts[3]) return [W.alias(parts[3])];
  const runnerMap: Record<string, (n: string) => string> = {
    on: (n) => `${n} ${onOff(to)}`, model: (n) => `${n} ${W.model} ${model(to)}`, fallback_model: (n) => `${n} ${W.fallbackModel} ${model(to)}`,
    access: (n) => `${n} ${W.access} ${typeof to === "string" && Object.hasOwn(W.accessWord, to) ? W.accessWord[to] : W.defaultValue}`, argv: (n) => `${n} ${W.command}`,
  };
  const deviceMap: Record<string, (n: string) => string> = {
    off: (n) => `${n} ${onOff(to !== true)}`, cap: (n) => `${n} ${W.concurrency} ${num(to)}`, named_cap: (n) => `${n} ${W.concurrency} ${num(to)}`,
    no_repo: (n) => `${n} ${W.repoWork} ${onOff(to !== true)}`, fast: (n) => `${n} ${W.fastMachine} ${onOff(to === true)}`,
  };
  if (parts[0] === "worker" && parts[1] === "runners" && parts[2]) return [runnerMap[parts[3]]?.(runnerName(parts[2], settings)) ?? `${runnerName(parts[2], settings)} ${parts.slice(3).join(".")}`];
  if (parts[0] === "devices" && parts[1] === "nodes" && parts[2]) return [deviceMap[parts[3]]?.(parts[2]) ?? `${parts[2]} ${parts.slice(3).join(".")}`];
  const { label, to: after } = changeValue(change, settings, models);
  return [[label, after].filter(Boolean).join(" ")];
}

export interface ChangedValue { readonly label: string; readonly from: string; readonly to: string; }

// Only old history lines still name these, so their words stay here.
const QUIET = { title: "방해 금지", start: "시작", end: "종료" };

function changeValue(change: SettingsChange, settings: Settings, models: readonly SettingsModel[]): ChangedValue {
  const parts = change.path.split("."), field = parts.at(-1) ?? change.path;
  const both = (label: string, word: (value: unknown) => string): ChangedValue => ({ label, from: word(change.from), to: word(change.to) });
  const model = (none: string) => (v: unknown) => (typeof v === "string" ? modelLabel(v, settings, models) : none);
  const effort = (none: string) => (v: unknown) => (typeof v === "string" ? effortWord(v) : none);
  const flag = (onWhenAbsent: boolean, reversed = false) => (v: unknown) => ((typeof v === "boolean" ? v !== reversed : onWhenAbsent) ? W.switchOn : W.switchOff);
  const plainWord = (none: string) => (v: unknown) => (typeof v === "string" || typeof v === "number" ? String(v) : none);
  const moment = (v: unknown) => (typeof v === "string" ? dateClock(Date.parse(v) / 1000) : W.empty);
  if (isEntry(parts)) {
    const thing = parts[2] === "aliases" ? W.alias(field) : parts[1] === "runners" ? runnerName(field, settings) : field;
    return { label: change.to === null ? W.remove(thing) : change.from === null ? W.added(thing) : thing, from: "", to: "" };
  }
  if (change.path === "worker.default_runner") return both(W.defaultRunner, (v) => runnerName(typeof v === "string" ? v : BUILTIN_RUNNER, settings));
  if (change.path === "worker.models.fallback") return both(W.fallbackModel, model(W.empty));
  if (parts[0] === "worker" && parts[1] === "models" && parts[2] === "defaults") return both(`${W.modeDefault(field)} ${W.model}`, model(W.defaultValue));
  if (parts[0] === "worker" && parts[1] === "runners" && parts.length === 4) {
    const name = runnerName(parts[2], settings);
    const access = (v: unknown) => (typeof v === "string" && Object.hasOwn(W.accessWord, v) ? W.accessWord[v] : W.defaultValue);
    if (field === "on") return both(name, flag(true));
    if (field === "model") return both(`${name} ${W.model}`, (v) => [model(W.ownModel)(v), typeof v === "string" && effortOf(v, settings) ? effortWord(effortOf(v, settings)!) : ""].filter(Boolean).join(SEP));
    if (field === "fallback_model") return both(`${name} ${W.fallbackModel}`, model(W.followDefault));
    if (field === "access") return both(`${name} ${W.access}`, access);
  }
  if (parts[0] === "devices" && parts[1] === "nodes" && parts.length === 4) {
    const name = parts[2];
    if (field === "off") return both(`${name} ${W.takesWork}`, flag(true, true));
    if (field === "cap" || field === "named_cap") return both(`${name} ${W.concurrency}`, plainWord(String(CAP_MIN)));
    if (field === "no_repo") return both(`${name} ${W.repoWork}`, flag(true, true));
    if (field === "fast") return both(`${name} ${W.fastMachine}`, flag(false));
  }
  if (parts[0] === "model_uses") {
    const goal = parts[1] === "goal", name = goal ? W.goal : [MODEL_USES.subagent, parts[2]].filter(Boolean).join(" "), none = goal ? MODEL_USES.agentDefault : MODEL_USES.parent;
    return field === "reasoning_effort" ? both(`${name} ${W.effort}`, effort(none)) : both(`${name} ${W.model}`, model(none));
  }
  if (change.path === "notifications.enabled") return both(W.bell, flag(true));
  if (parts[0] === "dnd") {
    const { title, start, end } = QUIET;
    if (field === "daily_start" || field === "daily_end") return both(`${title} ${field === "daily_start" ? start : end}`, plainWord(W.empty));
    if (field === "zone") return both(`${title} ${W.timezone}`, plainWord(W.empty));
    return field === "enabled" ? both(title, flag(false)) : both(`${title} ${end}`, moment);
  }
  return both(change.path, (v) => (v === null ? W.empty : JSON.stringify(v)));
}

export function changedValues(changes: readonly SettingsChange[], settings: Settings, models: readonly SettingsModel[]): ChangedValue[] {
  return valuesOf(entriesOf(changes, settings), settings, models);
}

/** What undoing the latest change does. It is reversed only after its lines are joined: whether an entry was added or removed shows in the settings it led to. */
export function undoValues(changes: readonly SettingsChange[], settings: Settings, models: readonly SettingsModel[]): ChangedValue[] {
  return valuesOf(entriesOf(changes, settings).map(({ path, from, to }) => ({ path, from: to, to: from })), settings, models);
}

const valuesOf = (changes: readonly SettingsChange[], settings: Settings, models: readonly SettingsModel[]) =>
  changes.flatMap((change) => change.path === "worker.routing"
    ? ruleWords(change.from, change.to, settings).map((label) => ({ label, from: "", to: "" }))
    : [changeValue(change, settings, models)]);

const entryOf = (path: string) => {
  const parts = path.split("."), size = [3, 4].find((n) => isEntry(parts.slice(0, n)));
  // A name may hold a dot, which the core's joined path does not mark: such a line stays as it was recorded.
  return size && parts.length <= size + 1 ? parts.slice(0, size).join(".") : undefined;
};
// A joined device and the built-in runner exist without an entry, so only a field that defines the entry makes it one.
const DEFINES = ["host", "role", "type", "provider"];

/** The core records one line per field. The lines of one entry become one when together they added or removed all of it. */
function entriesOf(changes: readonly SettingsChange[], settings: Settings): SettingsChange[] {
  const lines = changes.flatMap((c) => diffEntries(c.from, c.to, c.path, true)), joined = new Set<string>();
  return lines.flatMap((line) => {
    const entry = entryOf(line.path);
    if (!entry) return [line];
    const group = lines.filter((each) => entryOf(each.path) === entry);
    const now = entry.split(".").reduce<unknown>((at, key) => (isObject(at) ? at[key] : undefined), settings);
    const whole = changes.some((c) => entry === c.path || entry.startsWith(`${c.path}.`));
    const defined = entry !== `worker.runners.${BUILTIN_RUNNER}` && group.some((each) => DEFINES.includes(each.path.slice(entry.length + 1)));
    const removed = defined && group.every((each) => each.to === null) && (whole || now === undefined);
    const added = defined && group.every((each) => each.from === null) && (whole || (now !== undefined && diffEntries(undefined, now, entry, true).every((field) => group.some((each) => each.path === field.path))));
    // An entry without fields is recorded as a value of its own, which its first field replaces. The built-in runner's type only comes along with a choice.
    if (!added && !removed) return group.length > 1 && (line.path === entry || line.path === `worker.runners.${BUILTIN_RUNNER}.type`) ? [] : [line];
    if (joined.has(entry)) return [];
    joined.add(entry);
    return [{ path: entry, from: removed ? {} : null, to: removed ? null : {} }];
  });
}

export function changesLine(line: SettingsAuditLine, settings: Settings, models: readonly SettingsModel[]): string {
  const words = entriesOf(line.changes, settings).flatMap((c) => changeWords(c, settings, models));
  return !words.length ? W.noChange : words.length > 1 ? `${words[0]} ${W.more(words.length - 1)}` : words[0];
}

export const historyLine = (line: SettingsAuditLine, settings: Settings, models: readonly SettingsModel[]): { title: string; sub: string; at: string; place: string } => {
  const at = dateClock(line.at), place = [line.by && (W.byKind[line.by.kind] ?? line.by.kind), line.by?.device !== "local" && line.by?.device].filter(Boolean).join(SEP);
  return { title: changesLine(line, settings, models), at, place, sub: [at, place].filter(Boolean).join(SEP) };
};
