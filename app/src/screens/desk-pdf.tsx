import type { PDFDocumentLoadingTask } from "pdfjs-dist";
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import { useEffect, useRef, useState } from "preact/hooks";
import { PreviewStatus, readFailure, type PreviewState } from "./desk-media";

export function PdfPages({ content }: { content: Blob | string }) {
  const pages = useRef<HTMLDivElement>(null), [state, setState] = useState<PreviewState>("loading");
  useEffect(() => {
    const holder = pages.current!;
    let live = true, task: PDFDocumentLoadingTask | null = null;
    const draw = async () => {
      const pdfjs = await import("pdfjs-dist");
      pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;
      const source = typeof content === "string" ? { url: content } : { data: new Uint8Array(await content.arrayBuffer()) };
      if (!live) return;
      task = pdfjs.getDocument(source);
      const pdf = await task.promise;
      for (let n = 1; live && n <= pdf.numPages; n += 1) {
        const page = await pdf.getPage(n), viewport = page.getViewport({ scale: (holder.clientWidth * window.devicePixelRatio) / page.getViewport({ scale: 1 }).width });
        const canvas = document.createElement("canvas");
        canvas.width = Math.floor(viewport.width); canvas.height = Math.floor(viewport.height);
        await page.render({ canvas, viewport }).promise;
        if (live) holder.append(canvas);
      }
    };
    void draw().then(() => live && setState("drawn"), (error: unknown) => live && setState(readFailure(error)));
    return () => { live = false; void task?.destroy(); holder.replaceChildren(); };
  }, [content]);
  return <><div class="desk-pdf" ref={pages} /><PreviewStatus state={state} /></>;
}
