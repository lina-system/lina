import type { Answer, GoalItem, Item, Run, TaskItem, TodoItem } from "../api/client";
import { imagesOnly } from "../../../web/src/markdown";
import { dayLabel } from "../time";
import { SEP, stateLabel, STATE_WORD, W } from "../words";
import { answerRefused, displayGoal, endable, ownTodo, readingOf } from "./items";
import { answerLabel, choices, goalAsk, todoTitle } from "./todos";

/** An approval names the request it was read on, so the core refuses it once the card asks for something else. */
export function optionAnswer(item: Item, option: string): Answer {
  const revision = item.kind === "todo" ? item.todo.approval?.revision : undefined;
  return option === "approve" && revision ? { option, revision } : { option };
}

export interface Spend { readonly budget: string; readonly used: string; readonly left: string; readonly results: readonly { readonly label: string; readonly href: string }[] }

const httpsHref = (url: string): string | null => {
  try {
    const { protocol, username, password, href } = new URL(url);
    return protocol === "https:" && !username && !password ? href : null;
  } catch {
    return null;
  }
};

const spendOf = ({ goal }: GoalItem): Spend | null =>
  goal.spend ? { budget: goal.spend.budget, used: goal.spend.used, left: goal.spend.left, results: goal.spend.results.flatMap(({ label, url }) => { const href = httpsHref(url); return href ? [{ label, href }] : []; }) } : null;

export type GoalCounts = Pick<GoalItem["goal"], "tasks_verified" | "tasks_planned">;
export const goalCounts = (goal: GoalItem): GoalCounts => ({ tasks_verified: goal.goal.tasks_verified, tasks_planned: goal.goal.tasks_planned });
const OWN_PICTURE = /^(data:image\/|\/(?![/\\]))/;

export function optionOf(option: string): { label: string; picture: string | null } {
  const images = imagesOnly(option);
  return images?.length !== 1 ? { label: option, picture: null } : { label: images[0].alt, picture: OWN_PICTURE.test(images[0].src) ? images[0].src : null };
}

export interface ResultFile { readonly run: string; readonly name: string; }

export function resultTasks(item: Item, rows: readonly Item[]): TaskItem[] {
  if (item.kind === "task") return [item];
  return rows.filter((row): row is TaskItem => row.kind === "task" && (item.kind === "goal" ? row.goal_id === item.id : row.id === item.task_id));
}

/** Where a run's pull_request leads: a page on another site, named by its host, or the core's own pull request, known by its branch. */
export type RunLink = { readonly kind: "site"; readonly href: string; readonly site: string } | { readonly kind: "pull"; readonly branch: string | null };

