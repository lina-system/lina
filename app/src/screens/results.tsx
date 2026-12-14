import { useEffect, useRef, useState } from "preact/hooks";
import { A } from "../activity/words";
import { conversationItems, type GoalItem, type Item, type Run, type TaskItem, type TodoItem } from "../api/client";
import type { DeskFile } from "../data/source";
import type { Store } from "../data/store";
import { resultTasks, runLink } from "../model/card";
import { previewOf } from "../model/desk";
import { href } from "../router";
import { Box, Link, useApp } from "../ui/parts";
import { useOpen } from "../ui/side-nav";
import { REPORT_WORD, RUN_STATE_WORD, SEP, W } from "../words";
import { DeskFileScreen } from "./desk-file";
import { useAddress, type Content } from "./desk-media";
import { GoalSourceLinks } from "./goal-sources";

function Thumbnail({ content }: { content: Content }) {
  const src = useAddress(content), [failed, setFailed] = useState(false);
  if (failed) return <span class="sub">{W.readFailed()}</span>;
  return src ? <img class="result-thumb" alt="" src={src} onError={() => setFailed(true)} /> : null;
}

/** An image result reads its file once the row scrolls into view, and says so when the run's file is gone. */
function ImageResult({ run, name, address }: { run: string; name: string; address: string }) {
  const { store } = useApp(), [file, setFile] = useState<DeskFile | null>(null);
  const row = useRef<HTMLLIElement>(null);
  useEffect(() => {
    let live = true;
    const load = async () => {
      const result = await store.source.runFile(run, name);
      if (!live) return;
      if (!result.ok && (result.status === 401 || result.status === 403)) store.credentialRefused();
      setFile(result);
    };
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) { observer.disconnect(); void load(); }
    });
    if (row.current) observer.observe(row.current);
    return () => { live = false; observer.disconnect(); };
  }, [store, run, name]);
  const content = file?.ok ? file.kind === "bytes" ? file.blob : file.url : null;
  const gone = file && (file.ok ? !content : file.status === 404 || file.status === 410);
  return <li class="row" ref={row}>{gone
    ? <span class="row-body"><span class="wrap-line">{name}</span><span class="sub">{W.notFound}</span></span>
    : <Link href={address}>{content ? <Thumbnail content={content} /> : file ? <span class="sub">{W.readFailed()}</span> : null}<span class="wrap-line">{name}</span></Link>}
  </li>;
}

function RunRows({ run }: { run: Run }) {
  const link = runLink(run);
  return <ul class="rows">
    {run.artifacts.map((path) => {
      const address = href({ name: "result", run: run.run, path });
      return previewOf(path) === "image" ? <ImageResult key={path} run={run.run} name={path} address={address} />
        : <li key={path} class="row"><Link href={address}><span class="wrap-line">{path}</span></Link></li>;
    })}
    {link?.kind === "site" && <li class="row"><a href={link.href} target="_blank" rel="noopener noreferrer"><span class="wrap-line">{link.site}</span></a></li>}
    {/* The core names its pull request by an internal path; the person knows it by its branch, as in the run's activity. */}
    {link?.kind === "pull" && <li class="row" data-testid="result-pull"><span class="row-body"><span class="wrap-line">{A.pullRequest}</span>{link.branch && <code class="sub">{link.branch}</code>}</span></li>}
  </ul>;
}

export function CardResults({ item }: { item: GoalItem | TaskItem | TodoItem }) {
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
    .filter((run) => run.artifacts.length || runLink(run))
    .map((run) => ({ run, label: [title, RUN_STATE_WORD[run.state]].filter(Boolean).join(SEP) })));
  return <>{sources}{groups.length > 0 && <Box title={W.results} testid="item-results">{groups.map(({ run, label }) => {
    if (groups.length === 1) return <RunRows key={run.run} run={run} />;
    const repeated = groups.some((other) => other.run !== run && other.label === label &&
      other.run.artifacts.some((path) => run.artifacts.includes(path)));
    const heading = repeated ? `${label}${SEP}${W.runs} ${run.attempt}` : label;
    return <div key={run.run} class="result-group" role="group" aria-labelledby={`results-${run.run}`}>
      <h3 class="box-head wrap-line" id={`results-${run.run}`}>{heading}</h3>
      <RunRows run={run} />
    </div>;
  })}</Box>}</>;
}

function galleryRun(store: Store, run: string): Run | undefined {
  const from = (item?: Item) => item?.kind === "task" ? item.task.runs.find((record) => record.run === run) : undefined;
  for (const id of store.readIds("item")) {
    const match = from(store.get("item", id));
    if (match) return match;
  }
  for (const id of [undefined, ...store.readIds("items")]) {
    for (const item of store.get("items", id)?.items ?? []) {
      const match = from(item);
      if (match) return match;
    }
  }
}

/** A run's image steps to the run's other images by the buttons or a sideways swipe; any other file opens alone. */
export function ResultScreen({ run, path }: { run: string; path: string }) {
  const { store } = useApp(), open = useOpen(), start = useRef<Touch | null>(null);
  const file = <DeskFileScreen key={href({ name: "result", run, path })} run={run} path={path} read={(source) => source.runFile(run, path)} />;
  if (previewOf(path) !== "image") return file;
  const images = galleryRun(store, run)?.artifacts.filter((name) => previewOf(name) === "image") ?? [], index = images.indexOf(path);
  if (index < 0 || images.length < 2) return file;
  const move = (offset: number) => {
    const next = images[index + offset];
    if (next) open({ kind: "result", run, path: next });
  };
  return <div class="result-gallery" onTouchStart={(e) => { start.current = e.touches.length === 1 ? e.touches[0] : null; }}
    onTouchEnd={(e) => {
      const from = start.current;
      start.current = null;
      if (!from) return;
      const to = e.changedTouches[0], dx = to.clientX - from.clientX;
      if (Math.abs(dx) > 48 && Math.abs(dx) > Math.abs(to.clientY - from.clientY)) move(dx < 0 ? 1 : -1);
    }}>
    {file}
    <div class="result-steps">
      <button type="button" class="text-button" disabled={!index} onClick={() => move(-1)}>{REPORT_WORD.imagePrev}</button>
      <span class="sub">{REPORT_WORD.imageCount(index + 1, images.length)}</span>
      <button type="button" class="text-button" disabled={index === images.length - 1} onClick={() => move(1)}>{REPORT_WORD.imageNext}</button>
    </div>
  </div>;
}
