import type { Approval, Item, TodoItem } from "../api/client";
import { span } from "../time";
import { APPROVAL_RULE, GOAL_ASK, SEP, W } from "../words";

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
 * A secret approval's data as the card lays it out (lina#1670): the item's title, then the vault and, for a share, the
 * addresses, how long the link opens and whether it opens once. Only these keys are read, so no other value is drawn.
 */
export function approvalData(approval: Pick<Approval, "data">): { readonly title: string | null; readonly beside: readonly string[] } {
  const data = approval.data ?? {};
  const text = (value: unknown) => (typeof value === "string" && value ? value : null);
  const addresses = Array.isArray(data.addresses) ? data.addresses.filter((address): address is string => typeof address === "string") : [];
  const beside = [
    text(data.vault),
    addresses.length ? addresses.join(", ") : null,
    typeof data.expires_in === "number" && data.expires_in > 0 ? W.linkFor(span(data.expires_in)) : null,
    data.once === true ? W.opensOnce : null,
  ];
  return { title: text(data.title), beside: beside.filter((part): part is string => part !== null) };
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
