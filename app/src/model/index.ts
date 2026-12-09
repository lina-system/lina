import type { AgentCard, GoalItem, Item, TaskItem, TodoItem, WorkState } from "../api/client";
import { WORK_ONLY } from "../mode";
import { href } from "../router";
import { clockAt } from "../time";
import { holdsRefsOnly, nowMayShow, sentenceMayShow, unitMayShow, unitOf, withoutRefs } from "./fold";
import { buildRecordLists, readingOf, runningAgents, stopResult, todoList, type AgentGoals, type TodoList } from "./items";
import { cardKind, type CardKind } from "./kind";
import { choices, todoTitle } from "./todos";
import { CRUMB, KIND_TITLE, NOW_WORD, SEP, SOURCE_WORD, STOP_WAIT, STOP_WORD, W, reasonWord, stateLabel } from "../words";

export interface ModelInput {
  readonly items?: readonly Item[];
  readonly agents?: readonly AgentCard[];
  readonly cardsAt?: number;
  readonly finalMore?: boolean;
  readonly failed: readonly string[];
  readonly pending?: Pending;
  readonly seen?: ReadonlyMap<string, number>;
}

export interface Pending {
  readonly hidden: ReadonlySet<string>;
}

export interface Agent {
  readonly id: string;
  readonly name: string;
  readonly letter: string;
  readonly avatar: boolean;
  readonly index: number;
  readonly href: string;
  readonly lastMessageAt: number | null;
}

export interface StopReasonText {
  readonly lead: string;
  readonly text: string;
  readonly folded: boolean;
}

export interface CardRow {
  readonly key: string;
  readonly kind: "card";
  readonly work: CardKind;
  readonly id: string;
  readonly href: string;
  readonly title: string | null;
  readonly name: string;
  readonly agent: string | null;
  readonly state: WorkState;
  readonly reason: string | null;
  readonly startedAt: number | null;
  readonly stateAt: number | null;
  readonly endedAt: number | null;
  readonly now: string | null;
  readonly ownName?: string | null;
  readonly sub?: string | null;
  readonly when?: string | null;
  readonly goalTitle?: string | null;
  readonly stop?: { readonly words: string; readonly known: boolean; readonly owner: boolean; readonly retry: boolean; readonly reason?: StopReasonText | null } | null;
}

export type DecisionTarget = { readonly kind: "item"; readonly id: string } | { readonly kind: "card"; readonly id: string };

export interface GoalRow {
  readonly id: string;
  readonly state: WorkState;
  readonly reason: string | null;
  readonly stateSince: number | null;
}

export interface Model {
  readonly agents: readonly Agent[];
  readonly names: ReadonlyMap<string, string>;
  readonly todos: { readonly open: number; readonly waitingSince: ReadonlyMap<string, number>; readonly rows: readonly TodoItem[] };
  readonly todoList: TodoList;
  readonly agentGoals: AgentGoals;
  readonly running: ReadonlySet<string>;
  readonly unseen: ReadonlySet<string>;
  readonly keepers: ReadonlyMap<string, string>;
  readonly goals: readonly GoalRow[];
  readonly cards: ReadonlyMap<string, CardRow>;
  readonly unlisted: ReadonlySet<string>;
  readonly items: ReadonlyMap<string, Item>;
  readonly errors: readonly string[];
  readonly today: string;
  readonly now: number;
}

