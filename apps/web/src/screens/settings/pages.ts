import type { JSX } from "preact";
import type { Settings } from "../../../../client/src/api/client";
import { runnerName } from "../../../../client/src/model/settings";
import { usageWords as U } from "../../../../client/src/usage-words";
import { W } from "../../../../client/src/words";
import type { Route } from "../../router";
import { BellIcon, BotIcon, ChartIcon, CpuIcon, HistoryIcon, LanguageIcon, LaptopIcon, PlugIcon, ServerIcon, SlidersIcon } from "../../ui/icons";

export const PAGES = { alerts: W.bell, agents: W.agents, language: W.language, models: W.models, usage: U.page, connections: U.connections, devices: W.machine, history: W.history, advanced: W.advanced };
export type Page = keyof typeof PAGES;
export type MenuPage = Page | "nodes";
export const INDEX: readonly { title: string; pages: readonly Page[] }[] = [
  { title: W.settingsUse, pages: ["alerts", "agents", "language"] },
  { title: W.settingsData, pages: ["models", "usage", "connections"] },
  { title: W.settingsManage, pages: ["devices", "history", "advanced"] },
];
export const PAGE_ICON: Readonly<Record<MenuPage, () => JSX.Element>> = {
  alerts: BellIcon, agents: BotIcon, language: LanguageIcon, models: CpuIcon, usage: ChartIcon, connections: PlugIcon, devices: LaptopIcon, nodes: ServerIcon, history: HistoryIcon, advanced: SlidersIcon,
};
const PARENT: Readonly<Record<string, Page>> = { "default-runner": "models", fallback: "models", runner: "advanced", device: "devices", agent: "agents" };
const PAGE_TITLE: Readonly<Record<string, string>> = { ...PAGES, "default-runner": W.defaultRunner, fallback: W.fallbackModel, agent: W.agentSettings };
const RUNNER_FIELD_TITLE: Record<string, string> = { model: W.model, effort: W.effort, fallback: W.fallbackModel };

// A node's name may hold a slash, so everything after `device/` is the name.
export const pageParts = (page: string): string[] => (page.startsWith("device/") ? ["device", page.slice("device/".length)] : page.split("/"));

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

/** The pages over this one. The bare `device` address is the node list, which stands in the menu itself. */
export function settingAncestors(page: string): string[] {
  if (page === "device") return [];
  const parent = settingParent(page);
  return parent.name === "setting" ? [...settingAncestors(parent.page), parent.page] : [];
}
