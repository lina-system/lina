import type { Approval, Item, TodoItem } from "../api/client";
import { APPROVAL_RULE, GOAL_ASK, SEP } from "../words";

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

/** The label of the rule that asked, by its code, or null when there is no code or it is not listed. */
export function approvalLabel(approval: { readonly code?: string; readonly target?: string }): string | null {
  const { code } = approval;
  return code !== undefined && Object.hasOwn(APPROVAL_RULE, code) ? APPROVAL_RULE[code] : null;
}

/** An approval's one line in a list: its rule's label, else the command. Never the core's `action_summary`. */
export function approvalTitle(approval: { readonly code?: string; readonly target: string }): string {
  return approvalLabel(approval) ?? approval.target;
}

/** The agent's open approvals, then its open to-dos; `goals` gives a goal's to-do its goal's title. */
export function pinnedTodos(todos: readonly TodoItem[], agent: string, approvals: readonly Approval[] = [], goals: readonly { readonly id: string; readonly title: string }[] = []): readonly PinnedTodo[] {
  return [
    ...approvals.filter((approval) => approval.agent === agent).map((approval) => ({ id: approval.request_id, title: approvalTitle(approval) })),
    ...todos.filter((todo) => todo.agent === agent).map((todo) => ({ id: todo.id, title: todoTitle(todo, goals.find((goal) => goal.id === todo.goal_id)?.title) })),
  ];
}

/** A to-do the core raised about a goal (lina#1510): its title is the goal's state, its options are codes. */
export function goalAsk(item: Item): boolean {
  return item.kind === "todo" && item.goal_id !== null && Object.hasOwn(GOAL_ASK.state, item.title);
}

/** A to-do's title as drawn: a goal's to-do reads the agent's sentence, else its goal's title and the state's word. */
export function todoTitle(item: Item, goalTitle: string | undefined): string {
  if (!goalAsk(item)) return item.title;
  return item.line || [goalTitle, GOAL_ASK.state[item.title]].filter(Boolean).join(SEP);
}

/** An option as drawn: a goal's to-do's code by the app's word, any other option as it is. */
export function choiceLabel(item: Item, option: string): string {
  return goalAsk(item) && Object.hasOwn(GOAL_ASK.choice, option) ? GOAL_ASK.choice[option] : option;
}
