import type { Routes, Settings, SettingsAuditLine, SettingsHistory, SettingsModelCheck, SettingsModels, SettingsRevision, SettingsView } from "../../../client/src/api/client";
import type { SceneAccount, SettingsScene } from "../fixtures/synthetic";
import { SPENDING, SPENDING_FIELDS, type SpendingLimits } from "../../../client/src/model/spending";
import { ACCESS, BUILTIN_RUNNER, diffSettings, findModel, parseModel, RULE_SIZES, runnerTable, serviceOf, SERVICES } from "../../../client/src/model/settings";

export const currentSettings = (scene: SettingsScene): Settings => scene.revisions[scene.revisions.length - 1];

export function revisionOf(scene: SettingsScene): SettingsRevision {
  const line = scene.history[scene.history.length - 1];
  return line ? { id: line.rev, at: line.at, base: line.base, by: line.by } : { id: "r0", at: null, base: null, by: null };
}

/** `Caps::default` in core/src/goals/spend/cards.rs. */
const DEFAULT_SPENDING: SpendingLimits = { day: 120_000_000, month: 600_000_000, margin_percent: 50 };

export function settingsView(scene: SettingsScene, at: number): SettingsView {
  const settings = currentSettings(scene);
  return {
    version: 1, at, errors: [], revision: revisionOf(scene), settings, spending: settings.spending ?? DEFAULT_SPENDING, warnings: validate(settings), writable: scene.writable,
    ...(scene.linaAgent !== undefined ? { lina_agent: scene.linaAgent } : {}),
    ...(scene.personName !== undefined ? { person_name: scene.personName } : {}),
    ...(scene.personPicture ? { person_picture: true as const } : {}),
  };
}

export const historyView = (scene: SettingsScene, limit: number, at: number): SettingsHistory =>
  ({ version: 1, at, revisions: scene.history.slice(-Math.max(1, limit)).reverse() });

type ModelState = NonNullable<SettingsModelCheck["state"]>;
const WARN: Partial<Record<ModelState, (who: string) => string>> = {
  off: (who) => `${who} 모델이 꺼져 있습니다`,
  out_of_quota: (who) => `${who} 모델의 쿼터가 다 찼습니다`,
  no_account: (who) => `${who} 모델을 쓸 계정이 없습니다`,
};
const FALLBACK_WHO = "대체";
const stateOf = (value: string, settings: Settings, scene: SettingsScene): ModelState => {
  if (scene.modelsDown) return "unknown";
  const ref = parseModel(value, settings);
  return ref ? (findModel(ref, scene.models)?.state ?? "off") : "unknown";
};
const usable = (state: ModelState | null) => state === null || state === "ok" || state === "unknown";

function check(who: string, value: string | undefined, fallback: string | null, settings: Settings, scene: SettingsScene): SettingsModelCheck {
  if (!value) return { model: null, state: null, usable: true, fallback, warning: null };
  const state = stateOf(value, settings, scene);
  if (usable(state)) return { model: value, state, usable: true, fallback, warning: null };
  const tail = who === FALLBACK_WHO ? " · 다음 실행은 원래 모델로 갑니다" : fallback ? ` · 다음 실행은 ${fallback}로 갑니다` : " · 대체 모델이 없습니다";
  return { model: value, state, usable: false, fallback, warning: `${WARN[state]?.(who) ?? who}${tail}` };
}

const MODELS_DOWN = { source: "magpie", message: "magpie GET /models: no answer" };

export function modelsView(scene: SettingsScene, at: number): SettingsModels {
  const settings = currentSettings(scene), fallback = settings.worker?.models?.fallback ?? null;
  const runners = Object.entries(settings.worker?.runners ?? {}).map(([name, r]) => ({ name, ...check(name, r.model, r.fallback_model || fallback, settings, scene) }));
  const modes = Object.entries(settings.worker?.models?.defaults ?? {}).map(([mode, value]) => ({ mode, ...check(`${mode} 기본`, value, fallback, settings, scene) }));
  const fallbackCheck = check(FALLBACK_WHO, fallback ?? undefined, null, settings, scene);
  const warnings = [...runners, ...modes, fallbackCheck].map((e) => e.warning).filter((line): line is string => Boolean(line));
  return { version: 1, at, errors: scene.modelsDown ? [MODELS_DOWN] : [], models: scene.modelsDown ? [] : structuredClone(scene.models), runners, modes, fallback: fallbackCheck, warnings };
}

