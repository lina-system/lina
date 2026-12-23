import type { AgentTalkHistory, Item } from "../../client/src/api/client";
import { optionOf } from "../../client/src/model/card";
import { answerLabel, choices, todoTitle } from "../../client/src/model/todos";
import { W } from "../../client/src/words";
import { keptLines, lapsedInPlace, type ThreadLine } from "../../web/src/screens/talk";

export interface Line {
  readonly mine: boolean;
  readonly text: string;
}

export interface Question {
  readonly id: string;
  readonly title: string;
  readonly options: readonly string[];
  readonly labels: readonly string[];
}

export interface Conversation {
  readonly lines: readonly Line[];

  readonly question: Question | null;
}

// A goal's question that went ahead no longer waits on the person and is still open: another option corrects it (lina#787).
const isOpenQuestion = (item: Item | undefined): item is Extract<Item, { kind: "todo" }> =>
  item?.kind === "todo" && (item.on_person || (item.todo.went_ahead && !item.todo.approval)) && item.todo.options.length > 0 && item.state !== "done" && item.state !== "dropped";

function askedText({ approval, question, answer }: NonNullable<ThreadLine["asked"]>): string {
  const label = approval && answer === "approve" ? W.approvalApprove : approval && answer === "reject" ? W.approvalReject : answer;
  return label ? `${question}\n${label}` : question;
}

/** The items the history shows as cards: those the agent's side points at, and those the person's side answered. */
export function cardIds(history: AgentTalkHistory): string[] {
  return [...new Set(history.messages.flatMap((m) => m.answers ?? (m.role !== "user" && m.ref?.kind === "item" ? m.ref.id : [])))];
}

export function conversationOf(history: AgentTalkHistory, items: readonly Item[]): Conversation {
  const byId = new Map(items.map((item) => [item.id, item]));
  const lines: Line[] = [];
  let question: Question | null = null;
  for (const line of lapsedInPlace(keptLines(history), (id) => byId.get(id))) {
    // The lens lists what was said, not the part of a reply still being written.
    if (line.state === "streaming") continue;
    const said = line.text.trim();
    // The person's side also holds the card of an answer whose question this page of the history does not list.
    if (line.mine && (said || line.attached || line.ref === undefined || line.toGoal)) {
      lines.push({ mine: true, text: said });
      continue;
    }
    const item = line.ref?.kind === "item" ? byId.get(line.ref.id) : undefined;
    const title = item && todoTitle(item, item.goal_id === null ? undefined : byId.get(item.goal_id)?.title);
    const answer = item?.kind === "todo" ? item.todo.answer : null;
    const card = item && title && answer ? `${title}\n${answerLabel(item, answer)}` : title;
    const open = isOpenQuestion(item);
    const body = line.asked ? askedText(line.asked) : ((open ? title : said || card) ?? "");
    const text = body && line.label ? `${line.label}\n${body}` : body;
    lines.push({ mine: false, text });
    if (open) {
      const options = choices(item);
      question = { id: item.id, title: text, options, labels: options.map((option) => answerLabel(item, option)) };
    }
  }
  return { lines: lines.filter((line) => line.text), question };
}

const OPTION_BYTES = 63;

const TEXT_BYTES = 990;

const bytes = (text: string) => new TextEncoder().encode(text).length;

const ROW_WIDTH = 556;
export const ROW_HEIGHT = 27;
const widthOf = (char: string) => (char === " " ? 6 : char.charCodeAt(0) >= 0x1100 ? 18 : 11);

export function rowsOf(text: string): number {
  return text.split("\n").reduce((rows, paragraph) => rows + Math.max(1, Math.ceil([...paragraph].reduce((width, char) => width + widthOf(char), 0) / ROW_WIDTH)), 0);
}

export function cut(text: string, rows: number, limit: number = TEXT_BYTES): string {
  if (rowsOf(text) <= rows && bytes(text) <= limit) return text;
  let out = "";
  for (const char of text) {
    const next = `${out}${char}…`;
    if (rowsOf(next) > rows || bytes(next) > limit) break;
    out += char;
  }
  return `${out}…`;
}

export function optionLabel(option: string): string {
  return cut(optionOf(option).label.replace(/\s+/g, " ").trim(), 1, OPTION_BYTES);
}

function lineText(line: Line, me: string): string {
  return line.mine ? `${me}: ${line.text}` : line.text;
}

export function windowText(lines: readonly Line[], end: number, rows: number, me: string): string {
  let shown: string[] = [];
  for (let at = end; at >= 0; at -= 1) {
    const next = [lineText(lines[at], me), ...shown];
    const text = next.join("\n\n");
    if (rowsOf(text) > rows || bytes(text) > TEXT_BYTES) {
      if (!shown.length) shown = [cut(lineText(lines[at], me), rows)];
      break;
    }
    shown = next;
  }
  return shown.join("\n\n");
}
