import levels from "../../../../contracts/models/efforts.json" with { type: "json" };
import type { Effort } from "../api/client";
import type { MachineTool, NodeInvite, NodesView, RecordNode, Routes, Settings, SettingsAuditLine, SettingsChange, SettingsDevice, SettingsModel, SettingsPatch, SettingsRule, SettingsRunner } from "../api/client";
import { ago, dateClock } from "../time";
import { SETTINGS_WORD as S } from "../settings-words";
import { serviceName, SEP, W } from "../words";
import { SPENDING_FIELDS, spendingText } from "./spending";

export const BUILTIN_RUNNER = "lina-engine", CAP_MIN = 1, CAP_MAX = 16, RULE_SIZES = ["S", "M", "L"] as const, ACCESS = ["read-only", "workspace-write", "full"] as const;
export type RuleSize = (typeof RULE_SIZES)[number];
const RULE_NAME = /^[A-Za-z0-9][A-Za-z0-9_-]{0,40}$/;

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

function diffEntries(before: unknown, after: unknown, path = "", perField = false): SettingsChange[] {
  const filled = (value: unknown) => perField && isObject(value) && Object.keys(value).length > 0;
  if ((isObject(before) && isObject(after)) || filled(before) || filled(after)) {
    const a = isObject(before) ? before : {}, b = isObject(after) ? after : {};
    return [...new Set([...Object.keys(a), ...Object.keys(b)])].flatMap((k) => diffEntries(a[k], b[k], path ? `${path}.${k}` : k, perField));
  }
  return JSON.stringify(ordered(before)) === JSON.stringify(ordered(after)) ? [] : [{ path, from: before ?? null, to: after ?? null }];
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
  // The core says when a node counts as silent. Until it does, as on a copy kept from an older core, none is called so.
  const listed = settings.devices?.nodes ?? {}, read = machines?.nodes ?? [], at = machines?.at ?? 0, silentAfter = machines?.silentAfter ?? Infinity;
  const seen = (name: string): Pick<DeviceRow, "connected" | "running" | "tools"> => {
    const m = read.find((e) => e.name === name && hasReport(e));
    return m ? { connected: m.seenAt !== null && at - m.seenAt <= silentAfter, running: m.running, tools: m.tools } : { connected: null, running: 0, tools: [] };
  };
  const work = read.filter(hasReport).map((m) => m.name).filter((n) => (listed[n]?.role ?? "work") === "work").map((name): DeviceRow => ({ name, device: listed[name] ?? {}, role: "work", ...seen(name) }));
  const rest = Object.entries(listed).filter(([, d]) => d.role === "files" || d.role === "person").map(([name, d]): DeviceRow => ({ name, device: d, role: d.role === "person" ? "person" : "files", ...seen(name) }));
  return [...work, ...rest];
}

/** The rows of the nodes page: the work nodes that reported, then those that have not joined yet. */
export const listedNodes = (settings: Settings, machines: NodesView) => ({ rows: devicesOf(settings, machines).filter((row) => row.role === "work"), waiting: machines.nodes.filter((node) => !hasReport(node)) });

