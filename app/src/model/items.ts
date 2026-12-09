import type { AgentCard, GoalItem, Item, TaskItem, TodoItem, WorkState } from "../api/client";
import { goalAsk, openTodos, todoTitle } from "./todos";

export interface TodoRow {
  readonly kind: "todo" | "question";
  readonly id: string;
  readonly item: TodoItem;
  readonly title: string;
  readonly keeper: string;
  readonly due: string | null;
  readonly dueToday: boolean;
  readonly goal: { readonly id: string; readonly title: string } | null;
  readonly note: string | null;
}

export interface TodoGroup {
  readonly id: "today" | "week" | "later";
  readonly rows: readonly TodoRow[];
}

export interface GoalLine {
  readonly id: string;
  readonly title: string;
  readonly agent: string;
  readonly item: GoalItem;
}

export function shownGoal(goals: readonly GoalLine[], todos: readonly TodoItem[]): GoalLine | undefined {
  const deciding = goals.find(({ id, item }) => item.on_person || (item.goal.waits ?? []).some((wait) => wait.kind === "todo") || todos.some((todo) => todo.goal_id === id));
  return deciding ?? goals.reduce<GoalLine | undefined>((last, goal) => (!last || goal.item.since > last.item.since ? goal : last), undefined);
}

export type AgentGoals = readonly { readonly agent: { readonly id: string; readonly name: string }; readonly goals: readonly GoalLine[] }[];

export function runningAgents(goals: AgentGoals): ReadonlySet<string> {
  return new Set(goals.filter((each) => each.goals.some((goal) => goal.item.state === "running")).map((each) => each.agent.id));
}

export interface FinishedRow {
  readonly id: string;
  readonly item: Item;
  readonly title: string;
  readonly keeper: string;
  readonly done: boolean;
  readonly at: number;
}

export interface TodoList {
  readonly groups: readonly TodoGroup[];
  readonly agents: AgentGoals;
  readonly finished: { readonly rows: readonly FinishedRow[]; readonly more: boolean };
}

export function workState(state: Item["state"]): WorkState {
  switch (state) {
    case "not_started":
      return "planned";
    case "running":
      return "in_progress";
    case "waiting":
      return "waiting";
    case "done":
      return "done";
    default:
      return "stopped";
  }
}

export function readingOf(item: Item, tasks: readonly TaskItem[] = []): { state: WorkState; reason: string | null } {
  if (item.kind === "task" && item.state === "running") {
    const latest = [...item.task.runs].sort((a, b) => b.attempt - a.attempt)[0];
    if (latest?.state === "queued") return { state: "planned", reason: latest.no_machine ? "no_machine" : "queued" };
    if (latest?.state === "checking" || latest?.state === "unverified") return { state: "in_progress", reason: "verifying" };
  }
  if (item.kind === "goal" && item.state === "not_started") return { state: "planned", reason: "ceiling" };
  const waits = item.kind === "goal" ? (item.goal.waits ?? []) : [];
  if (item.kind === "goal" && item.state === "waiting" && !item.on_person && !waits.some((wait) => wait.kind === "todo")) {
    const queued = waits.find((wait) => wait.kind === "queued");
    if (queued) {
      const task = tasks.find((each) => each.goal_id === item.id && each.title === queued.task);
      const latest = task && [...task.task.runs].sort((a, b) => b.attempt - a.attempt)[0];
      return { state: "waiting", reason: latest?.no_machine ? "no_machine" : "queued" };
    }
  }
  if (item.state === "waiting" && (item.on_person || waits.some((wait) => wait.kind === "todo"))) return { state: "waiting", reason: "decision" };
  return { state: workState(item.state), reason: null };
}

export const itemOpen = (item: Item) => item.state !== "done" && item.state !== "dropped";
export const itemAgent = (item: Item) => item.doer ?? item.agent;

