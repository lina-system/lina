import type { Item, WaitItem } from "../api/client";

/** The person's open to-dos. The one place that reads the contract's word for them (`wait`). */
export function openTodos(items: readonly Item[]): readonly WaitItem[] {
  return items.filter((item): item is WaitItem => item.kind === "wait" && item.on_person && item.state !== "done" && item.state !== "dropped");
}
