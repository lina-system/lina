/**
 * What an agent's sidebar shows (lina-app#514). The agent's page is the bottom of every stack; a goal, a to-do, a work
 * card, a report, the activity or a file a run uploaded sits above it.
 */
export type SideItem =
  | { readonly kind: "agent" }
  | { readonly kind: "activity" }
  /** A goal, a to-do or a work card: the one item screen. */
  | { readonly kind: "item"; readonly id: string }
  | { readonly kind: "report"; readonly id: string; readonly version?: number }
  /** A file a run uploaded. */
  | { readonly kind: "result"; readonly run: string; readonly path: string };

/** Empty: the sidebar is closed. Otherwise its first entry is the agent's page. */
export type SideStack = readonly SideItem[];

const AGENT_PAGE: SideItem = { kind: "agent" };

export function sameSide(a: SideItem | undefined, b: SideItem | undefined): boolean {
  if (!a || !b || a.kind !== b.kind) return a === b;
  switch (a.kind) {
    case "item":
      return a.id === (b as typeof a).id;
    case "report":
      return a.id === (b as typeof a).id && a.version === (b as typeof a).version;
    case "result":
      return a.run === (b as typeof a).run && a.path === (b as typeof a).path;
    default:
      return true;
  }
}

/** The stack an item opened from outside the sidebar makes: the agent's page, and the item above it. */
export function under(item: SideItem): SideStack {
  return item.kind === "agent" ? [AGENT_PAGE] : [AGENT_PAGE, item];
}

/**
 * The stack after `item` is opened. From the chat (or anywhere outside the sidebar) it starts over from the agent's page.
 * From inside an open sidebar the item goes on top; a report at another version replaces the report on top instead.
 */
export function opened(stack: SideStack, item: SideItem, from: "chat" | "panel"): SideStack {
  if (from === "chat" || stack.length === 0) return under(item);
  const top = stack[stack.length - 1];
  if (sameSide(top, item)) return stack;
  if (item.kind === "agent") return [AGENT_PAGE];
  if (top.kind === "report" && item.kind === "report" && top.id === item.id) return [...stack.slice(0, -1), item];
  return [...stack, item];
}

/** One step back, never below the agent's page. */
export function popped(stack: SideStack): SideStack {
  return stack.length > 1 ? stack.slice(0, -1) : stack;
}

/**
 * The stack once the address names `top` (the address is the truth for the top): no top closes and clears; the same top
 * keeps the stack; the entry below the top is a step back; anything else starts from the agent's page.
 */
export function synced(stack: SideStack, top: SideItem | undefined): SideStack {
  if (!top) return [];
  if (sameSide(stack[stack.length - 1], top)) return stack;
  if (stack.length > 1 && sameSide(stack[stack.length - 2], top)) return popped(stack);
  return under(top);
}
