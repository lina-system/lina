import type { ComponentChildren, RefObject } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { A } from "../../../client/src/activity/words";
import { conversationItems, type GoalItem, type Item, type Run, type TaskItem, type TodoItem } from "../../../client/src/api/client";
import type { DeskFile } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { resultTasks, runLink } from "../../../client/src/model/card";
import { kindLabel, previewOf, sizeLabel } from "../../../client/src/model/desk";
import { back, currentPath, defaultListFor, href, navigate } from "../router";
import { PictureStage, usePictureKeys, type StepControl } from "../report/pictures";
import { ReportCard } from "../report/viewer";
import { CloseIcon, FileIcon, FolderIcon } from "../ui/icons";
import { agentName, Box, ErrorLine, Link, useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { FILE_WORDS, REPORT_WORD, runWord, SEP, VIEW_WORD, W } from "../../../client/src/words";
import { DeskFileScreen } from "./desk-file";
import { fetchContent, readFailure, useAddress, type Content } from "./desk-media";
import { FrameClose, Header } from "./details";
import { DownloadIcon, RetryIcon } from "./desk-icons";
import { ResultFace } from "./desk-revision";
import { openCurrent } from "./desk-versions";
import { useResultSource } from "./file-context";
import { GoalSourceLinks } from "./goal-sources";

const refused = (file: DeskFile) => !file.ok && (file.status === 401 || file.status === 403);
const contentOf = (file: DeskFile | null): Content | null => (file?.ok ? (file.kind === "bytes" ? file.blob : file.url) : null);

/** Reads a run's file once its row or its thumbnail scrolls into view. */
function useSeenFile(place: RefObject<Element | null>, read: () => Promise<DeskFile>, deps: readonly unknown[]): DeskFile | null {
  const { store } = useApp(), [file, setFile] = useState<DeskFile | null>(null);
  useEffect(() => {
    let live = true;
    const load = async () => {
      const result = await read();
      if (!live) return;
      if (refused(result)) store.credentialRefused();
      setFile(result);
    };
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) { observer.disconnect(); void load(); }
    });
    if (place.current) observer.observe(place.current);
    return () => { live = false; observer.disconnect(); };
  }, deps);
  return file;
}

function Thumbnail({ content, failed: fallback }: { content: Content; failed: ComponentChildren }) {
  const src = useAddress(content), [failed, setFailed] = useState(false);
  if (failed) return <>{fallback}</>;
  return src ? <img class="result-thumb" alt="" src={src} onError={() => setFailed(true)} /> : null;
}

/** An image result reads its file once the row scrolls into view, and says so when the run's file is gone. */
function ImageResult({ run, name, address }: { run: string; name: string; address: string }) {
  const { store } = useApp(), row = useRef<HTMLLIElement>(null);
  const file = useSeenFile(row, () => store.source.runFile(run, name), [store, run, name]), content = contentOf(file);
  const gone = file && (file.ok ? !content : file.status === 404 || file.status === 410);
  return <li ref={row}>{gone
    ? <span class="output-card is-gone"><FolderIcon /><span class="output-name one-line">{name}</span><span class="sub">{W.notFound}</span></span>
    : <Link class="output-card" href={address}><ResultFace run={run} name={name}>{content ? <Thumbnail content={content} failed={<span class="sub">{W.readFailed()}</span>} /> : file ? <span class="sub">{W.readFailed()}</span> : null}</ResultFace></Link>}
  </li>;
}

const FileResult = ({ run, path }: { run: string; path: string }) => {
  const address = href({ name: "result", run, path });
  return previewOf(path) === "image" ? <ImageResult run={run} name={path} address={address} /> : <li><Link class="output-card" href={address}><ResultFace run={run} name={path} /></Link></li>;
};

function RunRows({ run }: { run: Run }) {
  const link = runLink(run);
  return <ul class="output-cards">
    {run.artifacts.map((path) => <FileResult key={path} run={run.run} path={path} />)}
    {link?.kind === "site" && <li><a class="output-card" href={link.href} target="_blank" rel="noopener noreferrer"><span class="output-name one-line">{link.site}</span></a></li>}
    {/* The core names its pull request by an internal path; the person knows it by its branch, as in the run's activity. */}
    {link?.kind === "pull" && <li data-testid="result-pull"><span class="output-card is-plain"><span class="output-name one-line">{A.pullRequest}</span>{link.branch && <code class="sub">{link.branch}</code>}</span></li>}
  </ul>;
}

