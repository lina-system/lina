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

/** Draws an office file into the holder; what it returns undoes the drawing. Each library is loaded when its kind is first opened. */
const RENDER: Readonly<Record<Office, (bytes: ArrayBuffer, holder: HTMLElement) => Promise<(() => void) | void>>> = {
  async document(bytes, holder) {
    const { renderAsync } = await import("docx-preview");
    await renderAsync(bytes, holder, undefined, { inWrapper: false, ignoreWidth: true, ignoreHeight: true });
  },
  async sheet(bytes, holder) {
    const { read, utils } = await import("xlsx");
    const book = read(bytes, { type: "array" });
    for (const name of book.SheetNames) {
      const title = document.createElement("h3");
      title.textContent = name;
      const table = document.createElement("div");
      table.innerHTML = utils.sheet_to_html(book.Sheets[name], { header: "", footer: "" });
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

/** A document, spreadsheet or slide deck (lina-app#392), shown read-only in the page. */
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
