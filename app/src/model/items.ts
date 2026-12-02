import type { AgentCard, DevicesView, DueGroups, GoalItem, GoalList, Item, ItemDetail, ItemList, ItemRow, ItemSummary, Machine, MachinesView, MineRow, Run, TaskItem, WaitItem, WorkCardDetail, WorkCardList, WorkCardSummary, WorkGoal, WorkInbox, WorkState } from "../api/client";
import { openTodos } from "./todos";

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
  readonly todos: readonly WaitItem[];
  /** The agent that keeps each row, by the row's id: whose chat holds it. */
  readonly keepers: ReadonlyMap<string, string>;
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

const open = (item: Item) => item.state !== "done" && item.state !== "dropped";
const agentOf = (item: Item) => item.doer ?? item.owner;
/** The one line a stopped or waiting row says: what it waits for or why it stopped, else the agent's sentence. */
const askOf = (item: Item) => item.detail[0] ?? (item.line || null);

/** A task's first run time, the start of the work a finished row took. */
function startedAt(item: Item): number | null {
  const runs = item.kind === "task" ? item.task.runs : [];
  return runs.length ? Math.min(...runs.map((run) => run.at)) : null;
}

/** One row as a card's list line; `goalTitle` is its goal's title, `at` when the read landed (epoch seconds). */
export function workCard(item: Item, goalTitle: string | null, at: number): WorkCardSummary {
  const state = workState(item.state);
  const ended = state === "done";
  const ask = askOf(item);
  return {
    agent: agentOf(item),
    ...(state === "stopped" || state === "waiting" ? { ask } : {}),
    // A finished row counts its work from its first run to its end; any other counts from its last change.
    elapsedSeconds: Math.max(0, ended ? item.since - (startedAt(item) ?? item.since) : at - item.since),
    ...(ended ? { endedAt: item.since } : {}),
    goalTitle,
    id: item.id,
    now: ended ? null : item.line || null,
    plain: { title: item.title, now: ended ? null : item.line || null, result: ended ? item.line || null : null },
    reason: item.state === "stuck" ? "failed" : null,
    state,
    title: item.title,
    todoProgress: { done: 0, total: 0 },
    ...(item.on_person ? { waitingOn: "owner" } : {}),
  };
}

function cardRun(run: Run): WorkCardDetail["runs"][number] {
  const live = run.state === "running" || run.state === "checking" || run.state === "reviewing";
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
    reason: null,
    runCount: item.kind === "task" ? item.task.runs.length : 0,
    state: workState(item.state),
    stateSince: item.since,
    title: item.title,
    todos,
  };
}

/** One row as the record's item page: a goal, a to-do of the person (a wait with no goal) or a wait. */
export function itemDetail(item: Item): ItemDetail {
  const wait = item.kind === "wait" ? item.wait : null;
  return {
    ...itemSummary(item, null),
    artifacts: [],
    basis: [],
    children: [],
    // An answered wait keeps the answer's words as the one comment the page reads them from (answerOf).
    comments: wait?.answer ? [{ at: item.since, by: wait.answered_by ?? "", cid: item.id, kind: "answer", replies: [], status: "resolved", text: wait.answer }] : [],
    decision: wait ? { answered: wait.answered_by !== null, at: null, choices: wait.options, cid: item.id, kind: "ask", recommended: wait.recommend || null, text: wait.reason || item.title } : null,
    links: [],
    ownerDone: null,
    runs: [],
    why: item.line || null,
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
export function recordView(rows: readonly Item[], agents: readonly AgentCard[], at: number): RecordView {
  const items = [...new Map(rows.map((item) => [item.id, item])).values()].filter((item) => item.state !== "dropped");
  const goals = items.filter((item): item is GoalItem => item.kind === "goal");
  const tasks = items.filter((item): item is TaskItem => item.kind === "task");
  const waits = openTodos(items);
  const titles = new Map(goals.map((goal) => [goal.id, goal.title]));
  const cardOf = (task: TaskItem) => workCard(task, task.goal_id ? (titles.get(task.goal_id) ?? null) : null, at);
  const cards = tasks.map(cardOf);
  return {
    todos: waits,
    // An open to-do's agent is its owner, as in the inbox below.
    keepers: new Map([...items.map((item) => [item.id, agentOf(item)] as const), ...waits.map((wait) => [wait.id, wait.owner] as const)]),
    items: {
      agents: agents.map((agent) => ({ id: agent.id, name: agent.name })),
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
          reason: null,
          state: workState(goal.state),
          title: goal.title,
          workCards: tasks.filter((task) => task.goal_id === goal.id).map(cardOf),
        }),
      ),
    },
    cards: { cards },
    inbox: {
      blocked: [],
      questions: waits.filter((wait) => wait.goal_id).map((wait) => ({ agent: wait.owner, askedAt: wait.since, body: wait.title, cardId: wait.id, commentId: 0, title: wait.title })),
    },
    mine: waits.filter((wait) => !wait.goal_id).map((wait): MineRow => ({ agent: wait.owner, due: wait.due, id: wait.id, title: wait.title, waiting: false })),
    dueRows: items.filter((item) => open(item) && item.due && (item.kind !== "wait" || !item.goal_id)).map((item): ItemRow => ({ agent: agentOf(item), due: item.due, id: item.id, kind: item.kind === "goal" ? "goal" : "todo", title: item.title })),
  };
}

/** The open rows' due days as the due screen's groups on the owner's calendar: overdue, today, this week (to Sunday), later. */
export function dueGroups(rows: readonly ItemRow[], today: string): DueGroups {
  const date = new Date(`${today}T00:00:00`);
  date.setDate(date.getDate() + (7 - ((date.getDay() + 6) % 7)) - 1);
  const pad = (n: number) => String(n).padStart(2, "0");
  const weekEnd = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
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
