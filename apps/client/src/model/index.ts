import type { AgentCard, GoalItem, Item, TaskItem, TodoItem, WorkState } from "../api/client";
import { WORK_ONLY } from "../../../web/src/mode";
import { href } from "../../../web/src/router";
import { clockAt } from "../time";
import { CRUMB, KIND_TITLE, NOW_WORD, SEP, SOURCE_WORD, STOP_WAIT, STOP_WORD, W, reasonWord, stateLabel } from "../words";
import { holdsRefsOnly, nowMayShow, sentenceMayShow, unitMayShow, unitOf, withoutRefs } from "./fold";
import { buildRecordLists, latestRun, readingOf, runningAgents, stopResult, todoList, type AgentGoals, type TodoList } from "./items";
import { cardKind, type CardKind } from "./kind";
import { choices, goalAsk, todoTitle } from "./todos";

export interface ModelInput { readonly items?: readonly Item[]; readonly agents?: readonly AgentCard[]; readonly cardsAt?: number; readonly finalMore?: boolean; readonly failed: readonly string[]; readonly pending?: Pending; readonly seen?: ReadonlyMap<string, number>; }
export interface Pending { readonly hidden: ReadonlySet<string>; }
export interface Agent { readonly id: string; readonly name: string; readonly letter: string; readonly color: string | null; readonly index: number; readonly href: string; readonly lastMessageAt: number | null; }
export interface StopReasonText { readonly lead: string; readonly text: string; readonly folded: boolean; }
export interface CardRow {
  readonly key: string; readonly kind: "card"; readonly work: CardKind; readonly id: string; readonly href: string;
  readonly title: string | null; readonly name: string; readonly agent: string | null; readonly state: WorkState;
  readonly reason: string | null; readonly startedAt: number | null; readonly stateAt: number | null; readonly endedAt: number | null;
  readonly now: string | null; readonly ownName?: string | null; readonly sub?: string | null; readonly when?: string | null;
  readonly goalTitle?: string | null;
  readonly stop?: { readonly words: string; readonly known: boolean; readonly owner: boolean; readonly retry: boolean; readonly reason?: StopReasonText | null } | null;
}
export type DecisionTarget = { readonly kind: "item"; readonly id: string } | { readonly kind: "card"; readonly id: string };
export interface GoalRow { readonly id: string; readonly state: WorkState; readonly reason: string | null; readonly stateSince: number | null; }
export interface Model {
  readonly agents: readonly Agent[]; readonly names: ReadonlyMap<string, string>;
  readonly todos: { readonly open: number; readonly waitingSince: ReadonlyMap<string, number>; readonly rows: readonly TodoItem[] };
  readonly todoList: TodoList; readonly agentGoals: AgentGoals; readonly running: ReadonlySet<string>; readonly unseen: ReadonlySet<string>;
  readonly keepers: ReadonlyMap<string, string>; readonly goals: readonly GoalRow[]; readonly cards: ReadonlyMap<string, CardRow>;
  readonly unlisted: ReadonlySet<string>; readonly items: ReadonlyMap<string, Item>; readonly errors: readonly string[];
  readonly today: string; readonly now: number;
}
export interface ItemLine { readonly state: WorkState; readonly reason: string | null; readonly since: number | null; readonly asked: boolean; readonly overdue: boolean; }

export function localDay(epochSeconds: number): string {
  const date = new Date(epochSeconds * 1000), pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}
const maxOf = (values: (number | null | undefined)[]): number | null => { const p = values.filter((v): v is number => typeof v === "number"); return p.length ? Math.max(...p) : null; };
export const storedTitle = (title: string | null | undefined) => title?.replace(/\s+/g, " ").trim() || null;
export const cardTitle = (checked: string | null, own: string | null) => storedTitle(checked) ?? storedTitle(own);

