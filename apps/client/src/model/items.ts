import type { AgentCard, GoalItem, Item, TaskItem, TodoItem, WorkState } from "../api/client";
import { isHiddenInWork, type Route } from "../../../web/src/router";
import { localDay } from ".";
import { goalAsk, heldQuestion, openTodos, todoTitle } from "./todos";

export interface TodoRow {
  readonly kind: "todo" | "question"; readonly id: string; readonly item: TodoItem; readonly title: string;
  readonly keeper: string; readonly due: string | null; readonly dueToday: boolean;
  readonly goal: { readonly id: string; readonly title: string } | null; readonly note: string | null;
}
export interface TodoGroup { readonly id: "today" | "week" | "later"; readonly rows: readonly TodoRow[]; }
export interface GoalLine { readonly id: string; readonly title: string; readonly agent: string; readonly item: GoalItem; }
export type AgentGoals = readonly { readonly agent: { readonly id: string; readonly name: string }; readonly goals: readonly GoalLine[] }[];
export interface FinishedRow { readonly id: string; readonly item: Item; readonly title: string; readonly keeper: string; readonly done: boolean; readonly at: number; }
export interface TodoList { readonly groups: readonly TodoGroup[]; readonly agents: AgentGoals; readonly finished: { readonly rows: readonly FinishedRow[]; readonly more: boolean }; }

export function shownGoal(goals: readonly GoalLine[], todos: readonly TodoItem[]): GoalLine | undefined {
  return goals.find(({ id, item }) => item.on_person || (item.goal.waits ?? []).some((w) => w.kind === "todo") || todos.some((t) => t.goal_id === id))
    ?? goals.reduce<GoalLine | undefined>((last, g) => (!last || g.item.since > last.item.since ? g : last), undefined);
}
export const runningAgents = (goals: AgentGoals): ReadonlySet<string> => new Set(goals.filter((e) => e.goals.some((g) => g.item.state === "running")).map((e) => e.agent.id));

const WORK_STATES: Partial<Record<Item["state"], WorkState>> = { not_started: "planned", running: "in_progress", waiting: "waiting", done: "done" };
export const workState = (state: Item["state"]): WorkState => WORK_STATES[state] ?? "stopped";
export const latestRun = (task: TaskItem) => [...task.task.runs].sort((a, b) => b.attempt - a.attempt)[0];

/** What the core writes on a goal that the open judgements keep from starting. Any other goal not started yet just waits for its turn. */
const AT_CEILING = "judgement to-dos are at the ceiling";

export function readingOf(item: Item, tasks: readonly TaskItem[] = []): { state: WorkState; reason: string | null } {
  const held = item.kind === "task" && (item.state === "running" || item.state === "waiting") ? latestRun(item)?.mid_state : null;
  if (held) return { state: held === "progress_stalled" ? "in_progress" : "waiting", reason: held };
  // A task's open to-do is in its detail and comes first; without one, a delivered run that nothing checked reads as
  // such whether the record calls the task running or, once no run is active, waiting.
  if (item.kind === "task" && (item.state === "running" || (item.state === "waiting" && item.detail.length === 0))) {
    const latest = latestRun(item);
    if (latest?.state === "queued") return { state: "planned", reason: latest.no_node ? "no_node" : "queued" };
    if (latest?.state === "checking") return { state: "in_progress", reason: "verifying" };
    if (latest?.state === "unverified") return { state: workState(item.state), reason: "unchecked" };
  }
  if (item.kind === "goal" && item.state === "not_started") return { state: "planned", reason: item.detail.includes(AT_CEILING) ? "ceiling" : null };
  const waits = item.kind === "goal" ? (item.goal.waits ?? []) : [];
  if (item.kind === "goal" && item.state === "waiting" && !item.on_person && !waits.some((w) => w.kind === "todo")) {
    const queued = waits.find((w) => w.kind === "queued");
    if (queued) {
      if (!queued.task) return { state: "waiting", reason: "account_limit" };
      const task = tasks.find((e) => e.goal_id === item.id && e.title === queued.task);
      const latest = task && latestRun(task);
      return { state: "waiting", reason: latest?.no_node ? "no_node" : "queued" };
    }
  }
  if (item.state === "waiting" && (item.on_person || waits.some((w) => w.kind === "todo"))) return { state: "waiting", reason: "decision" };
  return { state: workState(item.state), reason: null };
}

/** A stopped step stops the goal only when no sibling run is still live. */
export function stoppedSteps(goal: string, rows: readonly Item[]) {
  const steps = rows.filter((row): row is TaskItem => row.kind === "task" && row.goal_id === goal && row.state !== "dropped");
  if (steps.some(step => (step.state === "running" || step.state === "waiting") && latestRun(step)?.state === "running")) return [];
  return steps.filter(step => readingOf(step).state === "stopped");
}

