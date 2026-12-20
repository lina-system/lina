import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import { useEffect, useRef, useState } from "preact/hooks";
import { useTheme } from "../theme";
import { download, PreviewStatus, readFailure, type Content, type PreviewState } from "./desk-media";

const CHUNK = 256 * 1024;

async function pdfSource(content: Content, size: number, signal: AbortSignal, fail: (error: unknown) => void) {
  if (typeof content !== "string") return { data: new Uint8Array(await content.arrayBuffer()) };
  const part = (begin: number, end: number) => download(content, { signal, headers: { Range: `bytes=${begin}-${end - 1}` } });
  const first = await part(0, CHUNK), data = new Uint8Array(await first.arrayBuffer());
  if (first.status !== 206 || data.length === size) return { data };
  if (data.length !== CHUNK) throw new Error("Incomplete PDF range");
  const { PDFDataRangeTransport } = await import("pdfjs-dist");
  const range = new PDFDataRangeTransport(size, data, true);
  const read = async (begin: number, end: number) => {
    const response = await part(begin, end);
    if (response.status !== 206) throw new Error("Expected a PDF range");
    const chunk = new Uint8Array(await response.arrayBuffer());
    if (chunk.length !== end - begin) throw new Error("Incomplete PDF range");
    if (!signal.aborted) range.onDataRange(begin, chunk);
  };
  range.requestDataRange = (begin, end) => { void read(begin, end).catch(fail); };
  return { range, rangeChunkSize: CHUNK, disableStream: true, disableAutoFetch: true };
}

export function PdfPages({ content, size }: { content: Content; size: number }) {
  const theme = useTheme();
  const pages = useRef<HTMLDivElement>(null), [state, setState] = useState<PreviewState>("loading");
  useEffect(() => {
    const holder = pages.current!, controller = new AbortController(), { signal } = controller;
    let dispose: (() => void) | undefined;
    const stop = () => {
      controller.abort();
      dispose?.();
      dispose = undefined;
      holder.replaceChildren();
    };
    const fail = (error: unknown) => {
      if (signal.aborted) return;
      stop();
      setState(readFailure(error));
    };
    const draw = async () => {
      const [pdfjs, input] = await Promise.all([import("pdfjs-dist"), pdfSource(content, size, signal, fail)]);
      pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;
      if (signal.aborted) return;
      const worker = input.range ? new pdfjs.PDFWorker() : undefined;
      const task = pdfjs.getDocument({ ...input, worker, disableWorkerRendering: !!worker });
      let opened = false;
      dispose = () => {
        if (worker && !opened) worker.destroy();
        else void task.destroy().finally(() => worker?.destroy());
      };
      const pdf = await task.promise;
      opened = true;
      for (let n = 1; !signal.aborted && n <= pdf.numPages; n += 1) {
        const page = await pdf.getPage(n), viewport = page.getViewport({ scale: (holder.clientWidth * window.devicePixelRatio) / page.getViewport({ scale: 1 }).width });
        const canvas = document.createElement("canvas");
        canvas.width = Math.floor(viewport.width); canvas.height = Math.floor(viewport.height);
        await page.render({ canvas, viewport }).promise;
        if (!signal.aborted) holder.append(canvas);
      }
    };
    void draw().then(() => !signal.aborted && setState("drawn"), fail);
    return stop;
  }, [content, size]);
  return <><div class="desk-pdf" data-paper={theme} ref={pages} /><PreviewStatus state={state} /></>;
}
