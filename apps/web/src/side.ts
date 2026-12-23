export type SideItem =
  | { readonly kind: "agent" }
  | { readonly kind: "agent-settings" }
  | { readonly kind: "notebook" }
  | { readonly kind: "entry"; readonly id: string }
  | { readonly kind: "activity" }
  | { readonly kind: "automations" }
  | { readonly kind: "automation"; readonly id: string }
  /** A goal, a to-do, or a card: the one item screen. */
  | { readonly kind: "item"; readonly id: string }
  | { readonly kind: "report"; readonly id: string; readonly version?: number }
  /** The passage an answer cites, by its span. */
  | { readonly kind: "source"; readonly id: string }
  /** A file a run uploaded. */
  | { readonly kind: "result"; readonly run: string; readonly path: string };

export type SideStack = readonly SideItem[];

const AGENT_PAGE: SideItem = { kind: "agent" };

export function sameSide(a: SideItem | undefined, b: SideItem | undefined): boolean {
  if (!a || !b || a.kind !== b.kind) return a === b;
  switch (a.kind) {
    case "entry":
    case "automation":
    case "source":
    case "item":
      return b.kind === a.kind && a.id === b.id;
    case "report":
      return a.id === (b as typeof a).id && a.version === (b as typeof a).version;
    case "result":
      return a.run === (b as typeof a).run && a.path === (b as typeof a).path;
    default:
      return true;
  }
}

export function under(item: SideItem): SideStack {
  if (item.kind === "entry") return [AGENT_PAGE, { kind: "notebook" }, item];
  if (item.kind === "automation") return [AGENT_PAGE, { kind: "automations" }, item];
  return item.kind === "agent" ? [AGENT_PAGE] : [AGENT_PAGE, item];
}

export function opened(stack: SideStack, item: SideItem, from: "chat" | "panel"): SideStack {
  if (from === "chat" || stack.length === 0) return under(item);
  const top = stack[stack.length - 1];
  if (sameSide(top, item)) return stack;
  if (item.kind === "agent") return [AGENT_PAGE];
  if (top.kind === "result" && item.kind === "result") return [...stack.slice(0, -1), item];
  if (top.kind === "report" && item.kind === "report" && top.id === item.id) return [...stack.slice(0, -1), item];
  return [...stack, item];
}

export function popped(stack: SideStack): SideStack {
  return stack.length > 1 ? stack.slice(0, -1) : stack;
}

export function synced(stack: SideStack, top: SideItem | undefined): SideStack {
  if (!top) return [];
  if (sameSide(stack[stack.length - 1], top)) return stack;
  if (stack.length > 1 && sameSide(stack[stack.length - 2], top)) return popped(stack);
  return under(top);
}
