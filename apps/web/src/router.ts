import { useLayoutEffect, useRef, useState } from "preact/hooks";
import { readJson, readStorage, writeJson } from "../../client/src/data/storage";
import { readToken, SIGN_IN_KEY } from "../../client/src/data/token";
import { WORK_ONLY } from "./mode";
import type { SideItem } from "./side";

export type ListName = "threads" | "settings" | "talks" | "todos" | "desk" | "nodes";
export type TodoPanel = { readonly kind: "chat"; readonly agent: string; readonly card?: string } | { readonly kind: "detail"; readonly id: string };
export type MessageTarget = { readonly session: string; readonly id: string };
export type Route =
  | { readonly name: "feed"; readonly view?: "timeline" | "articles" } | { readonly name: "article"; readonly id: string } | { readonly name: "scenarios" } | { readonly name: "scenario"; readonly id: string }
  | { readonly name: "home" } | { readonly name: Exclude<ListName, "todos" | "talks"> } | { readonly name: "todos"; readonly panel?: TodoPanel; readonly first?: true }
  | { readonly name: "talks"; readonly card?: string }
  | { readonly name: "thread"; readonly agent: string; readonly id: string; /** The goal's conversation stands open. */ readonly talk?: true }
  | { readonly name: "goal" | "item"; readonly id: string } | { readonly name: "talk"; readonly id: string; readonly side?: SideItem; readonly card?: string; readonly message?: MessageTarget }
  | { readonly name: "setting"; readonly page: string } | { readonly name: "report"; readonly id: string; readonly version?: number }
  | { readonly name: "file"; readonly repo: string; readonly path: string; readonly commit?: string } | { readonly name: "result"; readonly run: string; readonly path: string }
  | { readonly name: "view"; readonly id: string };

const LISTS: readonly ListName[] = ["threads", "settings", "talks", "todos", "desk", "nodes"];
const RETIRED_LISTS: Readonly<Record<string, Route>> = { home: { name: "todos" }, running: { name: "todos" }, inbox: { name: "todos" }, today: { name: "todos" }, due: { name: "todos" }, goals: { name: "todos" }, done: { name: "todos" }, status: { name: "settings" } };
// The pages that chose a model are gone: the service side fixes the models.
const isModelPage = ([kind, , field]: readonly string[]) => kind === "models" || kind === "fallback" || (kind === "runner" && (field === "model" || field === "fallback"));
const PATHS: Record<string, Route["name"]> = { agents: "talk", goals: "goal", items: "item", cards: "item", group: "item", talk: "talk" };
const SEGMENT: Record<string, string> = { goal: "goals", item: "items", talk: "talk" };
const HIDDEN_IN_WORK: ReadonlySet<Route["name"]> = new Set(["feed", "article", "scenarios", "scenario", "threads", "thread", "talks", "talk", "settings", "setting", "report", "desk", "file", "view", "nodes"]);

export const isHiddenInWork = (name: Route["name"]) => HIDDEN_IN_WORK.has(name);
export type Tab = "talk" | "work" | "status";
export const tabOf = (route: Route): Tab => (route.name === "talks" || route.name === "talk" ? "talk" : route.name === "settings" || route.name === "setting" || route.name === "nodes" ? "status" : "work");
const versionOf = (q: URLSearchParams) => { const v = q.get("v"); return v && /^[1-9]\d*$/.test(v) ? { version: Number(v) } : {}; };
const segs = (...parts: string[]) => parts.map(encodeURIComponent).join("/");

/** The name of a node or a coding tool may hold a slash, so all that follows `device/` or `runner/` is the name, but for a tool's own `effort` page. */
export function pageParts(page: string): string[] {
  const [, kind, name] = /^(device|runner)\/(.+)$/.exec(page) ?? [], effort = "/effort";
  if (!kind) return page.split("/");
  return kind === "runner" && name.endsWith(effort) ? [kind, name.slice(0, -effort.length), "effort"] : [kind, name];
}

