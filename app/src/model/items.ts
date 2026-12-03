import type { DevicesView, DueGroups, GoalItem, GoalList, Item, ItemDetail, ItemList, ItemRow, ItemSummary, Machine, MachinesView, MineRow, Person, Run, TaskItem, TodoItem, WorkCardDetail, WorkCardList, WorkCardSummary, WorkGoal, WorkInbox, WorkState } from "../api/client";
import { choiceLabel, goalAsk, openTodos, todoTitle } from "./todos";

/**
 * The core's work record (`Item[]`, work-client.yaml) in the shapes the version 1 view model reads: its cards, goals,
 * the owner's questions and own to-dos. One adapter, no other place reads an Item.
 */
export interface RecordView {
  /** The agents and the goal rows. */
  readonly items: ItemList;
  /** Every goal with its tasks as cards. */
  readonly goals: GoalList;
  /** Every task as a card. */
  readonly cards: WorkCardList;
  /** The open waits on the person that belong to a goal. */
  readonly inbox: WorkInbox;
  /** The person's own to-dos: open waits with no goal. */
  readonly mine: readonly MineRow[];
  /** Every open row that has a due day, for dueGroups. */
  readonly dueRows: readonly ItemRow[];
  /** The person's open to-dos, with a goal or without. */
  readonly todos: readonly TodoItem[];
  /** The agent that keeps each row, by the row's id: whose chat holds it. */
  readonly keepers: ReadonlyMap<string, string>;
  /** The agents' open goals, agent by agent, for the to-do list (lina-app#295). */
  readonly agentGoals: AgentGoals;
  /** The done and dropped rows the final read holds, newest first. */
  readonly finished: readonly FinishedRow[];
}

/**
 * One row of the person's to-dos in the to-do list (lina-app#295): a to-do the person wrote himself, else a question.
 * `keeper` is the agent that keeps it, whose chat holds its card; `note` what it says beyond its title; `item` the row
 * its card (lina-app#293) is drawn from.
 */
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

/** The to-dos due by when, on the owner's calendar: today (overdue too), this week (to Sunday), later. */
export interface TodoGroup {
  readonly id: "today" | "week" | "later";
  readonly rows: readonly TodoRow[];
}

/** An agent's open goal (lina-app#295); its card (lina-app#293), drawn from `item`, gives its ring and its status. */
export interface GoalLine {
  readonly id: string;
  readonly title: string;
  readonly agent: string;
  readonly item: GoalItem;
}

/** Each agent with an open goal and those goals, in the core's agent order. */
export type AgentGoals = readonly { readonly agent: { readonly id: string; readonly name: string }; readonly goals: readonly GoalLine[] }[];

/** A row of the final read: done, or dropped without being done; `at` is when it closed; its card is drawn from `item`. */
export interface FinishedRow {
  readonly id: string;
  readonly item: Item;
  readonly title: string;
  readonly keeper: string;
  readonly done: boolean;
  readonly at: number;
}

/**
 * The to-do list (lina-app#295): the person's to-dos in their groups (no group drawn empty), the agents' open goals, and
 * the finished rows, with whether a page more of them may remain.
 */
export interface TodoList {
  readonly groups: readonly TodoGroup[];
  readonly agents: AgentGoals;
  readonly finished: { readonly rows: readonly FinishedRow[]; readonly more: boolean };
}

/** The v1 state of a row's state. A dropped row is closed without being done: it reads as stopped where it is shown at all. */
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

/**
 * A row's v1 state, with the reason that reads in its place. The core reads a task running as soon as it has any run, so
 * a running task is read by its latest run (lina-app#337, #355): queued has not started, and a queued run no joined
 * machine can take says so from `no_machine`. Checking and unverified are being verified.
 */
function readingOf(item: Item): { state: WorkState; reason: string | null } {
  if (item.kind === "task" && item.state === "running") {
    const latest = [...item.task.runs].sort((a, b) => b.attempt - a.attempt)[0];
    if (latest?.state === "queued") return { state: "planned", reason: latest.no_machine ? "no_machine" : "queued" };
    if (latest?.state === "checking" || latest?.state === "unverified") return { state: "in_progress", reason: "verifying" };
  }
  // The person's move reads as what they have to do, never 대기: a to-do waiting on them, or a goal that waits on one of
  // the person's to-dos (goal.waits).
  if (item.state === "waiting" && (item.on_person || (item.kind === "goal" && item.goal.waits.some((wait) => wait.kind === "todo")))) return { state: "waiting", reason: "decision" };
  return { state: workState(item.state), reason: null };
}

