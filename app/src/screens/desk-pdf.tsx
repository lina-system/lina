import type { PDFDocumentLoadingTask } from "pdfjs-dist";
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import { useEffect, useRef, useState } from "preact/hooks";
import { W } from "../words";

/**
 * Every page of a PDF, drawn to the width it stands in (lina-app#79). pdf.js draws it because Chromium on Android shows
 * no PDF in a frame; it is loaded when a PDF is first opened.
 */
export function PdfPages({ content }: { content: Blob | string }) {
  const pages = useRef<HTMLDivElement>(null);
  const [state, setState] = useState<"loading" | "drawn" | "failed">("loading");
  useEffect(() => {
    const holder = pages.current!;
    let live = true;
    let task: PDFDocumentLoadingTask | null = null;
    const draw = async () => {
      const pdfjs = await import("pdfjs-dist");
      pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;
      const source = typeof content === "string" ? { url: content } : { data: new Uint8Array(await content.arrayBuffer()) };
      if (!live) return;
      task = pdfjs.getDocument(source);
      const pdf = await task.promise;
      for (let number = 1; live && number <= pdf.numPages; number += 1) {
        const page = await pdf.getPage(number);
        const scale = (holder.clientWidth * window.devicePixelRatio) / page.getViewport({ scale: 1 }).width;
        const viewport = page.getViewport({ scale });
        const canvas = document.createElement("canvas");
        canvas.width = Math.floor(viewport.width);
        canvas.height = Math.floor(viewport.height);
        await page.render({ canvas, viewport }).promise;
        if (live) holder.append(canvas);
      }
    };
    void draw().then(
      () => live && setState("drawn"),
      () => live && setState("failed"),
    );
    return () => {
      live = false;
      void task?.destroy();
      holder.replaceChildren();
    };
  }, [content]);
  return (
    <>
      <div class="desk-pdf" ref={pages} />
      {state === "loading" ? <p class="empty">{W.loading}</p> : null}
      {state === "failed" ? <p class="empty">{W.readFailed()}</p> : null}
    </>
  );
}
