import type { Item, TodoItem } from "../api/client";

/** The person's open to-dos. The one place that reads the contract's word for them (`wait`). */
export function openTodos(items: readonly Item[]): readonly TodoItem[] {
  return items.filter((item): item is TodoItem => item.kind === "todo" && item.on_person && item.state !== "done" && item.state !== "dropped");
}