const mainLimit = ({ limits }: SceneAccount) => limits.find(({ key }) => key === "weekly") ?? limits.find(({ key }) => key === "monthly");
/** No samples are kept here, so no rate is known. */
const NO_RATES = { ratePerHour: null, ratePerHour5h: null, ratePerHour7d: null, spanHours5h: null, spanHours7d: null };
const quotaWindow = ({ key, percent, resetAt, readAt, notReadSince = null }: SceneAccount["limits"][number], at: number) => {
  const runsOut = percent >= 100 && resetAt !== null && resetAt > at ? true : null;
  return { key, percent, left: Math.min(100, Math.max(0, 100 - percent)), readAt: readAt === undefined ? at : readAt, notReadSince, resetAt, ...NO_RATES, runsOut5h: runsOut, runsOut7d: runsOut, warn: false };
};
/** As `quota_view` in core/src/adapters/serve/magpie.rs: accounts grouped by service in its order, their five-hour limits apart. */
export function quotaView(scene: SettingsScene, at: number): Routes["quota"] {
  if (scene.modelsDown) return { version: 1, at, errors: [{ source: "magpie", message: "magpie GET /quotas: no answer" }], quota: null, missing: null };
  const known = SERVICES.map(([service]) => service), place = (service: string) => (known.includes(service) ? known.indexOf(service) : known.length);
  const services = [...new Set(scene.accounts.map(({ provider }) => serviceOf(provider)))].sort((a, b) => place(a) - place(b) || (a < b ? -1 : 1));
  const quota = services.map((service) => {
    const own = scene.accounts.filter(({ provider }) => serviceOf(provider) === service), mains = own.flatMap((account) => mainLimit(account)?.percent ?? []);
    return {
      service, percent: mains.length ? mains.reduce((sum, percent) => sum + percent, 0) / mains.length : null, ...NO_RATES,
      accounts: own.map((account, index) => ({
        id: account.id, number: index + 1, plan: account.plan, paused: account.state === "paused", active: false, state: account.state ?? "ok" as const,
        unavailable: !account.limits.length, mainWindow: mainLimit(account)?.key ?? null, warn: false,
        windows: account.limits.filter(({ short }) => !short).map((limit) => quotaWindow(limit, at)), shortWindows: account.limits.filter(({ short }) => short).map((limit) => quotaWindow(limit, at)),
      })),
    };
  });
  return { version: 1, at, errors: [], quota, missing: known.filter((service) => !services.includes(service)) };
}

const RULE_NAME = /^[A-Za-z0-9][A-Za-z0-9_-]{0,40}$/;
const PERSON_KEYS = ["cap", "named_cap", "last", "auto", "host"] as const;
const isCap = (value: unknown) => value === undefined || (Number.isInteger(value) && (value as number) >= 1);

export function validate(settings: Settings): { path: string; message: string }[] {
  const errors: { path: string; message: string }[] = [], err = (path: string, message: string) => errors.push({ path, message });
  for (const [name, device] of Object.entries(settings.devices?.nodes ?? {})) {
    const at = `devices.nodes.${name}`, role = device.role ?? "work";
    if (!["work", "files", "person"].includes(role)) err(`${at}.role`, "must be work, files or person");
    if (role === "person") {
      for (const key of PERSON_KEYS) if (device[key] !== undefined) err(`${at}.${key}`, "a person device takes no work");
      continue;
    }
    if (!device.host) err(`${at}.host`, "is required");
    for (const key of ["cap", "named_cap"] as const) if (!isCap(device[key])) err(`${at}.${key}`, "must be an integer of 1 or more");
  }
  for (const field of settings.spending ? SPENDING_FIELDS : []) {
    const value: unknown = settings.spending?.[field], { most } = SPENDING[field];
    if (value === undefined) err(`spending.${field}`, "required");
    else if (!Number.isInteger(value) || (value as number) < 0 || (value as number) > most) err(`spending.${field}`, `must be a whole number from 0 to ${most}`);
  }
  const runners = new Map(runnerTable(settings));
  for (const [name, runner] of Object.entries(settings.worker?.runners ?? {})) {
    const at = `worker.runners.${name}`;
    if (!runner.type) err(`${at}.type`, "is required");
    if (runner.access !== undefined && !(ACCESS as readonly string[]).includes(runner.access)) err(`${at}.access`, `must be one of ${ACCESS.join(", ")}`);
  }
  const chosen = settings.worker?.default_runner;
  if (chosen !== undefined) {
    const runner = runners.get(chosen);
    if (!runner) err("worker.default_runner", `unknown runner '${chosen}'`);
    else if (runner.on === false) err("worker.default_runner", `runner '${chosen}' is off`);
  } else if (runners.get(BUILTIN_RUNNER)?.on === false) err("worker.default_runner", `runner '${BUILTIN_RUNNER}' is off`);
  const names = new Set<string>();
  (settings.worker?.routing ?? []).forEach((rule, index) => {
    const at = `worker.routing[${index}]`;
    if (!RULE_NAME.test(rule.name ?? "")) err(`${at}.name`, "must be letters, digits, - or _");
    else if (names.has(rule.name)) err(`${at}.name`, `'${rule.name}' is used twice`);
    names.add(rule.name);
    if (!runners.has(rule.runner)) err(`${at}.runner`, `unknown runner '${rule.runner}'`);
    for (const size of rule.when?.size ?? []) if (!(RULE_SIZES as readonly string[]).includes(size)) err(`${at}.when.size`, "must be S, M or L");
  });
  return errors;
}

/** Whether an upgrade wrote the newest revision, which the core does not roll back (`upgrade` in core/src/platform/settings.rs). */
export const upgraded = (scene: SettingsScene) => { const by = revisionOf(scene).by; return by?.kind === "cli" && by.principal === "lina-core" && by.device === "migrate"; };

export const invalidDetail = ([first, ...rest]: readonly { path: string; message: string }[]) =>
  `${first.path}: ${first.message}${rest.length ? ` (+${rest.length} more)` : ""}`;

export function writeRevision(scene: SettingsScene, next: Settings, by: SettingsAuditLine["by"], at: number, rollbackOf?: string): SettingsAuditLine | null {
  const changes = diffSettings(currentSettings(scene), next);
  if (!changes.length) return null;
  const line: SettingsAuditLine = { rev: `r${scene.revisions.length}`, base: revisionOf(scene).id, at, by, changes, ...(rollbackOf ? { rollback_of: rollbackOf } : {}) };
  scene.revisions.push(structuredClone(next));
  scene.history.push(line);
  return line;
}