const open = (item: Item) => item.state !== "done" && item.state !== "dropped";
const agentOf = (item: Item) => item.doer ?? item.agent;
/** The one line a stopped or waiting row says: what it waits for or why it stopped, else the agent's sentence. */
const askOf = (item: Item, line: string) => item.detail[0] ?? (line || null) ?? latestCause(item);

/** The cause of a task's latest run, or null when it has none (lina-app#406). */
function latestCause(item: Item): string | null {
  if (item.kind !== "task") return null;
  return [...item.task.runs].sort((a, b) => b.attempt - a.attempt)[0]?.cause || null;
}

/** What a stopped task says of why: its core lines, the agent's sentence, else its latest run's cause; null when none (lina-app#406). */
export function stopResult(item: Item): string | null {
  return item.kind === "task" && workState(item.state) === "stopped" ? askOf(item, item.line) : null;
}

/**
 * A to-do the person wrote himself (`POST /work/items`): no goal, no task, no options, and no reason, recommendation or
 * material, one of which every to-do an agent or the core opens carries. Only it has the checkbox and stands under 나중
 * with no due day; any other to-do is a question, which ends by its answer (lina-app#429).
 */
export function ownTodo(item: TodoItem): boolean {
  const { options, reason, recommend, material } = item.todo;
  return !item.goal_id && !item.task_id && !options.length && !reason && !recommend && !material;
}

/** One row as a card's list line; `goalTitle` is its goal's title, `at` when the read landed (epoch seconds). */
export function workCard(item: Item, goalTitle: string | null, at: number): WorkCardSummary {
  const { state, reason } = readingOf(item);
  const ended = state === "done";
  // A goal's to-do from the core: its sentence is its title, so it is no line of its own.
  const line = goalAsk(item) ? "" : item.line;
  const title = todoTitle(item, goalTitle ?? undefined);
  const ask = askOf(item, line);
  return {
    agent: agentOf(item),
    ...(state === "stopped" || state === "waiting" ? { ask } : {}),
    // An open row counts from its last change. The contract gives no task's start (a run's `at` is its last change), so
    // how long a finished row took is not known: it counts nothing (lina-app#295).
    elapsedSeconds: ended ? 0 : Math.max(0, at - item.since),
    ...(ended ? { endedAt: item.since } : {}),
    goalTitle,
    id: item.id,
    now: ended ? null : line || null,
    plain: { title, now: ended ? null : line || null, result: ended ? line || null : null },
    reason: item.state === "stuck" ? "failed" : reason,
    state,
    title,
    todoProgress: { done: 0, total: 0 },
    ...(item.on_person ? { waitingOn: "owner" } : {}),
  };
}

function cardRun(run: Run): WorkCardDetail["runs"][number] {
  const live = run.state === "running" || run.state === "checking";
  return { endedAt: live ? null : run.at, id: run.attempt, lastHeartbeatAt: null, live, outcome: run.cause || null, profile: run.tool, startedAt: run.at, status: run.state, summary: run.cause || null };
}

/** One row as a card's page: the list line, and empty lists where the contract has nothing (comments, gates, to-dos...). */
export function workCardDetail(item: Item, goalTitle: string | null, at: number): WorkCardDetail {
  const card = workCard(item, goalTitle, at);
  return {
    ...card,
    artifacts: [],
    comments: [],
    gates: [],
    plain: { ...card.plain, history: [] },
    runs: item.kind === "task" ? item.task.runs.map(cardRun) : [],
    runsAwaitingVerdict: [],
    todos: [],
    workerRuns: [],
  };
}

/** One row as a line of the record's item list. */
function itemSummary(item: Item, todos: ItemSummary["todos"]): ItemSummary {
  const ended = item.state === "done" || item.state === "dropped";
  const { state, reason } = readingOf(item);
  return {
    addedBy: null,
    agent: agentOf(item),
    area: null,
    closedAt: ended ? item.since : null,
    commentCount: 0,
    createdAt: item.since,
    doneCondition: item.kind === "goal" ? item.goal.direction : item.kind === "task" ? item.task.done_when : null,
    due: item.due,
    id: item.id,
    kind: item.kind === "goal" ? "goal" : "todo",
    lastActivityAt: item.since,
    mine: item.on_person,
    parent: item.goal_id,
    projects: [],
    reason,
    runCount: item.kind === "task" ? item.task.runs.length : 0,
    state,
    stateSince: item.since,
    title: item.title,
    todos,
  };
}