/** The tasks whose runs are an item's results, read from the list and, for a goal, from its own conversation. */
function useResultTasks(item: GoalItem | TaskItem | TodoItem): TaskItem[] | null {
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
  return resultTasks(item, [...rows.values()]);
}

/** A goal's outputs in its own thread: its reports, then each file its runs left, as cards. */
export function GoalOutputs({ item }: { item: GoalItem }) {
  const reports = useApp().store.get("reports", item.id)?.reports ?? [], tasks = useResultTasks(item) ?? [];
  const files = tasks.flatMap(({ task }) => task.runs.flatMap((run) => run.artifacts.map((path) => ({ run: run.run, path }))));
  if (!reports.length && !files.length) return null;
  return <ul class="output-cards" aria-label={W.results} data-testid="goal-outputs">
    {reports.map((report) => <li key={report.id}><ReportCard id={report.id} known={report} /></li>)}
    {files.map(({ run, path }) => <FileResult key={`${run}/${path}`} run={run} path={path} />)}
  </ul>;
}

export function CardResults({ item }: { item: GoalItem | TaskItem | TodoItem }) {
  const tasks = useResultTasks(item);
  if (!tasks) return null;
  const sources = item.kind === "goal" && <GoalSourceLinks key={item.id} goal={item.id}
    results={JSON.stringify(tasks.flatMap(({ task }) => task.runs.map(({ run, state, artifacts }) => [run, state, artifacts])))} />;
  const groups = tasks.flatMap(({ title, task }) => task.runs
    .filter((run) => run.artifacts.length || runLink(run))
    .map((run) => ({ run, label: [title, runWord(run)].filter(Boolean).join(SEP) })));
  return <>{sources}{groups.length > 0 && <Box title={W.results} testid="item-results">{groups.map(({ run, label }) => {
    if (groups.length === 1) return <RunRows key={run.run} run={run} />;
    const repeated = groups.some((other) => other.run !== run && other.label === label &&
      other.run.artifacts.some((path) => run.artifacts.includes(path)));
    const heading = repeated ? `${label}${SEP}${FILE_WORDS.run(run.attempt)}` : label;
    return <div key={run.run} class="result-group" role="group" aria-labelledby={`results-${run.run}`}>
      <h3 class="box-head wrap-line" id={`results-${run.run}`}>{heading}</h3>
      <RunRows run={run} />
    </div>;
  })}</Box>}</>;
}

function galleryRun(store: Store, id: string): { run: Run; agent: string } | undefined {
  const from = (item?: Item) => {
    const run = item?.kind === "task" ? item.task.runs.find((record) => record.run === id) : undefined;
    return item && run && { run, agent: item.agent };
  };
  for (const read of store.readIds("item")) {
    const match = from(store.get("item", read));
    if (match) return match;
  }
  for (const list of [undefined, ...store.readIds("items")]) {
    for (const item of store.get("items", list)?.items ?? []) {
      const match = from(item);
      if (match) return match;
    }
  }
}

/**
 * A visit to a run's pictures. Each step draws the next picture in a new screen, so the control that opened the viewer,
 * the pictures read so far and the step in progress are kept here until the person leaves.
 */
interface Visit { readonly store: Store; readonly run: string; readonly opener: HTMLElement | null; readonly address: string; readonly files: Map<string, Promise<DeskFile>>; step: StepControl | null }
let visit: Visit | null = null;

function readPicture(store: Store, run: string, path: string, again = false): Promise<DeskFile> {
  const files = visit?.store === store && visit.run === run ? visit.files : null, kept = again ? undefined : files?.get(path);
  const read = kept ?? store.source.runFile(run, path);
  files?.set(path, read);
  // A picture that could not be read is read again the next time it is shown.
  void read.then((file) => { if (!file.ok && files?.get(path) === read) files.delete(path); });
  return read;
}

