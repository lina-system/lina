import type { ComponentChildren } from "preact";
import { useEffect, useMemo, useState } from "preact/hooks";
import type { DeskFile, Source } from "../../../client/src/data/source";
import { docBlocks, type DocRules } from "../markdown";
import { DESK_WORD, deskEntries, deskPlace, kindLabel, previewOf, sizeLabel, type Preview } from "../../../client/src/model/desk";
import { dateClock } from "../../../client/src/time";
import { CodeBlock } from "../kit/code-block";
import { blockFence } from "../report/blocks";
import { CheckIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { href } from "../router";
import { CODE_WORD, FILE_VERSION_WORD, FILE_WORDS, REPORT_WORD, SEP, W } from "../../../client/src/words";
import { CopyIcon, DownloadIcon, EyeIcon, FileCodeIcon, OpenOutIcon, SourceIcon } from "./desk-icons";
import { AudioPreview, download, fetchContent, mediaFailure, PreviewStatus, readFailure, RetryPreview, useAddress, VideoPreview, type Content } from "./desk-media";
import { OfficePreview } from "./desk-office";
import { PdfPages } from "./desk-pdf";
import { DeskVersions, FailedLine, failureOf, fileRefused, fileState, openCurrent } from "./desk-versions";
import { FrameClose, Header } from "./details";
import { RevisionPanel, useHistory } from "./desk-revision";
import { FileContext, useResultSource } from "./file-context";
import { GoalSourceLinks } from "./goal-sources";
import { useFileLookup } from "./use-file-lookup";
import "./desk.css";

type FileProps = { path: string; commit?: string; read: (source: Source) => Promise<DeskFile>; head?: boolean } & (
  | { repo: string; run?: never }
  | { repo?: never; run?: string }
);

export function DeskFileScreen(props: FileProps) {
  const [{ revision, notice }, setView] = useState({ revision: 0, notice: "" });
  const reload = (notice = "") => setView(({ revision }) => ({ revision: revision + 1, notice }));
  return <FileView key={JSON.stringify([props.repo, props.run, props.path, props.commit, revision])} {...props} reload={reload} notice={notice} />;
}

/** The file as it is now, beside an earlier version of it. */
function NewestPreview({ repo, path, name }: { repo: string; path: string; name: string }) {
  const { store } = useApp(), [file, setFile] = useState<DeskFile | null>(null), [reads, setReads] = useState(0);
  useEffect(() => {
    let live = true;
    setFile(null);
    void store.source.deskFile(repo, path).then((result) => {
      if (!live) return;
      if (!result.ok) fileRefused(store, repo, path, result.status);
      setFile(result);
    });
    return () => { live = false; };
  }, [store, repo, path, reads]);
  return <div class="desk-preview"><RetryPreview.Provider value={() => setReads(reads + 1)}><FilePreview file={file} name={name} /></RetryPreview.Provider></div>;
}

function FileView({ repo, run, path, commit, read, head = true, reload, notice }: FileProps & { reload: (notice?: string) => void; notice: string }) {
  const { store, wide } = useApp(), [file, setFile] = useState<DeskFile | null>(null);
  const { lookup, again, retry } = useFileLookup(repo, path, file), origin = useResultSource(run, path);
  const data = lookup?.kind === "data" ? lookup.data : undefined;
  // A file at a commit and a run's result are both one version; the file as it is now has them all.
  const named = useMemo(() => repo !== undefined && commit !== undefined ? { repo, path, commit } : null, [repo, path, commit]);
  const saved = named ?? origin?.saved ?? null, [history, readAgain, reading, place] = useHistory(file?.ok ? saved : null), { older } = place;
  useEffect(() => {
    let live = true;
    void read(store.source).then((result) => {
      if (!live) return;
      if (!result.ok) {
        if (repo !== undefined) fileRefused(store, repo, path, result.status);
        else if (result.status === 401 || result.status === 403) store.credentialRefused();
      }
      setFile(result);
    });
    return () => { live = false; };
  }, [store]);
  const cut = path.lastIndexOf("/"), name = path.slice(cut + 1), state = repo ? fileState(data && named ? { ...data, artifacts: data.artifacts.filter((a) => a.commit === named.commit) } : data, repo, path) : null;
  const content = file?.ok && (file.kind === "bytes" ? file.blob : file.url);
  // A window's own pane gives the file one bar: where it is, its name and size, what it offers, and Close last.
  const framed = head && wide, places = framed ? deskPlace(store.get("desk"), repo ?? "", path) : [repo, ...path.slice(0, Math.max(cut, 0)).split("/").filter(Boolean)];
  const above = repo ? <p class="file-path" data-testid="file-path">{places.join(" › ")}</p> : null;
  const line = file?.ok ? <>{[sizeLabel(file.size), kindLabel(name)].filter(Boolean).join(SEP)}{state ? <>{SEP}<span class="file-state" data-state={state} data-testid="file-state">{FILE_VERSION_WORD[state]}</span></> : null}</> : null;
  const entry = framed && !named ? deskEntries(store.get("desk"), repo ?? "")?.find((held) => held.kind === "file" && held.path === path) : undefined;
  const about = [name, entry?.changed_by?.name, entry && DESK_WORD.changedAt(dateClock(entry.changed_at))].filter(Boolean).join(SEP);
  const download = content ? (label: ComponentChildren) => <RetryPreview.Provider value={() => reload()}><FileDownload content={content} name={name} label={label} /></RetryPreview.Provider> : undefined;
  const preview = <div class="desk-preview"><RetryPreview.Provider value={() => reload()}><FilePreview file={file} name={name} about={framed ? about : undefined} /></RetryPreview.Provider></div>;
  const versions = repo && !named ? { repo, path, file, lookup: data, onChanged: reload, onFound: setFile, download } : null;
  const links = <>
    {data && file?.ok && <FileContext lookup={data} />}
    {lookup?.kind === "failed" && !lookup.denied && <FailedLine failure={failureOf(lookup)} what={W.cards} busy={again} retry={retry} />}
    {origin && file?.ok && <GoalSourceLinks goal={origin.goal} lookup={origin.lookup} />}
  </>;
  const source = origin && file?.ok && !older && <footer class="file-actions file-foot">
    <a href={href({ name: "file", repo: origin.lookup.repo, path: origin.lookup.path })} title={`${origin.lookup.repo}/${origin.lookup.path}`} onClick={(event) => openCurrent(event, store.source, origin.lookup.repo, origin.lookup.path)} data-testid="file-open-desk">{FILE_WORDS.openInDesk}</a>
  </footer>;
  const revision = { saved: file?.ok && (named || history) ? saved : null, versions: history, place, readAgain, reading, download, preview, newest: saved && <NewestPreview repo={saved.repo} path={saved.path} name={name} />, toCurrent: Boolean(named) || older };
  if (framed) {
    const bar = (actions: ComponentChildren) => <header class="desk-file-bar">
      {above}<h1 class="detail-title">{name}</h1>{line && <p class="head-line" data-testid="head-line">{line}</p>}{actions}<FrameClose />
    </header>;
    const body = (children: ComponentChildren) => <div class="desk-file-body">{notice && <p role="alert">{notice}</p>}{children}{links}{source}</div>;
    return <article class="detail desk-file is-framed" data-preview={previewOf(name) ?? undefined} data-testid="screen-file">
      {versions ? <DeskVersions {...versions} frame={{ bar, body, preview }} /> : <RevisionPanel {...revision} frame={{ bar, body, preview }} />}
    </article>;
  }
  return (
    <article class="detail desk-file" data-testid="screen-file">
      <Header title={null} above={above} line={line} />
      {notice && <p role="alert">{notice}</p>}
      {versions && file?.ok && <DeskVersions {...versions} />}
      {links}
      {versions ? preview : <RevisionPanel {...revision} />}
      {source}
    </article>
  );
}

function FileDownload({ content, name, label }: { content: Content; name: string; label: ComponentChildren }) {
  const url = useAddress(content);
  if (!url) return null;
  if (typeof content === "string") {
    const address = URL.parse(url, location.href);
    if (!address || !/^https?:$/.test(address.protocol)) return null;
    if (address.origin !== location.origin) return <ExternalDownload url={url} name={name} label={label} />;
  }
  return <a class="desk-download" href={url} download={name} target="_blank" rel="noreferrer">{label}</a>;
}

function ExternalDownload({ url, name, label }: { url: string; name: string; label: ComponentChildren }) {
  const [state, setState] = useState<"idle" | "loading" | ReturnType<typeof readFailure>>("idle");
  useEffect(() => {
    if (state !== "loading") return;
    const controller = new AbortController();
    const { signal } = controller;
    void download(url, (response) => response.blob(), { signal }).then((blob) => {
      if (signal.aborted) return;
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download = name;
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 0);
      setState("idle");
    }).catch((error: unknown) => {
      if (!signal.aborted) setState(readFailure(error));
    });
    return () => controller.abort();
  }, [state, url, name]);
  return state === "idle"
    ? <button type="button" class="desk-download" onClick={() => setState("loading")}>{label}</button>
    : <PreviewStatus state={state} />;
}