export const connectionWord = (row: DeviceRow) => (row.connected === null ? "" : row.connected ? W.connected : W.offline);
const toolProof = (tool: MachineTool) => W.toolFailed(tool.name, tool.failure ? W.failureWord[tool.failure.kind] : W.toolState[tool.state]);
export const failureWords = (row: DeviceRow) => row.tools.filter((tool) => tool.state === "failing").map(toolProof);
const contactAge = (seenAt: number, now: number) => ago(Math.max(0, now - seenAt));
/** After a core restart the stored report can be newer than the stored contact, or the only one. */
export const lastSeen = (node: RecordNode, now: number) => { const at = Math.max(node.seenAt ?? 0, node.lastReport?.at ?? 0); return at ? S.lastSeen(contactAge(at, now)) : null; };
/** Whether the node's values are its present ones. The running core keeps a silent node's `live`, and after a restart it has none of a node it has not heard yet, though a stored contact still counts. */
export const reportsNow = (row: DeviceRow | undefined, node: RecordNode | undefined) => row?.connected === true && (node?.live !== undefined || node?.lastReport?.live === undefined);
export const reportOf = (row: DeviceRow | undefined, node: RecordNode | undefined) => (reportsNow(row, node) ? node?.live : node?.lastReport?.live);
export const nodeStatus = (row: DeviceRow | undefined, node: RecordNode, now: number) => [(row && connectionWord(row)) || W.nodeWaiting, ...(row ? failureWords(row) : []), lastSeen(node, now)].filter((part) => part !== null);
/** A node's facts arrive together in its first report. */
export const hasFacts = (node: RecordNode) => node.os !== null;
/** When values that are not the present ones were reported. */
export const lastValue = (row: DeviceRow | undefined, node: RecordNode, now: number) => (reportsNow(row, node) ? null : node.lastReport ? S.lastValue(contactAge(node.lastReport.at, now)) : S.noReport);
export const grantWord = (granted: boolean | null | undefined) => (granted == null ? S.notChecked : granted ? S.granted : S.denied);
export const toolAccess = (node: RecordNode) => (node.tools.length ? node.tools.map(toolProof) : [W.toolMissing]);
export const gib = (mib: number) => Number((mib / 1024).toFixed(1));
/** Rounded down, so that too little space never reads as the 16 GB that would be enough. */
export const freeGib = (mib: number) => Math.floor((mib / 1024) * 10) / 10;
// The core's WORKSPACE_MIB: a node with less free space, or without a measurement, gets no work. An older node sends a failed measurement as zero.
const WORKSPACE_MIB = 16 * 1024;
export const lacksSpace = (live: NonNullable<RecordNode["live"]>) => (live.disk_mib ?? 0) < WORKSPACE_MIB;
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

export const effortOf = (value: string | undefined | null, settings: Settings) => parseModel(value, settings)?.effort ?? null;
export const effortWord = (effort: string) => isEffort(effort) ? W.effortWord[effort] : effort;
/** A runner's thinking level stands at the end of its model's value, so the model saved by then goes along unchanged. */
export function withEffort(settings: Settings, runner: string, effort: string): SettingsPatch {
  const model = parseModel(settings.worker?.runners?.[runner]?.model, settings);
  return model ? { worker: { runners: { [runner]: { model: modelValue(model, effort) } } } } : {};
}

/** The services as the core groups its accounts by them: SERVICES and service_of in core/src/adapters/serve/magpie.rs. */
export const SERVICES: readonly (readonly [service: string, providers: readonly string[]])[] = [
  ["OpenAI", ["openai", "codex", "chatgpt"]], ["Claude", ["claude", "anthropic"]], ["Grok", ["grok", "xai"]],
  ["Gemini", ["gemini"]], ["Antigravity", ["antigravity"]], ["Cursor", ["cursor"]],
];
export function serviceOf(provider: string): string {
  const lower = provider.toLowerCase();
  // Only the bare name: `google-antigravity` is Antigravity.
  if (lower === "google") return "Gemini";
  return SERVICES.find(([, names]) => names.some((name) => lower.includes(name)))?.[0] ?? provider;
}

type QuotaService = NonNullable<Routes["quota"]["quota"]>[number];
export interface QuotaAmount { readonly left: number; readonly resetAt: number | null; readonly lowest: boolean; }
/** What an account had left when it was last read, while its state now is not known. Never the current amount. */
export interface LastAmount { readonly last: number; readonly readAt: number | null; readonly lowest: boolean; }
/** `none` is a service of which every account is paused or signed out, `stopped` one that only its models tell is used up. */
export type QuotaState = QuotaAmount | LastAmount | "stopped" | "unknown" | "paused" | "reauth" | "none";
export interface ServiceQuota { readonly service: string; readonly name: string; readonly state: QuotaState; readonly accounts: readonly { readonly number: number; readonly state: QuotaState }[]; }

// Of equal amounts the earliest known reset counts.
const sooner = (a: { readonly resetAt: number | null }, b: { readonly resetAt: number | null }) => Number((a.resetAt ?? Infinity) > (b.resetAt ?? Infinity)) - Number((a.resetAt ?? Infinity) < (b.resetAt ?? Infinity));
export const isAmount = (state: QuotaState): state is QuotaAmount => typeof state === "object" && "left" in state;
const isLast = (state: QuotaState): state is LastAmount => typeof state === "object" && "last" in state;

