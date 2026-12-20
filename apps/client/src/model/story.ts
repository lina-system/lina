import type { GoalItem, Item, TaskItem, TodoItem } from "../api/client";
import { SECRET_WRITE, SEP, STATE_WORD, W } from "../words";
import { runStatus } from "./run-line";
import { answerLabel, goalAsk, heldQuestion, todoTitle } from "./todos";

export interface StoryLine {
  readonly at: number;
  readonly kind: "run" | "asked" | "answered" | "closed";
  readonly text: string;
}

export interface Story {
  readonly why: string | null;
  readonly decided: readonly { readonly text: string; readonly origin: Decision["origin"]; readonly heldTodo?: string }[];
  readonly follows: { readonly id: string; readonly title: string } | null;
  readonly check: TodoItem | null;
  readonly history: readonly StoryLine[];
}

const closed = (item: Item) => item.state === "done" || item.state === "dropped";

// A record line is `<time> · one sentence` (lina#68): a run's or an answer's text keeps its first line only.
const firstLine = (text: string | null | undefined) => (text ?? "").split("\n").map((line) => line.replace(/\s+/g, " ").trim()).find(Boolean) ?? "";
const line = (...parts: (string | null | undefined)[]) => parts.map(firstLine).filter(Boolean).join(SEP);

function whyOf(item: Item): string | null {
  const why = item.kind === "goal" ? item.goal.purpose : item.kind === "todo" ? (goalAsk(item) ? "" : item.todo.reason) : item.task.purpose;
  return why || null;
}

type Decision = GoalItem["goal"]["decisions"][number];

export function decisionLine({ sentence, data }: Decision): string {
  if (!data) return sentence ?? "";
  if (data.kind !== "vault_write") return "";
  return [SECRET_WRITE[data.action], data.title, data.fields?.join(", "), data.vault, data.restorable ? W.restorable : null].filter(Boolean).join(SEP);
}

function followed(item: Item, items: readonly Item[]): Story["follows"] {
  if (item.kind !== "task" || !item.task.after.length) return null;
  const earlier = items
    .filter((each): each is TaskItem => each.kind === "task" && each.goal_id === item.goal_id && item.task.after.includes(each.task.n) && closed(each))
    .sort((a, b) => b.task.n - a.task.n)[0];
  return earlier ? { id: earlier.id, title: earlier.title } : null;
}

export function story(item: Item, items: readonly Item[]): Story {
  const todos = items.filter((each): each is TodoItem => each.kind === "todo" && (item.kind === "goal" ? each.goal_id === item.id : each.task_id === item.id));
  const check = item.state === "done" ? (todos.find((todo) => todo.on_person && !heldQuestion(todo) && !todo.todo.went_ahead && !closed(todo) && (item.kind !== "goal" || todo.task_id === null)) ?? null) : null;

  const history: StoryLine[] = [];
  for (const run of item.kind === "task" ? item.task.runs : []) {
    history.push({ at: run.at, kind: "run", text: firstLine(runStatus(run)) });
  }
  for (const todo of item.kind === "todo" ? [item, ...todos] : todos) {
    if (heldQuestion(todo)) continue;
    const title = todoTitle(todo, [item, ...items].find((row) => row.id === todo.goal_id)?.title);
    if (todo.todo.answer !== null) history.push({ at: todo.since, kind: "answered", text: line(title, answerLabel(todo, todo.todo.answer)) });
    else if (!closed(todo)) history.push({ at: todo.since, kind: "asked", text: line(title) });
  }
  if (closed(item)) history.push({ at: item.since, kind: "closed", text: item.state === "done" ? line(STATE_WORD.done, item.line) : W.notDone });
  history.sort((a, b) => a.at - b.at);

  const decided = item.kind === "goal" ? item.goal.decisions.map((each) => ({ text: decisionLine(each), origin: each.origin, heldTodo: each.held_todo })).filter((each) => each.text) : [];
  return { why: whyOf(item), decided, follows: followed(item, items), check, history };
}