/** `about` is the line under a document's name in a window's own pane; elsewhere the text stands alone. */
function FilePreview({ file, name, about }: { file: DeskFile | null; name: string; about?: string }) {
  if (!file) return <PreviewStatus state="loading" />;
  if (!file.ok) return <PreviewStatus state={readFailure(file)} />;
  const preview = previewOf(name);
  if (file.size === 0) return <p class="empty">{REPORT_WORD.emptyBlock}</p>;
  if (!preview) return <p class="empty">{W.unsupportedPreview}</p>;
  const content = file.kind === "bytes" ? file.blob : file.url;
  if (!content) return <PreviewStatus state="no-url" />;
  const kind = kindLabel(name);
  if (about && kind && kind !== "CSV" && (preview === "text" || preview === "markdown")) return <TextPreview content={content} markdown={preview === "markdown"} sheet={{ name, kind, about }} />;
  return <Contents preview={preview} name={name} content={content} size={file.size} />;
}

export function Contents({ preview, name, content, size }: { preview: Preview; name: string; content: Content; size: number }) {
  if (preview === "text" && kindLabel(name) === "CSV") return <OfficePreview kind="csv" content={content} />;
  if (preview === "text" || preview === "markdown") return <TextPreview content={content} markdown={preview === "markdown"} />;
  if (preview === "image") return <ImagePreview name={name} content={content} />;
  if (preview === "pdf") return <PdfPages content={content} size={size} />;
  if (preview === "audio") return <AudioPreview content={content} />;
  if (preview === "video") return <VideoPreview content={content} />;
  return <OfficePreview kind={preview} content={content} />;
}