function accountState({ state, paused, unavailable, windows }: QuotaService["accounts"][number], now: number): QuotaState {
  if (state === "reauth") return "reauth";
  if (paused || state === "paused") return "paused";
  // A limit that has started again since its reading has no figure: the core sends an assumed one or the one from before.
  const figures = windows.filter(({ left, notReadSince, resetAt }) => Number.isFinite(left) && !notReadSince && (resetAt === null || resetAt > now)).sort((a, b) => a.left - b.left || sooner(a, b)), [lowest] = figures;
  // A limit without a figure may be the lowest one, unless another is used up already.
  if (unavailable || (state !== "ok" && state !== "unknown") || !lowest || (lowest.left > 0 && figures.length < windows.length)) return "unknown";
  if (state === "unknown") return { last: lowest.left, readAt: lowest.readAt, lowest: windows.length > 1 };
  // Until the last of its used-up limits resets, another one still stops the account.
  const until = lowest.left > 0 ? lowest : figures.filter(({ left }) => left <= 0).at(-1)!;
  return { left: lowest.left, resetAt: until.resetAt, lowest: windows.length > 1 };
}

function serviceState(states: readonly QuotaState[]): QuotaState {
  const usable = states.filter((state) => state !== "paused" && state !== "reauth");
  if (states.length && !usable.length) return "none";
  const [most] = usable.filter(isAmount).sort((a, b) => b.left - a.left || sooner(a, b));
  if (most && (most.left > 0 || usable.every(isAmount))) return most;
  return states.length === 1 && isLast(states[0]) ? states[0] : "unknown";
}

