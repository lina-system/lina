import { createContext, type ComponentChildren } from "preact";
import { useContext, useMemo, useRef } from "preact/hooks";
import { back, href, linkClick, navigate, openTodoPanel, parse, sideOfFrame, type Route } from "../router";
import { opened, popped, synced, type SideItem, type SideStack } from "../side";

/** Where an item was opened from: the chat, or the sidebar itself (lina-app#514). */
export type OpenedFrom = "chat" | "panel";

/**
 * The sidebar's navigation (lina-app#514). `agent` is the agent whose chat is the screen, else null: only a chat has a
 * sidebar. Each agent keeps its own stack; the address says which entry is on top.
 */
export interface SideNav {
  readonly agent: string | null;
  stackOf(agent: string): SideStack;
  open(agent: string, item: SideItem, from: OpenedFrom): void;
  back(agent: string): void;
  close(agent: string): void;
}

const NO_SIDE: SideNav = { agent: null, stackOf: () => [], open: () => {}, back: () => {}, close: () => {} };

export const SideNavCtx = createContext<SideNav>(NO_SIDE);
const FromCtx = createContext<OpenedFrom>("chat");

/** Everything drawn inside the sidebar opens its items from the panel, on top of the stack. */
export function FromPanel({ children }: { children: ComponentChildren }) {
  return <FromCtx.Provider value="panel">{children}</FromCtx.Provider>;
}

export function useSideNav(): SideNav {
  return useContext(SideNavCtx);
}

function chatAddress(agent: string, route: Route, side?: SideItem): Route {
  const card = route.name === "talk" && route.id === agent ? route.card : undefined;
  return { name: "talk", id: agent, ...(side ? { side } : {}), ...(card ? { card } : {}) };
}

/**
 * The navigation of the screen shown. The stacks live in a ref, one per agent, and the shown agent's follows its address
 * (`synced`) on every route: a stack is cleared by closing, or by the plain conversation's address, and otherwise stays
 * while another agent's chat is shown. A move while this agent's sidebar is open replaces the history entry; opening it
 * from the plain conversation pushes one, so the browser's back returns to the plain conversation.
 */
export function useSideNavFor(route: Route, history: readonly string[]): SideNav {
  const stacks = useRef(new Map<string, SideStack>());
  const shown = route.name === "talk" ? route : null;
  if (shown) stacks.current.set(shown.id, synced(stacks.current.get(shown.id) ?? [], shown.side));
  const latest = useRef({ route, history });
  latest.current = { route, history };
  const agent = shown?.id ?? null;
  return useMemo<SideNav>(() => {
    const move = (id: string, stack: SideStack) => {
      stacks.current.set(id, stack);
      const { route: at } = latest.current;
      const open = at.name === "talk" && at.id === id && at.side !== undefined;
      navigate(chatAddress(id, at, stack[stack.length - 1]), { replace: open });
    };
    return {
      agent,
      stackOf: (id) => stacks.current.get(id) ?? [],
      open: (id, item, from) => move(id, opened(stacks.current.get(id) ?? [], item, from)),
      back: (id) => move(id, popped(stacks.current.get(id) ?? [])),
      close: (id) => {
        stacks.current.delete(id);
        const { route: at, history: entries } = latest.current;
        const plain = href(chatAddress(id, at));
        if (entries.length > 1 && entries[entries.length - 2] === plain) back();
        else navigate(plain, { replace: true });
      },
    };
  }, [agent]);
}

/** An item opened where there is no chat's sidebar: the to-do list's panel, or the standalone screen of that item. */
function openAlone(item: SideItem): void {
  const shown = parse(window.location.hash);
  switch (item.kind) {
    case "item":
      if (shown.name === "todos") return openTodoPanel({ kind: "detail", id: item.id });
      return navigate({ name: "item", id: item.id });
    case "report":
      return navigate({ name: "report", id: item.id, ...(item.version ? { version: item.version } : {}) }, { replace: shown.name === "report" });
    case "result":
      return navigate({ name: "result", run: item.run, path: item.path });
    default:
      return;
  }
}

/**
 * Opens an item (lina-app#514): in the sidebar of the agent whose chat is shown, from the chat or from the panel by where
 * this component stands; elsewhere (the to-do list and its panel, a standalone screen) as it always did.
 */
export function useOpen(): (item: SideItem) => void {
  const nav = useSideNav();
  const from = useContext(FromCtx);
  return (item) => (nav.agent ? nav.open(nav.agent, item, from) : openAlone(item));
}

/** Click handler for an in-app link: a link to a goal, a to-do, a report or a run's file opens by `useOpen`, any other as `linkClick`. */
export function useLinkClick(): (event: MouseEvent) => void {
  const open = useOpen();
  const nav = useSideNav();
  return (event) => {
    const target = (event.currentTarget as HTMLAnchorElement | null)?.getAttribute("href");
    const item = nav.agent && target?.startsWith("#/") ? sideOfFrame(parse(target)) : undefined;
    if (!item || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return linkClick(event);
    event.preventDefault();
    open(item);
  };
}