const BRACKET = /\s*[([]([^()[\]]*)[)\]]/g;
export const asWritten = (text: string) => text.replace(BRACKET, (bracket, inner: string) => (holdsRefsOnly(inner) ? "" : bracket)).replace(/\s+/g, " ").trim();
export function wholeTitle(title: string | null | undefined): string | null {
  const whole = title ? asWritten(title) : "";
  return whole && withoutRefs(whole) === whole && sentenceMayShow(whole, true) ? whole : null;
}
export function itemContext(items: ReadonlyMap<string, Item>, item: Pick<Item, "id" | "kind" | "title" | "goal_id" | "line">): string {
  const parent = item.goal_id ? items.get(item.goal_id) : undefined;
  if (item.kind === "todo") return todoTitle(item as TodoItem, parent?.kind === "goal" ? (storedTitle(parent.title) ?? parent.title) : undefined);
  return [parent?.kind === "goal" ? parent.title : null, item.title].map(storedTitle).filter(Boolean).join(CRUMB);
}
/** A to-do's own name after its goal's in the item detail's head: an approval in the core's words (lina#323) and a goal's
 * question in its words, else its title as stored. */
export function ownTitle(item: Item): string {
  return item.kind === "todo" && (goalAsk(item) || item.todo.approval) ? todoTitle(item, undefined) : (storedTitle(item.title) ?? item.title);
}

export const ROW_REASON_MAX = 30;
export function cutAtWord(text: string, max: number): string {
  const flat = text.replace(/\s+/g, " ").trim(), letters = [...flat];
  if (letters.length <= max) return flat;
  const head = letters.slice(0, max - 1).join(""), space = head.lastIndexOf(" ");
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
  const first = (r: CardRow) => r.title ?? r.name, shared = new Map<string, number>();
  for (const r of rows) shared.set(first(r), (shared.get(first(r)) ?? 0) + 1);
  const named = rows.map((r) => {
    const own = r.ownName && r.ownName !== first(r) ? r.ownName : null;
    return own && (shared.get(first(r)) ?? 0) > 1 ? { ...r, name: own, sub: first(r), when: null } : { ...r, name: first(r), sub: own, when: null };
  });
  const key = (r: CardRow) => [r.name, r.sub ?? "", r.stop?.words ?? ""].join("\n"), seen = new Map<string, number>();
  for (const r of named) seen.set(key(r), (seen.get(key(r)) ?? 0) + 1);
  return named.map((r) => { const at = movedAt(r); return (seen.get(key(r)) ?? 0) > 1 && at !== null ? { ...r, when: clockAt(at, now) } : r; });
}

function stopWords(reason: string | null, asked = false): NonNullable<CardRow["stop"]> {
  const why = reason && Object.hasOwn(STOP_WORD.why, reason) ? STOP_WORD.why[reason] : null;
  if (asked || reason === "decision" || reason === "feedback") return { words: why ?? (reason && STOP_WAIT[reason]) ?? W.needsCheck, known: true, owner: true, retry: false };
  if (reason === "review") return { words: W.waitReview, known: true, owner: false, retry: false };
  return { words: (why ?? reasonWord(reason)) ?? "", known: false, owner: false, retry: false };
}

function taskCardRow(task: TaskItem, goalTitle: string | null): CardRow {
  const { state, reason } = readingOf(task), ownName = storedTitle(task.title), title = storedTitle(goalTitle) ?? ownName, work = cardKind(ownName ?? "");
  const taskReason = task.state === "stuck" ? "failed" : task.state === "dropped" ? "dropped" : reason;
  const stopResultText = state === "stopped" ? stopResult(task) : null;
  let stop = state === "stopped" ? stopWords(taskReason, task.on_person) : null;
  if (stop && stopResultText) {
    const whole = stopReasonText(stopResultText), short = cutAtWord(stopResultText, ROW_REASON_MAX);
    stop = !stop.words ? { ...stop, words: short, reason: { lead: "", text: whole?.text ?? stopResultText, folded: whole?.folded ?? false } }
      : { ...stop, words: [stop.words, short].filter(Boolean).join(SEP), ...(whole && whole.text !== short ? { reason: { lead: stop.words, ...whole } } : {}) };
  }
  return {
    key: `card:${task.id}`, kind: "card", work, id: task.id, href: href({ name: "item", id: task.id }), title, ownName,
    name: title ?? KIND_TITLE[work], agent: task.doer ?? task.agent, state, reason: taskReason,
    startedAt: state === "in_progress" ? task.since : null, stateAt: state === "done" ? null : task.since, endedAt: state === "done" ? task.since : null,
    now: state === "done" ? null : (task.line && nowMayShow(task.line, true) ? task.line.trim() : null), goalTitle, stop,
  };
}