export function stopResult(item: Item): string | null {
  if (item.kind !== "task" || workState(item.state) !== "stopped") return null;
  const runLine = [...item.task.runs].sort((a, b) => b.attempt - a.attempt)[0]?.line || null;
  return item.detail[0] ?? (item.line || null) ?? runLine;
}

export function reopenable(item: Item): item is TodoItem {
  return item.kind === "todo" && item.state === "done" && item.todo.answered_by === "person";
}

export function ownTodo(item: TodoItem): boolean {
  return item.todo.opened_by === "person";
}

export function endable(item: TodoItem): boolean {
  return item.todo.endable;
}

function finishedTodo(item: Item): item is TodoItem {
  if (item.kind !== "todo" || item.state !== "done") return false;
  return item.todo.answered_by === "person" || (item.todo.answered_by === "agent" && item.todo.answer_source !== "evidence");
}

function weekEndOf(today: string): string {
  const date = new Date(`${today}T00:00:00`);
  date.setDate(date.getDate() + (7 - ((date.getDay() + 6) % 7)) - 1);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

export function buildRecordLists(rows: readonly Item[], agents: readonly AgentCard[]) {
  const every = [...new Map(rows.map((item) => [item.id, item])).values()];
  const items = every.filter((item) => item.state !== "dropped");
  const goals = items.filter((item): item is GoalItem => item.kind === "goal");
  const todos = openTodos(items);
  const titles = new Map(goals.map((goal) => [goal.id, goal.title]));
  const keepers = new Map<string, string>([
    ...items.map((item) => [item.id, itemAgent(item)] as const),
    ...todos.map((wait) => [wait.id, wait.agent] as const),
  ]);
  const agentGoals: AgentGoals = agents
    .map((agent) => ({
      agent: { id: agent.id, name: agent.name },
      goals: goals.filter((goal) => itemOpen(goal) && goal.agent === agent.id).map((goal): GoalLine => ({ id: goal.id, title: goal.title, agent: goal.agent, item: goal })),
    }))
    .filter((each) => each.goals.length > 0);
  const finished: FinishedRow[] = every
    .filter(finishedTodo)
    .sort((a, b) => b.since - a.since)
    .map((item) => ({ id: item.id, item, title: todoTitle(item, item.goal_id ? titles.get(item.goal_id) : undefined), keeper: item.agent, done: true, at: item.since }));
  const goalTitles = new Map(goals.map((goal) => [goal.id, goal.title]));
  return { every, items, goals, todos, keepers, agentGoals, finished, goalTitles };
}

export function todoList(todos: readonly TodoItem[], goalTitles: ReadonlyMap<string, string>, agentGoals: AgentGoals, finished: readonly FinishedRow[], today: string, more: boolean): TodoList {
  const weekEnd = weekEndOf(today);
  const byDue = [...todos].sort((a, b) => (a.due === b.due ? 0 : a.due === null ? 1 : b.due === null ? -1 : a.due < b.due ? -1 : 1));
  const rows = byDue.map((todo) => {
    const kind = ownTodo(todo) ? "todo" : "question";
    const group: TodoGroup["id"] = todo.due ? (todo.due <= today ? "today" : todo.due <= weekEnd ? "week" : "later") : kind === "question" ? "today" : "later";
    const goalTitle = todo.goal_id ? (goalTitles.get(todo.goal_id) ?? "") : "";
    const goal = todo.goal_id && goalTitle ? { id: todo.goal_id, title: goalTitle } : null;
    const row: TodoRow = { kind, id: todo.id, item: todo, title: todoTitle(todo, goalTitle || undefined), keeper: todo.agent, due: todo.due, dueToday: todo.due === today, goal, note: goalAsk(todo) ? null : todo.todo.reason || todo.line || null };
    return { group, row };
  });
  const groups = (["today", "week", "later"] as const)
    .map((id) => ({ id, rows: rows.filter((each) => each.group === id).map((each) => each.row) }))
    .filter((group) => group.rows.length > 0);
  return { groups, agents: agentGoals, finished: { rows: finished, more } };
}