/** One row as the record's item page: a goal, a to-do of the person (a wait with no goal) or a wait. */
export function itemDetail(item: Item, goalTitle?: string): ItemDetail {
  const wait = item.kind === "todo" ? item.todo : null;
  const asked = goalAsk(item);
  return {
    ...itemSummary(item, null),
    title: todoTitle(item, goalTitle),
    artifacts: [],
    basis: [],
    children: [],
    // An answered wait keeps the answer's words as the one comment the page reads them from (answerOf).
    comments: wait?.answer ? [{ at: item.since, by: wait.answered_by ?? "", cid: item.id, kind: "answer", replies: [], status: "resolved", text: choiceLabel(item, wait.answer) }] : [],
    decision: wait ? { answered: wait.answered_by !== null, at: null, choices: wait.options, cid: item.id, kind: "ask", recommended: wait.recommend || null, text: asked ? "" : wait.reason } : null,
    links: [],
    ownerDone: null,
    runs: [],
    why: asked ? null : item.line || null,
    workCards: [],
  };
}

function goalRow(goal: GoalItem, tasks: readonly TaskItem[]): ItemSummary {
  const own = tasks.filter((task) => task.goal_id === goal.id);
  return itemSummary(goal, { done: own.filter((task) => task.state === "done").length, total: own.length });
}

/**
 * The whole record in the v1 shapes. `rows` are the open rows and the final ones the page holds (a row in both counts
 * once); `agents` are the core's `GET /agents`; `at` is when the rows were read (epoch seconds), what each card's
 * `elapsedSeconds` counts to. Dropped rows are not listed.
 */
export function recordView(rows: readonly Item[], agents: readonly Person[], at: number): RecordView {
  const every = [...new Map(rows.map((item) => [item.id, item])).values()];
  const items = every.filter((item) => item.state !== "dropped");
  const goals = items.filter((item): item is GoalItem => item.kind === "goal");
  const tasks = items.filter((item): item is TaskItem => item.kind === "task");
  const waits = openTodos(items);
  const titles = new Map(goals.map((goal) => [goal.id, goal.title]));
  const cardOf = (task: TaskItem) => workCard(task, task.goal_id ? (titles.get(task.goal_id) ?? null) : null, at);
  const cards = tasks.map(cardOf);
  return {
    todos: waits,
    // An open to-do's agent is its owner, as in the inbox below.
    keepers: new Map([...items.map((item) => [item.id, agentOf(item)] as const), ...waits.map((wait) => [wait.id, wait.agent] as const)]),
    agentGoals: agents
      .map((agent) => ({
        agent: { id: agent.id, name: agent.name },
        goals: goals.filter((goal) => open(goal) && goal.agent === agent.id).map((goal): GoalLine => ({ id: goal.id, title: goal.title, agent: goal.agent, item: goal })),
      }))
      .filter((each) => each.goals.length > 0),
    // The person's 완료 (lina-app#372): only a to-do the person ended. A task or goal the core dropped or finished is not a row here.
    finished: every
      .filter((item) => item.kind === "todo" && item.state === "done" && item.todo.answered_by === "person")
      .sort((a, b) => b.since - a.since)
      .map((item) => ({ id: item.id, item, title: todoTitle(item, item.goal_id ? titles.get(item.goal_id) : undefined), keeper: item.agent, done: true, at: item.since })),
    items: {
      agents: agents.map((agent) => ({ id: agent.id, name: agent.name, ...(agent.avatar ? { avatar: true as const } : {}) })),
      at,
      errors: [],
      items: goals.map((goal) => goalRow(goal, tasks)),
      owner: null,
      version: 1,
    },
    goals: {
      goals: goals.map(
        (goal): WorkGoal => ({
          agent: agentOf(goal),
          artifacts: [],
          elapsedSeconds: Math.max(0, at - goal.since),
          evidence: [],
          id: goal.id,
          ...readingOf(goal),
          title: goal.title,
          workCards: tasks.filter((task) => task.goal_id === goal.id).map(cardOf),
        }),
      ),
    },
    cards: { cards },
    inbox: {
      blocked: [],
      questions: waits.filter((wait) => wait.goal_id).map((wait) => {
        const title = todoTitle(wait, wait.goal_id ? titles.get(wait.goal_id) : undefined);
        return { agent: wait.agent, askedAt: wait.since, body: title, cardId: wait.id, commentId: 0, title };
      }),
    },
    mine: waits.filter((wait) => !wait.goal_id).map((wait): MineRow => ({ agent: wait.agent, due: wait.due, id: wait.id, title: wait.title, waiting: false })),
    dueRows: items.filter((item) => open(item) && item.due && (item.kind !== "todo" || !item.goal_id)).map((item): ItemRow => ({ agent: agentOf(item), due: item.due, id: item.id, kind: item.kind === "goal" ? "goal" : "todo", title: item.title })),
  };
}

