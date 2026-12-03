import { useEffect, useState } from "preact/hooks";
import type { DeskFile } from "../data/source";
import { docBlocks, type DocRules } from "../markdown";
import { kindLabel, previewOf, sizeLabel, type Preview } from "../model/desk";
import { blockFence } from "../report/blocks";
import { useApp } from "../ui/parts";
import { SEP, W } from "../words";
import { PdfPages } from "./desk-pdf";
import { Header } from "./details";

/** A file's contents: its own bytes, or the address a large file is read from. */
type Content = Blob | string;

/** One Desk file shown in place (lina-app#79): its name, size and kind, then its preview when its kind has one. */
export function DeskFileScreen({ repo, path }: { repo: string; path: string }) {
  const { store } = useApp();
  const [file, setFile] = useState<DeskFile | null>(null);
  useEffect(() => {
    let live = true;
    void store.source.deskFile(repo, path).then((answer) => live && setFile(answer));
    return () => {
      live = false;
    };
  }, [store, repo, path]);
  const name = path.slice(path.lastIndexOf("/") + 1);
  const preview = previewOf(name);
  const content = file?.ok ? (file.kind === "bytes" ? file.blob : file.url) : null;
  return (
    <article class="detail desk-file" data-testid="screen-file">
      <Header title={name} line={file?.ok ? [sizeLabel(file.size), kindLabel(name)].filter(Boolean).join(SEP) : null} />
      {!file ? <p class="empty">{W.loading}</p> : null}
      {file && !file.ok ? <p class="empty">{W.readFailed()}</p> : null}
      {preview && content !== null ? <Contents preview={preview} name={name} content={content} /> : null}
    </article>
  );
}

function Contents({ preview, name, content }: { preview: Preview; name: string; content: Content }) {
  const views = {
    text: () => <TextPreview content={content} />,
    markdown: () => <TextPreview content={content} markdown />,
    image: () => <ImagePreview name={name} content={content} />,
    pdf: () => <PdfPages content={content} />,
  };
  return views[preview]();
}

/** A document's images are not read from the Desk: each stands as its alt text. */
const RULES: DocRules = {
  fence: blockFence((lines) => docBlocks(lines, RULES)),
  image: (image, key) => <span key={key}>{image.alt}</span>,
  gallery: (images, key) => <span key={key}>{images}</span>,
};

async function textOf(content: Content): Promise<string> {
  if (typeof content !== "string") return content.text();
  const response = await fetch(content);
  if (!response.ok) throw new Error(String(response.status));
  return response.text();
}

function TextPreview({ content, markdown = false }: { content: Content; markdown?: boolean }) {
  const [read, setRead] = useState<{ readonly text: string | null } | null>(null);
  useEffect(() => {
    let live = true;
    void textOf(content).then(
      (text) => live && setRead({ text }),
      () => live && setRead({ text: null }),
    );
    return () => {
      live = false;
    };
  }, [content]);
  if (!read) return <p class="empty">{W.loading}</p>;
  if (read.text === null) return <p class="empty">{W.readFailed()}</p>;
  return markdown ? <div class="md report-body">{docBlocks(read.text, RULES)}</div> : <pre class="desk-text">{read.text}</pre>;
}

function ImagePreview({ name, content }: { name: string; content: Content }) {
  const [url, setUrl] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (typeof content === "string") {
      setUrl(content);
      return;
    }
    const made = URL.createObjectURL(content);
    setUrl(made);
    return () => URL.revokeObjectURL(made);
  }, [content]);
  if (failed) return <p class="empty">{W.readFailed()}</p>;
  return url ? <img class="desk-image" alt={name} src={url} onError={() => setFailed(true)} /> : null;
}
