import type { GoalItem, Item, Run } from "../api/client";
import { imagesOnly } from "../markdown";
import { dayLabel } from "../time";
import { READING_WORD, SEP, W } from "../words";
import { endable, ownTodo } from "./items";
import { answerLabel, approvalData, approvalLabel, choices, goalAsk, todoTitle } from "./todos";

/** A goal's tasks that passed verification and its planned tasks; null before a plan exists (lina-system/lina#1400). */
export type GoalCounts = Pick<GoalItem["goal"], "tasks_verified" | "tasks_planned">;

/** The ring's two counts, the one place that reads them. */
export function goalCounts(goal: GoalItem): GoalCounts {
  return { tasks_verified: goal.goal.tasks_verified, tasks_planned: goal.goal.tasks_planned };
}

/** A picture the app may draw: one the option carries itself, or a path on the app's own origin. Never another host. */
const OWN_PICTURE = /^(data:image\/|\/(?![/\\]))/;

/**
 * An option as its tile shows it: one markdown image (`![label](address)`) is a picture with its label, any other
 * option is its own label. The answer sent is always the option as the item holds it.
 */
export function optionOf(option: string): { label: string; picture: string | null } {
  const images = imagesOnly(option);
  if (images?.length !== 1) return { label: option, picture: null };
  return { label: images[0].alt, picture: OWN_PICTURE.test(images[0].src) ? images[0].src : null };
}

/** A file a run uploaded: the run's id and the name it uploaded the file under. */
export interface ResultFile {
  readonly run: string;
  readonly name: string;
}

/** A done card's result file: the first artifact of the last run of the task, the one its summary comes from; of a goal, the newest such run among its tasks. */
export function resultFile(item: Item, rows: readonly Item[]): ResultFile | null {
  const tasks = item.kind === "task" ? [item] : item.kind === "goal" ? rows.filter((row) => row.kind === "task" && row.goal_id === item.id) : [];
  let newest: Run | null = null;
  for (const task of tasks) {
    const runs = task.kind === "task" ? task.task.runs : [];
    const last = runs.reduce<Run | null>((later, run) => (!later || run.attempt > later.attempt ? run : later), null);
    if (last?.artifacts.length && (!newest || last.at > newest.at)) newest = last;
  }
  return newest ? { run: newest.run, name: newest.artifacts[0] } : null;
}

/** The mark on a card's left. Only the checkbox is a control. */
export type Mark =
  | { readonly kind: "checkbox"; readonly ticked: boolean }
  | { readonly kind: "question" }
  /** `part`: tasks_verified out of tasks_planned, 0 while either is null. */
  | { readonly kind: "ring"; readonly part: number }
  | { readonly kind: "done" }
  /** A to-do its agent ended with no words of the person's from that turn: the agent's face. */
  | { readonly kind: "agent" }
  | { readonly kind: "task"; readonly step: "not_started" | "going" | "passed" };

export interface CardOption {
  /** The option as the item holds it: what a tap sends. */
  readonly value: string;
  readonly label: string;
  readonly picture: string | null;
  readonly recommended: boolean;
}

/** One item as one object (lina-app#293): its card in the chat and its row in a list draw this, the same state and words. */
export interface Card {
  readonly id: string;
  readonly mark: Mark;
  readonly title: string;
  /** A done card, and a to-do while its tick shows. */
  readonly struck: boolean;
  /** The agent whose face starts the status line. */
  readonly agent: string;
  /** The one status line. On a folded card: the answer, when the agent wrote no line for it. */
  readonly status: string;
  /** An answered question: one line with the green check. */
  readonly folded: boolean;
  /** An open question's tiles, the recommended one first. */
  readonly options: readonly CardOption[];
  /** Every option is a picture: two tiles in a row. */
  readonly pictures: boolean;
  /** "All the rest as recommended" shows under the tiles. */
  readonly rest: boolean;
  /**
   * An open approval's card: the line under its title (the secret's title, else the command; null when the title is the
   * command), and whether its status line holds more than the agent's name, so it wraps. Null on any other card.
   */
  readonly approval: { readonly line: string | null; readonly wraps: boolean } | null;
  /** A done card's result file. */
  readonly file: ResultFile | null;
}