export const firstChat = (model: { readonly agents: readonly { readonly id: string }[] }, id?: string) => (id && model.agents.some((a) => a.id === id) ? id : null) ?? model.agents[0]?.id ?? null;
export function chatHolding(model: Pick<Model, "agents" | "keepers">, id: string): string | null { const k = model.keepers.get(id); return model.agents.some((a) => a.id === k) ? (k ?? null) : null; }
export function sidebarAgents(model: Pick<Model, "agents" | "todos">): readonly Agent[] {
  const since = (a: Agent) => model.todos.waitingSince.get(a.id) ?? Number.MAX_SAFE_INTEGER, latest = (a: Agent) => a.lastMessageAt ?? Number.NEGATIVE_INFINITY;
  return [...model.agents].sort((a, b) => latest(b) - latest(a) || since(a) - since(b));
}
export const unseenAgents = (agents: readonly Pick<Agent, "id" | "lastMessageAt">[], seen: ReadonlyMap<string, number>): ReadonlySet<string> =>
  new Set(agents.filter((a) => a.lastMessageAt !== null && a.lastMessageAt > (seen.get(a.id) ?? Number.NEGATIVE_INFINITY)).map((a) => a.id));

type GoalFacts = { readonly id: string; readonly title?: string; readonly state: WorkState; readonly reason: string | null; readonly stateSince: number | null };
function foldState(goal: GoalFacts, cards: readonly CardRow[], items: ReadonlyMap<string, Item>): GoalFacts {
  if (goal.state === "done" || goal.state === "stopped") return goal;
  const stopped = cards.filter((c) => c.state === "stopped");
  const live = (card: CardRow) => {
    const item = items.get(card.id);
    return item?.kind === "task" && item.state === "running" && latestRun(item)?.state === "running";
  };
  if (stopped.length && !cards.some(live)) return { ...goal, state: "stopped", reason: null, stateSince: maxOf(stopped.map((c) => c.stateAt)) };
  const running = cards.filter((c) => c.state === "in_progress");
  if (!running.length) return goal;
  const started = running.map((c) => c.startedAt).filter((at): at is number => at !== null);
  const stateSince = goal.state === "in_progress" && goal.stateSince !== null ? goal.stateSince : started.length ? Math.min(...started) : goal.stateSince;
  return { ...goal, state: "in_progress", reason: null, stateSince };
}

/** Lists use the same stop as the detail, including a stopped step with no live sibling.
 * Keep stuck goals distinct: they have their own reason and still accept a decision. */
export function displayGoal(goals: readonly GoalRow[], item: GoalItem): GoalItem {
  if (item.state !== "running" && item.state !== "waiting" && item.state !== "not_started") return item;
  return goals.find(g => g.id === item.id)?.state === "stopped" ? { ...item, state: "stopped" } : item;
}

