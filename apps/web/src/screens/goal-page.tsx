import type { ComponentChildren } from "preact";
import { useEffect } from "preact/hooks";
import type { GoalItem } from "../../../client/src/api/client";
import { goalCounts } from "../../../client/src/model/card";
import { goalChecks, goalOutputs, type GoalCheck, type GoalOutput, type GoalStep } from "../../../client/src/model/goal-plan";
import { answerRefused, displayGoal, itemOpen, latestRun, readingOf } from "../../../client/src/model/items";
import { todoTitle } from "../../../client/src/model/todos";
import { clockAt, dateClock } from "../../../client/src/time";
import { AUTOMATION, FINISH_WORD, READING_WORD, runWord, SEP, STATE_WORD, stateLabel, STOP_WAIT, THREAD_WORD as T, W } from "../../../client/src/words";
import { ReportCard } from "../report/viewer";
import { href, linkClick, type Route } from "../router";
import { CardMark, useCards } from "../ui/card";
import { ChevronIcon, DoneIcon, LockIcon } from "../ui/icons";
import { Box, Link, StateText, useApp } from "../ui/parts";
import { goalProgress } from "./goal-list";
import { useGoalSteps } from "./goal-plan";
import { GoalSourceLinks } from "./goal-sources";
import { FileResult, useResultTasks } from "./results";
import { TalkSvg } from "./talk-field";
import "./goal-page.css";

const DISC = "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0";
const ASKS = `${DISC}M9.1 9a3 3 0 0 1 5.8 1c0 2-3 2.4-3 4M12 17.2v.1`, CLOCK = `${DISC}M12 7v5l3.5 2`, BARRED = `${DISC}M5.8 5.8l12.4 12.4`;
const UNDERWAY = "M21 12a9 9 0 1 1-6.2-8.6";

/** One row of a goal's card: a mark on a tint, a title over a small line, and the way in. */
function ThreadRow({ to, testid, tone, mark, title, line }: { to: Route; testid?: string; tone?: "asks" | "lost"; mark: ComponentChildren; title: string; line: string }) {
  return <li><a class="flat-row" href={href(to)} onClick={linkClick} data-testid={testid}>
    <span class="thread-mark" data-tone={tone}>{mark}</span>
    <span class="flat-row-text"><strong>{title}</strong>{line && <small>{line}</small>}</span>
    <ChevronIcon />
  </a></li>;
}

/** A goal's ring, or the mark of work under way while a running goal has no count to draw. */
function GoalMark({ goal }: { goal: GoalItem }) {
  const cardFor = useCards(), { tasks_verified: done, tasks_planned: planned } = goalCounts(goal);
  return !(done !== null && planned) && readingOf(goal).state === "in_progress" ? <TalkSvg d={UNDERWAY} /> : <CardMark card={cardFor(goal)} />;
}

/** What a goal does next: its first unfinished step with how it stands, else the line its agent wrote. */
function nextLine(goal: GoalItem, steps: readonly GoalStep[], names: ReadonlyMap<string, string>, now: number): string {
  const { waits } = goal.goal, step = itemOpen(goal) ? steps.find(({ item, state }) => state !== "done" && item.state !== "dropped") : undefined;
  const limit = waits.find(({ kind, task, until }) => kind === "queued" && !task && until !== undefined && until > now)?.until ?? step?.until;
  const held = limit && limit > now ? W.talkLimitUntil(clockAt(limit, now)) : null;
  if (!step) return [held, goal.line].filter(Boolean).join(SEP);
  const review = latestRun(step.item)?.review_deadline;
  if (!held && review && review > now) return [step.item.title, READING_WORD.verifying, T.until(clockAt(review, now))].join(SEP);
  const taker = names.get(waits.find(({ kind, task }) => kind === "handed" && task === step.item.title)?.doer ?? "");
  return [step.item.title, held ?? (taker ? W.preparer(taker) : stateLabel(step.state, step.reason))].join(SEP);
}

/**
 * The follow-ups the agent keeps for this goal, its steps and its to-dos (lina#2215): while the goal is open, one still
 * waiting says why and when it looks again; one that ended as unattainable says so with its evidence and what could be
 * done instead, also once the goal has ended. A list that could not be read says that.
 */
