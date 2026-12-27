import type { JSX } from "preact";
import type { Settings } from "../../../../client/src/api/client";
import { runnerName } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { usageWords as U } from "../../../../client/src/usage-words";
import { W } from "../../../../client/src/words";
import { href, pageParts, type Route } from "../../router";
import { BellIcon, BotIcon, ChartIcon, CpuIcon, HistoryIcon, LanguageIcon, LaptopIcon, PlugIcon, ServerIcon, SlidersIcon } from "../../ui/icons";

export const PAGES = { alerts: W.bell, agents: W.agents, language: W.language, accounts: S.accounts, usage: U.page, connections: U.connections, devices: W.machine, history: W.history, advanced: W.advanced };
export type Page = keyof typeof PAGES;
export type MenuPage = Page | "nodes";
export const INDEX: readonly { title: string; pages: readonly MenuPage[] }[] = [
  { title: W.settingsUse, pages: ["alerts", "agents", "language"] },
  { title: W.settingsData, pages: ["accounts", "usage", "connections"] },
  { title: W.settingsManage, pages: ["devices", "nodes", "history", "advanced"] },
];
export const PAGE_ICON: Readonly<Record<MenuPage, () => JSX.Element>> = {
  alerts: BellIcon, agents: BotIcon, language: LanguageIcon, accounts: CpuIcon, usage: ChartIcon, connections: PlugIcon, devices: LaptopIcon, nodes: ServerIcon, history: HistoryIcon, advanced: SlidersIcon,
};
export const menuTitle = (page: MenuPage) => (page === "nodes" ? W.nodes : PAGES[page]);
export const menuHref = (page: MenuPage) => href(page === "nodes" ? { name: "nodes" } : { name: "setting", page });
const PARENT: Readonly<Record<string, Page>> = { "default-runner": "advanced", runner: "advanced", device: "devices", agent: "agents" };
const PAGE_TITLE: Readonly<Record<string, string>> = { ...PAGES, "default-runner": W.defaultRunner, agent: W.agentSettings };

export function settingTitle(page: string, settings?: Settings, names?: ReadonlyMap<string, string>): string {
  const [kind, name, field] = pageParts(page);
  if (kind === "agent") return names?.get(name) || W.agentSettings;
  if (kind === "runner") return field === "effort" ? W.effort : name && settings ? runnerName(name, settings) : W.runner;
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
