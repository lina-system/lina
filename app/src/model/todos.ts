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

export function approvalLabel(approval: { readonly code?: string; readonly target?: string }): string | null {
  const { code } = approval;
  return code !== undefined && Object.hasOwn(APPROVAL_RULE, code) ? APPROVAL_RULE[code] : null;
}

export function approvalTitle(approval: { readonly code?: string; readonly target: string }): string {
  return approvalLabel(approval) ?? approval.target;
}

export function approvalData(approval: { readonly code?: string; readonly data?: Record<string, unknown> }): { readonly title: string | null; readonly beside: readonly string[] } {
  const data = approval.data ?? {};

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

export function goalAsk(item: Item): boolean {
  return item.kind === "todo" && item.goal_id !== null && Object.hasOwn(GOAL_ASK.state, item.title);
}

const APPROVAL_CHOICE: Readonly<Record<string, string>> = { reject: W.approvalReject, approve: W.approvalApprove };

export function todoTitle(item: Item, goalTitle: string | undefined): string {

  if (item.kind === "todo" && item.todo.approval) return approvalTitle(item.todo.approval);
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
