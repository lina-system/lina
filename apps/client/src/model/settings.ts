import levels from "../../../../contracts/models/efforts.json" with { type: "json" };
import type { Effort } from "../api/client";
import type { MachineTool, NodeInvite, NodesView, RecordNode, Settings, SettingsAuditLine, SettingsChange, SettingsDevice, SettingsModel, SettingsModelCheck, SettingsModels, SettingsPatch, SettingsRule, SettingsRunner } from "../api/client";
import { ago, dateClock } from "../time";
import { SETTINGS_WORD as S } from "../settings-words";
import { READING_WORD, serviceName, SEP, W } from "../words";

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

const TOOLS: Readonly<Record<string, string>> = { [BUILTIN_RUNNER]: W.wordmark, claude: "Claude Code", codex: "Codex", cursor: "Cursor", antigravity: "Antigravity" };
/** What the core says a runner runs: its type, or for a command the program. Only a runner without either is told by its key. */
const toolOf = (key: string, { type, argv }: SettingsRunner) => [type, argv?.[0]?.split("/").at(-1), key].flatMap((word) => (word && Object.hasOwn(TOOLS, word) ? [TOOLS[word]] : []))[0];

/** A runner goes by its tool, never by its model. A key is free text, so a name that is taken gets the runner's own key behind it. */
export function runnerName(name: string, settings: Settings): string {
  const table = new Map<string, SettingsRunner>([...runnerTable(settings), ...(settings.worker?.runners?.[name] || name === BUILTIN_RUNNER ? [] : [[name, {}] as const])]);
  const tools = new Map([...table].map(([key, runner]) => [key, toolOf(key, runner)])), used = new Set([...tools].flatMap(([key, tool]) => (tool ? [] : [key])));
  for (const [key, tool] of tools) {
    if (!tool) continue;
    let own = [...tools.values()].filter((each) => each === tool).length > 1 ? `${tool}${SEP}${key}` : tool;
    while (used.has(own)) own += `${SEP}${key}`;
    if (key === name) return own;
    used.add(own);
  }
  return name;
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
export const failureWords = (row: DeviceRow) => row.tools.filter((r) => r.state === "failing").map((r) => W.toolFailed(r.name, r.failure ? W.failureWord[r.failure.kind] : W.toolState.failing));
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

export interface SettingsWarning { readonly runner?: string; readonly title: string; readonly detail?: string; }
const STOPPED: Partial<Record<NonNullable<SettingsModelCheck["state"]>, string>> = { out_of_quota: READING_WORD.account_limit, off: W.switchOff, no_account: W.noAccount };

/** The checks that failed, worded from their fields: the core's own sentence names models. */
export function settingsWarnings(view: SettingsModels, settings: Settings): SettingsWarning[] {
  // The core names a fallback without checking it for the row, so its state is looked up here. Unknown makes no claim.
  const stateOf = (value: string) => {
    if (value === view.fallback.model) return view.fallback.state;
    const ref = parseModel(value, settings);
    return ref ? (findModel(ref, view.models)?.state ?? "off") : "unknown";
  };
  const stopped = ({ state }: SettingsModelCheck) => (state && STOPPED[state]) ?? "";
  const line = (name: string, check: SettingsModelCheck): SettingsWarning => {
    const next = check.fallback === null ? "off" : stateOf(check.fallback);
    return { title: `${name} ${stopped(check)}`, detail: next && STOPPED[next] ? S.noReplacement : undefined };
  };
  return [
    ...view.runners.filter((c) => !c.usable).map((c) => ({ runner: c.name, ...line(runnerName(c.name, settings), c) })),
    ...view.modes.filter((c) => !c.usable).map((c) => line(c.mode, c)),
    ...(view.fallback.usable ? [] : [{ title: S.replacementUnusable, detail: stopped(view.fallback) }]),
  ];
}

export const effortOf = (value: string | undefined | null, settings: Settings) => parseModel(value, settings)?.effort ?? null;
export const effortWord = (effort: string) => isEffort(effort) ? W.effortWord[effort] : effort;
/** A runner's thinking level stands at the end of its model's value, so the model saved by then goes along unchanged. */
export function withEffort(settings: Settings, runner: string, effort: string): SettingsPatch {
  const model = parseModel(settings.worker?.runners?.[runner]?.model, settings);
  return model ? { worker: { runners: { [runner]: { model: modelValue(model, effort) } } } } : {};
}

export function quotaWord(model: SettingsModel, now: number, until: (seconds: number) => string, stale = false): { text: string; tone: "" | "is-red" | "is-grey" } {
  if (stale || (model.state !== "out_of_quota" && model.state !== "no_account" && (model.state !== "ok" || model.left === null))) {
    return { text: model.state === "out_of_quota" && !stale ? W.usedUp : W.quotaUnknown, tone: "is-grey" };
  }
  if (model.state === "out_of_quota") return { text: W.usedUp, tone: "is-red" };
  if (model.state === "no_account") return { text: W.noAccount, tone: "is-grey" };
  return { text: W.quotaLeft(model.left!, model.resetAt === null ? null : until(model.resetAt - now)), tone: "" };
}

export interface ServiceQuota { readonly service: string; readonly name: string; readonly limit: SettingsModel | null; readonly several: boolean; readonly noAccount: boolean; }
/** One line per service. The core reports a limit per model, and models with the same figures may share one, so only different figures count as several. */
export function serviceQuotas(models: readonly SettingsModel[]): ServiceQuota[] {
  const amount = (model: SettingsModel) => (model.state === "out_of_quota" ? 0 : model.left!), reset = (model: SettingsModel) => model.resetAt ?? Infinity;
  return [...new Set(models.map((model) => model.provider))].map((service) => {
    const own = models.filter((model) => model.provider === service), limits = own.filter((model) => model.state === "out_of_quota" || (model.state === "ok" && model.left !== null));
    // Of equal amounts the earliest known reset counts, as in the core's own choice among accounts.
    const [limit = null] = [...limits].sort((a, b) => amount(a) - amount(b) || Number(reset(a) > reset(b)) - Number(reset(a) < reset(b)));
    return { service, name: serviceName(service), limit, several: new Set(limits.map((model) => `${amount(model)}/${model.resetAt}`)).size > 1, noAccount: own.every((model) => model.state === "no_account") };
  });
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

function changeWords(change: SettingsChange, settings: Settings): string[] {
  const parts = change.path.split("."), to = change.to;
  const num = (v: unknown) => (typeof v === "number" ? v : W.defaultValue);
  if (isEntry(parts)) {
    const name = parts.at(-1) ?? change.path;
    const thing = parts[2] === "aliases" ? W.alias(name) : parts[1] === "runners" ? runnerName(name, settings) : name;
    return [to === null ? W.remove(thing) : change.from === null ? W.added(thing) : thing];
  }
  if (change.path === "worker.routing") return ruleWords(change.from, to, settings);
  if (change.path === "worker.default_runner") return [`${W.defaultRunner} ${typeof to === "string" ? runnerName(to, settings) : W.defaultValue}`];
  if (parts[0] === "worker" && parts[1] === "models" && parts[2] === "aliases" && parts[3]) return [W.alias(parts[3])];
  const runnerMap: Record<string, (n: string) => string> = {
    on: (n) => `${n} ${onOff(to)}`,
    access: (n) => `${n} ${W.access} ${typeof to === "string" && Object.hasOwn(W.accessWord, to) ? W.accessWord[to] : W.defaultValue}`, argv: (n) => `${n} ${W.command}`,
  };
  const deviceMap: Record<string, (n: string) => string> = {
    off: (n) => `${n} ${onOff(to !== true)}`, cap: (n) => `${n} ${W.concurrency} ${num(to)}`, named_cap: (n) => `${n} ${W.concurrency} ${num(to)}`,
    no_repo: (n) => `${n} ${W.repoWork} ${onOff(to !== true)}`, fast: (n) => `${n} ${W.fastMachine} ${onOff(to === true)}`,
  };
  if (parts[0] === "worker" && parts[1] === "runners" && parts[2] && !(parts.length === 4 && MODEL_FIELDS.includes(parts[3]))) return [runnerMap[parts[3]]?.(runnerName(parts[2], settings)) ?? `${runnerName(parts[2], settings)} ${parts.slice(3).join(".")}`];
  if (parts[0] === "devices" && parts[1] === "nodes" && parts[2]) return [deviceMap[parts[3]]?.(parts[2]) ?? `${parts[2]} ${parts.slice(3).join(".")}`];
  const { label, to: after } = changeValue(change, settings);
  return [[label, after].filter(Boolean).join(" ")];
}

export interface ChangedValue { readonly label: string; readonly from: string; readonly to: string; }

// Only old history lines still name these, so their words stay here.
const QUIET = { title: "방해 금지", start: "시작", end: "종료" };
const MODEL_FIELDS = ["model", "fallback_model"];
const MODEL_USES = { subagent: "하위 에이전트", agentDefault: "담당 기본값", parent: "상위 작업 따름" };

function changeValue(change: SettingsChange, settings: Settings): ChangedValue {
  const parts = change.path.split("."), field = parts.at(-1) ?? change.path;
  const both = (label: string, word: (value: unknown) => string): ChangedValue => ({ label, from: word(change.from), to: word(change.to) });
  const modelChanged = (what: string): ChangedValue => ({ label: `${what} ${S.changed}`, from: "", to: "" });
  const effort = (none: string) => (v: unknown) => (typeof v === "string" ? effortWord(v) : none);
  const flag = (onWhenAbsent: boolean, reversed = false) => (v: unknown) => ((typeof v === "boolean" ? v !== reversed : onWhenAbsent) ? W.switchOn : W.switchOff);
  const plainWord = (none: string) => (v: unknown) => (typeof v === "string" || typeof v === "number" ? String(v) : none);
  const moment = (v: unknown) => (typeof v === "string" ? dateClock(Date.parse(v) / 1000) : W.empty);
  if (isEntry(parts)) {
    const thing = parts[2] === "aliases" ? W.alias(field) : parts[1] === "runners" ? runnerName(field, settings) : field;
    return { label: change.to === null ? W.remove(thing) : change.from === null ? W.added(thing) : thing, from: "", to: "" };
  }
  if (change.path === "worker.default_runner") return both(W.defaultRunner, (v) => runnerName(typeof v === "string" ? v : BUILTIN_RUNNER, settings));
  if (change.path === "worker.models.fallback") return modelChanged(W.fallbackModel);
  if (parts[0] === "worker" && parts[1] === "models" && parts[2] === "defaults") return modelChanged(`${W.modeDefault(field)} ${W.model}`);
  if (parts[0] === "worker" && parts[1] === "runners" && parts.length === 4) {
    const name = runnerName(parts[2], settings);
    const access = (v: unknown) => (typeof v === "string" && Object.hasOwn(W.accessWord, v) ? W.accessWord[v] : W.defaultValue);
    if (field === "on") return both(name, flag(true));
    const [was, is] = [change.from, change.to].map((v) => parseModel(typeof v === "string" ? v : null, settings));
    if (field === "model" && was && is && was.provider === is.provider && was.id === is.id) return { label: `${name} ${W.effort}`, from: was.effort ? effortWord(was.effort) : W.defaultValue, to: is.effort ? effortWord(is.effort) : W.defaultValue };
    if (field === "model") return modelChanged(`${name} ${W.model}`);
    if (field === "fallback_model") return modelChanged(`${name} ${W.fallbackModel}`);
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
    return field === "reasoning_effort" ? both(`${name} ${W.effort}`, effort(none)) : modelChanged(`${name} ${W.model}`);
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

export function changedValues(changes: readonly SettingsChange[], settings: Settings): ChangedValue[] {
  return valuesOf(entriesOf(changes, settings), settings);
}

/** What undoing the latest change does. It is reversed only after its lines are joined: whether an entry was added or removed shows in the settings it led to. */
export function undoValues(changes: readonly SettingsChange[], settings: Settings): ChangedValue[] {
  return valuesOf(entriesOf(changes, settings).map(({ path, from, to }) => ({ path, from: to, to: from })), settings);
}

const valuesOf = (changes: readonly SettingsChange[], settings: Settings) =>
  changes.flatMap((change) => change.path === "worker.routing"
    ? ruleWords(change.from, change.to, settings).map((label) => ({ label, from: "", to: "" }))
    : [changeValue(change, settings)]);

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

export function changesLine(line: SettingsAuditLine, settings: Settings): string {
  const words = entriesOf(line.changes, settings).flatMap((c) => changeWords(c, settings));
  return !words.length ? W.noChange : words.length > 1 ? `${words[0]} ${W.more(words.length - 1)}` : words[0];
}

export const historyLine = (line: SettingsAuditLine, settings: Settings): { title: string; sub: string; at: string; place: string } => {
  const at = dateClock(line.at), place = [line.by && (W.byKind[line.by.kind] ?? line.by.kind), line.by?.device !== "local" && line.by?.device].filter(Boolean).join(SEP);
  return { title: changesLine(line, settings), at, place, sub: [at, place].filter(Boolean).join(SEP) };
};