function FollowUps({ goal }: { goal: GoalItem }) {
  const { store } = useApp(), { id, agent } = goal, { records } = useGoalSteps(goal), status = store.status("automations", agent);
  const own = new Set([`goal:${id}`, ...[...records, ...store.listed()].filter((item) => item.goal_id === id).map((item) => `${item.kind}:${item.id}`)]);
  const checks = (store.get("automations", agent)?.automations ?? []).filter((each) => each.kind === "follow_up" && own.has(`${each.target_kind}:${each.target_id}`));
  return <>
    {checks.map((check) => {
      const lost = check.end_reason === "unattainable";
      if (!lost && !(check.state === "waiting" && itemOpen(goal))) return null;
      const line = lost ? [T.unattainable, check.end_evidence, check.end_alternatives?.length && T.alternatives(check.end_alternatives)]
        : [check.external_wait_reason ?? AUTOMATION.waiting, check.next_run !== null && `${AUTOMATION.next} ${dateClock(check.next_run)}`];
      return <ThreadRow key={check.id} to={{ name: "talk", id: agent, side: { kind: "automation", id: check.id } }} testid="thread-check" tone={lost ? "lost" : undefined}
        mark={<TalkSvg d={lost ? BARRED : CLOCK} />} title={check.name} line={line.filter(Boolean).join(SEP)} />;
    })}
    {status !== "ok" && status !== "pending" && <li class="flat-row" role="status" data-testid="thread-checks-unread">
      <span class="thread-mark"><TalkSvg d={CLOCK} /></span>
      <span class="flat-row-text"><strong>{AUTOMATION.follow_up}</strong><small>{W.readFailed()}</small></span>
      <button type="button" class="text-button" onClick={() => void store.invalidate([["automations", agent]])}>{W.retry}</button>
    </li>}
  </>;
}

/** The review a step's newest run is under, with the time its window ends. */
const reviewUntil = (step: GoalStep["item"], now: number) => { const at = latestRun(step)?.review_deadline; return at && at > now ? T.until(clockAt(at, now)) : null; };

/** The goal's steps in their order, each with how it stands, on the way to its own detail. */
function Steps({ steps }: { steps: readonly GoalStep[] }) {
  const { now } = useApp();
  return <li><ol class="goal-steps" aria-label={W.plan} data-testid="goal-steps">{steps.map(({ item, state, reason, depth, until }) => {
    const more = until !== null && until > now ? W.talkLimitUntil(clockAt(until, now)) : reviewUntil(item, now);
    return <li key={item.id} style={{ paddingInlineStart: `${Math.min(depth, 4) * 12}px` }}>
      <Link class="plan-step" href={href({ name: "item", id: item.id })}>
        <span class="plan-mark" data-state={state} aria-hidden="true" />
        <span class="title">{item.title}</span>
        <span class="sub"><StateText state={state} reason={reason} />{more && `${SEP}${more}`}</span>
      </Link>
    </li>;
  })}</ol></li>;
}

const Files = ({ output: { run } }: { output: GoalOutput }) => <>{run.artifacts.map((path) => <FileResult key={`${run.run}/${path}`} run={run.run} path={path} />)}</>;

/** The newest report and the newest files with how their review stands, the last files that passed, then the earlier ones folded. */
function Outputs({ goal }: { goal: GoalItem }) {
  const { store, now } = useApp(), { latest, usable, earlier } = goalOutputs(useResultTasks(goal) ?? []);
  const [report, ...reports] = [...(store.get("reports", goal.id)?.reports ?? [])].sort((a, b) => b.updatedAt - a.updatedAt);
  if (!report && !latest) return null;
  const said = ({ task, run }: GoalOutput) => <p class="sub wrap-line">{[task.title, runWord(run), run === latestRun(task) && reviewUntil(task, now)].filter(Boolean).join(SEP)}</p>;
  const older = reports.length + earlier.reduce((sum, { run }) => sum + run.artifacts.length, 0);
  return <Box title={T.latest} testid="goal-latest">
    {latest && said(latest)}
    <ul class="output-cards" aria-label={T.latest} data-testid="goal-outputs">
      {report && <li><ReportCard id={report.id} known={report} /></li>}
      {latest && <Files output={latest} />}
    </ul>
    {usable && <div data-testid="goal-usable"><h3 class="box-head">{T.usable}</h3>{said(usable)}<ul class="output-cards" aria-label={T.usable}><Files output={usable} /></ul></div>}
    {older > 0 && <details class="goal-earlier" data-testid="goal-earlier"><summary>{T.before(older)}</summary><ul class="output-cards" aria-label={T.before(older)}>
      {reports.map((each) => <li key={each.id}><ReportCard id={each.id} known={each} /></li>)}
      {earlier.map((output) => <Files key={output.run.run} output={output} />)}
    </ul></details>}
  </Box>;
}

const checkWord = ({ step, by }: GoalCheck) => {
  if (by) return FINISH_WORD[by === "core" ? "proven" : "not_proven"];
  const last = latestRun(step.item);
  return last?.state === "rejected" && step.state !== "done" ? runWord(last) : stateLabel(step.state, step.reason);
};

