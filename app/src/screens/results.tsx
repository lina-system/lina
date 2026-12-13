import { conversationItems, type GoalItem, type TodoItem } from "../api/client";
import { resultTasks } from "../model/card";
import { href } from "../router";
import { Box, Link, useApp } from "../ui/parts";
import { RUN_STATE_WORD, SEP, W } from "../words";
import { DeskFileScreen } from "./desk-file";
import { GoalSourceLinks } from "./goal-sources";

export function CardResults({ item }: { item: GoalItem | TodoItem }) {
  const { store } = useApp();
  if (store.denied) return null;
  const rows = new Map(store.listed().map((row) => [row.id, row]));
  if (item.kind === "goal" && item.conversation_id) {
    const conversation = store.get("items", conversationItems(item.conversation_id));
    for (const row of conversation?.items ?? []) rows.set(row.id, row);
  }
  if (item.kind === "todo") {
    if (!item.task_id || store.status("item", item.task_id) !== "ok") return null;
    const task = store.get("item", item.task_id);
    if (task?.kind !== "task" || task.id !== item.task_id) return null;
    rows.set(task.id, task);
  }
  const tasks = resultTasks(item, [...rows.values()]);
  const sources = item.kind === "goal" && <GoalSourceLinks key={item.id} goal={item.id}
    results={JSON.stringify(tasks.flatMap(({ task }) => task.runs.map(({ run, state, artifacts }) => [run, state, artifacts])))} />;
  const groups = tasks.flatMap(({ title, task }) => task.runs
    .filter((run) => run.artifacts.length)
    .map((run) => ({ run, label: [title, RUN_STATE_WORD[run.state]].filter(Boolean).join(SEP) })));
  return <>{sources}{groups.length > 0 && <Box title={W.results} testid="item-results">{groups.map(({ run, label }) => {
    const files = <ul class="rows" key={run.run}>{run.artifacts.map((path) => (
      <li key={path} class="row"><Link href={href({ name: "result", run: run.run, path })}><span class="wrap-line">{path}</span></Link></li>
    ))}</ul>;
    if (groups.length === 1) return files;
    const repeated = groups.some((other) => other.run !== run && other.label === label &&
      other.run.artifacts.some((path) => run.artifacts.includes(path)));
    const heading = repeated ? `${label}${SEP}${W.runs} ${run.attempt}` : label;
    return <div key={run.run} role="group" aria-labelledby={`results-${run.run}`}>
      <h3 class="box-head wrap-line" id={`results-${run.run}`}>{heading}</h3>
      {files}
    </div>;
  })}</Box>}</>;
}

export function ResultScreen({ run, path }: { run: string; path: string }) {
  return <DeskFileScreen key={href({ name: "result", run, path })} run={run} path={path} read={(source) => source.runFile(run, path)} />;
}
