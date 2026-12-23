import type { AgentCard, NodesView, Routes, Settings } from "../api/client";
import type { ScenarioSummary } from "../api/unbuilt";
import { SETTINGS_ALIAS as A, SETTINGS_WORD as S } from "../settings-words";
import { usageWords as U } from "../usage-words";
import { MODEL_USES as M } from "../model-uses-words";
import { AUTOMATION, SCENARIO_WORD, W } from "../words";
import { devicesOf, runnerName, runnerTable } from "./settings";

type Destination =
  | { readonly name: "setting"; readonly page: string }
  | { readonly name: "nodes" | "scenarios" }
  | { readonly name: "scenario"; readonly id: string }
  | { readonly name: "talk"; readonly id: string; readonly side: { readonly kind: "automations" } };

export interface SettingPlace { readonly title: string; readonly path: readonly string[]; readonly scope: string; readonly alias: string; readonly to: Destination; }

export interface PlaceInput {
  readonly settings: Settings;
  readonly agents: readonly AgentCard[];
  readonly connections: Routes["connections"]["connections"];
  readonly devices: NodesView | undefined;
  readonly scenarios: readonly ScenarioSummary[];
}

const setting = (page: string): Destination => ({ name: "setting", page });

// Accounts, agents, devices and scenarios are only those the core returned: search never names one this device may not see.
export function settingPlaces({ settings, agents, connections, devices, scenarios }: PlaceInput): SettingPlace[] {
  const { account, device, agents: everyAgent, work } = S.scope;
  const place = (title: string, path: readonly string[], scope: string, alias: string, to: Destination): SettingPlace => ({ title, path: [W.settings, ...path], scope, alias, to });
  return [
    place(W.bell, [], account, A.alerts, setting("alerts")),
    place(W.pushRow, [W.bell], device, A.push, setting("alerts")),
    place(W.agents, [], everyAgent, A.agents, setting("agents")),
    ...agents.map((agent) => place(agent.name, [W.agents], S.only(agent.name), `${A.agent} ${agent.specialty}`, setting(`agent/${agent.id}`))),
    place(W.language, [], device, A.language, setting("language")),
    place(W.models, [], account, A.models, setting("models")),
    place(W.defaultRunner, [W.models], work, A.runner, setting("default-runner")),
    place(W.fallbackModel, [W.models], work, A.fallback, setting("fallback")),
    place(M.title, [W.models], everyAgent, A.uses, setting("models")),
    place(U.page, [], account, A.usage, setting("usage")),
    place(U.connections, [], account, A.connections, setting("connections")),
    ...connections.map(({ name }) => place(name, [U.connections], account, A.connection, setting("connections"))),
    place(W.machine, [], account, A.devices, setting("devices")),
    ...devicesOf(settings, devices).map(({ name }) => place(name, [W.machine], S.only(name), A.device, setting(`device/${name}`))),
    place(W.nodes, [], account, A.nodes, { name: "nodes" }),
    place(W.history, [], account, A.history, setting("history")),
    place(W.advanced, [], account, A.advanced, setting("advanced")),
    place(W.rules, [W.advanced], work, A.rules, setting("advanced")),
    place(W.access, [W.advanced], work, A.access, setting("advanced")),
    ...runnerTable(settings).map(([name]) => place(runnerName(name, settings), [W.advanced], S.only(runnerName(name, settings)), A.runners, setting(`runner/${name}`))),
    place(W.versionGroup, [W.advanced], device, A.version, setting("advanced")),
    ...agents.map((agent): SettingPlace => ({ title: AUTOMATION.title, path: [W.agents, agent.name], scope: S.only(agent.name), alias: A.schedule, to: { name: "talk", id: agent.id, side: { kind: "automations" } } })),
    ...(scenarios.length ? [{ title: SCENARIO_WORD.title, path: [], scope: account, alias: A.scenarios, to: { name: "scenarios" } } satisfies SettingPlace] : []),
    ...scenarios.map((scenario): SettingPlace => ({ title: scenario.name, path: [SCENARIO_WORD.title], scope: account, alias: [A.scenarios, ...scenario.inputs].join(" "), to: { name: "scenario", id: scenario.id } })),
  ];
}

const plain = (text: string) => text.normalize("NFC").toLowerCase();

export function findPlaces(places: readonly SettingPlace[], query: string): SettingPlace[] {
  const words = plain(query).split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  const whole = words.join("");
  const rank = (place: SettingPlace): number => {
    const title = plain(place.title).replace(/\s+/g, ""), names = plain(place.alias).split(/\s+/);
    if (title === whole) return 0;
    if (title.includes(whole)) return 1;
    if (words.every((word) => names.includes(word))) return 2;
    const text = [plain(place.title), ...place.path.slice(1).map(plain), ...names].join(" ");
    return words.every((word) => text.includes(word)) ? 3 : -1;
  };
  return places.map((place) => ({ place, at: rank(place) })).filter(({ at }) => at >= 0).sort((a, b) => a.at - b.at).map(({ place }) => place);
}
