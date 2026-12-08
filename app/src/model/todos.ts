import type { Item, TodoItem } from "../api/client";
import { APPROVAL_RULE, DECISION_CHOICE, GOAL_ASK, SEP, W } from "../words";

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

/** The label of the rule that asked, by its code, or null when there is no code or it is not listed. */
export function approvalLabel(approval: { readonly code?: string; readonly target?: string }): string | null {
  const { code } = approval;
  return code !== undefined && Object.hasOwn(APPROVAL_RULE, code) ? APPROVAL_RULE[code] : null;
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

/** The app's words for a to-do whose options are codes: a goal's (lina#1510) and a decision's (lina#1836). */
function codeWords(item: Item): Readonly<Record<string, string>> | null {
  if (goalAsk(item)) return GOAL_ASK.choice;
  return item.kind === "todo" && item.todo.decision !== undefined ? DECISION_CHOICE : null;
}

/**
 * An option or answer as drawn: a code by the app's word, any other option or the person's own words as they are. A
 * code the app does not know is null, so it is never drawn as it is.
 */
function choiceLabel(item: Item, option: string): string | null {
  const words = codeWords(item);
  if (words && Object.hasOwn(words, option)) return words[option];
  return words && item.kind === "todo" && item.todo.options.includes(option) ? null : option;
}

/** An answer as drawn: a code the app does not know reads 답함. */
export function answerLabel(item: Item, answer: string): string {
  return choiceLabel(item, answer) ?? W.answered;
}

/** A to-do's options the app can draw: each but a code it does not know. */
export function choices(item: Item): string[] {
  return item.kind !== "todo" ? [] : item.todo.options.filter((option) => choiceLabel(item, option) !== null);
}
