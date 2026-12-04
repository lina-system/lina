import type { AgentTalkHistory, Item } from "../api/client";
import { optionOf } from "../model/card";
import { choiceLabel, todoTitle } from "../model/todos";
import { ownText } from "../screens/talk";

export interface Line {
  readonly mine: boolean;
  readonly text: string;
}

/** A question card of the conversation that still waits on the person: its to-do, the options it sends and their labels. */
export interface Question {
  readonly id: string;
  readonly title: string;
  readonly options: readonly string[];
  readonly labels: readonly string[];
}

export interface Conversation {
  readonly lines: readonly Line[];
  /** The newest open question, whose options the touchpad answers; null when none waits. */
  readonly question: Question | null;
}

const isOpenQuestion = (item: Item | undefined): item is Extract<Item, { kind: "todo" }> =>
  item?.kind === "todo" && item.on_person && item.todo.options.length > 0 && item.state !== "done" && item.state !== "dropped";

/**
 * The conversation from the agent's history and the open rows of the work record. A card (an item `ref` with no
 * words) reads as its item's title; a card whose item is not open, or a report's ref with no words, shows nothing.
 */
export function conversationOf(history: AgentTalkHistory, items: readonly Item[]): Conversation {
  const byId = new Map(items.map((item) => [item.id, item]));
  const lines: Line[] = [];
  let question: Question | null = null;
  for (const message of history.messages) {
    if (message.role === "user") {
      lines.push({ mine: true, text: ownText(message.content).trim() });
      continue;
    }
    const item = message.ref?.kind === "item" ? byId.get(message.ref.id) : undefined;
    const title = item && todoTitle(item, item.goal_id === null ? undefined : byId.get(item.goal_id)?.title);
    if (isOpenQuestion(item)) {
      question = { id: item.id, title: title ?? "", options: item.todo.options, labels: item.todo.options.map((option) => choiceLabel(item, option)) };
      lines.push({ mine: false, text: question.title });
    } else if (message.content.trim()) lines.push({ mine: false, text: message.content.trim() });
    else if (title) lines.push({ mine: false, text: title });
  }
  return { lines: lines.filter((line) => line.text), question };
}

/** A list item on the lens holds at most 63 bytes of UTF-8. */
const OPTION_BYTES = 63;
/** A text container holds at most 999 bytes of UTF-8. */
const TEXT_BYTES = 990;

const bytes = (text: string) => new TextEncoder().encode(text).length;

/**
 * The lens draws text from the top and clips what does not fit, so a window is sized in rows of the lens's own font,
 * measured on the maker's simulator: a row is 27 px high, a Hangul syllable about 17 px wide and a space about 5. The
 * widths here err wide so a window never runs past the bottom.
 */
const ROW_WIDTH = 556;
export const ROW_HEIGHT = 27;
const widthOf = (char: string) => (char === " " ? 6 : char.charCodeAt(0) >= 0x1100 ? 18 : 11);

/** The rows `text` takes on the lens, each paragraph starting a row. */
export function rowsOf(text: string): number {
  return text.split("\n").reduce((rows, paragraph) => rows + Math.max(1, Math.ceil([...paragraph].reduce((width, char) => width + widthOf(char), 0) / ROW_WIDTH)), 0);
}

/** `text` cut at a character boundary to fit `rows` rows and the container's bytes, an ellipsis last when cut. */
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

/**
 * The lines that end at `end` and fit in `rows` rows, oldest first, a blank line between two: the newest whole lines
 * that fit, and the line at `end` cut to fit when it alone does not.
 */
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