export function buildModel(input: ModelInput, now: number): Model {
  const today = localDay(now), rawAgents = input.agents ?? [];
  const agents: Agent[] = rawAgents.map((p, index) => ({
    id: p.id, name: p.name, letter: Array.from(p.name)[0]?.toUpperCase() ?? "",
    color: p.color, index, href: href({ name: "talk", id: p.id }), lastMessageAt: p.last_message_at ?? null,
  }));
  const names = new Map(agents.map((a) => [a.id, a.name])), lists = buildRecordLists(input.items ?? [], rawAgents), waitingSince = new Map<string, number>();
  for (const todo of lists.todos) waitingSince.set(todo.agent, Math.min(todo.since, waitingSince.get(todo.agent) ?? todo.since));
  const itemMap = new Map<string, Item>(lists.items.map((item) => [item.id, item])), tasks = lists.items.filter((i): i is TaskItem => i.kind === "task");
  const droppedRan = lists.every.filter((i): i is TaskItem => i.kind === "task" && i.state === "dropped" && i.task.runs.length > 0);
  const unlisted = new Set<string>(droppedRan.map((t) => t.id)), cards = new Map<string, CardRow>();
  for (const task of [...tasks, ...droppedRan]) {
    const goal = task.goal_id ? itemMap.get(task.goal_id) : undefined, row = taskCardRow(task, goal?.title ?? null);
    cards.set(row.id, row);
    if (task.state !== "dropped" && goal?.state === "done" && row.state === "stopped") unlisted.add(task.id);
  }
  const goals: GoalRow[] = lists.goals.map((g) => {
    const { state, reason } = readingOf(g, tasks);
    return foldState({ id: g.id, state, reason, stateSince: g.since }, [...cards.values()].filter((c) => itemMap.get(c.id)?.goal_id === g.id && !unlisted.has(c.id)), itemMap);
  });
  const agentGoals = lists.agentGoals.map(({ agent, goals: rows }) => ({
    agent, goals: rows.map(row => ({ ...row, item: displayGoal(goals, row.item) })),
  }));
  const errors = [...new Set(input.failed)].map((s) => SOURCE_WORD[s] ?? SOURCE_WORD.detail).filter((w, i, all) => all.indexOf(w) === i);
  return {
    agents, names, todos: { open: lists.todos.length, waitingSince, rows: lists.todos },
    todoList: todoList(lists.todos, lists.goalTitles, agentGoals, lists.finished, today, input.finalMore ?? false),
    agentGoals, running: runningAgents(agentGoals), unseen: unseenAgents(agents, input.seen ?? new Map()),
    keepers: lists.keepers, goals, cards, unlisted, items: itemMap, errors, today, now,
  };
}

export function restatesReason(reason: string | null, now: string | null | undefined): boolean {
  if (!reason || !now) return false;
  if (reason === "review") return now === NOW_WORD.review;
  return reason === "blocked_by_item" ? now === NOW_WORD.item : Object.hasOwn(STOP_WAIT, reason) && now === STOP_WAIT[reason];
}
const tasksOf = (items: ReadonlyMap<string, Item>) => [...items.values()].filter((e): e is TaskItem => e.kind === "task");
export function itemLine(model: Pick<Model, "goals" | "items" | "cards" | "unlisted" | "today">, item: Item): ItemLine {
  const st = item.kind === "goal" ? (model.goals.find((g) => g.id === item.id) ?? goalState(model, item)) : todoState(model, item, tasksOf(model.items));
  const openAsk = item.kind === "todo" && item.on_person && item.todo.answered_by === null, overdue = st.state !== "done" && item.due !== null && item.due < model.today;
  return openAsk ? { state: st.state, reason: st.reason ?? "decision", since: item.since, asked: true, overdue } : { state: st.state, reason: st.reason, since: st.stateSince, asked: false, overdue };
}
export const itemWords = (line: ItemLine) => !line.overdue ? stateLabel(line.state, line.reason) : line.state === "planned" ? W.dueOverdue : [stateLabel(line.state, line.reason), W.dueOverdue].join(SEP);
export function goalCards(model: Model, goal: GoalItem): { rows: readonly CardRow[] } {
  const rows = [...model.cards.values()].filter((card) => { const item = model.items.get(card.id); return !item && !model.unlisted.has(card.id) ? false : item ? item.goal_id === goal.id : card.goalTitle === goal.title; });
  return { rows: WORK_ONLY ? [] : apart(rows, model.now).map((r) => (r.sub !== null && r.sub === r.title ? { ...r, sub: null } : r)) };
}
export function todoState(model: Pick<Model, "cards" | "unlisted" | "items">, todo: Item, tasks?: readonly TaskItem[]) {
  const { state, reason } = readingOf(todo, tasks ?? tasksOf(model.items));
  return { state, reason, stateSince: todo.since };
}
export function goalState(model: Pick<Model, "cards" | "unlisted" | "items">, goal: Item) {
  const { state, reason } = readingOf(goal, tasksOf(model.items));
  const fold = foldState({ id: goal.id, state, reason, stateSince: goal.since }, [...model.cards.values()].filter((c) => !model.unlisted.has(c.id) && model.items.get(c.id)?.goal_id === goal.id), model.items);
  return { state: fold.state, reason: fold.reason, stateSince: fold.stateSince };
}
export const itemChoices = (item: Item) => choices(item);
