import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { DeskFile, Source } from "../../../client/src/data/source";
import { docBlocks, type DocRules } from "../markdown";
import { DESK_WORD, deskPlace, kindLabel, previewOf, sizeLabel, type Preview } from "../../../client/src/model/desk";
import { CodeBlock } from "../kit/code-block";
import { blockFence } from "../report/blocks";
import { useApp } from "../ui/parts";
import { href, linkClick } from "../router";
import { FILE_VERSION_WORD, FILE_WORDS, REPORT_WORD, SEP, W } from "../../../client/src/words";
import { AudioPreview, download, fetchContent, PreviewStatus, readFailure, RetryPreview, useAddress, VideoPreview, type Content } from "./desk-media";
import { OfficePreview } from "./desk-office";
import { PdfPages } from "./desk-pdf";
import { DeskVersions, fileState } from "./desk-versions";
import { FrameClose, Header } from "./details";
import { FileContext, useResultSource } from "./file-context";
import { GoalSourceLinks } from "./goal-sources";
import { useFileLookup } from "./use-file-lookup";
import "./desk.css";

type FileProps = { path: string; read: (source: Source) => Promise<DeskFile>; head?: boolean } & (
  | { repo: string; run?: never }
  | { repo?: never; run?: string }
);

export function DeskFileScreen(props: FileProps) {
  const [{ revision, notice }, setView] = useState({ revision: 0, notice: "" });
  const reload = (notice = "") => setView(({ revision }) => ({ revision: revision + 1, notice }));
  return <FileView key={JSON.stringify([props.repo, props.run, props.path, revision])} {...props} reload={reload} notice={notice} />;
}

function FileView({ repo, run, path, read, head = true, reload, notice }: FileProps & { reload: (notice?: string) => void; notice: string }) {
  const { store, wide } = useApp(), [file, setFile] = useState<DeskFile | null>(null);
  const lookup = useFileLookup(repo, path, file), origin = useResultSource(run, path);
  const data = lookup?.kind === "data" ? lookup.data : undefined;
  useEffect(() => {
    let live = true;
    void read(store.source).then((result) => {
      if (!live) return;
      if (!result.ok && (result.status === 401 || result.status === 403)) store.credentialRefused();
      setFile(result);
    });
    return () => { live = false; };
  }, [store]);
  const cut = path.lastIndexOf("/"), name = path.slice(cut + 1), state = repo ? fileState(data, repo, path) : null;
  const content = file?.ok && (file.kind === "bytes" ? file.blob : file.url);
  // A window's own pane gives the file one bar: where it is, its name and size, what it offers, and Close last.
  const framed = head && wide, places = framed ? deskPlace(store.get("desk"), repo ?? "", path) : [repo, ...path.slice(0, Math.max(cut, 0)).split("/").filter(Boolean)];
  const above = repo ? <p class="file-path" data-testid="file-path">{places.join(" › ")}</p> : null;
  const line = file?.ok ? <>{[sizeLabel(file.size), kindLabel(name)].filter(Boolean).join(SEP)}{state ? <>{SEP}<span class="file-state" data-state={state} data-testid="file-state">{FILE_VERSION_WORD[state]}</span></> : null}</> : null;
  const download = content ? (label: string) => <RetryPreview.Provider value={() => reload()}><FileDownload content={content} name={name} label={label} /></RetryPreview.Provider> : undefined;
  const preview = <div class="desk-preview"><RetryPreview.Provider value={() => reload()}><FilePreview file={file} name={name} sheet={framed} /></RetryPreview.Provider></div>;
  const versions = repo ? { repo, path, file, lookup: data, onChanged: reload, download } : null;
  const links = <>
    {data && file?.ok && <FileContext lookup={data} />}
    {lookup?.kind === "failed" && !lookup.denied && <p class="sub" role="status">{W.readFailed(W.cards)}</p>}
    {origin && file?.ok && <GoalSourceLinks goal={origin.goal} lookup={origin.lookup} />}
  </>;
  const source = origin && file?.ok && <footer class="file-actions file-foot">
    <a href={href({ name: "file", repo: origin.lookup.repo, path: origin.lookup.path })} title={`${origin.lookup.repo}/${origin.lookup.path}`} onClick={linkClick} data-testid="file-open-desk">{FILE_WORDS.openInDesk}</a>
  </footer>;
  if (framed) {
    const bar = (actions: ComponentChildren) => <header class="desk-file-bar">
      {above}<h1 class="detail-title">{name}</h1>{line && <p class="head-line" data-testid="head-line">{line}</p>}{actions}<FrameClose />
    </header>;
    const body = (children: ComponentChildren) => <div class="desk-file-body">{notice && <p role="alert">{notice}</p>}{children}{links}{source}</div>;
    return <article class="detail desk-file is-framed" data-preview={previewOf(name) ?? undefined} data-testid="screen-file">
      {versions ? <DeskVersions {...versions} frame={{ bar, body, preview }} /> : <>{bar(null)}{body(preview)}</>}
    </article>;
  }
  return (
    <article class="detail desk-file" data-testid="screen-file">
      <Header title={null} above={above} line={line} />
      {notice && <p role="alert">{notice}</p>}
      {versions && file?.ok && <DeskVersions {...versions} />}
      {links}
      {preview}
      {source}
    </article>
  );
}

