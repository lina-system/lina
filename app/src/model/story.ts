import type { GoalItem, Item, TaskItem, TodoItem } from "../api/client";
import { RUN_STATE_WORD, SECRET_WRITE, SEP, STATE_WORD, W } from "../words";
import { answerLabel, goalAsk, todoTitle } from "./todos";

/** One line of an item's history. `at` is null when the contract holds no time for it. */
export interface StoryLine {
  readonly at: number | null;
  readonly kind: "run" | "asked" | "answered" | "closed";
  readonly text: string;
}

/** An opened item's detail: why it is, what it follows, what the person is to check, then what happened, oldest first. */
export interface Story {
  readonly why: string | null;
  readonly decided: readonly { readonly text: string; readonly origin: Decision["origin"] }[];
  readonly follows: { readonly id: string; readonly title: string } | null;
  readonly check: TodoItem | null;
  readonly history: readonly StoryLine[];
}

const closed = (item: Item) => item.state === "done" || item.state === "dropped";

function whyOf(item: Item): string | null {
  const why = item.kind === "goal" ? item.goal.purpose : item.kind === "todo" ? (goalAsk(item) ? "" : item.todo.reason) : item.task.purpose;
  return why || null;
}

type Decision = GoalItem["goal"]["decisions"][number];

/** A goal's decision as one line: its sentence, or a secret write's data by the app's labels (lina#1669). */
export function decisionLine({ sentence, data }: Decision): string {
  if (!data) return sentence ?? "";
  return [SECRET_WRITE[data.action], data.title, data.fields?.join(", "), data.vault, data.restorable ? W.restorable : null].filter(Boolean).join(SEP);
}

/** The latest closed task, by its place in the plan, among those this task waits for. */
function followed(item: Item, items: readonly Item[]): Story["follows"] {
  if (item.kind !== "task" || !item.task.after.length) return null;
  const earlier = items
    .filter((each): each is TaskItem => each.kind === "task" && each.goal_id === item.goal_id && item.task.after.includes(each.task.n) && closed(each))
    .sort((a, b) => b.task.n - a.task.n)[0];
  return earlier ? { id: earlier.id, title: earlier.title } : null;
}

export function story(item: Item, items: readonly Item[]): Story {
  const todos = items.filter((each): each is TodoItem => each.kind === "todo" && (item.kind === "goal" ? each.goal_id === item.id : each.task_id === item.id));
  const check = item.state === "done" ? (todos.find((todo) => todo.on_person && !closed(todo) && (item.kind !== "goal" || todo.task_id === null)) ?? null) : null;

  const history: StoryLine[] = [];
  for (const run of item.kind === "task" ? item.task.runs : []) {
    history.push({ at: run.at, kind: "run", text: [RUN_STATE_WORD[run.state], run.line].filter(Boolean).join(SEP) });
  }
  for (const todo of item.kind === "todo" ? [item, ...todos] : todos) {
    const title = todoTitle(todo, [item, ...items].find((row) => row.id === todo.goal_id)?.title);
    if (todo.todo.answer !== null) history.push({ at: todo.since, kind: "answered", text: [title, answerLabel(todo, todo.todo.answer)].filter(Boolean).join(SEP) });
    else if (!closed(todo)) history.push({ at: todo.since, kind: "asked", text: title });
  }
  if (closed(item)) history.push({ at: item.since, kind: "closed", text: item.state === "done" ? [STATE_WORD.done, item.line].filter(Boolean).join(SEP) : W.notDone });
  history.sort((a, b) => (a.at ?? 0) - (b.at ?? 0));

  const decided = item.kind === "goal" ? item.goal.decisions.map((each) => ({ text: decisionLine(each), origin: each.origin })).filter((each) => each.text) : [];
  return { why: whyOf(item), decided, follows: followed(item, items), check, history };
}