export function localDay(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function maxOf(values: (number | null | undefined)[]): number | null {
  const present = values.filter((value): value is number => typeof value === "number");
  return present.length ? Math.max(...present) : null;
}

export function storedTitle(title: string | null | undefined): string | null {
  return title?.replace(/\s+/g, " ").trim() || null;
}

export function cardTitle(checked: string | null, own: string | null): string | null {
  return storedTitle(checked) ?? storedTitle(own);
}

const BRACKET = /\s*[([]([^()[\]]*)[)\]]/g;

export function asWritten(text: string): string {
  return text
    .replace(BRACKET, (bracket, inner: string) => (holdsRefsOnly(inner) ? "" : bracket))
    .replace(/\s+/g, " ")
    .trim();
}

export function wholeTitle(title: string | null | undefined): string | null {
  const whole = title ? asWritten(title) : "";
  return whole && withoutRefs(whole) === whole && sentenceMayShow(whole, true) ? whole : null;
}

export function itemContext(items: ReadonlyMap<string, Item>, item: Pick<Item, "id" | "kind" | "title" | "goal_id" | "line">): string {
  const parent = item.goal_id ? items.get(item.goal_id) : undefined;
  if (item.kind === "todo") return todoTitle(item as TodoItem, parent?.kind === "goal" ? (storedTitle(parent.title) ?? parent.title) : undefined);
  return [parent?.kind === "goal" ? parent.title : null, item.title].map(storedTitle).filter(Boolean).join(CRUMB);
}

export const ROW_REASON_MAX = 30;

export function cutAtWord(text: string, max: number): string {
  const flat = text.replace(/\s+/g, " ").trim();
  const letters = [...flat];
  if (letters.length <= max) return flat;
  const head = letters.slice(0, max - 1).join("");
  const space = head.lastIndexOf(" ");
  return `${(space > 0 ? head.slice(0, space) : head).replace(/[\s.,:;·]+$/, "")}…`;
}

const IDENTIFIER = /^[\w.-]+$/;

export function stopReasonText(text: string | null | undefined): { readonly text: string; readonly folded: boolean } | null {
  const whole = text?.trim();
  if (!whole || IDENTIFIER.test(whole)) return null;
  const unit = unitOf(whole);
  return unitMayShow(unit) ? { text: unit, folded: false } : { text: whole, folded: true };
}

const movedAt = (row: CardRow) => row.endedAt ?? row.startedAt ?? row.stateAt;

export function apart(rows: readonly CardRow[], now: number): CardRow[] {
  const first = (row: CardRow) => row.title ?? row.name;
  const shared = new Map<string, number>();
  for (const row of rows) shared.set(first(row), (shared.get(first(row)) ?? 0) + 1);
  const named = rows.map((row) => {
    const own = row.ownName && row.ownName !== first(row) ? row.ownName : null;
    return own && (shared.get(first(row)) ?? 0) > 1 ? { ...row, name: own, sub: first(row), when: null } : { ...row, name: first(row), sub: own, when: null };
  });
  const key = (row: CardRow) => [row.name, row.sub ?? "", row.stop?.words ?? ""].join("\n");
  const seen = new Map<string, number>();
  for (const row of named) seen.set(key(row), (seen.get(key(row)) ?? 0) + 1);
  return named.map((row) => {
    const at = movedAt(row);
    return (seen.get(key(row)) ?? 0) > 1 && at !== null ? { ...row, when: clockAt(at, now) } : row;
  });
}

function stopWords(reason: string | null, { asked = false }: { asked?: boolean }): NonNullable<CardRow["stop"]> {
  const why = reason && Object.hasOwn(STOP_WORD.why, reason) ? STOP_WORD.why[reason] : null;
  if (asked || reason === "decision" || reason === "feedback") {
    return why ? { words: why, known: true, owner: true, retry: false } : { words: (reason && STOP_WAIT[reason]) || W.needsCheck, known: true, owner: true, retry: false };
  }
  if (reason === "review") return { words: W.waitReview, known: true, owner: false, retry: false };
  const word = why ?? reasonWord(reason);
  return { words: word ?? "", known: false, owner: false, retry: false };
}

function taskCardRow(task: TaskItem, goalTitle: string | null): CardRow {
  const { state, reason } = readingOf(task);
  const ownName = storedTitle(task.title);
  const title = storedTitle(goalTitle) ?? ownName;
  const work = cardKind(ownName ?? "");
  const nowLine = task.line && nowMayShow(task.line, true) ? task.line.trim() : null;
  const stopResultText = state === "stopped" ? stopResult(task) : null;
  const baseStop = state === "stopped" ? stopWords(task.state === "stuck" ? "failed" : task.state === "dropped" ? "dropped" : reason, { asked: task.on_person }) : null;
  let stop = baseStop;
  if (baseStop && stopResultText) {
    const whole = stopReasonText(stopResultText);
    const short = cutAtWord(stopResultText, ROW_REASON_MAX);
    stop = !baseStop.words
      ? { ...baseStop, words: short, reason: { lead: "", text: whole?.text ?? stopResultText, folded: whole?.folded ?? false } }
      : { ...baseStop, words: [baseStop.words, short].filter(Boolean).join(SEP), ...(whole && whole.text !== short ? { reason: { lead: baseStop.words, ...whole } } : {}) };
  }
  return {
    key: `card:${task.id}`,
    kind: "card",
    work,
    id: task.id,
    href: href({ name: "item", id: task.id }),
    title,
    ownName,
    name: title ?? KIND_TITLE[work],
    agent: task.doer ?? task.agent,
    state,
    reason: task.state === "stuck" ? "failed" : task.state === "dropped" ? "dropped" : reason,
    startedAt: state === "in_progress" ? task.since : null,
    stateAt: state === "done" ? null : task.since,
    endedAt: state === "done" ? task.since : null,
    now: state === "done" ? null : nowLine,
    goalTitle,
    stop,
  };
}

export function firstChat(model: { readonly agents: readonly { readonly id: string }[] }, id?: string): string | null {
  if (id && model.agents.some((agent) => agent.id === id)) return id;
  return model.agents[0]?.id ?? null;
}

export function chatHolding(model: Pick<Model, "agents" | "keepers">, id: string): string | null {
  const keeper = model.keepers.get(id);
  return model.agents.some((agent) => agent.id === keeper) ? (keeper ?? null) : null;
}

export function sidebarAgents(model: Pick<Model, "agents" | "todos">): readonly Agent[] {
  const since = (agent: Agent) => model.todos.waitingSince.get(agent.id) ?? Number.MAX_SAFE_INTEGER;
  const latest = (agent: Agent) => agent.lastMessageAt ?? Number.NEGATIVE_INFINITY;
  return [...model.agents].sort((a, b) => latest(b) - latest(a) || since(a) - since(b));
}

export function unseenAgents(agents: readonly Pick<Agent, "id" | "lastMessageAt">[], seen: ReadonlyMap<string, number>): ReadonlySet<string> {
  return new Set(agents.filter((agent) => agent.lastMessageAt !== null && agent.lastMessageAt > (seen.get(agent.id) ?? Number.NEGATIVE_INFINITY)).map((agent) => agent.id));
}

type GoalFacts = { readonly id: string; readonly title?: string; readonly state: WorkState; readonly reason: string | null; readonly stateSince: number | null };

function foldState(goal: GoalFacts, cards: readonly CardRow[]): GoalFacts {
  if (goal.state === "done") return goal;
  const stopped = cards.filter((card) => card.state === "stopped");
  if (stopped.length) return { ...goal, state: "stopped", reason: null, stateSince: maxOf(stopped.map((card) => card.stateAt)) };
  const running = cards.filter((card) => card.state === "in_progress");
  if (running.length) {
    const started = running.map((card) => card.startedAt).filter((at): at is number => at !== null);
    const own = goal.state === "in_progress" && goal.stateSince !== null;
    return { ...goal, state: "in_progress", reason: null, stateSince: own ? goal.stateSince : started.length ? Math.min(...started) : goal.stateSince };
  }
  return goal;
}

export function buildModel(input: ModelInput, now: number): Model {
  const today = localDay(now);
  const rawAgents = input.agents ?? [];
  const agents: Agent[] = rawAgents.map((person, index) => ({
    id: person.id,
    name: person.name,
    letter: Array.from(person.name)[0]?.toUpperCase() ?? "",
    avatar: "avatar" in person ? (person as { avatar?: unknown }).avatar === true : false,
    index,
    href: href({ name: "talk", id: person.id }),
    lastMessageAt: person.last_message_at ?? null,
  }));
  const names = new Map<string, string>(agents.map((agent) => [agent.id, agent.name]));
  const lists = buildRecordLists(input.items ?? [], rawAgents);
  const waitingSince = new Map<string, number>();
  for (const todo of lists.todos) waitingSince.set(todo.agent, Math.min(todo.since, waitingSince.get(todo.agent) ?? todo.since));

  const itemMap = new Map<string, Item>(lists.items.map((item) => [item.id, item]));
  const tasks = lists.items.filter((item): item is TaskItem => item.kind === "task");
  const droppedRan = lists.every.filter((item): item is TaskItem => item.kind === "task" && item.state === "dropped" && item.task.runs.length > 0);
  const unlisted = new Set<string>(droppedRan.map((task) => task.id));
  const cards = new Map<string, CardRow>();
  for (const task of [...tasks, ...droppedRan]) {
    const goal = task.goal_id ? itemMap.get(task.goal_id) : undefined;
    const row = taskCardRow(task, goal?.title ?? null);
    cards.set(row.id, row);
    if (task.state !== "dropped" && goal?.state === "done" && row.state === "stopped") unlisted.add(task.id);
  }

  const goals: GoalRow[] = lists.goals.map((goal) => {
    const { state, reason } = readingOf(goal, tasks);
    const goalTasks = [...cards.values()].filter((card) => itemMap.get(card.id)?.goal_id === goal.id && !unlisted.has(card.id));
    return foldState({ id: goal.id, state, reason, stateSince: goal.since }, goalTasks);
  });

  const errorSources = new Set<string>(input.failed);
  const errors = [...errorSources].map((source) => SOURCE_WORD[source] ?? SOURCE_WORD.detail).filter((word, index, all) => all.indexOf(word) === index);

  return {
    agents, names,
    todos: { open: lists.todos.length, waitingSince, rows: lists.todos },
    todoList: todoList(lists.todos, lists.goalTitles, lists.agentGoals, lists.finished, today, input.finalMore ?? false),
    agentGoals: lists.agentGoals,
    running: runningAgents(lists.agentGoals),
    unseen: unseenAgents(agents, input.seen ?? new Map()),
    keepers: lists.keepers,
    goals, cards, unlisted, items: itemMap, errors, today, now,
  };
}

export function restatesReason(reason: string | null, now: string | null | undefined): boolean {
  if (!reason || !now) return false;
  if (reason === "review") return now === NOW_WORD.review;
  if (reason === "blocked_by_item") return now === NOW_WORD.item;
  return Object.hasOwn(STOP_WAIT, reason) && now === STOP_WAIT[reason];
}

export interface ItemLine {
  readonly state: WorkState;
  readonly reason: string | null;
  readonly since: number | null;
  readonly asked: boolean;
  readonly overdue: boolean;
}

export function itemLine(model: Pick<Model, "goals" | "items" | "cards" | "unlisted" | "today">, item: Item): ItemLine {
  const tasks = [...model.items.values()].filter((each): each is TaskItem => each.kind === "task");
  const goal = item.kind === "goal" ? (model.goals.find((each) => each.id === item.id) ?? goalState(model, item)) : null;
  const { state, reason } = goal ?? todoState(model, item, tasks);
  const stateSince = goal ? goal.stateSince : todoState(model, item, tasks).stateSince;
  const openAsk = item.kind === "todo" && item.on_person && item.todo.answered_by === null;
  const overdue = state !== "done" && item.due !== null && item.due < model.today;
  if (openAsk) return { state, reason: reason ?? "decision", since: item.since, asked: true, overdue };
  return { state, reason, since: stateSince, asked: false, overdue };
}

export function itemWords(line: ItemLine): string {
  if (!line.overdue) return stateLabel(line.state, line.reason);
  return line.state === "planned" ? W.dueOverdue : [stateLabel(line.state, line.reason), W.dueOverdue].join(SEP);
}

export function goalCards(model: Model, goal: GoalItem): { rows: readonly CardRow[] } {
  const rows = [...model.cards.values()].filter((card) => {
    const task = model.items.get(card.id) ?? (model.unlisted.has(card.id) ? true : null);
    if (!task) return false;

    const item = model.items.get(card.id);
    return item ? item.goal_id === goal.id : card.goalTitle === goal.title;
  });
  const ordered = apart(rows, model.now).map((row) => (row.sub !== null && row.sub === row.title ? { ...row, sub: null } : row));
  return { rows: WORK_ONLY ? [] : ordered };
}

export function todoState(model: Pick<Model, "cards" | "unlisted" | "items">, todo: Item, tasks?: readonly TaskItem[]): { state: WorkState; reason: string | null; stateSince: number | null } {
  const allTasks = tasks ?? [...model.items.values()].filter((each): each is TaskItem => each.kind === "task");
  const { state, reason } = readingOf(todo, allTasks);
  return { state, reason, stateSince: todo.since };
}

export function goalState(model: Pick<Model, "cards" | "unlisted" | "items">, goal: Item): { state: WorkState; reason: string | null; stateSince: number | null } {
  const tasks = [...model.items.values()].filter((each): each is TaskItem => each.kind === "task");
  const { state, reason } = readingOf(goal, tasks);
  const childCards = [...model.cards.values()].filter((card) => !model.unlisted.has(card.id) && model.items.get(card.id)?.goal_id === goal.id);
  const fold = foldState({ id: goal.id, state, reason, stateSince: goal.since }, childCards);
  return { state: fold.state, reason: fold.reason, stateSince: fold.stateSince };
}

export function itemChoices(item: Item): readonly string[] {
  return choices(item);
}