function FileDownload({ content, name, label }: { content: Content; name: string; label: string }) {
  const url = useAddress(content);
  if (!url) return null;
  if (typeof content === "string") {
    const address = URL.parse(url, location.href);
    if (!address || !/^https?:$/.test(address.protocol)) return null;
    if (address.origin !== location.origin) return <ExternalDownload url={url} name={name} label={label} />;
  }
  return <a class="desk-download" href={url} download={name} target="_blank" rel="noreferrer">{label}</a>;
}

function ExternalDownload({ url, name, label }: { url: string; name: string; label: string }) {
  const [state, setState] = useState<"idle" | "loading" | ReturnType<typeof readFailure>>("idle");
  useEffect(() => {
    if (state !== "loading") return;
    const controller = new AbortController();
    const { signal } = controller;
    void download(url, { signal }).then((response) => response.blob()).then((blob) => {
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

function FilePreview({ file, name, sheet }: { file: DeskFile | null; name: string; sheet: boolean }) {
  if (!file) return <PreviewStatus state="loading" />;
  if (!file.ok) return <PreviewStatus state={readFailure(file)} />;
  const preview = previewOf(name);
  if (file.size === 0) return <p class="empty">{REPORT_WORD.emptyBlock}</p>;
  if (!preview) return <p class="empty">{W.unsupportedPreview}</p>;
  const content = file.kind === "bytes" ? file.blob : file.url;
  if (!content) return <PreviewStatus state="no-url" />;
  const kind = kindLabel(name);
  if (sheet && kind && kind !== "CSV" && (preview === "text" || preview === "markdown")) return <TextPreview content={content} markdown={preview === "markdown"} sheet={kind} />;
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

function TextPreview({ content, markdown, sheet }: { content: Content; markdown: boolean; sheet?: string }) {
  const [read, setRead] = useState<{ text: string } | { state: "loading" | ReturnType<typeof readFailure> }>({ state: "loading" });
  useEffect(() => {
    let live = true;
    void fetchContent(content).then((r) => r.text()).then(
      (text) => live && setRead({ text }),
      (error: unknown) => live && setRead({ state: readFailure(error) }),
    );
    return () => { live = false; };
  }, [content]);
  if ("state" in read) return <PreviewStatus state={read.state} />;
  if (sheet) return <TextSheet text={read.text} markdown={markdown} kind={sheet} />;
  return markdown ? <div class="md report-body">{docBlocks(read.text, RULES)}</div> : <pre class="desk-text">{read.text}</pre>;
}

/** Text as numbered lines; a document as it reads, with its lines one press away. */
function TextSheet({ text, markdown, kind }: { text: string; markdown: boolean; kind: string }) {
  const [raw, setRaw] = useState(false), lines = <CodeBlock lang={kind} lines={text.replace(/\r?\n$/, "").split(/\r?\n/)} />;
  if (!markdown) return lines;
  return <div class="desk-sheet">
    <div class="desk-segments" role="group" aria-label={W.preview}>
      {[false, true].map((shown) => <button key={String(shown)} type="button" aria-pressed={raw === shown} onClick={() => setRaw(shown)}>{shown ? DESK_WORD.code : W.preview}</button>)}
    </div>
    {raw ? lines : <div class="md report-body">{docBlocks(text, RULES)}</div>}
  </div>;
}

function ImagePreview({ name, content }: { name: string; content: Content }) {
  const url = useAddress(content), [failed, setFailed] = useState(false);
  return failed ? <PreviewStatus state="failed" /> : url ? <img class="desk-image" alt={name} src={url} onError={() => setFailed(true)} /> : null;
}
