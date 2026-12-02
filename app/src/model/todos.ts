import type { Item, TodoItem } from "../api/client";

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
