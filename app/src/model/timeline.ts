import type { Item } from "../api/client";
import { answerLabel } from "./todos";

export function answerOf(item: Item): { readonly at: number; readonly text: string } | null {
  if (item.kind !== "todo" || item.todo.answered_by === null || item.todo.answer === null) return null;
  return { at: item.since, text: answerLabel(item, item.todo.answer) };
}
