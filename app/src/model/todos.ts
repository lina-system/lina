import type { Approval, Item, TodoItem } from "../api/client";
import { APPROVAL_RULE } from "../words";

export function quickAddKeeper(text: string, agents: readonly { readonly id: string; readonly name: string }[]): { readonly agent: string | null; readonly text: string } {
  for (const mention of text.matchAll(/(?<=^|\s)@(\S+)/g)) {
    const word = mention[1].toLowerCase();
    const named = agents.find((agent) => agent.id.toLowerCase() === word || agent.name.toLowerCase() === word);
    if (named) return { agent: named.id, text: `${text.slice(0, mention.index)}${text.slice(mention.index + mention[0].length)}`.replace(/\s+/g, " ").trim() };
  }
  return { agent: null, text: text.trim() };
}

export function openTodos(items: readonly Item[]): readonly TodoItem[] {
  return items.filter((item): item is TodoItem => item.kind === "todo" && item.on_person && item.state !== "done" && item.state !== "dropped");
}

export interface PinnedTodo {
  readonly id: string;
  readonly title: string;
}

/** The label of the rule that asked, by its code, or null. The generated type has no `code` until lina#1554. */
export function approvalLabel(approval: Approval): string | null {
  const { code } = approval as Approval & { readonly code?: string };
  return code !== undefined && Object.hasOwn(APPROVAL_RULE, code) ? APPROVAL_RULE[code] : null;
}

/** An approval's one line in a list: its rule's label, else the command. Never the core's `action_summary`. */
export function approvalTitle(approval: Approval): string {
  return approvalLabel(approval) ?? approval.target;
}

/** The agent's open approvals, then its open to-dos. */
export function pinnedTodos(todos: readonly TodoItem[], agent: string, approvals: readonly Approval[] = []): readonly PinnedTodo[] {
  return [
    ...approvals.filter((approval) => approval.agent === agent).map((approval) => ({ id: approval.request_id, title: approvalTitle(approval) })),
    ...todos.filter((todo) => todo.agent === agent).map((todo) => ({ id: todo.id, title: todo.title })),
  ];
}
