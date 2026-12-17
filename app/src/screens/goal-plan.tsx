import { conversationItems, type GoalItem } from "../api/client";
import { goalSteps, type GoalStep } from "../model/goal-plan";
import { openTodos, todoTitle } from "../model/todos";
import { href } from "../router";
import { FolderIcon } from "../ui/icons";
import { Link, StateText, useApp } from "../ui/parts";
import { clockAt } from "../time";
import { SEP, stateLabel, W } from "../words";
import "./goal-plan.css";

const limitLine = ({ until }: GoalStep, now: number) => (until !== null && until > now ? W.talkLimitUntil(clockAt(until, now)) : null);

function Step({ step, now }: { step: GoalStep; now: number }) {
  const { item, state, reason, depth } = step;
  const limit = limitLine(step, now);
  const files = item.task.runs.flatMap(({ run, artifacts }) => artifacts.map((path) => ({ run, path })));
  return (
    <li data-testid="row" style={{ paddingInlineStart: `${Math.min(depth, 4) * 12}px` }}>
      <Link class="plan-step" href={href({ name: "item", id: item.id })}>
        <span class="plan-mark" data-state={state} aria-hidden="true" />
        <span class="title">{item.title}</span>
        <span class="sub"><StateText state={state} reason={reason} />{limit && `${SEP}${limit}`}</span>
      </Link>
      {files.length > 0 && <details class="plan-files">
        <summary>{W.evidence}</summary>
        {files.map(({ run, path }) => <Link key={`${run}/${path}`} class="plan-file" href={href({ name: "result", run, path })}><FolderIcon /><span class="one-line">{path}</span></Link>)}
      </details>}
    </li>
  );
}

export function GoalPlan({ item }: { item: GoalItem }) {
  const { store, now } = useApp();
  if (store.denied) return null;
  const key = item.conversation_id ? conversationItems(item.conversation_id) : undefined;
  const records = key ? store.get("items", key)?.items : store.get("items") && store.listed();
  const steps = goalSteps(item, records ?? []);
  const current = steps.filter((step) => (step.state === "in_progress" && step.reason !== "unchecked") || limitLine(step, now));
  const decisions = openTodos(records ?? []).filter((todo) => todo.goal_id === item.id);
  const reports = store.get("reports", item.id)?.reports ?? [];
  return (
    <section class="goal-plan" data-testid="goal-plan">
      {decisions.map((todo) => <Link key={todo.id} class="story-link" href={href({ name: "item", id: todo.id })}>{todoTitle(todo, item.title)}</Link>)}
      {steps.length ? <details open>
        <summary class="box-head">{W.plan}</summary>
        <ol aria-label={W.plan}>{steps.map((step) => <Step key={step.item.id} step={step} now={now} />)}</ol>
      </details> : <span class="sub">{records ? W.noPlan : store.status("items", key) === "failed" ? W.readFailed(W.plan) : W.loading}</span>}
      {current.length > 0 && <div class="plan-current" aria-live="polite">{current.map((step) =>
        <Link key={step.item.id} href={href({ name: "item", id: step.item.id })}>{[limitLine(step, now) ?? stateLabel(step.state, step.reason), step.item.title].join(SEP)}</Link>)}</div>}
      {reports.map((report) => <Link key={report.id} class="story-link" href={href({ name: "report", id: report.id })}>{report.title}</Link>)}
    </section>
  );
}
