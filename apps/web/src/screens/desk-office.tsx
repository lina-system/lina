import type { ECharts } from "echarts";
import { useEffect, useRef, useState } from "preact/hooks";
import { fetchContent, PreviewStatus, readFailure, type Content, type PreviewState } from "./desk-media";

export type Office = "document" | "sheet" | "csv" | "slides";
const PAGE = "section.docx { padding: 16px !important; margin-bottom: 12px; background: #fff; box-shadow: none; border: var(--line) solid var(--separator); }";

function keepSafeLinks(root: ParentNode) {
  for (const link of root.querySelectorAll("a[href]")) {
    if (/^(https?|mailto):/i.test(link.getAttribute("href")!.trim())) Object.assign(link, { target: "_blank", rel: "noopener noreferrer" });
    else link.removeAttribute("href");
  }
}

// The slide library closes every chart on the page whenever it draws any deck, so a chart in an open deck ignores that
// call until its own deck closes.
const keepChart = (chart: ECharts) => {
  const node = chart.getDom();
  if (node.isConnected && node.closest(".desk-slides")) chart.dispose = () => {};
  else if (node.classList.contains("chart-node")) queueMicrotask(() => { chart.dispose(); node.remove(); });
};

const RENDER: Readonly<Record<Office, (bytes: ArrayBuffer, holder: HTMLElement) => Promise<(() => void) | void>>> = {
  async document(bytes, holder) {
    const { renderAsync } = await import("docx-preview");
    const root = holder.appendChild(document.createElement("div")).attachShadow({ mode: "open" });
    root.appendChild(document.createElement("style")).textContent = PAGE;
    const page = root.appendChild(document.createElement("div"));
    await renderAsync(bytes, page, page, { inWrapper: false, ignoreWidth: true, ignoreHeight: true, renderAltChunks: false, ignoreFonts: true });
    keepSafeLinks(root);
  },
  csv: (bytes, holder) => renderSheets(bytes, holder, true),
  sheet: (bytes, holder) => renderSheets(bytes, holder, false),
  async slides(bytes, holder) {
    const [{ init }, { getInstanceByDom, registerPostInit }] = await Promise.all([import("pptx-preview"), import("echarts")]);
    registerPostInit(keepChart);
    const width = holder.clientWidth;
    const slides = init(holder, { width, height: Math.round((width * 9) / 16), mode: "list" });
    await slides.preview(bytes);
    return () => {
      for (const node of holder.querySelectorAll<HTMLElement>(".chart-node")) {
        const chart = getInstanceByDom(node);
        if (chart) { Reflect.deleteProperty(chart, "dispose"); chart.dispose(); }
        node.remove();
      }
      // Also ends charts that other closed decks left behind.
      slides.destroy();
    };
  },
};

async function renderSheets(bytes: ArrayBuffer, holder: HTMLElement, csv: boolean) {
  const { read, utils } = await import("xlsx");
  const book = csv ? read(new TextDecoder().decode(bytes), { type: "string", raw: true, FS: "," }) : read(bytes, { type: "array" });
  for (const name of book.SheetNames) {
    if (!csv) holder.appendChild(document.createElement("h3")).textContent = name;
    const table = document.createElement("table");
    for (const row of utils.sheet_to_json<unknown[]>(book.Sheets[name], { header: 1, raw: false, defval: "" })) {
      const line = table.insertRow();
      for (const cell of row) line.insertCell().textContent = String(cell);
    }
    holder.append(table);
  }
}

export function OfficePreview({ kind, content }: { kind: Office; content: Content }) {
  const holder = useRef<HTMLDivElement>(null), [state, setState] = useState<PreviewState>("loading");
  useEffect(() => {
    const into = holder.current!;
    let live = true, undo: (() => void) | void;
    setState("loading");
    void fetchContent(content, (r) => r.arrayBuffer()).then((b) => (live ? RENDER[kind](b, into) : undefined))
      .then((done) => { undo = done; if (live) setState("drawn"); }, (error: unknown) => live && setState(readFailure(error)));
    return () => { live = false; undo?.(); into.replaceChildren(); };
  }, [kind, content]);
  return <><div class={`desk-office desk-${kind}`} ref={holder} /><PreviewStatus state={state} /></>;
}