/** Keeps the visit across steps, and gives the focus to the viewer when it opens and back to its opener when it closes. */
function usePictureVisit(run: string, path: string, viewer: RefObject<HTMLElement | null>): (control: StepControl) => void {
  const { store } = useApp();
  useLayoutEffect(() => {
    const active = document.activeElement;
    const here: Visit = visit?.step && visit.store === store && visit.run === run ? visit
      : { store, run, address: href({ name: "result", run, path }), opener: active instanceof HTMLElement && active !== document.body ? active : null, files: new Map(), step: null };
    const control = here.step && viewer.current?.querySelector<HTMLElement>(`[data-step="${here.step}"]:not(:disabled)`);
    visit = here;
    here.step = null;
    (control || viewer.current)?.focus({ preventScroll: true });
    return () => {
      if (here.step) return;
      visit = null;
      // The screen under the viewer is drawn, and a pane it covered takes the focus again, once this render is done.
      queueMicrotask(() => {
        if (document.activeElement && document.activeElement !== document.body) return;
        const opener = here.opener?.isConnected ? here.opener : [...document.querySelectorAll<HTMLAnchorElement>("a[href]")].find((link) => link.getAttribute("href") === here.address);
        opener?.focus({ preventScroll: true });
      });
    };
  }, []);
  return (control) => { if (visit) visit.step = control; };
}

function StripThumb({ run, path }: { run: string; path: string }) {
  const { store } = useApp(), box = useRef<HTMLSpanElement>(null), file = useSeenFile(box, () => readPicture(store, run, path), [store, run, path]), content = contentOf(file);
  return <span class="picture-thumb" ref={box}>{content ? <Thumbnail content={content} failed={<FileIcon />} /> : file ? <FileIcon /> : null}</span>;
}

function StagePicture({ content, name, onBroken }: { content: Content; name: string; onBroken: () => void }) {
  const src = useAddress(content);
  return src ? <img alt={name} src={src} onError={onBroken} /> : null;
}

function SavePicture({ content, name, framed }: { content: Content | null; name: string; framed: boolean }) {
  const [state, setState] = useState<"idle" | "busy" | "failed">("idle");
  const save = async (from: Content) => {
    setState("busy");
    try {
      const blob = await fetchContent(from, async (r) => r instanceof Response ? r.blob() : r), link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download = name;
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 0);
      setState("idle");
    } catch { setState("failed"); }
  };
  return <div class={framed ? "file-actions" : "picture-save"}>
    <button type="button" class={framed ? undefined : "choice"} disabled={!content || state === "busy"} onClick={() => content && void save(content)}>{framed && <DownloadIcon />}{FILE_WORDS.download}</button>
    <ErrorLine line={state === "failed" ? W.readFailed() : undefined} />
  </div>;
}

/** Why a picture is not on the stage, and whether reading it again can help; null while it is read or drawn. */
function pictureError(file: DeskFile | null, content: Content | null, broken: boolean, denied: boolean): { word: string; again: boolean } | null {
  if (denied || (file && refused(file))) return { word: VIEW_WORD.noAccess, again: false };
  if (!file) return null;
  if (!file.ok) return { word: readFailure(file) === "missing" ? REPORT_WORD.imageMissing : file.status === 0 ? W.offline : REPORT_WORD.imageFailed, again: true };
  if (!content) return { word: W.missingFileUrl, again: true };
  return broken ? { word: REPORT_WORD.imageFailed, again: true } : null;
}

