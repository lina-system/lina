import type { Item, TaskItem, TodoItem } from "../api/client";
import { RUN_STATE_WORD, SEP, STATE_WORD, W } from "../words";
import { choiceLabel, goalAsk, todoTitle } from "./todos";

/** One line of an item's history. `at` is null when the contract holds no time for it. */
export interface StoryLine {
  readonly at: number | null;
  readonly kind: "run" | "asked" | "answered" | "closed";
  readonly text: string;
  readonly worker?: string | null;
  readonly machine?: string | null;
}

/** An opened item's detail: why it is, what it follows, what the person is to check, then what happened, oldest first. */
export interface Story {
  readonly why: string | null;
  readonly follows: { readonly id: string; readonly title: string } | null;
  readonly check: TodoItem | null;
  readonly history: readonly StoryLine[];
}

const closed = (item: Item) => item.state === "done" || item.state === "dropped";

function whyOf(item: Item): string | null {
  const why = item.kind === "goal" ? item.goal.direction : item.kind === "todo" ? (goalAsk(item) ? "" : item.todo.reason) : item.task.done_when;
  return why || null;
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
    const text = [RUN_STATE_WORD[run.state], run.cause, ...run.artifacts, run.pull_request].filter(Boolean).join(SEP);
    history.push({ at: run.at, kind: "run", text, worker: run.tool, machine: run.machine });
  }
  for (const todo of item.kind === "todo" ? [item, ...todos] : todos) {
    const title = todoTitle(todo, [item, ...items].find((row) => row.id === todo.goal_id)?.title);
    if (todo.todo.answer !== null) history.push({ at: todo.since, kind: "answered", text: [title, choiceLabel(todo, todo.todo.answer)].join(SEP) });
    else if (!closed(todo)) history.push({ at: todo.since, kind: "asked", text: title });
  }
  if (closed(item)) history.push({ at: item.since, kind: "closed", text: item.state === "done" ? [STATE_WORD.done, item.line].filter(Boolean).join(SEP) : W.notDone });
  history.sort((a, b) => (a.at ?? 0) - (b.at ?? 0));

  return { why: whyOf(item), follows: followed(item, items), check, history };
}
