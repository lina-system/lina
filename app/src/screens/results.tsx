import { useEffect, useRef, useState } from "preact/hooks";
import { conversationItems, type Item, type Run } from "../api/client";
import type { DeskFile } from "../data/source";
import type { Store } from "../data/store";
import { resultTasks } from "../model/card";
import { previewOf } from "../model/desk";
import { href } from "../router";
import { dateClock } from "../time";
import { Box, Link, useApp } from "../ui/parts";
import { useOpen } from "../ui/side-nav";
import { REPORT_WORD, RUN_STATE_WORD, SEP, W } from "../words";
import { DeskFileScreen } from "./desk-file";
import { useAddress, type Content } from "./desk-media";

function site(address: string | null): URL | null {
  if (!address) return null;
  try {
    const url = new URL(address);
    return /^https?:$/.test(url.protocol) && !url.username && !url.password ? url : null;
  } catch { return null; }
}

function Thumbnail({ content }: { content: Content }) {
  const src = useAddress(content), [failed, setFailed] = useState(false);
  if (failed) return <span class="sub">{W.readFailed()}</span>;
  return src ? <img class="result-thumb" alt="" src={src} onError={() => setFailed(true)} /> : null;
}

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

function runRows({ run, artifacts, pull_request }: Run) {
  const link = site(pull_request);
  const files = artifacts.map((name) => {
    const address = href({ name: "result", run, path: name });
    return previewOf(name) === "image" ? <ImageResult key={address} run={run} name={name} address={address} />
      : <li class="row" key={address}><Link href={address}><span class="wrap-line">{name}</span></Link></li>;
  });
  if (link) files.push(<li class="row" key={run}><a href={link.href} target="_blank" rel="noopener noreferrer"><span class="wrap-line">{link.hostname}</span></a></li>);
  return files;
}

export function CardResults({ item }: { item: Item }) {
  const { store } = useApp();
  const conversation = item.conversation_id && store.get("items", conversationItems(item.conversation_id));
  const rows = new Map(store.listed().map((row) => [row.id, row]));
  if (conversation) for (const row of conversation.items) rows.set(row.id, row);
  if (item.kind === "todo" && item.task_id) {
    const task = store.get("item", item.task_id);
    if (task) rows.set(task.id, task);
  }
  const groups = resultTasks(item, [...rows.values()]).flatMap(({ title, task }) => task.runs.map((run) => ({
    id: run.run, label: [title, dateClock(run.at), RUN_STATE_WORD[run.state]].filter(Boolean).join(SEP), files: runRows(run),
  }))).filter(({ files }) => files.length);
  if (!groups.length) return null;
  return <Box title={W.results} testid="item-results">{groups.map(({ id, label, files }) => {
    const list = <ul class="rows" key={id}>{files}</ul>;
    if (groups.length === 1) return list;
    return <div class="result-group" key={id} role="group" aria-labelledby={`results-${id}`}>
      <h3 class="box-head wrap-line" id={`results-${id}`}>{label}</h3>
      {list}
    </div>;
  })}</Box>;
}

function galleryRun(store: Store, run: string) {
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

export function ResultScreen(result: { run: string; path: string }) {
  const { run, path } = result;
  const { store } = useApp(), open = useOpen(), start = useRef<Touch | null>(null);
  const file = <DeskFileScreen key={href({ name: "result", run, path })} {...result} read={(source) => source.runFile(run, path)} />;
  if (previewOf(path) !== "image") return file;
  const record = galleryRun(store, run);
  const images = record?.artifacts.filter((name) => previewOf(name) === "image") ?? [], index = images.indexOf(path);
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
      <button class="text-button" disabled={!index} onClick={() => move(-1)}>{REPORT_WORD.imagePrev}</button>
      <span class="sub">{REPORT_WORD.imageCount(index + 1, images.length)}</span>
      <button class="text-button" disabled={index === images.length - 1} onClick={() => move(1)}>{REPORT_WORD.imageNext}</button>
    </div>
  </div>;
}
