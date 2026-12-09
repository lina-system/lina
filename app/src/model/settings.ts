import type { AgentCard, MachineRunner, MachinesView, Settings, SettingsAuditLine, SettingsChange, SettingsDevice, SettingsModel, SettingsModels, SettingsRule, SettingsRunner } from "../api/client";
import { ago } from "../time";
import { serviceName, SEP, W } from "../words";

export const BUILTIN_RUNNER = "claude";

export const CAP_MIN = 1;
export const CAP_MAX = 16;
export const RULE_SIZES = ["S", "M", "L"] as const;
export type RuleSize = (typeof RULE_SIZES)[number];
export const ACCESS = ["read-only", "workspace-write", "full"] as const;

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function mergePatch<T>(target: T, patch: unknown): T {
  if (!isObject(patch)) return structuredClone(patch) as T;
  const result: Record<string, unknown> = isObject(target) ? { ...target } : {};
  for (const [key, value] of Object.entries(patch)) {
    if (value === null) delete result[key];
    else result[key] = mergePatch(result[key], value);
  }
  return result as T;
}

export function diffSettings(before: unknown, after: unknown, path = ""): SettingsChange[] {
  if (isObject(before) && isObject(after)) {
    const keys = [...new Set([...Object.keys(before), ...Object.keys(after)])];
    return keys.flatMap((key) => diffSettings(before[key], after[key], path ? `${path}.${key}` : key));
  }
  if (JSON.stringify(before) === JSON.stringify(after)) return [];
  return [{ path, from: before ?? null, to: after ?? null }];
}

export function runnerTable(settings: Settings): [string, SettingsRunner][] {
  const table = new Map<string, SettingsRunner>([[BUILTIN_RUNNER, { type: BUILTIN_RUNNER }]]);
  for (const [name, runner] of Object.entries(settings.worker?.runners ?? {})) table.set(name, runner);
  return [...table];
}

export function runnerName(name: string, settings: Settings): string {
  const row = runnerTable(settings).find(([key]) => key === name);
  if (!row) return W.workModels;
  return row[1].model ? modelLabel(row[1].model, settings, []) : W.ownModel;
}

export function defaultRunner(settings: Settings): string {
  return settings.worker?.default_runner || BUILTIN_RUNNER;
}

export function runnerOn(runner: SettingsRunner | undefined): boolean {
  return runner?.on !== false;
}

export type DeviceRole = "work" | "files" | "person";

const CONNECTED_WITHIN = 10 * 60;

export interface DeviceRow {
  readonly name: string;
  readonly device: SettingsDevice;
  readonly role: DeviceRole;

  readonly connected: boolean | null;

  readonly runners: readonly MachineRunner[];
}

export function devicesOf(settings: Settings, machines: MachinesView | undefined): DeviceRow[] {
  const listed = settings.devices?.workers ?? {};
  const read = machines?.machines ?? [];
  const at = machines?.at ?? 0;
  const seen = (name: string): Pick<DeviceRow, "connected" | "runners"> => {
    const machine = read.find((each) => each.name === name);
    if (!machine) return { connected: null, runners: [] };
    return { connected: machine.seenAt !== null && at - machine.seenAt <= CONNECTED_WITHIN, runners: machine.runners };
  };
  const joined = read.filter((machine) => machine.joined).map((machine) => machine.name);
  const work = joined.filter((name) => (listed[name]?.role ?? "work") === "work").map((name): DeviceRow => ({ name, device: listed[name] ?? {}, role: "work", ...seen(name) }));
  const rest = Object.entries(listed).filter(([, device]) => device.role === "files" || device.role === "person");
  return [...work, ...rest.map(([name, device]): DeviceRow => ({ name, device, role: device.role === "person" ? "person" : "files", ...seen(name) }))];
}

export function machineRunnerLine({ state, failure }: MachineRunner, now: number): string {
  if (!failure) return W.runnerState[state];
  return [W.failureWord[failure.kind], ago(Math.max(0, now - failure.since))].join(SEP);
}

export function capField(role: DeviceRole): "cap" | "named_cap" {
  return role === "work" ? "cap" : "named_cap";
}

export function capOf(row: DeviceRow): number {
  return (row.role === "work" ? row.device.cap : (row.device.named_cap ?? row.device.cap)) ?? CAP_MIN;
}

export interface ModelRef {
  readonly provider: string;
  readonly id: string;
  readonly effort: string | null;
}

export function parseModel(value: string | undefined | null, settings: Settings): ModelRef | null {
  if (!value) return null;
  const alias = Object.entries(settings.worker?.models?.aliases ?? {}).find(([name]) => name.toLowerCase() === value.trim().toLowerCase())?.[1];
  if (alias) return alias.provider && alias.id ? { provider: alias.provider, id: alias.id, effort: alias.thinking ?? null } : null;
  const slash = value.indexOf("/");
  if (slash <= 0) return null;
  const [id, effort] = value.slice(slash + 1).split(":");
  return id ? { provider: value.slice(0, slash), id, effort: effort || null } : null;
}