export function displayGoal(rows: readonly Item[], item: GoalItem): GoalItem {
  if (item.state !== "running" && item.state !== "waiting" && item.state !== "not_started") return item;
  return stoppedSteps(item.id, rows).length ? { ...item, state: "stopped" } : item;
}

// Stopped goals remain available for reading, but cannot take a directed message.
const listed = (item: Item) => item.state !== "done" && item.state !== "dropped";
export const itemOpen = (item: Item) => item.kind === "goal"
  ? item.state === "not_started" || item.state === "running" || item.state === "waiting" || item.state === "stuck"
  : listed(item);
export const currentGoals = (groups: AgentGoals, agent: string) =>
  groups.find(each => each.agent.id === agent)?.goals.filter(({ item }) => itemOpen(item)) ?? [];
export const itemAgent = (item: Item) => item.doer ?? item.agent;
export const stopResult = (item: Item) =>
  item.kind !== "task" || workState(item.state) !== "stopped" ? null : item.detail[0] ?? (item.line || null) ?? (latestRun(item)?.line || null);
/** Why the core takes no answer to this to-do from the device that asks, or null. Never worked out from the kind of card (lina#1770). */
export const answerRefused = (item: Item) => (item.kind === "todo" ? item.todo.accepts.reason : null);
/** `refused`: another device could open it again. Null when none can, so nothing offers it. */
export function reopening(item: Item): { readonly refused: "not_owner_device" | "device_unknown" | null } | null {
  if (item.kind !== "todo" || item.todo.reopen.reason === "not_reopenable") return null;
  return { refused: item.todo.reopen.reason };
}
export const ownTodo = (item: TodoItem) => item.todo.opened_by === "person";

export type Prepared = NonNullable<TodoItem["todo"]["prepared"]>;
/** The agent assigned to prepare a to-do, unless it is the keeper, whose face the to-do already shows (lina#60). */
export const assignedOther = (item: TodoItem): string | null => (item.todo.assignedAgent !== item.agent ? item.todo.assignedAgent : null);
/** Where a prepared file opens: the Desk once committed, else the run's own file. `route` is null where this app has no such screen. */
export function preparedFile(results: Prepared["results"], workOnly: boolean): { readonly name: string; readonly route: Route | null } | null {
  if (!results) return null;
  const [path, route]: [string, Route] = results.kind === "desk" ? [results.path, { name: "file", repo: results.repo, path: results.path }] : [results.name, { name: "result", run: results.run, path: results.name }];
  return { name: path.split("/").pop() || path, route: workOnly && isHiddenInWork(route.name) ? null : route };
}
export const endable = (item: TodoItem) => item.todo.endable;
const finishedTodo = (item: Item): item is TodoItem =>
  item.kind === "todo" && item.state === "done" && (item.todo.answered_by === "person" || (item.todo.answered_by === "agent" && item.todo.answer_source !== "evidence"));

function weekEndOf(today: string): string {
  const date = new Date(`${today}T00:00:00`);
  date.setDate(date.getDate() + (7 - ((date.getDay() + 6) % 7)) - 1);
  return localDay(date.getTime() / 1000);
}

export function buildRecordLists(rows: readonly Item[], agents: readonly AgentCard[]) {
  const every = [...new Map(rows.map((i) => [i.id, i])).values()], items = every.filter((i) => i.state !== "dropped");
  const goals = items.filter((i): i is GoalItem => i.kind === "goal"), todos = openTodos(items);
  const goalTitles = new Map(goals.map((g) => [g.id, g.title]));
  const keepers = new Map<string, string>([...items.map((i) => [i.id, itemAgent(i)] as const), ...todos.map((w) => [w.id, w.agent] as const)]);
  const agentGoals: AgentGoals = agents
    .map((a) => ({ agent: { id: a.id, name: a.name }, goals: goals.filter((g) => listed(g) && g.agent === a.id).map((g): GoalLine => ({ id: g.id, title: g.title, agent: g.agent, item: displayGoal(items, g) })) }))
    .filter((e) => e.goals.length > 0);
  const finished: FinishedRow[] = every.filter(finishedTodo).filter((item) => !heldQuestion(item)).sort((a, b) => b.since - a.since)
    .map((item) => ({ id: item.id, item, title: todoTitle(item, item.goal_id ? goalTitles.get(item.goal_id) : undefined), keeper: item.agent, done: true, at: item.since }));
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
    return { group, row: { kind, id: todo.id, item: todo, title: todoTitle(todo, goalTitle || undefined), keeper: todo.agent, due: todo.due, dueToday: todo.due === today, goal, note: goalAsk(todo) ? null : todo.todo.reason || todo.line || null } satisfies TodoRow };
  });
  const groups = (["today", "week", "later"] as const).map((id) => ({ id, rows: rows.filter((e) => e.group === id).map((e) => e.row) })).filter((g) => g.rows.length > 0);
  return { groups, agents: agentGoals, finished: { rows: finished, more } };
}
