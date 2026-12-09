import type { Item, TodoItem } from "../api/client";
import { span } from "../time";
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

/** An approval's one line in a list: its rule's label, else the command. Never the core's `action_summary`. */
export function approvalTitle(approval: { readonly code?: string; readonly target: string }): string {
  return approvalLabel(approval) ?? approval.target;
}

/**
 * An approval's data as the card lays it out: for a secret (lina#1670) the item's title, then the vault and, for a share,
 * the addresses, how long the link opens and whether it opens once; for a command sent over ssh (lina#428) the machine
 * and that a yes covers it until the conversation ends. Only these keys are read, so no other value is drawn.
 */
export function approvalData(approval: { readonly code?: string; readonly data?: Record<string, unknown> }): { readonly title: string | null; readonly beside: readonly string[] } {
  const data = approval.data ?? {};
  // A yes over ssh grants every rule in `codes`; the title names the first, so the others are named here.
  const alsoGranted = Array.isArray(data.codes)
    ? data.codes.filter((code): code is string => typeof code === "string" && code !== approval.code).map((code) => approvalLabel({ code }) ?? code)
    : [];
  const text = (value: unknown) => (typeof value === "string" && value ? value : null);
  const addresses = Array.isArray(data.addresses) ? data.addresses.filter((address): address is string => typeof address === "string") : [];
  const beside = [
    ...alsoGranted,
    text(data.vault),
    addresses.length ? addresses.join(", ") : null,
    typeof data.expires_in === "number" && data.expires_in > 0 ? W.linkFor(span(data.expires_in)) : null,
    data.once === true ? W.opensOnce : null,
    text(data.host),
    data.lasts === "conversation" ? W.duringConversation : null,
  ];
  return { title: text(data.title), beside: beside.filter((part): part is string => part !== null) };
}

/** A to-do the core raised about a goal (lina#1510): its title is the goal's state, its options are codes. */
export function goalAsk(item: Item): boolean {
  return item.kind === "todo" && item.goal_id !== null && Object.hasOwn(GOAL_ASK.state, item.title);
}

/** An approval's two answers, in the order its card lays them out: declining first. */
const APPROVAL_CHOICE: Readonly<Record<string, string>> = { reject: W.approvalReject, approve: W.approvalApprove };

/** A to-do's title as drawn: a goal's to-do reads the agent's sentence, else its goal's title and the state's word. */
export function todoTitle(item: Item, goalTitle: string | undefined): string {
  // An approval's own title is the core's summary, an English reason or a raw code (lina#278).
  if (item.kind === "todo" && item.todo.approval) return approvalTitle(item.todo.approval);
  if (!goalAsk(item)) return item.title;
  return item.line || [goalTitle, GOAL_ASK.state[item.title]].filter(Boolean).join(SEP);
}

/** The app's words for a to-do whose options are codes: a goal's (lina#1510), a decision's (lina#1836) and an approval's. */
function codeWords(item: Item): Readonly<Record<string, string>> | null {
  if (goalAsk(item)) return GOAL_ASK.choice;
  if (item.kind === "todo" && item.todo.approval) return APPROVAL_CHOICE;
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
  if (item.kind !== "todo") return [];
  const options = item.todo.approval ? Object.keys(APPROVAL_CHOICE).filter((code) => item.todo.options.includes(code)) : item.todo.options;
  return options.filter((option) => choiceLabel(item, option) !== null);
}
