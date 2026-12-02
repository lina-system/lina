import type { Item, TodoItem } from "../api/client";

/** The person's open to-dos. The one place that reads the contract's word for them (`wait`). */
export function openTodos(items: readonly Item[]): readonly TodoItem[] {
  return items.filter((item): item is TodoItem => item.kind === "todo" && item.on_person && item.state !== "done" && item.state !== "dropped");
}

/** One open to-do the pinned bar can name and jump to. */
export interface PinnedTodo {
  readonly id: string;
  readonly title: string;
}

/** Open to-dos one agent waits on from the person, in the item read's order. An answered to-do is not open. */
export function pinnedTodos(todos: readonly TodoItem[], agent: string): readonly PinnedTodo[] {
  return todos
    .filter((todo) => todo.agent === agent && todo.todo.answer === null && todo.todo.answered_by === null)
    .map((todo) => ({ id: todo.id, title: todo.title }));
}
