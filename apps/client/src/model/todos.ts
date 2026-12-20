import type { Item, TodoItem } from "../api/client";
import { DECISION_CHOICE, GOAL_ASK, SEP, W } from "../words";

export function quickAddKeeper(text: string, agents: readonly { readonly id: string; readonly name: string }[]): { readonly agent: string | null; readonly text: string } {
  for (const mention of text.matchAll(/(?<=^|\s)@(\S+)/g)) {
    const word = mention[1].toLowerCase();
    const named = agents.find((agent) => agent.id.toLowerCase() === word || agent.name.toLowerCase() === word);
    if (named) return { agent: named.id, text: `${text.slice(0, mention.index)}${text.slice(mention.index + mention[0].length)}`.replace(/\s+/g, " ").trim() };
  }
  return { agent: null, text: text.trim() };
}

export function heldQuestion(item: Item): boolean {
  return item.kind === "todo" && !(item.todo.shown ?? (item.on_person || item.todo.answered_by !== null));
}

export function openTodos(items: readonly Item[]): readonly TodoItem[] {
  return items.filter((item): item is TodoItem => item.kind === "todo" && item.on_person && !heldQuestion(item) && !item.todo.went_ahead && item.state !== "done" && item.state !== "dropped");
}

export function goalAsk(item: Item): boolean {
  return item.kind === "todo" && item.goal_id !== null && Object.hasOwn(GOAL_ASK.state, item.title);
}

const APPROVAL_CHOICE: Readonly<Record<string, string>> = { reject: W.approvalReject, approve: W.approvalApprove };

/** An approval reads as the core's words for it (lina#323), the same line on every surface that shows it. */
export function todoTitle(item: Item, goalTitle: string | undefined): string {
  if (item.kind === "todo" && item.todo.approval) return item.todo.approval.words.text;
  if (!goalAsk(item)) return item.title;
  return item.line || [goalTitle, GOAL_ASK.state[item.title]].filter(Boolean).join(SEP);
}

function codeWords(item: Item): Readonly<Record<string, string>> | null {
  if (goalAsk(item)) return GOAL_ASK.choice;
  if (item.kind === "todo" && item.todo.approval) return APPROVAL_CHOICE;
  return item.kind === "todo" && item.todo.decision !== undefined ? DECISION_CHOICE : null;
}

function choiceLabel(item: Item, option: string): string | null {
  const words = codeWords(item);
  if (words && Object.hasOwn(words, option)) return words[option];
  return words && item.kind === "todo" && item.todo.options.includes(option) ? null : option;
}

export function answerLabel(item: Item, answer: string): string {
  return choiceLabel(item, answer) ?? W.answered;
}

export function choices(item: Item): string[] {
  if (item.kind !== "todo") return [];
  const options = item.todo.approval ? Object.keys(APPROVAL_CHOICE).filter((code) => item.todo.options.includes(code)) : item.todo.options;
  return options.filter((option) => choiceLabel(item, option) !== null);
}
