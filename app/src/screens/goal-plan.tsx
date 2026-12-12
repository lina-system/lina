import { conversationItems, type GoalItem } from "../api/client";
import { goalSteps, type GoalStep } from "../model/goal-plan";
import { openTodos, todoTitle } from "../model/todos";
import { href } from "../router";
import { Link, StateText, useApp } from "../ui/parts";
import { SEP, stateLabel, W } from "../words";
import "./goal-plan.css";

function Step({ step }: { step: GoalStep }) {
  const { item, state, reason, depth } = step;
  const files = item.task.runs.flatMap(({ run, artifacts }) => artifacts
    .filter((name) => name.split("/").filter((part) => part && part !== ".").join("/") !== "RESULT.md")
    .map((path) => ({ run, path })));
  return (
    <li data-testid="row" style={{ paddingInlineStart: `${Math.min(depth, 4) * 12}px` }}>
      <Link class="plan-step" href={href({ name: "item", id: item.id })}>
        <span class="title">{item.title}</span>
        <span class="sub"><StateText state={state} reason={reason} /></span>
      </Link>
      {files.length > 0 && <details class="plan-files">
        <summary>{W.evidence}</summary>
        {files.map(({ run, path }) => <Link key={`${run}/${path}`} class="story-link" href={href({ name: "result", run, path })}>{path}</Link>)}
      </details>}
    </li>
  );
}

export function GoalPlan({ item }: { item: GoalItem }) {
  const { store } = useApp();
  const key = item.conversation_id ? conversationItems(item.conversation_id) : undefined;
  const records = key ? store.get("items", key)?.items : store.get("items") && store.listed();
  const steps = goalSteps(item, records ?? []);
  const current = steps.filter((step) => step.state === "in_progress");
  const decisions = openTodos(records ?? []).filter((todo) => todo.goal_id === item.id);
  const reports = store.get("reports", item.id)?.reports ?? [];
  return (
    <section class="goal-plan" data-testid="goal-plan">
      {decisions.map((todo) => <Link key={todo.id} class="story-link" href={href({ name: "item", id: todo.id })}>{todoTitle(todo, item.title)}</Link>)}
      {steps.length ? <details open>
        <summary class="box-head">{W.plan}</summary>
        <ol aria-label={W.plan}>{steps.map((step) => <Step key={step.item.id} step={step} />)}</ol>
      </details> : <span class="sub">{records ? W.noPlan : store.status("items", key) === "failed" ? W.readFailed(W.plan) : W.loading}</span>}
      {current.length > 0 && <div class="plan-current" aria-live="polite">{current.map(({ item: task, state, reason }) =>
        <Link key={task.id} href={href({ name: "item", id: task.id })}>{[stateLabel(state, reason), task.title].join(SEP)}</Link>)}</div>}
      {reports.map((report) => <Link key={report.id} class="story-link" href={href({ name: "report", id: report.id })}>{report.title}</Link>)}
    </section>
  );
}