/** What the goal must meet to be finished. The count is the core's own, and only what it proved carries the check mark. */
function Checks({ goal, steps }: { goal: GoalItem; steps: readonly GoalStep[] }) {
  const checks = goalChecks(goal, steps), { tasks_verified: done, tasks_planned: planned } = goalCounts(goal);
  if (!checks.length) return null;
  return <Box title={[T.checks, done !== null && planned && T.verified(done, planned)].filter(Boolean).join(SEP)} testid="goal-checks">
    <ul class="goal-checks">{checks.map((check) => <li key={check.step.item.id}>
      <span class="plan-mark" data-state={check.by === "core" ? "done" : undefined} aria-hidden="true" />
      <span class="wrap-line">{check.step.item.task.done_when}</span>
      <span class="sub">{checkWord(check)}</span>
    </li>)}</ul>
  </Box>;
}

/**
 * A goal on one page: a card with how far it is, its steps, what waits on the owner, what is being followed up and the
 * goals linked to it, then its latest output, what it must meet and its sources. A part with nothing in it leaves no trace.
 */
export function GoalPage({ goal, told }: { goal: GoalItem; /** Changes when the goal was told something, which can bring a source. */ told: number }) {
  const { model, store, now } = useApp(), cardFor = useCards(), { steps, unread } = useGoalSteps(goal), { id } = goal;
  const { tasks_verified: done, tasks_planned: planned } = goalCounts(goal), counted = done !== null && planned, stopped = goal.state === "stopped";
  const todos = model.todos.rows.filter((todo) => todo.goal_id === id);
  const held = readingOf(goal).reason === "ceiling", judgements = model.todos.rows.filter((todo) => todo.todo.judgement).length;
  // A goal the core does not give this person has no item, so it leaves no row and no word that it exists.
  const children = goal.goal.finish?.delegated.map((part) => part.goal) ?? [];
  useEffect(() => store.ensure(children.map((child) => ["item", child])), [store, children.join()]);
  // A goal names no parent; a finished one names the goals that ended its parts, so only a parent this device read shows.
  const parents = store.known().flatMap((item) => (item.kind === "goal" && item.goal.finish?.delegated.some((part) => part.goal === id) ? [item.id] : []));
  const linked = [...parents.map((other) => [other, T.parent]), ...children.map((other) => [other, T.child]), [goal.goal.follows, T.earlier], ...goal.goal.followed_by.map((other) => [other, T.later])]
    .flatMap(([other, word]) => { const item = other ? store.item(other) : undefined; return item?.kind === "goal" ? [{ item: displayGoal(store.listed(), item), word }] : []; });
  const runs = steps.flatMap(({ item }) => item.task.runs.map(({ run, state, artifacts }) => [run, state, artifacts]));
  return <div class="thread-context" data-testid="goal-page">
    <ul class="thread-rows">
      <ThreadRow to={{ name: "goal", id }} testid="thread-progress" mark={<GoalMark goal={goal} />}
        title={stopped ? goalProgress(goal) : counted ? W.progressOf(done, planned) : held ? READING_WORD.ceiling : STATE_WORD[readingOf(goal).state]}
        line={stopped ? "" : (planned && unread) || nextLine(goal, counted || !goal.line ? steps : [], model.names, now)} />
      {held && <ThreadRow to={{ name: "todos" }} testid="thread-held" tone="asks" mark={<TalkSvg d={ASKS} />} title={judgements ? T.heldBy(judgements) : T.asked} line={T.heldWhy} />}
      {steps.length > 0 && <Steps steps={steps} />}
      {todos.map((todo) => {
        // A wait that only a read can end takes no answer, so its row does not call it a question (lina#856).
        const approval = Boolean(todo.todo.approval), asks = answerRefused(todo) !== "no_answer" && (approval || cardFor(todo).mark.kind === "question");
        return <ThreadRow key={todo.id} to={{ name: "item", id: todo.id }} tone={asks ? "asks" : undefined} mark={approval ? <LockIcon /> : asks ? <TalkSvg d={ASKS} /> : <DoneIcon />}
          title={todoTitle(todo, goal.title)} line={asks ? [W.todos, approval ? STOP_WAIT.feedback : T.asked].join(SEP) : W.todos} />;
      })}
      <FollowUps goal={goal} />
      {linked.map(({ item, word }) => <ThreadRow key={item.id} to={{ name: "thread", id: item.id, agent: item.agent }} testid="thread-linked" mark={<GoalMark goal={item} />}
        title={item.title} line={[word, goalProgress(item)].join(SEP)} />)}
    </ul>
    <Outputs goal={goal} />
    <Checks goal={goal} steps={steps} />
    <GoalSourceLinks key={id} goal={id} title={T.sources} results={JSON.stringify([told, runs])} />
  </div>;
}