/** The last day of the owner's calendar week `today` falls in: its Sunday. */
function weekEndOf(today: string): string {
  const date = new Date(`${today}T00:00:00`);
  date.setDate(date.getDate() + (7 - ((date.getDay() + 6) % 7)) - 1);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** The open rows' due days as the due screen's groups on the owner's calendar: overdue, today, this week (to Sunday), later. */
export function dueGroups(rows: readonly ItemRow[], today: string): DueGroups {
  const weekEnd = weekEndOf(today);
  const sorted = [...rows].sort((a, b) => (a.due ?? "").localeCompare(b.due ?? ""));
  const due = (row: ItemRow) => row.due ?? "";
  return {
    overdue: sorted.filter((row) => due(row) < today),
    today: sorted.filter((row) => due(row) === today),
    week: sorted.filter((row) => due(row) > today && due(row) <= weekEnd),
    later: sorted.filter((row) => due(row) > weekEnd),
  };
}

/**
 * The to-do list on the owner's calendar day `today` (lina-app#295). A dated to-do stands by its due day: overdue and
 * today under today, then this week (to Sunday), then later. With no date, a question stands under today; only the
 * person's own to-dos (ownTodo) stand under later. Dated rows come first,
 * the earliest first; the rest keep the core's order. `more`: a page more of the finished rows may remain.
 */
export function todoList(view: RecordView | undefined, today: string, more: boolean): TodoList {
  // A record built in part (a test's) lists no to-dos, goals or finished rows where it leaves them out, as buildModel reads it.
  if (!view) return { groups: [], agents: [], finished: { rows: [], more: false } };
  const titles = new Map((view.goals?.goals ?? []).map((goal) => [goal.id, goal.title]));
  const weekEnd = weekEndOf(today);
  const byDue = [...(view.todos ?? [])].sort((a, b) => (a.due === b.due ? 0 : a.due === null ? 1 : b.due === null ? -1 : a.due < b.due ? -1 : 1));
  const rows = byDue.map((todo) => {
    const kind = ownTodo(todo) ? "todo" : "question";
    const group: TodoGroup["id"] = todo.due ? (todo.due <= today ? "today" : todo.due <= weekEnd ? "week" : "later") : kind === "question" ? "today" : "later";
    const goal = todo.goal_id ? { id: todo.goal_id, title: titles.get(todo.goal_id) ?? "" } : null;
    const row: TodoRow = { kind, id: todo.id, item: todo, title: todoTitle(todo, goal?.title), keeper: todo.agent, due: todo.due, dueToday: todo.due === today, goal: goal?.title ? goal : null, note: goalAsk(todo) ? null : todo.todo.reason || todo.line || null };
    return { group, row };
  });
  const groups = (["today", "week", "later"] as const).map((id) => ({ id, rows: rows.filter((each) => each.group === id).map((each) => each.row) })).filter((group) => group.rows.length > 0);
  return { groups, agents: view.agentGoals ?? [], finished: { rows: view.finished ?? [], more } };
}

/**
 * The core's machines (`GET /devices`) as the status screen's rows. The record holds a machine's runners and how their
 * sign-ins stand, its room and last report: its readings and proxy are not in the contract, so those stay empty. A runner
 * whose newest sign-in did not end signed_in (none yet, failed, needs_person) needs one: its cell offers it.
 */
export function devicesView(view: MachinesView): DevicesView {
  return {
    at: view.at,
    errors: [],
    machines: view.machines.map((machine): Machine => {
      const ok = machine.joined && machine.seenAt !== null;
      return {
        cap: machine.cap,
        cores: null,
        cpu: null,
        disk: null,
        freeGb: null,
        load: null,
        memory: null,
        metricsAt: null,
        metricsWhy: null,
        name: machine.name,
        proxy: null,
        reachable: machine.seenAt !== null,
        role: "work",
        runners: machine.runners.map(({ name, signIn, signingIn }) => {
          const signedIn = signIn === "signed_in";
          return { fleet: null, installed: null, name, ready: null, signIn: signedIn ? signIn : null, signingIn, type: null, why: signedIn ? null : "sign_in" };
        }),
        running: machine.running,
        state: ok ? "ok" : "warn",
        temp: null,
        why: machine.joined ? null : "pending",
      };
    }),
    monitored: [],
    person: [],
    version: 1,
  };
}
