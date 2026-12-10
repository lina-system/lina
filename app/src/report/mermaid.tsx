import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { useMedia, useResize } from "../ui/parts";
import { REPORT_WORD } from "../words";
import { BrokenBlock } from "./broken";

type Mermaid = (typeof import("mermaid"))["default"];
let library: Promise<Mermaid> | null = null;
const mermaid = () => (library ??= import("mermaid").then((m) => m.default));

function token(name: string, fallback: string): string {
  if (typeof document === "undefined") return fallback;
  const probe = document.createElement("span");
  probe.style.color = `var(${name}, ${fallback})`;
  document.body.append(probe);
  const color = getComputedStyle(probe).color || fallback;
  probe.remove();
  return color;
}

const dark = () => typeof window.matchMedia === "function" && window.matchMedia("(prefers-color-scheme: dark)").matches;

export function themeVariables(): Record<string, string | boolean> {
  const label = token("--label", "#000"), bg = token("--bg", "#fff"), fill = token("--bg-2", "#f2f2f7");
  const line = token("--label-2", "#666"), accent = token("--accent", "#007aff");
  const font = getComputedStyle(document.documentElement).getPropertyValue("--font").trim() || "sans-serif";
  return {
    darkMode: dark(), background: bg, fontFamily: font, fontSize: "14px",
    primaryColor: fill, primaryTextColor: label, primaryBorderColor: accent,
    secondaryColor: bg, secondaryTextColor: label, secondaryBorderColor: line,
    tertiaryColor: bg, tertiaryTextColor: label, tertiaryBorderColor: line,
    lineColor: line, textColor: label, mainBkg: fill, nodeBorder: accent,
    clusterBkg: bg, clusterBorder: line, edgeLabelBackground: bg,
    noteBkgColor: fill, noteTextColor: label, noteBorderColor: line,
    actorBkg: fill, actorBorder: accent, actorTextColor: label, signalColor: label, signalTextColor: label,
  };
}

let drawn = 0;
type Drawing = { readonly svg: string; readonly width: number } | { readonly error: string } | null;

export function oneLine(error: unknown): string {
  const text = error instanceof Error ? error.message : String(error);
  return (text.split("\n").find((e) => e.trim()) ?? text).trim().slice(0, 160);
}

export function MermaidBlock({ source }: { source: string }) {
  const [drawing, setDrawing] = useState<Drawing>(null), scheme = useMedia("(prefers-color-scheme: dark)");
  useEffect(() => {
    let live = true;
    const id = `report-mermaid-${(drawn += 1)}`;
    void (async () => {
      try {
        const lib = await mermaid();
        lib.initialize({ startOnLoad: false, securityLevel: "strict", theme: "base", themeVariables: themeVariables(), flowchart: { htmlLabels: false } });
        const { svg } = await lib.render(id, source);
        const width = Number(/viewBox="[\d.-]+ [\d.-]+ ([\d.]+)/.exec(svg)?.[1] ?? 0);
        if (live) setDrawing({ svg, width });
      } catch (error) {
        document.getElementById(`d${id}`)?.remove();
        if (live) setDrawing({ error: oneLine(error) });
      }
    })();
    return () => { live = false; };
  }, [source, scheme]);
  if (drawing && "error" in drawing) return <BrokenBlock kind={REPORT_WORD.diagram} error={drawing.error} source={source} />;
  return (
    <figure class="report-diagram" aria-busy={drawing ? undefined : "true"}>
      {drawing ? <Zoomable svg={drawing.svg} width={drawing.width} /> : <p class="report-diagram-wait">{REPORT_WORD.drawing}</p>}
    </figure>
  );
}

const ZOOMS = [0.5, 0.75, 1, 1.5, 2, 3], DIAGRAM_PADDING = 24, FIRST_ZOOM_MIN = 0.75;

function Zoomable({ svg, width }: { svg: string; width: number }) {
  const box = useRef<HTMLDivElement>(null), [room, setRoom] = useState(0), [zoom, setZoom] = useState<number | "fit" | null>(null);
  useResize(() => box.current, () => { if (box.current) setRoom(Math.max(0, box.current.clientWidth - DIAGRAM_PADDING)); });
  const fit = width > 0 && room > 0 ? Math.min(1, room / width) : 1;
  useLayoutEffect(() => { if (room > 0) setZoom((c) => c ?? Math.max(fit, Math.min(1, FIRST_ZOOM_MIN))); }, [room > 0]);
  const scale = zoom === "fit" ? fit : (zoom ?? fit), steps = [...new Set([...ZOOMS, fit])].sort((a, b) => a - b);
  const lower = [...steps].reverse().find((e) => e < scale - 0.005), higher = steps.find((e) => e > scale + 0.005);
  const drag = useRef<{ x: number; y: number; left: number; top: number } | null>(null);
  const end = () => { drag.current = null; };
  return (
    <>
      <div class="report-diagram-tools">
        <button type="button" class="text-button" onClick={() => lower !== undefined && setZoom(lower)} aria-label={REPORT_WORD.zoomOut} disabled={lower === undefined}>−</button>
        <button type="button" class="text-button" onClick={() => setZoom("fit")}>{REPORT_WORD.zoomFit}</button>
        <button type="button" class="text-button" onClick={() => higher !== undefined && setZoom(higher)} aria-label={REPORT_WORD.zoomIn} disabled={higher === undefined}>+</button>
        <span class="report-diagram-zoom" data-testid="diagram-zoom">{Math.round(scale * 100)}%</span>
      </div>
      <div
        class="report-diagram-box" ref={box} tabIndex={0}
        onPointerDown={(e) => { if (e.pointerType === "mouse" && box.current) { drag.current = { x: e.clientX, y: e.clientY, left: box.current.scrollLeft, top: box.current.scrollTop }; box.current.setPointerCapture?.(e.pointerId); } }}
        onPointerMove={(e) => { if (drag.current && box.current) { box.current.scrollLeft = drag.current.left - (e.clientX - drag.current.x); box.current.scrollTop = drag.current.top - (e.clientY - drag.current.y); } }}
        onPointerUp={end} onPointerCancel={end}
      >
        <div class="report-diagram-svg" style={width ? { width: `${Math.round(width * scale)}px` } : undefined} dangerouslySetInnerHTML={{ __html: svg }} />
      </div>
    </>
  );
}
