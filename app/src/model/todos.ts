import type { Item, TodoItem } from "../api/client";

/**
 * Who keeps a to-do the quick-add row takes, and its words (lina-app#295): the agent its text names as `@<name>` or
 * `@<id>` (the core's agent list), the mention left out; else the first agent the core lists, the one for glasses and
 * voice. Null with no agent listed.
 */
export function quickAddKeeper(text: string, agents: readonly { readonly id: string; readonly name: string }[]): { readonly agent: string | null; readonly text: string } {
  for (const mention of text.matchAll(/(?<=^|\s)@(\S+)/g)) {
    const word = mention[1].toLowerCase();
    const named = agents.find((agent) => agent.id.toLowerCase() === word || agent.name.toLowerCase() === word);
    if (named) return { agent: named.id, text: `${text.slice(0, mention.index)}${text.slice(mention.index + mention[0].length)}`.replace(/\s+/g, " ").trim() };
  }
  return { agent: agents[0]?.id ?? null, text: text.trim() };
}

/** The person's open to-dos. The one place that reads the contract's word for them (`wait`). */
export function openTodos(items: readonly Item[]): readonly TodoItem[] {
  return items.filter((item): item is TodoItem => item.kind === "todo" && item.on_person && item.state !== "done" && item.state !== "dropped");
}

export interface PinnedTodo {
  readonly id: string;
  readonly title: string;
}

export function pinnedTodos(todos: readonly TodoItem[], agent: string): readonly PinnedTodo[] {
  return todos.filter((todo) => todo.agent === agent).map((todo) => ({ id: todo.id, title: todo.title }));
}
