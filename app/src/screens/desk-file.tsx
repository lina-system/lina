import { useEffect, useState } from "preact/hooks";
import type { DeskFile, Source } from "../data/source";
import { docBlocks, type DocRules } from "../markdown";
import { kindLabel, previewOf, sizeLabel } from "../model/desk";
import { blockFence } from "../report/blocks";
import { useApp } from "../ui/parts";
import { SEP, W } from "../words";
import { AudioPreview, ContentError, fetchContent, PreviewStatus, useAddress, VideoPreview, type Content } from "./desk-media";
import { OfficePreview } from "./desk-office";
import { PdfPages } from "./desk-pdf";
import { Header } from "./details";

type FileProps = { path: string; read: (source: Source) => Promise<DeskFile> } & (
  | { repo: string; run?: never }
  | { repo?: never; run?: string }
);

export function DeskFileScreen(props: FileProps) {
  const [revision, setRevision] = useState(0);
  const reload = () => setRevision((n) => n + 1);
  return <FileView key={JSON.stringify([props.repo, props.run, props.path, revision])} {...props} reload={reload} />;
}

function FileView({ path, read, reload }: FileProps & { reload: () => void }) {
  const { store } = useApp(), [file, setFile] = useState<DeskFile | null>(null);
  useEffect(() => {
    let live = true;
    void read(store.source).then((result) => {
      if (!live) return;
      if (!result.ok && (result.status === 401 || result.status === 403)) store.credentialRefused();
      setFile(result);
    });
    return () => { live = false; };
  }, [store]);
  const name = path.slice(path.lastIndexOf("/") + 1);
  return (
    <article class="detail desk-file" data-testid="screen-file">
      <Header title={name} line={file?.ok ? [sizeLabel(file.size), kindLabel(name)].filter(Boolean).join(SEP) : null} />
      <FilePreview file={file} name={name} reload={reload} />
    </article>
  );
}

function ReadError({ status, reload }: { status: number | "no-url"; reload: () => void }) {
  const message = status === "no-url" ? W.missingFileUrl : status === 404 || status === 410 ? W.notFound : W.readFailed();
  return <p class="empty">{message} <button type="button" class="text-button" onClick={reload}>{W.retry}</button></p>;
}

function FilePreview({ file, name, reload }: { file: DeskFile | null; name: string; reload: () => void }) {
  if (!file) return <PreviewStatus state="loading" />;
  if (!file.ok) return <ReadError status={file.status} reload={reload} />;
  const preview = previewOf(name);
  if (!preview) return <p class="empty">{W.unsupportedPreview}</p>;
  const content = file.kind === "bytes" ? file.blob : file.url;
  if (!content) return <ReadError status="no-url" reload={reload} />;
  if (preview === "text" || preview === "markdown") return <TextPreview content={content} markdown={preview === "markdown"} reload={reload} />;
  if (preview === "image") return <ImagePreview name={name} content={content} />;
  if (preview === "pdf") return <PdfPages content={content} />;
  if (preview === "audio") return <AudioPreview content={content} />;
  if (preview === "video") return <VideoPreview content={content} />;
  return <OfficePreview kind={preview} content={content} />;
}

const RULES: DocRules = { fence: blockFence((l) => docBlocks(l, RULES)), image: (i, k) => <span key={k}>{i.alt}</span>, gallery: (imgs, k) => <span key={k}>{imgs}</span> };

function TextPreview({ content, markdown, reload }: { content: Content; markdown: boolean; reload: () => void }) {
  const [read, setRead] = useState<{ text: string } | { status: number } | null>(null);
  useEffect(() => {
    let live = true;
    void fetchContent(content).then((r) => r.text()).then(
      (text) => live && setRead({ text }),
      (error: unknown) => live && setRead({ status: error instanceof ContentError ? error.status : 0 }),
    );
    return () => { live = false; };
  }, [content]);
  if (!read) return <PreviewStatus state="loading" />;
  if ("status" in read) return <ReadError status={read.status} reload={reload} />;
  return markdown ? <div class="md report-body">{docBlocks(read.text, RULES)}</div> : <pre class="desk-text">{read.text}</pre>;
}

function ImagePreview({ name, content }: { name: string; content: Content }) {
  const url = useAddress(content), [failed, setFailed] = useState(false);
  return failed ? <PreviewStatus state="failed" /> : url ? <img class="desk-image" alt={name} src={url} onError={() => setFailed(true)} /> : null;
}
