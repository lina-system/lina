import { createContext, type ComponentChildren } from "preact";
import { useContext, useLayoutEffect, useMemo, useRef } from "preact/hooks";
import { back, href, linkClick, navigate, openTodoPanel, parse, plainClick, sideOfFrame, type Route } from "../router";
import { opened, popped, synced, type SideItem, type SideStack } from "../side";

export type OpenedFrom = "chat" | "panel";
export interface SideNav { readonly agent: string | null; stackOf(agent: string): SideStack; open(agent: string, item: SideItem, from: OpenedFrom): void; back(agent: string): void; close(agent: string, focusComposer?: boolean): void }

const NO_SIDE: SideNav = { agent: null, stackOf: () => [], open: () => {}, back: () => {}, close: () => {} };
export const SideNavCtx = createContext<SideNav>(NO_SIDE);
const FromCtx = createContext<OpenedFrom>("chat");
export const FromPanel = ({ children }: { children: ComponentChildren }) => <FromCtx.Provider value="panel">{children}</FromCtx.Provider>;
export const useSideNav = () => useContext(SideNavCtx);

function chatAddress(agent: string, route: Route, side?: SideItem): Route {
  const card = route.name === "talk" && route.id === agent ? route.card : undefined;
  return { name: "talk", id: agent, ...(side ? { side } : {}), ...(card ? { card } : {}) };
}

export function useSideNavFor(route: Route, history: readonly string[]): SideNav {
  const stacks = useRef(new Map<string, SideStack>()), shown = route.name === "talk" ? route : null;
  if (shown) stacks.current.set(shown.id, synced(stacks.current.get(shown.id) ?? [], shown.side));
  const latest = useRef({ route, history });
  latest.current = { route, history };
  const agent = shown?.id ?? null, focus = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (!focus.current || shown?.side) return;
    if (agent === focus.current) document.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea")?.focus();
    focus.current = null;
  }, [agent, shown?.side]);
  return useMemo<SideNav>(() => {
    const move = (id: string, stack: SideStack) => {
      stacks.current.set(id, stack);
      const { route: at } = latest.current;
      navigate(chatAddress(id, at, stack[stack.length - 1]), { replace: at.name === "talk" && at.id === id && at.side !== undefined });
    };
    return {
      agent,
      stackOf: (id) => stacks.current.get(id) ?? [],
      open: (id, item, from) => move(id, opened(stacks.current.get(id) ?? [], item, from)),
      back: (id) => move(id, popped(stacks.current.get(id) ?? [])),
      close: (id, focusComposer) => {
        focus.current = focusComposer ? id : null;
        stacks.current.delete(id);
        const { route: at, history: entries } = latest.current, plain = href(chatAddress(id, at));
        if (entries.length > 1 && entries[entries.length - 2] === plain) back(); else navigate(plain, { replace: true, direction: "pop" });
      },
    };
  }, [agent]);
}

function openAlone(item: SideItem): void {
  const shown = parse(window.location.hash);
  if (item.kind === "item") return shown.name === "todos" ? openTodoPanel({ kind: "detail", id: item.id }) : navigate({ name: "item", id: item.id });
  if (item.kind === "report") return navigate({ name: "report", id: item.id, ...(item.version ? { version: item.version } : {}) }, { replace: shown.name === "report" });
  if (item.kind === "result") navigate({ name: "result", run: item.run, path: item.path }, { replace: shown.name === "result" });
}

export function useOpen(): (item: SideItem) => void {
  const nav = useSideNav(), from = useContext(FromCtx);
  return (item) => (nav.agent ? nav.open(nav.agent, item, from) : openAlone(item));
}

export function useLinkClick(): (event: MouseEvent) => void {
  const open = useOpen(), nav = useSideNav();
  return (e) => {
    const target = (e.currentTarget as HTMLAnchorElement | null)?.getAttribute("href");
    const item = nav.agent && target?.startsWith("#/") ? sideOfFrame(parse(target)) : undefined;
    if (!item || !plainClick(e)) return linkClick(e);
    e.preventDefault(); open(item);
  };
}