export function modelValue(model: Pick<SettingsModel, "provider" | "id">, effort: string | null): string {
  return `${model.provider}/${model.id}${effort ? `:${effort}` : ""}`;
}

export function findModel(ref: ModelRef | null, models: readonly SettingsModel[]): SettingsModel | undefined {
  return ref ? models.find((model) => model.provider === ref.provider && model.id === ref.id) : undefined;
}

export function modelName(model: SettingsModel): string {
  return model.id;
}

export function modelLabel(value: string | undefined | null, settings: Settings, models: readonly SettingsModel[]): string {
  if (!value) return W.defaultValue;
  const ref = parseModel(value, settings);
  const model = findModel(ref, models);
  return model ? modelName(model) : (ref?.id ?? value);
}

export function warningLines(view: SettingsModels, settings: Settings): string[] {
  const checks = [...view.runners, ...view.modes, view.fallback];
  const values = [...new Set(checks.flatMap((check) => [check.model, check.fallback]).filter((value): value is string => Boolean(value)))].sort((a, b) => b.length - a.length);

  const runnerOf = new Map(view.runners.flatMap((check) => (check.warning ? [[check.warning, check.name] as const] : [])));
  const named = (line: string) => {
    const runner = runnerOf.get(line);
    return runner && line.startsWith(runner) ? `${runnerName(runner, settings)}${line.slice(runner.length)}` : line;
  };
  return view.warnings.map((line) => values.reduce((text, value) => text.split(value).join(modelLabel(value, settings, view.models)), named(line)));
}

export function effortOf(value: string | undefined | null, settings: Settings): string | null {
  return parseModel(value, settings)?.effort ?? null;
}

export const EFFORTS: readonly string[] = Object.keys(W.effortWord);

export function effortWord(effort: string): string {
  return Object.hasOwn(W.effortWord, effort) ? W.effortWord[effort] : effort;
}

export function agentLine(agent: Pick<AgentCard, "model" | "reasoning_effort">, settings: Settings, models: readonly SettingsModel[]): string {
  if (!agent.model) return W.empty;
  return [modelLabel(agent.model, settings, models), agent.reasoning_effort ? effortWord(agent.reasoning_effort) : ""].filter(Boolean).join(SEP);
}

export function runnerLine(runner: SettingsRunner, settings: Settings, _models: readonly SettingsModel[]): string {
  const effort = effortOf(runner.model, settings);
  return effort ? effortWord(effort) : "";
}

export function pickModel(model: SettingsModel): string {
  return modelValue(model, null);
}

export function quotaWord(model: SettingsModel, now: number, until: (seconds: number) => string, stale = false): { text: string; tone: "" | "is-red" | "is-grey" } {
  if (stale) return { text: W.quotaUnknown, tone: "is-grey" };
  if (model.state === "out_of_quota") return { text: W.usedUp, tone: "is-red" };
  if (model.state === "no_account") return { text: W.noAccount, tone: "is-grey" };
  if (model.state !== "ok" || model.left === null) return { text: W.quotaUnknown, tone: "is-grey" };
  return { text: W.quotaLeft(model.left, model.resetAt === null ? null : until(model.resetAt - now)), tone: "" };
}

export function modelGroups(models: readonly SettingsModel[]): { service: string; name: string; models: SettingsModel[] }[] {
  const groups = new Map<string, SettingsModel[]>();
  for (const model of models) groups.set(model.provider, [...(groups.get(model.provider) ?? []), model]);
  return [...groups].map(([service, list]) => ({ service, name: serviceName(service), models: list }));
}

export function rulesOf(settings: Settings): SettingsRule[] {
  return settings.worker?.routing ?? [];
}

export function ruleLabel(rule: SettingsRule): string {
  const labels = rule.when?.runner_label ? [rule.when.runner_label] : (rule.when?.labels_any ?? []);
  const sizes = rule.when?.size ?? [];
  return [labels.length ? labels.join(", ") : rule.name, sizes.length ? sizes.join("/") : null].filter(Boolean).join(SEP);
}

const RULE_NAME = /^[A-Za-z0-9][A-Za-z0-9_-]{0,40}$/;

export function newRuleName(label: string, rules: readonly SettingsRule[]): string {
  const taken = new Set(rules.map((rule) => rule.name));
  if (RULE_NAME.test(label) && !taken.has(label)) return label;
  let index = rules.length + 1;
  while (taken.has(`rule-${index}`)) index += 1;
  return `rule-${index}`;
}

export function newRule(label: string, size: RuleSize | null, runner: string, rules: readonly SettingsRule[]): SettingsRule {
  return { name: newRuleName(label, rules), when: { labels_any: [label], ...(size ? { size: [size] } : {}) }, runner };
}

function onOff(on: unknown): string {
  return on === false ? W.turnedOff : W.turnedOn;
}

