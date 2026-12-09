import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { WORK_ONLY } from "./mode";
import type { SideItem } from "./side";

export type ListName = "settings" | "talks" | "todos" | "desk";

export type TodoPanel = { readonly kind: "chat"; readonly agent: string; readonly card?: string } | { readonly kind: "detail"; readonly id: string };
export type Route =
  | { readonly name: "home" }
  | { readonly name: Exclude<ListName, "todos"> }
  /** The to-do list, its panel open beside it when the address names one (`#/todos?chat=<agent>&card=<id>`, `?detail=<id>`). */
  | { readonly name: "todos"; readonly panel?: TodoPanel }
  | { readonly name: "goal" | "item"; readonly id: string }
  /**
   * `talk` is the owner's own window on one agent (`#/talk/<agent>`); `talks` (`#/talk`) lists the agents. `side` is what
   * that agent's sidebar shows beside the window (lina-app#514): `/me`, `/activity`, `/items/<id>`, `/reports/<id>`
   * (`?v=<n>`) or `/runs/<run>/<path>`. `card` opens the window at that item's card (`#/talk/<agent>?card=<id>`,
   * lina-app#386) and may accompany a side path.
   */
  | { readonly name: "talk"; readonly id: string; readonly side?: SideItem; readonly card?: string }
  /** A list the settings push (`#/settings/runner/codex/model`): `page` is the path after `settings/`. */
  | { readonly name: "setting"; readonly page: string }
  /** A report in the viewer (`#/reports/<id>`), or one earlier version of it (`?v=<n>`, lina-app#50). */
  | { readonly name: "report"; readonly id: string; readonly version?: number }
  /** One Desk file, shown in place (`#/desk/<repo>/<path>`, lina-app#79). */
  | { readonly name: "file"; readonly repo: string; readonly path: string }
  /** One file a run uploaded, shown in place (`#/runs/<run>/<name>`, lina-app#479). */
  | { readonly name: "result"; readonly run: string; readonly path: string };

const LISTS: readonly ListName[] = ["settings", "talks", "todos", "desk"];

const RETIRED_LISTS: Readonly<Record<string, Route>> = { home: { name: "todos" }, running: { name: "todos" }, inbox: { name: "todos" }, today: { name: "todos" }, due: { name: "todos" }, goals: { name: "todos" }, done: { name: "todos" }, status: { name: "settings" } };
const PATHS: Record<string, Route["name"]> = { agents: "talk", goals: "goal", items: "item", cards: "item", group: "item", talk: "talk" };
const SEGMENT: Record<string, string> = { goal: "goals", item: "items", talk: "talk" };

const HIDDEN_IN_WORK: ReadonlySet<Route["name"]> = new Set(["talks", "talk", "settings", "setting", "report", "desk", "file"]);

export function isHiddenInWork(name: Route["name"]): boolean {
  return HIDDEN_IN_WORK.has(name);
}

export type Tab = "talk" | "work" | "status";

export function tabOf(route: Route): Tab {
  if (route.name === "talks" || route.name === "talk") return "talk";
  return route.name === "settings" || route.name === "setting" ? "status" : "work";
}