const RULES: DocRules = { fence: blockFence((l) => docBlocks(l, RULES)), image: (i, k) => <span key={k}>{i.alt}</span>, gallery: (imgs, k) => <span key={k}>{imgs}</span> };

type Sheet = { name: string; kind: string; about: string };

function TextPreview({ content, markdown, sheet }: { content: Content; markdown: boolean; sheet?: Sheet }) {
  const [read, setRead] = useState<{ text: string } | { state: "loading" | ReturnType<typeof readFailure> }>({ state: "loading" });
  useEffect(() => {
    let live = true;
    void fetchContent(content, (r) => r.text()).then(
      (text) => live && setRead({ text }),
      (error: unknown) => live && setRead({ state: readFailure(error) }),
    );
    return () => { live = false; };
  }, [content]);
  if ("state" in read) return <PreviewStatus state={read.state} />;
  if (sheet) return markdown ? <TextSheet {...sheet} text={read.text} content={content} /> : <Lines {...sheet} text={read.text} />;
  return markdown ? <div class="md report-body">{docBlocks(read.text, RULES)}</div> : <pre class="desk-text">{read.text}</pre>;
}

function CopyText({ text, words = false }: { text: string; words?: boolean }) {
  const [copied, setCopied] = useState(false), word = copied ? CODE_WORD.copied : CODE_WORD.copy;
  const copy = () => void navigator.clipboard?.writeText(text).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return <button type="button" class={words ? "desk-copy" : "tool"} aria-label={words ? undefined : word} onClick={copy}>{copied ? <CheckIcon /> : <CopyIcon />}{words && word}</button>;
}

/** Text as numbered lines under the file's name. The chat's block numbers them; its own head, which knows no file, is hidden. */
function Lines({ text, name, kind }: { text: string; name: string; kind: string }) {
  return <div class="desk-code">
    <div class="desk-code-head"><b>{name}</b><span>{kind}</span><CopyText text={text} words /></div>
    <CodeBlock lang={kind} lines={text.replace(/\r?\n$/, "").split(/\r?\n/)} />
  </div>;
}

/** A document as it reads, with its lines one press away. */
function TextSheet({ text, name, kind, about, content }: Sheet & { text: string; content: Content }) {
  const [raw, setRaw] = useState(false);
  // Opened beside the app the text stays text: a file's own type could make the browser run it here.
  const plain = useAddress(useMemo(() => new Blob([text], { type: "text/plain;charset=utf-8" }), [text]));
  return <div class="desk-sheet">
    <header>
      <span class="desk-sheet-mark"><FileCodeIcon /></span>
      <div><strong class="one-line">{name}</strong><small class="one-line">{about}</small></div>
      <div class="desk-segments" role="group" aria-label={W.preview}>
        {[false, true].map((shown) => <button key={String(shown)} type="button" aria-pressed={raw === shown} onClick={() => setRaw(shown)}>{shown ? <><SourceIcon />{DESK_WORD.code}</> : <><EyeIcon />{W.preview}</>}</button>)}
      </div>
      <div class="desk-sheet-tools">
        <CopyText text={text} />
        <FileDownload content={content} name={name} label={<><DownloadIcon /><span class="visually-hidden">{DESK_WORD.get}</span></>} />
        {plain && <a href={plain} target="_blank" rel="noreferrer" aria-label={DESK_WORD.openOut}><OpenOutIcon /></a>}
      </div>
    </header>
    {raw ? <Lines text={text} name={name} kind={kind} /> : <div class="md report-body">{docBlocks(text, RULES)}</div>}
  </div>;
}

function ImagePreview({ name, content }: { name: string; content: Content }) {
  const url = useAddress(content), [failure, setFailure] = useState<ReturnType<typeof mediaFailure> | null>(null);
  return failure ? <PreviewStatus state={failure} /> : url ? <img class="desk-image" alt={name} src={url} onError={() => setFailure(mediaFailure(content))} /> : null;
}
