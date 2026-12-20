import { conversationItems, type GoalItem, type TaskItem } from "../../../client/src/api/client";
import { goalSteps, type GoalStep } from "../../../client/src/model/goal-plan";
import { latestRun } from "../../../client/src/model/items";
import { openTodos, todoTitle } from "../../../client/src/model/todos";
import { href } from "../router";
import { FolderIcon } from "../ui/icons";
import { AgentMark, agentName, Box, Link, StateText, useApp } from "../ui/parts";
import { ago, clockAt } from "../../../client/src/time";
import { FINISH_WORD, runWord, SEP, stateLabel, W } from "../../../client/src/words";
import "./goal-plan.css";

/** A goal's steps and the records they come from; until those are read, `unread` is the line that stands for them. */
export function useGoalSteps(item: GoalItem) {
  const { store } = useApp();
  const key = item.conversation_id ? conversationItems(item.conversation_id) : undefined;
  const records = key ? store.get("items", key)?.items : store.get("items") && store.listed();
  const unread = records ? null : store.status("items", key) === "failed" ? W.readFailed(W.plan) : W.loading;
  return { records: records ?? [], steps: goalSteps(item, records ?? []), unread };
}

const hasFiles = (step: TaskItem) => step.task.runs.some((run) => run.artifacts.length > 0);
const StepFiles = ({ step }: { step: TaskItem }) => <>{step.task.runs.flatMap(({ run, artifacts }) => artifacts.map((path) =>
  <Link key={`${run}/${path}`} class="plan-file" href={href({ name: "result", run, path })}><FolderIcon /><span class="one-line">{path}</span></Link>))}</>;

const limitLine = ({ until }: GoalStep, now: number) => (until !== null && until > now ? W.talkLimitUntil(clockAt(until, now)) : null);

function Step({ step, now }: { step: GoalStep; now: number }) {
  const { item, state, reason, depth } = step;
  const limit = limitLine(step, now);
  return (
    <li data-testid="row" style={{ paddingInlineStart: `${Math.min(depth, 4) * 12}px` }}>
      <Link class="plan-step" href={href({ name: "item", id: item.id })}>
        <span class="plan-mark" data-state={state} aria-hidden="true" />
        <span class="title">{item.title}</span>
        <span class="sub"><StateText state={state} reason={reason} />{limit && `${SEP}${limit}`}</span>
      </Link>
      {hasFiles(item) && <details class="plan-files"><summary>{W.evidence}</summary><StepFiles step={item} /></details>}
    </li>
  );
}

export function GoalPlan({ item }: { item: GoalItem }) {
  const { store, now } = useApp(), { records, steps, unread } = useGoalSteps(item);
  if (store.denied) return null;
  const current = steps.filter((step) => (step.state === "in_progress" && step.reason !== "unchecked") || limitLine(step, now));
  const decisions = openTodos(records).filter((todo) => todo.goal_id === item.id);
  const reports = store.get("reports", item.id)?.reports ?? [];
  return (
    <section class="goal-plan" data-testid="goal-plan">
      {decisions.map((todo) => <Link key={todo.id} class="story-link" href={href({ name: "item", id: todo.id })}>{todoTitle(todo, item.title)}</Link>)}
      {steps.length ? <details open>
        <summary class="box-head">{W.plan}</summary>
        <ol aria-label={W.plan}>{steps.map((step) => <Step key={step.item.id} step={step} now={now} />)}</ol>
      </details> : <span class="sub">{unread ?? W.noPlan}</span>}
      {current.length > 0 && <div class="plan-current" aria-live="polite">{current.map((step) =>
        <Link key={step.item.id} href={href({ name: "item", id: step.item.id })}>{[limitLine(step, now) ?? stateLabel(step.state, step.reason), step.item.title].join(SEP)}</Link>)}</div>}
      {reports.map((report) => <Link key={report.id} class="story-link" href={href({ name: "report", id: report.id })}>{report.title}</Link>)}
    </section>
  );
}

const Proof = ({ id, title, line, step }: { id: string; title: string; line?: string; step?: TaskItem }) => (
  <li class="plan-proof"><Link href={href({ name: "item", id })}><span class="wrap-line">{title}</span>{line ? <span class="sub wrap-line">{line}</span> : null}</Link>{step ? <StepFiles step={step} /> : null}</li>
);

/** What proves a goal's steps: the finished ones that left files, and once the goal is done, its tasks by who checked them. */
export function GoalEvidence({ item }: { item: GoalItem }) {
  const { steps } = useGoalSteps(item), { finish } = item.goal;
  if (finish) {
    const step = (id: string) => steps.find((each) => each.item.id === id)?.item;
    return <>{(["proven", "not_proven"] as const).map((checked) => finish[checked].length ? (
      <Box key={checked} title={FINISH_WORD[checked]} testid={`finish-${checked}`}>
        <ul class="plan-proofs">{finish[checked].map(({ task, title, done_when }) => <Proof key={task} id={task} title={title} line={done_when} step={step(task)} />)}</ul>
      </Box>
    ) : null)}</>;
  }
  const proven = steps.filter((step) => step.state === "done" && hasFiles(step.item));
  return proven.length ? <ul class="plan-proofs">{proven.map(({ item: step }) => <Proof key={step.id} id={step.id} title={step.title} step={step} />)}</ul> : null;
}

/** Who works a goal's steps: each step's latest run with its agent, when it began and how it stands. */
export function GoalWorkers({ item }: { item: GoalItem }) {
  const { model, now } = useApp();
  const rows = useGoalSteps(item).steps.flatMap(({ item: step }) => { const run = latestRun(step); return run ? [{ step, run, worker: step.doer ?? step.agent }] : []; });
  return rows.length ? <ul class="flat-rows">{rows.map(({ step, run, worker }) => (
    <li key={step.id}><Link class="flat-row goal-worker" href={href({ name: "item", id: step.id })}>
      <AgentMark id={worker} />
      <span class="flat-row-text"><strong>{step.title}</strong><small>{[agentName(model, worker), ago(now - run.at)].filter(Boolean).join(SEP)}</small></span>
      <small>{runWord(run)}</small>
    </Link></li>
  ))}</ul> : null;
}