function isEntry(parts: readonly string[]): boolean {
  if (parts.length === 3) return (parts[0] === "devices" && parts[1] === "workers") || (parts[0] === "worker" && parts[1] === "runners");
  return parts.length === 4 && parts[0] === "worker" && parts[1] === "models" && parts[2] === "aliases";
}

function thingChanges(path: string, from: unknown, to: unknown): SettingsChange[] {
  const parts = path.split(".");
  const whole = isEntry(parts) && (!isObject(from) || !isObject(to));
  if (!whole && (isObject(from) || isObject(to))) {
    const before = isObject(from) ? from : {};
    const after = isObject(to) ? to : {};
    const keys = [...new Set([...Object.keys(before), ...Object.keys(after)])];
    return keys.flatMap((key) => thingChanges(path ? `${path}.${key}` : key, before[key], after[key]));
  }
  if (JSON.stringify(from) === JSON.stringify(to)) return [];
  return [{ path, from: from ?? null, to: to ?? null }];
}

function asRules(value: unknown): SettingsRule[] {
  return Array.isArray(value) ? (value as SettingsRule[]) : [];
}

function ruleWords(from: unknown, to: unknown, settings: Settings): string[] {
  const before = asRules(from);
  const after = asRules(to);
  const was = new Map(before.map((rule) => [rule.name, rule]));
  const is = new Set(after.map((rule) => rule.name));
  const words = [
    ...after.filter((rule) => !was.has(rule.name)).map((rule) => W.added(W.rule(ruleLabel(rule)))),
    ...before.filter((rule) => !is.has(rule.name)).map((rule) => W.remove(W.rule(ruleLabel(rule)))),
    ...after.filter((rule) => was.has(rule.name) && JSON.stringify(was.get(rule.name)) !== JSON.stringify(rule)).map((rule) => W.ruleTo(ruleLabel(rule), runnerName(rule.runner, settings))),
  ];
  const kept = (rules: SettingsRule[], other: Set<string>) => rules.map((rule) => rule.name).filter((name) => other.has(name));
  if (!words.length && kept(before, is).join("\n") !== kept(after, new Set(was.keys())).join("\n")) words.push(W.ruleOrder);
  return words;
}

function changeWords(change: SettingsChange, settings: Settings, models: readonly SettingsModel[]): string[] {
  const parts = change.path.split(".");
  const to = change.to;
  const model = (value: unknown) => (typeof value === "string" ? modelLabel(value, settings, models) : W.followDefault);
  const number = (value: unknown) => (typeof value === "number" ? value : W.defaultValue);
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
  if (parts[0] === "worker" && parts[1] === "runners" && parts[2]) {
    const name = runnerName(parts[2], settings);
    const word: Record<string, () => string> = {
      on: () => `${name} ${onOff(to)}`,
      model: () => `${name} ${W.model} ${model(to)}`,
      fallback_model: () => `${name} ${W.fallbackModel} ${model(to)}`,
      access: () => `${name} ${W.access} ${typeof to === "string" && Object.hasOwn(W.accessWord, to) ? W.accessWord[to] : W.defaultValue}`,
      argv: () => `${name} ${W.command}`,
    };
    return [word[parts[3]] ? word[parts[3]]() : `${name} ${parts.slice(3).join(".")}`];
  }
  if (parts[0] === "devices" && parts[1] === "workers" && parts[2]) {
    const name = parts[2];
    const word: Record<string, () => string> = {
      off: () => `${name} ${onOff(to !== true)}`,
      cap: () => `${name} ${W.concurrency} ${number(to)}`,
      named_cap: () => `${name} ${W.concurrency} ${number(to)}`,
      no_repo: () => `${name} ${W.repoWork} ${onOff(to !== true)}`,
      fast: () => `${name} ${W.fastMachine} ${onOff(to === true)}`,
    };
    return [word[parts[3]] ? word[parts[3]]() : `${name} ${parts.slice(3).join(".")}`];
  }
  return [change.path];
}

export function changesLine(line: SettingsAuditLine, settings: Settings, models: readonly SettingsModel[]): string {
  const words = line.changes.flatMap((change) => thingChanges(change.path, change.from, change.to)).flatMap((change) => changeWords(change, settings, models));
  if (!words.length) return W.noChange;
  return words.length > 1 ? `${words[0]} ${W.more(words.length - 1)}` : words[0];
}

export function stamp(at: number): string {
  const date = new Date(at * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

const CLI_DEVICE = "local";

export function historyLine(line: SettingsAuditLine, settings: Settings, models: readonly SettingsModel[]): { title: string; who: string } {
  return {
    title: [stamp(line.at), line.by ? (W.byKind[line.by.kind] ?? line.by.kind) : "", changesLine(line, settings, models)].filter(Boolean).join(SEP),
    who: !line.by || line.by.device === CLI_DEVICE ? "" : line.by.device,
  };
}