export function parse(hash: string, workOnly: boolean = WORK_ONLY): Route {

  const root: Route = { name: workOnly ? "todos" : "talks" };
  if (hash === "") return root;
  const [path, query = ""] = hash.replace(/^#\/?/, "").split("?");
  const parts = path.split("/").filter(Boolean).map(decodeURIComponent);
  let route: Route = root;
  if (parts.length === 0) route = root;
  else if (parts.length === 1 && Object.hasOwn(RETIRED_LISTS, parts[0])) route = RETIRED_LISTS[parts[0]];
  else if (parts.length === 1 && parts[0] === "todos") {
    const panel = new URLSearchParams(query);
    const [chat, card, detail] = [panel.get("chat"), panel.get("card"), panel.get("detail")];
    route = chat ? { name: "todos", panel: card ? { kind: "chat", agent: chat, card } : { kind: "chat", agent: chat } } : detail ? { name: "todos", panel: { kind: "detail", id: detail } } : { name: "todos" };
  } else if (parts.length === 1 && parts[0] === "talk") route = { name: "talks" };
  else if (parts.length >= 2 && parts[0] === "talk") route = talkRoute(parts[1], parts.slice(2), new URLSearchParams(query));
  else if (parts.length === 1 && (LISTS as readonly string[]).includes(parts[0]) && parts[0] !== "talks") route = { name: parts[0] as ListName };
  else if (parts[0] === "settings") route = { name: "setting", page: parts.slice(1).join("/") };
  else if (parts[0] === "desk" && parts.length >= 3) route = { name: "file", repo: parts[1], path: parts.slice(2).join("/") };
  else if (parts[0] === "runs" && parts.length >= 3) route = { name: "result", run: parts[1], path: parts.slice(2).join("/") };
  else if (parts.length === 2 && parts[0] === "reports") {
    const version = new URLSearchParams(query).get("v");
    route = version && /^[1-9]\d*$/.test(version) ? { name: "report", id: parts[1], version: Number(version) } : { name: "report", id: parts[1] };
  } else {
    const name = PATHS[parts[0]];
    if (parts.length === 2 && name && name !== "home") route = { name, id: parts[1] } as Route;
  }
  return workOnly && isHiddenInWork(route.name) ? { name: "todos" } : route;
}

function sideOf(rest: readonly string[], query: URLSearchParams): SideItem | undefined {
  if (rest.length === 1 && rest[0] === "me") return { kind: "agent" };
  if (rest.length === 1 && rest[0] === "activity") return { kind: "activity" };
  if (rest.length === 2 && rest[0] === "items") return { kind: "item", id: rest[1] };
  if (rest.length === 2 && rest[0] === "reports") {
    const version = query.get("v");
    return version && /^[1-9]\d*$/.test(version) ? { kind: "report", id: rest[1], version: Number(version) } : { kind: "report", id: rest[1] };
  }
  if (rest.length >= 3 && rest[0] === "runs") return { kind: "result", run: rest[1], path: rest.slice(2).join("/") };
  return undefined;
}

function talkRoute(id: string, rest: readonly string[], query: URLSearchParams): Route {
  const goal = query.get("goal");
  const side = sideOf(rest, query) ?? (rest.length === 0 && goal ? ({ kind: "item", id: goal } as const) : undefined);
  const card = query.get("card");
  return { name: "talk", id, ...(side ? { side } : {}), ...(card ? { card } : {}) };
}

function sidePath(side: SideItem): { path: string; query: Record<string, string> } {
  if (side.kind === "agent") return { path: "/me", query: {} };
  if (side.kind === "activity") return { path: "/activity", query: {} };
  if (side.kind === "item") return { path: `/items/${encodeURIComponent(side.id)}`, query: {} };
  if (side.kind === "report") return { path: `/reports/${encodeURIComponent(side.id)}`, query: side.version ? { v: String(side.version) } : {} };
  return { path: `/runs/${[side.run, ...side.path.split("/")].map(encodeURIComponent).join("/")}`, query: {} };
}

function talkHref(route: Extract<Route, { name: "talk" }>): string {
  const side = route.side ? sidePath(route.side) : { path: "", query: {} };
  const query = new URLSearchParams({ ...side.query, ...(route.card ? { card: route.card } : {}) }).toString();
  return `#/talk/${encodeURIComponent(route.id)}${side.path}${query ? `?${query}` : ""}`;
}

export function href(route: Route): string {
  if (route.name === "home") return "#/";
  if (route.name === "setting") return `#/settings/${route.page.split("/").map(encodeURIComponent).join("/")}`;
  if (route.name === "talk") return talkHref(route);
  if (route.name === "file") return `#/desk/${[route.repo, ...route.path.split("/")].map(encodeURIComponent).join("/")}`;
  if (route.name === "result") return `#/runs/${[route.run, ...route.path.split("/")].map(encodeURIComponent).join("/")}`;
  if (route.name === "report") return `#/reports/${encodeURIComponent(route.id)}${route.version ? `?v=${route.version}` : ""}`;
  if ("id" in route) return `#/${SEGMENT[route.name]}/${encodeURIComponent(route.id)}`;
  if (route.name === "todos" && route.panel) {
    const panel = route.panel;
    return `#/todos?${new URLSearchParams(panel.kind === "detail" ? { detail: panel.id } : panel.card ? { chat: panel.agent, card: panel.card } : { chat: panel.agent })}`;
  }
  if (route.name === "talks") return "#/talk";
  return `#/${route.name}`;
}

export function isList(route: Route): boolean {
  return (LISTS as readonly string[]).includes(route.name);
}

export function isFrame(route: Route): boolean {
  return route.name === "goal" || route.name === "item" || route.name === "report" || route.name === "file" || route.name === "result";
}

export function sideOfFrame(route: Route): SideItem | undefined {
  if (route.name === "goal" || route.name === "item") return { kind: "item", id: route.id };
  if (route.name === "report") return route.version ? { kind: "report", id: route.id, version: route.version } : { kind: "report", id: route.id };
  if (route.name === "result") return { kind: "result", run: route.run, path: route.path };
  return undefined;
}

export function chatSideOf(route: Route, stack: readonly string[]): Route | null {
  const side = sideOfFrame(route);
  if (!side) return null;
  const base = baseOf(route, stack);
  return base.name === "talk" ? { name: "talk", id: base.id, side, ...(base.card ? { card: base.card } : {}) } : null;
}

export function baseOf(route: Route, stack: readonly string[]): Route {
  if (!isFrame(route)) return route;
  for (let index = stack.length - 2; index >= 0; index -= 1) {
    const below = parse(stack[index]);
    if (!isFrame(below)) return below;
  }

  const earlier = stack.length >= 2 ? parse(stack[stack.length - 2]) : null;
  if (earlier) return baseOf(earlier, stack.slice(0, -1));
  return defaultListFor(route);
}

const DEFAULT_LIST: Partial<Record<Route["name"], Route>> = { setting: { name: "settings" }, file: { name: "desk" }, talk: { name: "talks" } };
export const defaultListFor = (route: Route): Route => DEFAULT_LIST[route.name] ?? { name: "todos" };

export interface NavState {
  readonly stack: readonly string[];
  readonly scroll: Readonly<Record<string, number>>;
}

function currentHash(): string {
  return window.location.hash || href(parse(""));
}

function rewriteHiddenHash(): void {
  if (!WORK_ONLY) return;
  const hash = currentHash();
  if (!isHiddenInWork(parse(hash, false).name)) return;
  const home = href({ name: "home" });
  if (hash === home) return;
  const current = readState();
  const stack = current.stack.map((entry) => (isHiddenInWork(parse(entry, false).name) ? home : entry));
  window.history.replaceState({ stack: stack.length ? stack : [home], scroll: current.scroll }, "", home);
}

function rewriteFrameOverChat(): void {
  if (WORK_ONLY) return;
  const current = readState();
  const side = chatSideOf(parse(currentHash()), current.stack);
  if (!side) return;
  const target = href(side);
  window.history.replaceState({ stack: [...current.stack.slice(0, -1), target], scroll: current.scroll }, "", target);
}

function readState(): NavState {
  const state = window.history.state as Partial<NavState> | null;
  return { stack: state?.stack ?? [currentHash()], scroll: state?.scroll ?? {} };
}

type ScrollReader = () => Record<string, number>;
let readScroll: ScrollReader = () => ({});

export function onSaveScroll(reader: ScrollReader): void {
  readScroll = reader;
}

export type Direction = "push" | "pop" | "none";

export function directionOf(from: readonly string[], to: readonly string[]): Direction {
  if (to.length > from.length) return "push";
  if (to.length < from.length) return "pop";
  return "none";
}

export type Motion = (direction: Direction, apply: () => Promise<void>) => void;
const instant: Motion = (_direction, apply) => void apply();
let motion: Motion = instant;

export function onStackMotion(next: Motion | null): void {
  motion = next ?? instant;
}

const listeners = new Set<(direction?: Direction) => void>();

export function navigate(to: Route | string, options: { replace?: boolean; direction?: Direction } = {}): void {
  const hash = typeof to === "string" ? to : href(to);
  const current = readState();
  window.history.replaceState({ ...current, scroll: readScroll() }, "");
  if (hash === currentHash() && !options.replace) return;
  const stack = options.replace ? [...current.stack.slice(0, -1), hash] : [...current.stack, hash];
  const next: NavState = { stack, scroll: {} };
  if (options.replace) window.history.replaceState(next, "", hash);
  else window.history.pushState(next, "", hash);
  const direction = options.direction ?? directionOf(current.stack, stack);
  for (const listener of listeners) listener(direction);
}

export function openTodoPanel(panel: TodoPanel): void {
  const shown = parse(currentHash());
  navigate({ name: "todos", panel }, { replace: shown.name === "todos" && shown.panel !== undefined });
}

let ownBack = false;

export function back(): void {
  ownBack = true;
  window.history.back();
}

export function useNav(): { route: Route; state: NavState; hash: string } {
  const read = () => {
    rewriteHiddenHash();
    rewriteFrameOverChat();
    return { route: parse(currentHash()), state: readState(), hash: currentHash() };
  };
  const [nav, setNav] = useState(read);
  const shown = useRef(nav);
  const committed = useRef(nav);
  const settle = useRef<(() => void) | null>(null);

  useLayoutEffect(() => {
    committed.current = nav;
    settle.current?.();
    settle.current = null;
  }, [nav]);
  useEffect(() => {
    const update = (direction?: Direction) => {
      const next = read();

      if (next.hash === shown.current.hash && next.state.stack.length === shown.current.state.stack.length) return;
      const way = direction ?? directionOf(shown.current.state.stack, next.state.stack);
      shown.current = next;
      motion(
        way,
        () =>
          new Promise<void>((resolve) => {

            if (committed.current === shown.current) {
              resolve();
              return;
            }
            settle.current?.();
            settle.current = resolve;

            setNav(shown.current);
          }),
      );
    };

    const onHistory = (event: Event) => {
      const ours = ownBack;
      if (event.type === "popstate") ownBack = false;
      update(event.type === "popstate" && !ours ? "none" : undefined);
    };
    listeners.add(update);
    window.addEventListener("popstate", onHistory);
    window.addEventListener("hashchange", onHistory);
    return () => {
      listeners.delete(update);
      window.removeEventListener("popstate", onHistory);
      window.removeEventListener("hashchange", onHistory);
      settle.current?.();
    };
  }, []);
  return nav;
}

export function linkClick(event: MouseEvent): void {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const anchor = (event.currentTarget as HTMLAnchorElement | null) ?? null;
  const target = anchor?.getAttribute("href");
  if (!target || !target.startsWith("#/")) return;
  event.preventDefault();
  navigate(target);
}
