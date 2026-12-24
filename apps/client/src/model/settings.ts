import levels from "../../../../contracts/models/efforts.json" with { type: "json" };
import type { Effort } from "../api/client";
import type { AgentCard, MachineTool, NodeInvite, NodesView, RecordNode, Settings, SettingsAuditLine, SettingsChange, SettingsDevice, SettingsModel, SettingsModels, SettingsRule, SettingsRunner } from "../api/client";
import { ago, dateClock } from "../time";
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

/** The same value with its keys in one order: the core's store does not keep the order it was sent. */
const ordered = (value: unknown): unknown => Array.isArray(value) ? value.map(ordered)
  : isObject(value) ? Object.fromEntries(Object.keys(value).sort().map((key) => [key, ordered(value[key])])) : value;

function diffEntries(before: unknown, after: unknown, path = "", wholeAt?: (path: string, from: unknown, to: unknown) => boolean): SettingsChange[] {
  const whole = wholeAt?.(path, before, after) ?? false;
  if (!whole && ((isObject(before) && isObject(after)) || (wholeAt && (isObject(before) || isObject(after))))) {
    const a = isObject(before) ? before : {}, b = isObject(after) ? after : {};
    return [...new Set([...Object.keys(a), ...Object.keys(b)])].flatMap((k) => diffEntries(a[k], b[k], path ? `${path}.${k}` : k, wholeAt));
  }
  return JSON.stringify(ordered(before)) === JSON.stringify(ordered(after)) ? [] : [{ path, from: before ?? null, to: after ?? null }];
}

export const diffSettings = (before: unknown, after: unknown, path = ""): SettingsChange[] => diffEntries(before, after, path);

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
export const nodeLine = (row: DeviceRow) => [connectionWord(row), ...row.tools.filter((r) => r.state === "failing").map((r) => W.toolFailed(r.name, r.failure ? W.failureWord[r.failure.kind] : W.toolState.failing))].filter(Boolean).join(SEP);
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
  !agent.model ? W.empty : [modelLabel(agent.model, settings, models), agent.reasoning_effort ? effortWord(agent.reasoning_effort) : ""].filter(Boolean).join(SEP);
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
  return [change.path];
}

export function changesLine(line: SettingsAuditLine, settings: Settings, models: readonly SettingsModel[]): string {
  const words = line.changes.flatMap((c) => diffEntries(c.from, c.to, c.path, (p, f, t) => isEntry(p.split(".")) && (!isObject(f) || !isObject(t)))).flatMap((c) => changeWords(c, settings, models));
  return !words.length ? W.noChange : words.length > 1 ? `${words[0]} ${W.more(words.length - 1)}` : words[0];
}

export const historyLine = (line: SettingsAuditLine, settings: Settings, models: readonly SettingsModel[]): { title: string; sub: string } => ({
  title: changesLine(line, settings, models),
  sub: [dateClock(line.at), line.by && (W.byKind[line.by.kind] ?? line.by.kind), line.by?.device !== "local" && line.by?.device].filter(Boolean).join(SEP),
});