const CORE_PULL = /^\/forge\/pulls\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export function runLink({ pull_request: address, branch }: Pick<Run, "pull_request" | "branch">): RunLink | null {
  if (!address) return null;
  if (CORE_PULL.test(address)) return { kind: "pull", branch: branch?.name ?? null };
  const url = URL.parse(address);
  return url && (url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password ? { kind: "site", href: url.href, site: url.hostname } : null;
}

export function resultFile(item: Item, rows: readonly Item[]): ResultFile | null {
  let newest: Run | null = null;
  for (const { task } of resultTasks(item, rows)) {
    const last = task.runs.reduce<Run | null>((later, run) => (!later || run.attempt > later.attempt ? run : later), null);
    if (last?.artifacts.length && (!newest || last.at > newest.at)) newest = last;
  }
  return newest ? { run: newest.run, name: newest.artifacts[0] } : null;
}

export type Mark =
  | { readonly kind: "checkbox"; readonly ticked: boolean }
  | { readonly kind: "question" }
  /** `part`: tasks_verified out of tasks_planned; null while either is null, which is no count, not 0. */
  | { readonly kind: "ring"; readonly part: number | null }
  | { readonly kind: "done" }
  /** A to-do its agent ended with no words of the person's from that turn: the agent's face. */
  | { readonly kind: "agent" }
  | { readonly kind: "task"; readonly step: "not_started" | "going" | "passed" };

export interface CardOption { readonly value: string; readonly label: string; readonly picture: string | null; readonly recommended: boolean; readonly accepted: boolean }

export interface Card {
  readonly id: string; readonly mark: Mark; readonly title: string; readonly struck: boolean; readonly agent: string;
  /** An open question's small line above its title: that it is a question, whose it is and which goal it belongs to. */
  readonly above: string | null;
  /** A judgement recommends nothing, and its small line says that it is one. */
  readonly judgement: boolean;
  /** Why a question is asked, open or answered; null on every other card and when the agent gave none in words. */
  readonly reason: string | null;
  readonly status: string; readonly folded: boolean; readonly options: readonly CardOption[]; readonly pictures: boolean;
  /** The question offers nothing to choose from, so it is answered in the person's own words. */
  readonly writes: boolean;
  /** Why the core takes no answer to it from this device. */
  readonly refused: TodoItem["todo"]["accepts"]["reason"];
  readonly rest: boolean; readonly approval: { readonly line: string | null; readonly code: boolean; readonly wraps: boolean } | null; readonly file: ResultFile | null;
  readonly spend: Spend | null;
}

export interface CardContext { readonly rows: readonly Item[]; readonly names: ReadonlyMap<string, string>; readonly today: string; readonly ticked: boolean }

const closed = (item: Item) => item.state === "done" || item.state === "dropped";

export function cardOf(item: Item, context: CardContext): Card {
  const name = context.names.get(item.agent) ?? "";
  const card: Card = { id: item.id, mark: { kind: "done" }, title: item.title, struck: false, agent: item.agent, above: null, judgement: false, reason: null, status: item.line, folded: false, options: [], pictures: false, writes: false, refused: answerRefused(item), rest: false, approval: null, file: item.state === "done" ? resultFile(item, context.rows) : null, spend: null };
  if (item.kind === "task") return { ...card, mark: { kind: "task", step: item.state === "not_started" ? "not_started" : item.state === "done" ? "passed" : "going" } };
  if (item.kind === "goal") {
    const spend = spendOf(item);
    if (item.state === "done") return { ...card, struck: true, spend };
    const { tasks_verified: verified, tasks_planned: planned } = goalCounts(item);
    const part = verified !== null && planned ? Math.min(1, verified / planned) : null;
    const status = displayGoal(context.rows, item).state === "stopped" ? STATE_WORD.stopped : item.state === "stuck" ? [W.stuck, item.line].filter(Boolean).join(SEP) : item.state === "not_started" ? stateLabel(readingOf(item).state, readingOf(item).reason) : item.line;
    return { ...card, mark: { kind: "ring", part }, status, spend };
  }
  if (ownTodo(item)) {
    const done = closed(item);
    const due = item.due === null ? null : item.due === context.today ? W.dueToday : dayLabel(item.due);
    return { ...card, mark: done ? { kind: "done" } : { kind: "checkbox", ticked: context.ticked }, struck: done || context.ticked, status: [due, name].filter(Boolean).join(SEP) };
  }
  const goal = item.goal_id === null ? undefined : context.rows.find((row) => row.id === item.goal_id);
  // A question that went ahead on its recommendation stays a question the person can still answer (lina#709). The gate
  // never goes ahead (lina#112).
  const wentAhead = item.todo.went_ahead && !item.todo.approval;
  // The core makes a question without options endable once its goal ends; one already answered stays a question.
  const answered = closed(item) && !!item.todo.answer;
  const reason = item.todo.approval || (endable(item) && !answered) || goalAsk(item) ? null : item.todo.reason.trim() || null;

  if (closed(item) && !wentAhead) {
    if (item.todo.answered_by === "agent" && item.todo.answer_source !== "this_turn") {
      return { ...card, reason, mark: { kind: "agent" }, folded: true, title: todoTitle(item, goal?.title), status: (item.todo.note ?? item.line).replace(/\s+/g, " ").trim() };
    }
    const answer = item.todo.answer === null ? "" : optionOf(answerLabel(item, item.todo.answer)).label.replace(/\s+/g, " ").trim();
    return { ...card, reason, folded: true, struck: !answer, title: todoTitle(item, goal?.title), status: answer };
  }
  const mark: Mark = endable(item) ? { kind: "checkbox", ticked: context.ticked } : { kind: "question" };
  const struck = endable(item) && context.ticked;
  const { approval } = item.todo, accepts = (value: string) => item.todo.accepts.options.includes(value);
  if (approval) {
    // The core's words for the approval (lina#323), laid out: what is done, what to (the item's own title, else the command
    // as code), and the rest beside the agent.
    const { words } = approval;
    return {
      ...card, mark, struck, title: words.action, status: [name || item.agent, ...words.beside].join(SEP),
      // Approving comes first, as the filled button; refusing stands beside it.
      options: choices(item).sort((a, b) => Number(b === "approve") - Number(a === "approve")).map((value): CardOption => ({ value, label: answerLabel(item, value), picture: null, recommended: false, accepted: accepts(value) })),
      approval: { line: words.about ?? null, code: words.command, wraps: words.beside.length > 0 },
    };
  }
  const asked = goalAsk(item), { judgement } = item.todo, recommend = judgement ? undefined : item.todo.recommend;
  const options = choices(item).map((value): CardOption => ({ value, ...optionOf(answerLabel(item, value)), recommended: value === recommend, accepted: accepts(value) }));
  // Gone ahead, the card says what was taken and that it was taken by default; another option is the person's correction.
  const taken = wentAhead ? optionOf(answerLabel(item, item.todo.answer ?? item.todo.recommend ?? "")).label.replace(/\s+/g, " ").trim() : "";
  const canTakeRest = (row: Item) => row.kind === "todo" && row.goal_id !== null && row.goal_id === item.goal_id
    && !closed(row) && (row.on_person || row.todo.went_ahead) && !row.todo.approval && !row.todo.judgement
    && row.todo.options.length > 0 && !!row.todo.recommend;
  // A goal's ask with no line of its own has the goal's title in its own title, so only the agent names it.
  const owner = (asked && !item.line) || !goal?.title ? name : goal.title;
  return {
    ...card, reason, mark, struck, title: todoTitle(item, goal?.title),
    judgement,
    above: mark.kind === "question" ? [judgement ? W.judgement : W.ask, name, owner === name ? null : owner].filter(Boolean).join(SEP) : null,
    status: wentAhead ? `${W.byDefault}${SEP}${taken}` : mark.kind === "question" ? "" : owner,
    options: [...options.filter((option) => option.recommended), ...options.filter((option) => !option.recommended)],
    writes: mark.kind === "question" && !options.length && !wentAhead && card.refused !== "no_answer",
    pictures: options.every((option) => option.picture !== null),
    rest: canTakeRest(item) && context.rows.some((row) => row.id !== item.id && canTakeRest(row)),
  };
}