export interface CardContext {
  /** The open and the final rows: a question's goal, the questions that wait for one goal, a goal's tasks. */
  readonly rows: readonly Item[];
  /** Each agent's name by its id. */
  readonly names: ReadonlyMap<string, string>;
  /** Today on the person's calendar, YYYY-MM-DD. */
  readonly today: string;
  /** The person's tick on this to-do shows, before its answer is sent. */
  readonly ticked: boolean;
}

const closed = (item: Item) => item.state === "done" || item.state === "dropped";

export function cardOf(item: Item, context: CardContext): Card {
  const name = context.names.get(item.agent) ?? "";
  const card: Card = { id: item.id, mark: { kind: "done" }, title: item.title, struck: false, agent: item.agent, status: item.line, folded: false, options: [], pictures: false, rest: false, approval: null, file: null };
  if (item.kind === "task") return { ...card, mark: { kind: "task", step: item.state === "not_started" ? "not_started" : item.state === "done" ? "passed" : "going" } };
  if (item.kind === "goal") {
    if (item.state === "done") return { ...card, struck: true, file: resultFile(item, context.rows) };
    const { tasks_verified: verified, tasks_planned: planned } = goalCounts(item);
    const part = verified !== null && planned ? Math.min(1, verified / planned) : 0;
    const status = item.state === "stuck" ? [W.stuck, item.line].filter(Boolean).join(SEP) : item.state === "not_started" ? READING_WORD.ceiling : item.line;
    return { ...card, mark: { kind: "ring", part }, status };
  }
  if (ownTodo(item)) {
    const done = closed(item);
    const due = item.due === null ? null : item.due === context.today ? W.dueToday : dayLabel(item.due);
    return { ...card, mark: done ? { kind: "done" } : { kind: "checkbox", ticked: context.ticked }, struck: done || context.ticked, status: [due, name].filter(Boolean).join(SEP) };
  }
  const goal = item.goal_id === null ? undefined : context.rows.find((row) => row.id === item.goal_id);
  // An ended to-do folds to its title and the stored answer: the label of a choice, or the person's own words when the
  // agent recorded their answer from that turn's message (lina-app#422). One the agent ended on the person's earlier
  // word or on evidence (lina#1756) folds as the agent's face and its line (lina-app#477). Any other with no answer
  // folds as its title alone, struck (lina-app#438).
  if (closed(item)) {
    if (item.todo.answered_by === "agent" && item.todo.answer_source !== "this_turn") {
      return { ...card, mark: { kind: "agent" }, folded: true, title: todoTitle(item, goal?.title), status: (item.todo.note ?? item.line).replace(/\s+/g, " ").trim() };
    }
    const answer = item.todo.answer === null ? "" : optionOf(answerLabel(item, item.todo.answer)).label.replace(/\s+/g, " ").trim();
    return { ...card, folded: true, struck: !answer, title: todoTitle(item, goal?.title), status: answer };
  }
  const mark: Mark = endable(item) ? { kind: "checkbox", ticked: context.ticked } : { kind: "question" };
  const struck = endable(item) && context.ticked;
  const { approval } = item.todo;
  if (approval) {
    const data = approvalData(approval);
    return {
      ...card,
      mark,
      struck,
      title: todoTitle(item, undefined),
      status: [name || item.agent, ...data.beside].join(SEP),
      options: choices(item).map((value): CardOption => ({ value, label: answerLabel(item, value), picture: null, recommended: false })),
      approval: { line: approvalLabel(approval) ? (data.title ?? approval.target) : null, wraps: data.beside.length > 0 },
    };
  }
  const asked = goalAsk(item);
  const recommend = item.todo.recommend;
  const options = choices(item).map((value): CardOption => ({ value, ...optionOf(answerLabel(item, value)), recommended: value === recommend }));
  const waiting = context.rows.filter((row) => row.kind === "todo" && row.goal_id !== null && row.goal_id === item.goal_id && row.todo.options.length > 0 && !closed(row)).length;
  return {
    ...card,
    mark,
    struck,
    title: todoTitle(item, goal?.title),
    status: (asked && !item.line) || !goal?.title ? name : goal.title,
    options: [...options.filter((option) => option.recommended), ...options.filter((option) => !option.recommended)],
    pictures: options.every((option) => option.picture !== null),
    rest: !!recommend && waiting >= 2,
  };
}