/** One line per service, from its account with the most left, and one per account that gives nothing now, unless the service's line says it already. `now` is the core's clock. Without a good `read` of `view` it says no amount, and `models` are those of a good read only. */
export function serviceQuotas(view: Routes["quota"] | undefined, read: boolean, models: readonly SettingsModel[], now: number): ServiceQuota[] {
  const listed = (service: string) => models.filter(({ provider }) => serviceOf(provider) === service);
  const missing = (view?.missing ?? []).filter((service) => listed(service).length).map((service) => ({ service, accounts: [] }));
  return [...(view?.quota ?? []), ...missing].map(({ service, accounts }) => {
    const all = read ? accounts.map((account) => ({ number: account.number, state: accountState(account, now) })) : [], own = listed(service);
    const reported = serviceState(all.map((account) => account.state)), usedUp = isAmount(reported) && reported.left <= 0;
    // The core counts a five-hour limit for a model and leaves it out of the accounts (lina#654), so a stop only the models tell has no figure to show.
    const out = !usedUp && own.length > 0 && own.every(({ state }) => state === "out_of_quota");
    // The core judges a model by the last reading alone, whatever the account's state is and although its used-up limits have started again since. A failed read leaves the accounts last read, which still tell that.
    const active = accounts.filter(({ state, paused }) => !paused && state !== "paused" && state !== "reauth");
    const old = (accounts.length > 0 && !active.length) || active.some(({ state, windows, shortWindows }) => {
      const used = [...windows, ...shortWindows].filter(({ left }) => left <= 0);
      return state !== "ok" || (used.length > 0 && used.every(({ resetAt }) => resetAt !== null && resetAt <= now));
    });
    const state = !out ? reported : !old ? "stopped" : isAmount(reported) ? "unknown" : reported;
    return { service, name: serviceName(service), state, accounts: all.filter(({ state: each }) => each === "paused" || each === "reauth" || (all.length > 1 && (isAmount(each) ? each.left <= 0 : isLast(each) || state !== "unknown"))) };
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
/** The settings that hold entries by name, each with the fields that define an entry. A joined device and the built-in runner exist without one, so any other field makes no entry. */
const TABLES: Readonly<Record<string, readonly string[]>> = { "devices.nodes": ["host", "role"], "worker.runners": ["type"], "worker.models.aliases": ["provider"] };
/** The entry a line belongs to and its field, none for the entry itself. `hidden` is a line whose value stays unsaid: it lies below a field, where a key may name a model, or only its path tells the entry. */
interface Place { readonly table: string; readonly name: string; readonly field?: string; readonly hidden: boolean; }
interface Line extends SettingsChange { readonly place?: Place; }

const valueAt = (at: unknown, key: string): unknown => (isObject(at) && Object.hasOwn(at, key) ? at[key] : undefined);

/** A name may hold a dot, which the core's joined path does not mark. So the entry is the longest name in the settings that fits, else one that a line of the same change defines, else all before a known field. */
function placeOf(path: string, lines: readonly SettingsChange[], settings: Settings): Place | undefined {
  const table = Object.keys(TABLES).find((each) => path.startsWith(`${each}.`));
  if (!table) return undefined;
  const parts = path.slice(table.length + 1).split("."), entries = table.split(".").reduce<unknown>(valueAt, settings);
  const sizes = parts.map((_, at) => parts.length - at), named = (size: number) => parts.slice(0, size).join(".");
  const held = sizes.find((size) => { const entry = valueAt(entries, named(size)); return entry !== undefined && (size >= parts.length - 1 || valueAt(entry, parts[size]) !== undefined); });
  const defined = held ?? sizes.find((size) => lines.some((line) => TABLES[table].some((field) => line.path === `${table}.${named(size)}.${field}`)));
  const size = defined ?? (parts.length > 2 && KNOWN.includes(parts.at(-1)!) ? parts.length - 1 : 1);
  return { table, name: named(size), field: parts[size], hidden: parts.length > size + 1 || (held === undefined && size > 1) };
}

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

function entryWord({ place, from, to }: Line, settings: Settings): string {
  const { table, name } = place!, thing = table === "worker.models.aliases" ? W.alias(name) : table === "worker.runners" ? runnerName(name, settings) : name;
  return to === null ? W.remove(thing) : from === null ? W.added(thing) : thing;
}

function changeWords(change: Line, settings: Settings): string[] {
  const { place, to } = change;
  const num = (v: unknown) => (typeof v === "number" ? v : W.defaultValue);
  if (place && !place.field) return [entryWord(change, settings)];
  if (change.path === "worker.routing") return ruleWords(change.from, to, settings);
  if (change.path === "worker.default_runner") return [`${W.defaultRunner} ${typeof to === "string" ? runnerName(to, settings) : W.defaultValue}`];
  const runnerMap: Record<string, (n: string) => string> = {
    on: (n) => `${n} ${onOff(to)}`,
    access: (n) => `${n} ${W.access} ${typeof to === "string" && Object.hasOwn(W.accessWord, to) ? W.accessWord[to] : W.defaultValue}`,
  };
  const deviceMap: Record<string, (n: string) => string> = {
    off: (n) => `${n} ${onOff(to !== true)}`, cap: (n) => `${n} ${W.concurrency} ${num(to)}`, named_cap: (n) => `${n} ${W.concurrency} ${num(to)}`,
    no_repo: (n) => `${n} ${W.repoWork} ${onOff(to !== true)}`, fast: (n) => `${n} ${W.fastMachine} ${onOff(to === true)}`,
  };
  if (place?.field && !place.hidden) {
    const { table, name, field } = place;
    if (table === "worker.runners" && Object.hasOwn(runnerMap, field)) return [runnerMap[field](runnerName(name, settings))];
    if (table === "devices.nodes" && Object.hasOwn(deviceMap, field)) return [deviceMap[field](name)];
    if (table === "devices.nodes" && DEVICE_FIELDS.includes(field)) return [`${name} ${field}`];
  }
  const { label, to: after } = changeValue(change, settings);
  return [[label, after].filter(Boolean).join(" ")];
}

export interface ChangedValue { readonly label: string; readonly from: string; readonly to: string; }

const COMMANDS = ["argv", "follow_up_argv", "model_args"];
// The fields of a device that hold no model and no command. The core takes others, too.
const DEVICE_FIELDS = ["host", "role", "kind", "deny", "volumes", "root", "scan_s", "last", "auto", "lina"];
const KNOWN = [...DEVICE_FIELDS, "off", "cap", "named_cap", "no_repo", "fast", "model_check", ...COMMANDS, "on", "access", "type", "model", "fallback_model", "provider", "id", "thinking"];

function changeValue(change: Line, settings: Settings): ChangedValue {
  const { place } = change, parts = change.path.split("."), field = parts.at(-1) ?? change.path;
  const both = (label: string, word: (value: unknown) => string): ChangedValue => ({ label, from: word(change.from), to: word(change.to) });
  // For a value that names a model, its address or a command: only that it changed.
  const changed = (name: string, field?: string): ChangedValue => ({ label: S.onlyChanged(name, field), from: "", to: "" });
  const effort = (none: string) => (v: unknown) => (typeof v === "string" ? effortWord(v) : none);
  const flag = (onWhenAbsent: boolean, reversed = false) => (v: unknown) => ((typeof v === "boolean" ? v !== reversed : onWhenAbsent) ? W.switchOn : W.switchOff);
  const plainWord = (none: string) => (v: unknown) => (typeof v === "string" || typeof v === "number" ? String(v) : none);
  const moment = (v: unknown) => (typeof v === "string" ? dateClock(Date.parse(v) / 1000) : W.empty);
  if (place && !place.field) return { label: entryWord(change, settings), from: "", to: "" };
  if (change.path === "worker.default_runner") return both(W.defaultRunner, (v) => runnerName(typeof v === "string" ? v : BUILTIN_RUNNER, settings));
  const level = (v: string | null) => (v === null ? W.defaultValue : isEffort(v) ? W.effortWord[v] : null);
  const levels = (what: string, from: string | null, to: string | null): ChangedValue | null => { const [was, is] = [level(from), level(to)]; return was && is ? { label: `${what} ${W.effort}`, from: was, to: is } : null; };
  if (parts[0] === "worker" && parts[1] === "models") {
    if (parts[2] === "defaults" && parts[3]) return changed(W.modeDefault(parts.slice(3).join(".")), W.model);
    if (!place) return changed(parts[2] === "fallback" ? W.fallbackModel : W.model);
    const name = W.alias(place.name), [was, is] = [change.from, change.to].map((v) => canonical(typeof v === "string" ? v : undefined));
    return (place.field === "thinking" && !place.hidden && levels(name, was, is)) || changed(name);
  }
  if (place?.table === "worker.runners") {
    const { field = "", hidden } = place, name = runnerName(place.name, settings);
    if (hidden) return changed(`${name} ${field}`);
    const access = (v: unknown) => (typeof v === "string" && Object.hasOwn(W.accessWord, v) ? W.accessWord[v] : W.defaultValue);
    if (field === "on") return both(name, flag(true));
    const [was, is] = [change.from, change.to].map((v) => parseModel(typeof v === "string" ? v : null, settings));
    if (field === "model") return (was && is && was.provider === is.provider && was.id === is.id && levels(name, was.effort, is.effort)) || changed(name, W.model);
    if (field === "fallback_model") return changed(name, W.fallbackModel);
    if (field === "access") return both(`${name} ${W.access}`, access);
    if (COMMANDS.includes(field)) return changed(name, W.command);
    // The core takes fields of a runner that the contract does not list, and any of them may hold a command.
    return changed(`${name} ${field}`);
  }
  if (place?.table === "devices.nodes") {
    const { name, field = "", hidden } = place;
    if (field === "off") return both(`${name} ${W.takesWork}`, flag(true, true));
    if (field === "no_repo") return both(`${name} ${W.repoWork}`, flag(true, true));
    if (field === "fast") return both(`${name} ${W.fastMachine}`, flag(false));
    // A switch or a number names no model and no command, so it is said even where only the path tells the device.
    if ((field === "cap" || field === "named_cap") && (!hidden || [change.from, change.to].every((v) => v == null || typeof v === "number"))) return both(`${name} ${W.concurrency}`, plainWord(String(CAP_MIN)));
    if (hidden) return changed(`${name} ${field}`);
    if (field === "model_check") return changed(name, S.modelCheck);
    if (!DEVICE_FIELDS.includes(field)) return changed(`${name} ${field}`);
  }
  if (parts[0] === "model_uses") {
    const [name, none] = parts[1] === "goal" ? [W.goal, S.modelUses.agentDefault]
      : parts[1] === "judge" ? [S.modelUses.judge, W.defaultValue]
      : [[S.modelUses.subagent, parts[2]].filter(Boolean).join(" "), S.modelUses.parent];
    return field === "reasoning_effort" ? both(`${name} ${W.effort}`, effort(none)) : changed(name, W.model);
  }
  if (change.path === "intake.model") return changed(S.intakeModel);
  const limit = SPENDING_FIELDS.find((each) => change.path === `spending.${each}`);
  if (limit) return both(S.spending[limit], (v) => (typeof v === "number" ? S.spending.value(limit, spendingText(limit, v)) : W.defaultValue));
  if (change.path === "notifications.enabled") return both(W.notifyAll, flag(true));
  if (parts[0] === "dnd") {
    const { title, start, end } = S.quiet;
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
  return valuesOf(entriesOf(changes, settings).map((line) => ({ ...line, from: line.to, to: line.from })), settings);
}

/** Several fields of one alias or command read as one line, because none of them shows a value. Rules and entries keep a line each: two may share a name. */
function valuesOf(changes: readonly Line[], settings: Settings): ChangedValue[] {
  const said = new Set<string>();
  return changes.flatMap((change) => {
    if (change.path === "worker.routing") return ruleWords(change.from, change.to, settings).map((label) => ({ label, from: "", to: "" }));
    const value = changeValue(change, settings);
    if (value.from || value.to || (change.place && !change.place.field)) return [value];
    return said.has(value.label) ? [] : (said.add(value.label), [value]);
  });
}

/** The core records one line per field. The lines of one entry become one when together they added or removed all of it. */
function entriesOf(changes: readonly SettingsChange[], settings: Settings): Line[] {
  const all = changes.flatMap((c) => diffEntries(c.from, c.to, c.path, true)), lines = all.map((line): Line => ({ ...line, place: placeOf(line.path, all, settings) })), joined = new Set<string>();
  return lines.flatMap((line) => {
    if (!line.place) return [line];
    const { table, name } = line.place, entry = `${table}.${name}`;
    const group = lines.filter(({ place }) => place?.table === table && place.name === name);
    const now = valueAt(table.split(".").reduce<unknown>(valueAt, settings), name);
    const whole = changes.some((c) => entry === c.path || entry.startsWith(`${c.path}.`));
    const defined = entry !== `worker.runners.${BUILTIN_RUNNER}` && group.some(({ place }) => !!place?.field && TABLES[table].includes(place.field));
    const removed = defined && group.every((each) => each.to === null) && (whole || now === undefined);
    const added = defined && group.every((each) => each.from === null) && (whole || (now !== undefined && diffEntries(undefined, now, entry, true).every((field) => group.some((each) => each.path === field.path))));
    // An entry without fields is recorded as a value of its own, which its first field replaces. The built-in runner's type only comes along with a choice.
    if (!added && !removed) return group.length > 1 && (line.path === entry || line.path === `worker.runners.${BUILTIN_RUNNER}.type`) ? [] : [line];
    if (joined.has(entry)) return [];
    joined.add(entry);
    return [{ path: entry, from: removed ? {} : null, to: removed ? null : {}, place: { table, name, hidden: false } }];
  });
}

export function changesLine(line: SettingsAuditLine, settings: Settings): string {
  const words = [...new Set(entriesOf(line.changes, settings).flatMap((c) => changeWords(c, settings)))];
  return !words.length ? W.noChange : words.length > 1 ? `${words[0]} ${W.more(words.length - 1)}` : words[0];
}

export const historyLine = (line: SettingsAuditLine, settings: Settings): { title: string; sub: string; at: string; place: string } => {
  const at = dateClock(line.at), place = [line.by && (W.byKind[line.by.kind] ?? line.by.kind), line.by?.device !== "local" && line.by?.device].filter(Boolean).join(SEP);
  return { title: changesLine(line, settings), at, place, sub: [at, place].filter(Boolean).join(SEP) };
};
