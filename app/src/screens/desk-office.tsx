import { useEffect, useRef, useState } from "preact/hooks";
import type { Content } from "./desk-media";
import { W } from "../words";

export type Office = "document" | "sheet" | "slides";

async function bytesOf(content: Content): Promise<ArrayBuffer> {
  if (typeof content !== "string") return content.arrayBuffer();
  const response = await fetch(content);
  if (!response.ok) throw new Error(String(response.status));
  return response.arrayBuffer();
}

const PAGE = "section.docx { padding: 16px !important; margin-bottom: 12px; background: #fff; box-shadow: none; border: var(--line) solid var(--separator); }";

function keepSafeLinks(root: ParentNode) {
  for (const link of root.querySelectorAll("a[href]")) {
    if (/^(https?|mailto):/i.test(link.getAttribute("href")!.trim())) Object.assign(link, { target: "_blank", rel: "noopener noreferrer" });
    else link.removeAttribute("href");
  }
}

const RENDER: Readonly<Record<Office, (bytes: ArrayBuffer, holder: HTMLElement) => Promise<(() => void) | void>>> = {
  async document(bytes, holder) {
    const { renderAsync } = await import("docx-preview");
    const host = holder.appendChild(document.createElement("div"));
    const root = host.attachShadow({ mode: "open" });
    const look = root.appendChild(document.createElement("style"));
    look.textContent = PAGE;
    const page = root.appendChild(document.createElement("div"));

    await renderAsync(bytes, page, page, { inWrapper: false, ignoreWidth: true, ignoreHeight: true, renderAltChunks: false, ignoreFonts: true });
    keepSafeLinks(root);
  },
  async sheet(bytes, holder) {
    const { read, utils } = await import("xlsx");
    const book = read(bytes, { type: "array" });

    for (const name of book.SheetNames) {
      const title = document.createElement("h3");
      title.textContent = name;
      const table = document.createElement("table");
      for (const row of utils.sheet_to_json<unknown[]>(book.Sheets[name], { header: 1, raw: false, defval: "" })) {
        const line = table.insertRow();
        for (const cell of row) line.insertCell().textContent = String(cell);
      }
      holder.append(title, table);
    }
  },
  async slides(bytes, holder) {
    const { init } = await import("pptx-preview");
    const width = holder.clientWidth;
    const slides = init(holder, { width, height: Math.round((width * 9) / 16), mode: "list" });
    await slides.preview(bytes);
    return () => slides.destroy();
  },
};

export function OfficePreview({ kind, content }: { kind: Office; content: Content }) {
  const holder = useRef<HTMLDivElement>(null);
  const [state, setState] = useState<"loading" | "drawn" | "failed">("loading");
  useEffect(() => {
    const into = holder.current!;
    let live = true;
    let undo: (() => void) | void;
    setState("loading");
    void bytesOf(content)
      .then((bytes) => (live ? RENDER[kind](bytes, into) : undefined))
      .then(
        (done) => {
          undo = done;
          if (live) setState("drawn");
        },
        () => live && setState("failed"),
      );
    return () => {
      live = false;
      undo?.();
      into.replaceChildren();
    };
  }, [kind, content]);
  return (
    <>
      <div class={`desk-office desk-${kind}`} ref={holder} />
      {state === "loading" ? <p class="empty">{W.loading}</p> : null}
      {state === "failed" ? <p class="empty">{W.readFailed()}</p> : null}
    </>
  );
}