/** A run's pictures, one on the dark stage at a time. */
function RunPictures({ run, path, agent, images, head = true }: { run: string; path: string; agent: string | undefined; images: readonly string[]; head?: boolean }) {
  const { store, model, wide } = useApp(), nav = useSideNav(), open = useOpen(), viewer = useRef<HTMLElement>(null);
  const [revision, setRevision] = useState(0), [file, setFile] = useState<DeskFile | null>(null), [broken, setBroken] = useState(false);
  const stepping = usePictureVisit(run, path, viewer), origin = useResultSource(run, path);
  useEffect(() => {
    let live = true;
    setFile(null);
    setBroken(false);
    void readPicture(store, run, path, revision > 0).then((read) => {
      if (!live) return;
      if (refused(read)) store.credentialRefused();
      setFile(read);
    });
    return () => { live = false; };
  }, [store, revision]);
  const at = images.indexOf(path), name = path.slice(path.lastIndexOf("/") + 1), content = store.denied ? null : contentOf(file);
  const error = pictureError(file, content, broken, store.denied), near = at > 0 ? at - 1 : at + 1;
  const move = (to: number, control: StepControl) => { stepping(control); open({ kind: "result", run, path: images[to] }); };
  // On a wide window a picture with an address of its own stands in the detail frame, whose own Escape closes it.
  const close = nav.agent ? () => nav.stackOf(nav.agent!).length > 2 ? nav.back(nav.agent!) : nav.close(nav.agent!)
    : wide ? undefined : () => currentPath().length > 1 ? back() : navigate(defaultListFor({ name: "result", run, path }), { replace: true });
  usePictureKeys({ at, count: images.length, onMove: move, onClose: close, skip: (e) => Boolean((e.target as Element | null)?.closest?.("input, textarea, select, [role=separator], [role=tablist]") || document.querySelector(".popover, dialog[open], [data-testid=search-palette]")) });
  const framed = head && wide, save = <SavePicture content={error ? null : content} name={name} framed={framed} />;
  const above = <p class="file-path">{[[agentName(model, agent), REPORT_WORD.workResult].filter(Boolean).join(" "), images.length > 1 ? REPORT_WORD.imageTotal(images.length) : ""].filter(Boolean).join(SEP)}</p>;
  const line = error?.word === REPORT_WORD.imageMissing ? W.notFound : file?.ok && !error ? [sizeLabel(file.size), kindLabel(name)].filter(Boolean).join(SEP) : null;
  const body = <>
    {origin && file?.ok && <GoalSourceLinks goal={origin.goal} lookup={origin.lookup} />}
    <PictureStage at={at} onMove={move} name={name} pictures={images.map((image) => ({ name: image, thumb: store.denied ? <FileIcon /> : <StripThumb key={image === path ? revision : 0} run={run} path={image} /> }))}>
      {error ? <div class="picture-lost" role="alert">
        <span class="picture-lost-mark"><FileIcon /><CloseIcon /></span><strong>{error.word}</strong><span class="picture-lost-name">{name}</span>
        <div class="picture-lost-actions">
          {error.again && <button type="button" class="choice is-filled" onClick={() => setRevision((n) => n + 1)}><RetryIcon />{W.retry}</button>}
          {images[near] && <button type="button" class="text-button" onClick={() => move(near, near < at ? "prev" : "next")}>{near < at ? REPORT_WORD.imageSeePrev : REPORT_WORD.imageSeeNext}</button>}
        </div>
      </div> : content ? <StagePicture content={content} name={name} onBroken={() => setBroken(true)} /> : <p class="picture-wait" role="status">{W.loading}</p>}
    </PictureStage>
    {origin && file?.ok && <footer class="file-actions file-foot">
      <a href={href({ name: "file", repo: origin.lookup.repo, path: origin.lookup.path })} title={`${origin.lookup.repo}/${origin.lookup.path}`} onClick={(event) => openCurrent(event, store.source, origin.lookup.repo, origin.lookup.path)} data-testid="file-open-desk">{FILE_WORDS.openInDesk}</a>
    </footer>}
  </>;
  if (framed) return <article class="detail desk-file run-pictures is-framed" data-testid="screen-file" ref={viewer} tabIndex={-1}>
    <header class="desk-file-bar">{above}<h1 class="detail-title">{name}</h1>{line && <p class="head-line" data-testid="head-line">{line}</p>}{save}<FrameClose /></header>
    <div class="desk-file-body">{body}</div>
  </article>;
  return <article class="detail desk-file run-pictures" data-testid="screen-file" ref={viewer} tabIndex={-1}>
    <div class="picture-head"><Header title={null} above={above} line={error ? null : line} />{save}</div>
    {body}
  </article>;
}

/** A run's image opens in the picture viewer among the run's other images; any other file opens alone. */
export function ResultScreen({ run, path, head }: { run: string; path: string; head?: boolean }) {
  const { store } = useApp(), key = href({ name: "result", run, path });
  if (previewOf(path) !== "image") return <DeskFileScreen key={key} run={run} path={path} head={head} read={(source) => source.runFile(run, path)} />;
  const found = galleryRun(store, run), images = found?.run.artifacts.filter((name) => previewOf(name) === "image") ?? [];
  return <RunPictures key={key} run={run} path={path} head={head} agent={found?.agent} images={images.includes(path) ? images : [path]} />;
}