export function parse(hash: string, workOnly: boolean = WORK_ONLY): Route {
  const root: Route = { name: workOnly ? "todos" : "talks" };
  if (hash === "") return root;
  const [path, query = ""] = hash.replace(/^#\/?/, "").split("?"), parts = path.split("/").filter(Boolean).map(decodeURIComponent), q = new URLSearchParams(query);
  let route: Route = root;
  if (parts.length === 0) route = root;
  else if (parts[0] === "me") route = { name: "setting", page: "me" };
  else if (parts[0] === "world" || parts[0] === "timeline") route = { name: "feed" };
  else if (parts[0] === "feed") {
    const view = q.get("view");
    route = parts[1] === "a" && parts[2] ? { name: "article", id: parts[2] } : view === "articles" || view === "timeline" ? { name: "feed", view } : { name: "feed" };
  }
  else if (parts[0] === "scenarios") route = parts[1] ? { name: "scenario", id: parts[1] } : { name: "scenarios" };
  else if (parts.length === 1 && Object.hasOwn(RETIRED_LISTS, parts[0])) route = RETIRED_LISTS[parts[0]];
  else if (parts.length === 1 && (parts[0] === "todos" || (parts[0] === "talk" && q.get("view") === "mine"))) {
    const [chat, card, detail] = [q.get("chat"), q.get("card"), q.get("detail")];
    route = chat ? { name: "todos", panel: card ? { kind: "chat", agent: chat, card } : { kind: "chat", agent: chat } } : detail ? { name: "todos", panel: { kind: "detail", id: detail } } : q.get("at") === "first" ? { name: "todos", first: true } : { name: "todos" };
  } else if (parts.length === 1 && parts[0] === "talk") { const card = q.get("card"); route = card ? { name: "talks", card } : { name: "talks" }; }
  else if (parts.length >= 2 && parts[0] === "talk") route = talkRoute(parts[1], parts.slice(2), q);
  else if (parts.length === 1 && (LISTS as readonly string[]).includes(parts[0]) && parts[0] !== "talks") route = { name: parts[0] as ListName };
  else if (parts[0] === "threads" && (parts.length === 3 || (parts.length === 4 && parts[3] === "talk"))) route = { name: "thread", agent: parts[1], id: parts[2], ...(parts[3] ? { talk: true as const } : {}) };
  else if (parts[0] === "settings" && isModelPage(parts.slice(1))) route = { name: "settings" };
  else if (parts[0] === "settings") route = { name: "setting", page: parts.slice(1).join("/") };
  else if (parts[0] === "desk" && parts.length >= 3) {
    // Any `commit`, even an empty one, stays: without it the address would open the current file instead.
    const commit = q.get("commit");
    route = { name: "file", repo: parts[1], path: parts.slice(2).join("/"), ...(commit === null ? {} : { commit }) };
  }
  else if (parts[0] === "runs" && parts.length >= 3) route = { name: "result", run: parts[1], path: parts.slice(2).join("/") };
  else if (parts.length === 2 && parts[0] === "views") route = { name: "view", id: parts[1] };
  else if (parts.length === 2 && parts[0] === "reports") route = { name: "report", id: parts[1], ...versionOf(q) };
  else if (parts.length === 2 && PATHS[parts[0]] && PATHS[parts[0]] !== "home") route = { name: PATHS[parts[0]], id: parts[1] } as Route;
  return workOnly && isHiddenInWork(route.name) ? { name: "todos" } : route;
}

function sideOf(rest: readonly string[], query: URLSearchParams): SideItem | undefined {
  if (rest[0] === "notebook" && rest.length === 1) return { kind: "notebook" };
  if (rest[0] === "notebook" && rest.length === 2) return { kind: "entry", id: rest[1] };
  if (rest.length === 1 && rest[0] === "settings") return { kind: "agent-settings" };
  if (rest.length === 1 && (rest[0] === "me" || rest[0] === "activity")) return { kind: rest[0] === "me" ? "agent" : "activity" };
  if (rest[0] === "automations" && rest.length === 1) return { kind: "automations" };
  if (rest.length === 2 && rest[0] === "automations") return { kind: "automation", id: rest[1] };
  if (rest.length === 2 && rest[0] === "items") return { kind: "item", id: rest[1] };
  if (rest.length === 2 && rest[0] === "reports") return { kind: "report", id: rest[1], ...versionOf(query) };
  if (rest.length >= 3 && rest[0] === "runs") return { kind: "result", run: rest[1], path: rest.slice(2).join("/") };
  return undefined;
}
function talkRoute(id: string, rest: readonly string[], query: URLSearchParams): Route {
  const goal = query.get("goal"), card = query.get("card"), side = sideOf(rest, query) ?? (rest.length === 0 && goal ? ({ kind: "item", id: goal } as const) : undefined);
  const session = query.get("session"), message = query.get("message");
  if (session && message && !side && !card) return { name: "talk", id, message: { session, id: message } };
  return { name: "talk", id, ...(side ? { side } : {}), ...(card ? { card } : {}) };
}
function sidePath(side: SideItem): { path: string; query: Record<string, string> } {
  if (side.kind === "agent") return { path: "/me", query: {} };
  if (side.kind === "notebook") return { path: "/notebook", query: {} };
  if (side.kind === "entry") return { path: `/notebook/${encodeURIComponent(side.id)}`, query: {} };
  if (side.kind === "agent-settings") return { path: "/settings", query: {} };
  if (side.kind === "activity") return { path: "/activity", query: {} };
  if (side.kind === "automations") return { path: "/automations", query: {} };
  if (side.kind === "automation") return { path: `/automations/${encodeURIComponent(side.id)}`, query: {} };
  if (side.kind === "item") return { path: `/items/${encodeURIComponent(side.id)}`, query: {} };
  if (side.kind === "report") return { path: `/reports/${encodeURIComponent(side.id)}`, query: side.version ? { v: String(side.version) } : {} };
  return { path: `/runs/${segs(side.run, ...side.path.split("/"))}`, query: {} };
}

export function href(route: Route): string {
  switch (route.name) {
    case "article": return `#/feed/a/${encodeURIComponent(route.id)}`;
    case "feed": return route.view ? `#/feed?view=${route.view}` : "#/feed";
    case "scenario": return `#/scenarios/${encodeURIComponent(route.id)}`;
    case "home": return "#/";
    case "thread": return `#/threads/${segs(route.agent, route.id)}${route.talk ? "/talk" : ""}`;
    case "setting": return route.page === "me" ? "#/me" : `#/settings/${segs(...pageParts(route.page))}`;
    case "talk": { const side = route.side ? sidePath(route.side) : { path: "", query: {} }, query = new URLSearchParams({ ...side.query, ...(route.card ? { card: route.card } : {}), ...(route.message ? { session: route.message.session, message: route.message.id } : {}) }).toString(); return `#/talk/${encodeURIComponent(route.id)}${side.path}${query ? `?${query}` : ""}`; }
    case "file": return `#/desk/${segs(route.repo, ...route.path.split("/"))}${route.commit === undefined ? "" : `?${new URLSearchParams({ commit: route.commit })}`}`;
    case "result": return `#/runs/${segs(route.run, ...route.path.split("/"))}`;
    case "view": return `#/views/${encodeURIComponent(route.id)}`;
    case "report": return `#/reports/${encodeURIComponent(route.id)}${route.version ? `?v=${route.version}` : ""}`;
    case "goal": case "item": return `#/${SEGMENT[route.name]}/${encodeURIComponent(route.id)}`;
    case "todos": return !route.panel ? (route.first ? "#/todos?at=first" : "#/todos") : `#/todos?${new URLSearchParams(route.panel.kind === "detail" ? { detail: route.panel.id } : route.panel.card ? { chat: route.panel.agent, card: route.panel.card } : { chat: route.panel.agent })}`;
    case "talks": return route.card ? `#/talk?${new URLSearchParams({ card: route.card })}` : "#/talk";
    default: return `#/${route.name}`;
  }
}

export const isList = (route: Route) => route.name === "feed" || route.name === "scenarios" || (LISTS as readonly string[]).includes(route.name);
export const isFrame = (route: Route) =>
  route.name === "goal" || route.name === "item" || route.name === "report" || route.name === "file" || route.name === "result" || route.name === "view" ||
  (route.name === "todos" && route.panel?.kind === "detail") || (route.name === "setting" && route.page.startsWith("device/"));
export function sideOfFrame(route: Route): SideItem | undefined {
  if (route.name === "goal" || route.name === "item") return { kind: "item", id: route.id };
  if (route.name === "report") return { kind: "report", id: route.id, ...(route.version ? { version: route.version } : {}) };
  return route.name === "result" ? { kind: "result", run: route.run, path: route.path } : undefined;
}
export function chatSideOf(route: Route, stack: readonly string[]): Route | null {
  const side = sideOfFrame(route);
  if (!side) return null;
  const base = baseOf(route, stack);
  return base.name === "talk" ? { name: "talk", id: base.id, side, ...(base.card ? { card: base.card } : {}) } : null;
}
export function baseOf(route: Route, stack: readonly string[]): Route {
  if (!isFrame(route)) return route;
  for (let i = stack.length - 2; i >= 0; i -= 1) { const below = parse(stack[i]); if (!isFrame(below)) return below; }
  const earlier = stack.length >= 2 ? parse(stack[stack.length - 2]) : null;
  return earlier ? baseOf(earlier, stack.slice(0, -1)) : defaultListFor(route);
}

const DEFAULT_LIST: Partial<Record<Route["name"], Route>> = { thread: { name: "threads" }, setting: { name: "settings" }, file: { name: "desk" }, view: { name: "desk" }, talk: { name: "talks" } };
export const defaultListFor = (route: Route): Route =>
  route.name === "setting" && isFrame(route) ? { name: "setting", page: "devices" } : (DEFAULT_LIST[route.name] ?? { name: "todos" });
// Short-lived phone pages keep their owning screen mounted, including its draft and selection.
export function pageOf(hash: string) {
  const page = new URLSearchParams(hash.split("?")[1]).get("page");
  if (!page) return null;
  if (page === "search" && !WORK_ONLY) return page;
  const route = parse(hash);
  if (WORK_ONLY) return page === "bell" ? page : null;
  if (homeList(route) && page === "related") return relatedIn(hash) ? page : null;
  if (route.name === "feed" && page === "compose") return page;
  if (route.name === "setting" && route.page === "me" && (page === "profile" || page === "notices")) return page;
  if ((route.name === "nodes" || (route.name === "setting" && route.page === "device")) && page === "join") return page;
  if (route.name === "setting" && route.page === "devices" && page === "pair") return page;
  return route.name === "setting" && isFrame(route) && ["rename", "keeper", "renew", "remove"].includes(page) ? page : null;
}
const relatedIn = (hash: string) => new URLSearchParams(hash.split("?")[1]).get("goal");
/** The goal whose connection view the address names: a page on a phone, the card beside the list on a wide window. */
export const relatedGoal = (hash: string) => pageOf(hash) === "related" ? relatedIn(hash) : null;
export const relatedHref = (goal: string) => `#/talk?${new URLSearchParams({ goal, page: "related" })}`;
export function openPage(page: string) {
  const [path, query] = href(parse(currentHash())).split("?"), params = new URLSearchParams(query);
  params.set("page", page);
  navigate(`${path}?${params}`);
}
export interface NavState { readonly stack: readonly string[]; readonly scroll: Readonly<Record<string, number>>; }
const currentHash = () => window.location.hash || href(parse(""));
export type Destination = "home" | "feed" | "desk" | "settings";
const roots = { home: WORK_ONLY ? "#/todos" : "#/talk", feed: "#/feed", desk: "#/desk", settings: "#/me" };
const sessionKey = "lina-app:paths";
const positions = new Map<string, NavState["scroll"]>();
type Paths = Partial<Record<Destination, readonly string[]>>;
let paths: Paths = {}, active: Destination = "home";
// The saved paths and each history entry name the sign-in that visited them, by its id and never by its token; null is
// nobody. The address the window stands on when someone signs in becomes theirs; Back opens no other entry of nobody.
type SignIn = string | null;
let signIn: SignIn = null;
const signInNow = (): SignIn => (readToken() === null ? null : readStorage(SIGN_IN_KEY) ?? "");
const foreign = (kept: { readonly signIn?: SignIn }) => kept.signIn !== null && kept.signIn !== signIn;
const entryAt = (i: number) => ({ i, signIn });
export const activeTab = () => active;
export const tabFor = (route: Route): Destination => route.name === "feed" || route.name === "article" ? "feed" : route.name === "desk" || route.name === "file" || route.name === "view" ? "desk" : tabOf(route) === "status" || route.name === "scenario" || route.name === "scenarios" ? "settings" : "home";
export const homeList = (route: Route) => route.name === "talks" || route.name === "threads" || (WORK_ONLY && route.name === "todos" && !route.panel);
export const tabRoot = (route: Route) => homeList(route) || route.name === "feed" || route.name === "desk" || (route.name === "setting" && route.page === "me");
export const homeAgent = () => new URLSearchParams(paths.home?.[0]?.split("?")[1]).get("agent");
export const currentPath = () => paths[active] ?? [currentHash()];
const depthOf = (tab: Destination, stack: readonly string[]) => stack.length - (tab === "home" ? 1 : 0);
let ownBack = false, shownDepth = 0;
export function nextPath(path: readonly string[], hash: string, pick = false): readonly string[] {
  const found = path.indexOf(hash);
  if (found >= 0) return path.slice(0, found + 1);
  if (pick) return [path[0], hash];
  if (path.length < 6) return [...path, hash];
  // To-dos under a long path stay: they are the root of their own tab on a phone.
  const drop = parse(path[1]).name === "todos" ? 2 : 1;
  return [...path.slice(0, drop), ...path.slice(drop + 1), hash];
}
let recent: Partial<Record<Destination, string[]>> = {};
export const recentFor = (tab: Destination) => recent[tab] ?? [];
function remember(tab: Destination, stack: readonly string[]) {
  const route = parse(stack[stack.length - 1]);
  const last = stack[stack.length - 1];
  if (!pageOf(last) && (route.name === "talk" || route.name === "thread" || route.name === "file" || route.name === "article" || route.name === "setting")) {
    const address = route.name === "talk" ? href({ name: "talk", id: route.id }) : route.name === "thread" ? href({ name: "thread", agent: route.agent, id: route.id }) : last;
    recent[tab] = [address, ...recentFor(tab).filter(hash => hash !== address)].slice(0, 5);
  }
  active = tab;
  paths = { ...paths, [tab]: stack };
  writeJson("session", sessionKey, { active, paths, signIn });
}
/** Someone left and nobody signed in since. What still ends for them, as a late answer, moves this window nowhere. */
let left = false;
/** Drops where the person who leaves has been and stands at the root. What was opened since, with nobody signed in, stays. */
export function forgetPaths() {
  if (signIn === null) return;
  signIn = null; left = true; paths = {}; recent = {}; positions.clear(); pending = null;
  commit({ tab: "home", stack: [roots.home], direction: "none" }, history.state?.i ?? 0);
}
/** The person who signed in goes on from where this window stands. */
export function claimPaths() {
  left = false;
  if (signIn === signInNow()) return;
  signIn = signInNow();
  writeJson("session", sessionKey, { active, paths, signIn });
  history.replaceState(entryAt(shownDepth), "");
}
/** An address of Settings as it reads today, so that no entry Back returns to keeps one of a removed page. */
function living(hash: string) {
  if (parse(hash).name !== "settings") return hash;
  const page = pageOf(hash);
  return page ? `#/settings?page=${page}` : "#/settings";
}
function externalAddress(hash: string) {
  if (WORK_ONLY && isHiddenInWork(parse(hash, false).name)) return "#/";
  const route = parse(hash);
  return (route.name === "feed" || (route.name === "todos" && hash.startsWith("#/talk?"))) && !pageOf(hash) ? href(route) : living(hash);
}
function startSession() {
  signIn = signInNow(); left = false;
  shownDepth = history.state?.i ?? 0;
  paths = {}; positions.clear(); pending = null; ownBack = false;
  const hash = currentHash(), route = parse(hash);
  const saved = readJson<{ active: Destination; paths: Paths; signIn?: SignIn } | null>("session", sessionKey, null);
  // Only an entry this app wrote can be the former person's; an address opened from outside has no depth.
  const former = Number.isInteger(history.state?.i) && (foreign(history.state) || (saved !== null && foreign(saved)));
  if (saved && !former && Number.isInteger(history.state?.i) && saved.paths?.[saved.active]?.at(-1) === hash) {
    active = saved.active;
    paths = Object.fromEntries(Object.entries(saved.paths).map(([tab, stack]) => [tab, stack.map(living)]));
    // What nobody signed in had opened is now this person's.
    writeJson("session", sessionKey, { active, paths, signIn });
    history.replaceState(entryAt(shownDepth), "", living(hash) === hash ? undefined : living(hash));
    return;
  }
  const target = former ? roots.home : externalAddress(hash);
  shownDepth = 0;
  remember(tabFor(former ? parse(target) : route), [target]);
  history.replaceState(entryAt(0), "", window.location.hash ? target : undefined);
}
type ScrollReader = () => Record<string, number>;
let readScroll: ScrollReader = () => ({});
export const onSaveScroll = (reader: ScrollReader) => { readScroll = reader; };
export type Direction = "push" | "pop" | "none" | "tab";
export const directionOf = (from: readonly string[], to: readonly string[]): Direction => (to.length > from.length ? "push" : to.length < from.length ? "pop" : "none");
export type Motion = (direction: Direction, apply: () => Promise<void>) => void;
const instant: Motion = (_d, apply) => void apply();
let motion: Motion = instant;
export const onStackMotion = (next: Motion | null) => { motion = next ?? instant; };
const listeners = new Set<(direction?: Direction) => void>();

let opensAgain = 0;
export const openedAgain = () => opensAgain;

// A browser entry is only a depth. Switching tabs reuses the depths already
// available. Only a user navigation that needs more slots can push entries.
type Move = { tab: Destination; stack: readonly string[]; direction: Direction };
let pending: Move | null = null;
function commit({ tab, stack, direction }: Move, depth: number) {
  shownDepth = depth;
  remember(tab, stack);
  history.replaceState(entryAt(depth), "", stack[stack.length - 1]);
  for (const listener of listeners) listener(direction);
}
function move(tab: Destination, stack: readonly string[], direction: Direction) {
  const depth = history.state?.i ?? 0;
  // A direct address has no physical entries beneath it. Never invent one on a replace.
  const target = tab === active ? Math.max(0, depth + stack.length - currentPath().length) : depthOf(tab, stack);
  positions.set(currentHash(), readScroll());
  const next = { tab, stack, direction };
  if (target < depth) {
    pending = next;
    const nav = (window as Window & { navigation?: {
      currentEntry?: { index: number };
      entries(): { index: number; key: string; sameDocument: boolean }[];
      traverseTo(key: string): unknown;
    } }).navigation;
    const entry = nav?.entries().find(item => item.index === (nav.currentEntry?.index ?? 0) + target - depth);
    if (nav && entry?.sameDocument) nav.traverseTo(entry.key);
    else history.go(target - depth);
    return;
  }
  for (let i = depth + 1; i <= target; ++i) history.pushState(entryAt(i), "", stack[stack.length - 1 - (target - i)]);
  commit(next, target);
}
/** Where a tab's kept path starts, once it has been opened. */
export const tabStart = (tab: Destination) => paths[tab]?.[0];
function homeStart() {
  const first = paths.home?.[0];
  return first && homeList(parse(first)) && !pageOf(first) ? first : roots.home;
}
function toTop() {
  for (const pane of document.querySelectorAll<HTMLElement>(".phone-main, .goals-body, .list-pane")) pane.scrollTop = 0;
}
export function selectTab(tab: Destination, first?: string) {
  if (left) return;
  if (!first && active === tab && currentPath().length === 1 && tabRoot(parse(currentHash()))) {
    toTop();
    return;
  }
  const stack = first || active === tab ? [first ?? roots[tab]] : paths[tab] ?? [roots[tab]];
  if (first) positions.delete(first);
  move(tab, stack, active === tab ? "none" : "tab");
}
const todosPath = (stack: readonly string[] = []) => stack.some(hash => parse(hash).name === "todos");
/** The phone bar shows to-dos as a tab of their own. They stand on Home's path above its list, where Home's own row opens them too. */
export const todosTab = () => active === "home" && todosPath(paths.home);
export function selectTodos() {
  if (left) return;
  if (todosTab() && currentHash() === "#/todos") return toTop();
  // Back from another tab, they open where they were left.
  if (active !== "home" && todosPath(paths.home)) return selectTab("home");
  move("home", [homeStart(), "#/todos"], todosTab() ? "none" : "tab");
}
/** The phone bar's Home. A path kept in to-dos belongs to the tab beside it. */
export function selectHome() {
  if (left) return;
  if (todosPath(paths.home)) move("home", [homeStart()], "tab");
  else selectTab("home");
}
function popped() {
  const depth = history.state?.i, direction = ownBack ? "pop" : "none";
  ownBack = false;
  if (pending) {
    const next = pending;
    pending = null;
    commit(next, depth ?? 0);
    return;
  }
  const hash = currentHash();
  if (typeof depth !== "number") {
    commit({ tab: tabFor(parse(hash)), stack: [externalAddress(hash)], direction: "none" }, 0);
    return;
  }
  // Nobody's entry was opened before the sign-in, and it may have been another person's sign-in.
  if (history.state.signIn !== signIn) {
    commit({ tab: "home", stack: [roots.home], direction: "none" }, 0);
    return;
  }
  const path = currentPath(), delta = shownDepth - depth;
  if (delta > 0) {
    const root = delta >= path.length;
    commit({ tab: root ? "home" : active, stack: root ? [roots.home] : path.slice(0, -delta), direction }, depth);
  } else if (hash !== path.at(-1)) {
    const tab = tabRoot(parse(hash)) ? tabFor(parse(hash)) : active;
    commit({ tab, stack: tab !== active ? [living(hash)] : nextPath(path, living(hash)), direction: "none" }, depth);
  }
}
/** `opened` is for what the person opened outside the app, as a notification: it opens on the token screen too. */
export function navigate(to: Route | string, options: { replace?: boolean; direction?: Direction; again?: boolean; pick?: Destination; opened?: boolean } = {}): void {
  if (left && !options.opened) return;
  const path = currentPath(), tab = options.pick ?? active;
  let hash = typeof to === "string" ? living(to) : href(to);
  if (hash === currentHash() && (!options.replace || options.again)) {
    if (options.again) opensAgain += 1;
    if (options.again || (typeof to !== "string" && to.name === "talk" && to.message)) for (const listener of listeners) listener("none");
    return;
  }
  if (options.pick) {
    const first = paths[tab]?.[0] ?? roots[tab];
    const stack = [tabRoot(parse(first)) ? first : roots[tab], hash];
    move(tab, stack, tab === active && path.length === 1 ? "push" : "none");
    return;
  }
  const search = pageOf(currentHash()) === "search";
  const from = !search && pageOf(currentHash()) && !pageOf(hash) ? path.filter(entry => !pageOf(entry)) : path;
  const side = !search && !WORK_ONLY && chatSideOf(parse(hash), [...from, hash]);
  if (side) hash = href(side);
  const switchView = parse(hash).name === "feed" && parse(currentHash()).name === "feed" && !pageOf(hash);
  const here = parse(currentHash()), next = parse(hash);
  const sibling = !search && !options.again && here.name === "talk" && next.name === "talk" && here.id !== next.id && !next.message && !next.card;
  const stack = nextPath((options.replace && (!search || pageOf(hash) === "search")) || switchView || sibling ? from.slice(0, -1) : from, hash);
  move(tab, stack, options.direction ?? directionOf(path, stack));
}
/** An address that only carried something in: its entry stands for where the app already was, one step above that entry. */
export function stayHere(): void {
  shownDepth += 1;
  // Before the app has started there is no such place yet, and it opens as without an address.
  history.replaceState(entryAt(shownDepth), "", paths[active]?.at(-1) ?? window.location.pathname + window.location.search);
}
export function openTodoPanel(panel: TodoPanel): void {
  const shown = parse(currentHash());
  navigate({ name: "todos", panel }, { replace: shown.name === "todos" && shown.panel !== undefined });
}
export function back() {
  if (left) return;
  ownBack = true;
  history.back();
}

function narrow() {
  const path = currentPath(), hash = currentHash(), route = parse(hash);
  // Settings links already follow the same parent hierarchy at both widths.
  if (path.length < 3 || route.name === "setting" || path.some(entry => pageOf(entry))) return;
  const stack = [path[0]];
  // A detail keeps the details under it and the screen they opened over, and to-dos stay a step of their own under both.
  let from = path.length - 1;
  while (from > 0 && isFrame(parse(path[from]))) from -= 1;
  const todos = path.slice(1, from).find(entry => parse(entry).name === "todos");
  if (todos && parse(path[from]).name !== "todos") stack.push(todos);
  stack.push(...path.slice(Math.max(from, 1), -1));
  if (route.name === "talk" && route.side) stack.push(href({ name: "talk", id: route.id }));
  if (route.name === "scenario") stack.push("#/scenarios");
  stack.push(hash);
  if (stack.length < path.length && depthOf(active, stack) <= history.state?.i) move(active, stack, "none");
}

export function useNav(): { route: Route; state: NavState; hash: string } {
  const read = () => ({ route: parse(currentHash()), state: { stack: currentPath(), scroll: positions.get(currentHash()) ?? {} }, hash: currentHash(), again: opensAgain, tab: active });
  const [nav, setNav] = useState(() => { startSession(); return read(); }), shown = useRef(nav), committed = useRef(nav), settle = useRef<(() => void) | null>(null);
  useLayoutEffect(() => { committed.current = nav; settle.current?.(); settle.current = null; }, [nav]);
  useLayoutEffect(() => {
    const update = (direction?: Direction) => {
      const next = read();
      if (next.hash === shown.current.hash && next.state.stack.length === shown.current.state.stack.length && next.again === shown.current.again && next.tab === shown.current.tab && !(next.route.name === "talk" && next.route.message && direction === "none")) return;
      const way = direction ?? directionOf(shown.current.state.stack, next.state.stack);
      shown.current = next;
      motion(way, () => new Promise<void>((resolve) => { if (committed.current === shown.current) return resolve(); settle.current?.(); settle.current = resolve; setNav(shown.current); }));
    };
    const onHistory = (event: Event) => {
      if (event.type === "popstate" || currentHash() !== currentPath().at(-1)) popped();
    };
    const media = window.matchMedia?.("(min-width: 900px)");
    const resize = () => { if (!media?.matches) narrow(); };
    media?.addEventListener?.("change", resize);
    listeners.add(update); window.addEventListener("popstate", onHistory); window.addEventListener("hashchange", onHistory);
    return () => { media?.removeEventListener?.("change", resize); listeners.delete(update); window.removeEventListener("popstate", onHistory); window.removeEventListener("hashchange", onHistory); settle.current?.(); };
  }, []);
  return nav;
}

export const plainClick = (event: MouseEvent) => !event.defaultPrevented && event.button === 0 && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey;
export function linkClick(event: MouseEvent, pick?: Destination): void {
  if (!plainClick(event)) return;
  const target = ((event.currentTarget as HTMLAnchorElement | null) ?? null)?.getAttribute("href");
  if (!target || !target.startsWith("#/")) return;
  event.preventDefault(); navigate(target, { pick });
}
