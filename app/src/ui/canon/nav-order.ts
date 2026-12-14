const personal = ["conversations", "settings", "nodes", "me"] as const;
const order = {
  full: ["search", "todo", "scenario", "feed", "timeline", "desk", ...personal],
  m4: ["search", "todo", "desk", "feed", ...personal],
} as const;

export type NavEntry = typeof order.full[number];

export function navOrder(scope: keyof typeof order): readonly NavEntry[] {
  return order[scope];
}
