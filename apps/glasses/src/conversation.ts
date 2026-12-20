import type { AgentTalkHistory, Item } from "../../client/src/api/client";
import { optionOf } from "../../client/src/model/card";
import { answerLabel, choices, todoTitle } from "../../client/src/model/todos";
import { userText } from "../../web/src/screens/talk";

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

export function conversationOf(history: AgentTalkHistory, items: readonly Item[]): Conversation {
  const byId = new Map(items.map((item) => [item.id, item]));
  const lines: Line[] = [];
  let question: Question | null = null;
  for (const message of history.messages) {
    if (message.role === "user") {
      lines.push({ mine: true, text: userText(message).trim() });
      continue;
    }
    const item = message.ref?.kind === "item" ? byId.get(message.ref.id) : undefined;
    const title = item && todoTitle(item, item.goal_id === null ? undefined : byId.get(item.goal_id)?.title);
    const open = isOpenQuestion(item);
    const body = (open ? title : message.content.trim() || title) ?? "";
    const text = body && message.kind_label ? `${message.kind_label}\n${body}` : body;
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
