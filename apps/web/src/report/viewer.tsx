import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { reportKey, type CoreReportSummary } from "../../../client/src/api/client";
import { readStorage, writeStorage } from "../../../client/src/data/storage";
import { href, plainClick } from "../router";
import type { SideItem } from "../side";
import { ago, dateClock } from "../../../client/src/time";
import { ChevronIcon, ReportIcon } from "../ui/icons";
import { AgentMark, agentName, Box, CloseButton, useApp, useDismiss, useOutgoingSeen, useResize } from "../ui/parts";
import { useLinkClick, useOpen } from "../ui/side-nav";
import { REPORT_WORD, SEP, VIEW_WORD, W } from "../../../client/src/words";
import { ReportBody } from "./body";
import { readingMinutes } from "./reading";
import { reportOfPage, type ReportReference } from "./reference";

export function reportLinkClick(event: MouseEvent, open: (item: SideItem) => void): void {
  if (!plainClick(event)) return;
  const target = event.target as Node | null;
  const anchor = (target instanceof Element ? target : target?.parentElement)?.closest("a[href]");
  const id = anchor ? reportOfPage(anchor.getAttribute("href") ?? "") : null;
  if (!id) return;
  event.preventDefault();
  open({ kind: "report", id });
}

const ReportRow = ({ title, agent, line }: { title: string; agent: string | undefined; line: string }) => (
  <>
    <ReportIcon />
    <span class="report-card-text"><span class="report-card-title">{title}</span><span class="report-card-line"><AgentMark id={agent} /><span class="one-line">{line}</span></span></span>
  </>
);

export function ReportCard({ id, reference, known, action }: { id: string; reference?: ReportReference; known?: CoreReportSummary; action?: string }) {
  const { model, store } = useApp(), open = useOpen();
  const card = useRef<HTMLAnchorElement>(null);
  useLayoutEffect(() => {
    if (known || !card.current) return;
    let live = true, unwatch: (() => void) | undefined;
    const observer = new IntersectionObserver((entries) => {
      if (!live) return;
      if (entries[entries.length - 1]?.isIntersecting) {
        unwatch ??= store.watchReportCard(id);
      } else {
        unwatch?.();
        unwatch = undefined;
      }
    });
    observer.observe(card.current);
    return () => {
      live = false;
      observer.disconnect();
      unwatch?.();
    };
  }, [store, id, Boolean(known)]);
  const report = known ?? store.get("report", id), title = report?.summary || report?.title || reference?.summary || REPORT_WORD.report;
  // Under a summary the line names the report as well; a card whose title is the report's name does not repeat it.
  const line = action || [report ? agentName(model, report.agent) : "", report?.summary ? report.title : ""].filter(Boolean).join(SEP);
  return (
    <a ref={card} class="report-card" href={href({ name: "report", id })} data-testid="report-card" data-report={id} onClick={(e) => { if (!plainClick(e)) return; e.preventDefault(); open({ kind: "report", id }); }}>
      <ReportRow title={title} agent={report?.agent} line={line} />
      <ChevronIcon />
    </a>
  );
}

export const DraftReportCard = ({ title, line, agent }: { title: string; line: string; agent: string | undefined }) => (
  <div class="report-card" data-testid="report-draft"><ReportRow title={title || REPORT_WORD.report} agent={agent} line={line} /></div>
);

export function CardReports({ id }: { id: string }) {
  const reports = useApp().store.get("reports", id)?.reports ?? [];
  return reports.length ? <Box title={REPORT_WORD.report} testid="card-reports"><div class="report-cards">{reports.map((r) => <ReportCard key={r.id} id={r.id} known={r} />)}</div></Box> : null;
}

type TextSize = "s" | "m" | "l";
const SIZE_KEY = "lina.report.size", WIDTH_KEY = "lina.report.width", MIN_WIDTH = 320, CHAT_ROOM = 360, CLOSE_SHARE = 0.25, SWITCH_PX = 28;
const savedSize = (): TextSize => { const v = readStorage(SIZE_KEY); return v === "s" || v === "l" ? v : "m"; };
const savedWidth = (): number => { const n = Number(readStorage(WIDTH_KEY)); return Number.isFinite(n) && n >= MIN_WIDTH ? n : innerWidth >= 1440 ? 380 : 340; };
export const useEscape = (close: (() => void) | undefined) =>
  useDismiss(Boolean(close), () => close?.(), { preventDefault: true, skip: () => Boolean(document.querySelector(".popover, [data-testid=report-lightbox]")) });

// A narrow table hides its header out of the flow, and what a chart or a diagram holds changes as it is drawn.
const BLOCKS = ".report-lead, .report-body :is(p, h2, h3, h4, li, tr, pre, summary, .report-figure, .chart, .report-diagram):not(thead *, .chart *, .report-diagram *)";
/** The block at the reading edge: its words, its order from the start and the end, how far its top is from the edge, and its height then. */
interface Place { readonly text: string | null; readonly at: number; readonly fromEnd: number; readonly gap: number; readonly height: number }
/** The same block in a report drawn or written anew: the one with its words, else the one in its order. */
function sameBlock(blocks: readonly Element[], { text, at, fromEnd }: Place): number {
  const has = (i: number) => blocks[i]?.textContent === text;
  if (has(at)) return at;
  if (has(blocks.length - fromEnd)) return blocks.length - fromEnd;
  const nearest = blocks.reduce((near, _, i) => (has(i) && (near < 0 || Math.abs(i - at) < Math.abs(near - at)) ? i : near), -1);
  return nearest < 0 ? at : nearest;
}
// Crossing 900 px draws the report anew in the other shell, in the same pass that removes this one.
let left: { readonly key: string; readonly place: Place | null } | null = null;

function useReadingPlace(report: { current: HTMLElement | null }, key: string, drawn: boolean, revision: string): void {
  const place = useRef<Place | null>(null), put = useRef(-1), seen = useRef(-1), size = useRef(""), shown = useRef(revision);
  // The bar's height belongs to the blocks' places: a new width changes both.
  const laid = useRef<{ readonly bar: number; readonly blocks: readonly { readonly block: Element; readonly top: number; readonly height: number }[] }>({ bar: 0, blocks: [] });
  const sizeNow = () => `${report.current!.offsetWidth}x${report.current!.offsetHeight}`;
  const read = () => {
    const el = report.current!;
    let scroller = el.parentElement!;
    while (scroller.parentElement && !/auto|scroll/.test(getComputedStyle(scroller).overflowY)) scroller = scroller.parentElement;
    const bar = el.querySelector(".report-bar, .report-tools")!.getBoundingClientRect();
    return { scroller, blocks: [...el.querySelectorAll(BLOCKS)], bar, top: el.getBoundingClientRect().top };
  };
  // Kept from the report's own top, so neither a scroll nor a notice that moves the whole pane changes them.
  const measure = (blocks: readonly Element[], bar: number) => {
    const from = report.current!.getBoundingClientRect().top;
    size.current = sizeNow();
    laid.current = { bar, blocks: blocks.map((block) => { const box = block.getBoundingClientRect(); return { block, top: box.top - from, height: box.height }; }) };
  };
  const note = () => {
    const { scroller, blocks, bar, top: from } = read(), own = scroller.scrollTop === put.current;
    put.current = -1;
    seen.current = scroller.scrollTop;
    if (own) return;
    // The width can change, or an image can be drawn, between a scroll and its event. The person scrolled in the layout before it, so the place is read there, and `hold` then finds it in the new one.
    if (!size.current || sizeNow() === size.current) measure(blocks, bar.height);
    const { bar: barHeight, blocks: were } = laid.current, line = bar.top + barHeight - from, at = were.findIndex(({ top, height }) => top + height > line + 1), found = were[at];
    place.current = found ? { text: found.block.textContent, at, fromEnd: were.length - at, gap: found.top - line, height: found.height } : null;
  };
  const renew = () => { size.current = ""; note(); };
  const hold = () => {
    if (!place.current) return renew();
    const { scroller, blocks, bar } = read(), { gap, height } = place.current, box = blocks[sameBlock(blocks, place.current)]?.getBoundingClientRect();
    if (!box) return renew();
    scroller.scrollTop += box.top - bar.bottom - (gap < 0 ? (gap * box.height) / height : gap);
    put.current = seen.current = scroller.scrollTop;
    measure(blocks, bar.height);
  };
  // Read while the last version is still drawn: a scroll whose event comes after the new one would be placed in the wrong text.
  if (shown.current !== revision) {
    shown.current = revision;
    if (drawn && report.current) note();
  }
  useLayoutEffect(() => {
    if (!drawn) return;
    place.current = left?.key === key ? left.place : null;
    put.current = -1;
    size.current = "";
    // The shell puts back its own scroll after this effect, so the place is taken again once it has.
    if (place.current) queueMicrotask(() => { if (report.current) hold(); });
    const moved = () => {
      const { scroller } = read();
      // A report that got shorter pulls the page up to its new end, which `hold` is about to correct. Any other scroll is the person's.
      if (sizeNow() !== size.current && scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 1) return;
      note();
    };
    const scrolled = (event: Event) => { if ((event.target as Node).contains(report.current)) moved(); };
    // What is drawn late is settled at once: a scroll before it was made in the layout before it, and one after it in the new one.
    const drew = () => {
      if (!report.current || sizeNow() === size.current) return;
      if (read().scroller.scrollTop !== seen.current) moved();
      hold();
    };
    const el = report.current!, added = new MutationObserver(drew);
    added.observe(el, { childList: true, subtree: true });
    // An image gets its height when it loads, which changes no element.
    el.addEventListener("load", drew, true);
    document.addEventListener("scroll", scrolled, true);
    return () => {
      added.disconnect();
      el.removeEventListener("load", drew, true);
      document.removeEventListener("scroll", scrolled, true);
      left = { key, place: place.current };
      queueMicrotask(() => { left = null; });
    };
  }, [key, drawn]);
  useResize(() => (drawn ? report.current : null), hold, [key, drawn, revision]);
}

/**
 * A report, read. `head` is its own bar with the title and the close button; a frame that names the report in a bar of
 * its own (the chat's side panel, the phone sheet) turns it off.
 */
export function ReportView({ id, version, onClose, onEscape, head = true }: { id: string; version?: number; onClose?: () => void; onEscape?: () => void; head?: boolean }) {
  const { model, store, now } = useApp(), open = useOpen(), linkClick = useLinkClick();
  const key = reportKey(id, version), report = store.denied ? undefined : store.get("report", key), status = store.status("report", key);
  const [size, setSize] = useState<TextSize>(savedSize), [seen, setSeen] = useState<number | null>(null);
  const article = useRef<HTMLElement>(null), versionBar = useRef<HTMLDivElement>(null);
  useEscape(onEscape ?? onClose);
  useOutgoingSeen("report", report ? id : null);
  useLayoutEffect(() => {
    const box = versionBar.current;
    if (!box) return;
    let moved = false, put = -1, size = "", live = true;
    const sizeNow = () => `${box.clientWidth}x${box.scrollWidth}`;
    const center = () => {
      if (!live || moved) return;
      const shown = box.querySelector<HTMLElement>("[aria-pressed=true]");
      if (!shown) return;
      box.scrollLeft = shown.offsetLeft - (box.clientWidth - shown.offsetWidth) / 2;
      put = box.scrollLeft;
      size = sizeNow();
    };
    const scrolled = () => {
      if (Math.abs(box.scrollLeft - put) <= 1) return;
      // Narrower text pulls the bar back to its new end, which `center` corrects. Any other scroll is the person's.
      if (sizeNow() !== size && box.scrollLeft + box.clientWidth >= box.scrollWidth - 1) return;
      moved = true;
    };
    center();
    box.addEventListener("scroll", scrolled);
    const observer = typeof ResizeObserver === "function" ? new ResizeObserver(center) : null;
    if (observer) {
      observer.observe(box);
      for (const child of box.children) observer.observe(child);
    }
    const fonts = document.fonts;
    fonts?.addEventListener?.("loadingdone", center);
    void fonts?.ready?.then(center);
    return () => {
      live = false;
      box.removeEventListener("scroll", scrolled);
      observer?.disconnect();
      fonts?.removeEventListener?.("loadingdone", center);
    };
  }, [id, report?.shownVersion, report?.versions.length]);
  useReadingPlace(article, key, Boolean(report), `${report?.shownVersion}:${report?.updatedAt}`);
  useEffect(() => { if (report && seen === null && version === undefined) setSeen(report.version); }, [report?.version]);
  const choose = (next: TextSize) => { setSize(next); writeStorage(SIZE_KEY, next); };
  const bar = (title: string, tools: ComponentChildren) => head ? <header class="report-bar"><h1 class="report-title">{title}</h1>{tools}{onClose ? <CloseButton onClose={onClose} testid="report-close" /> : null}</header> : tools;
  if (!report) {
    const failed = !store.denied && status === "failed";
    const line = store.denied ? VIEW_WORD.noAccess : status === "missing" ? REPORT_WORD.missing : failed ? (store.offline ? W.offline : REPORT_WORD.failed) : W.loading;
    return <article class="report" data-testid="report">{bar(REPORT_WORD.report, null)}<p class="empty" data-testid="report-state">{line}{failed ? <button type="button" class="text-button" onClick={() => void store.readFailed()}>{W.retry}</button> : null}</p></article>;
  }
  const updated = version === undefined && seen !== null && report.version > seen;
  const shownAt = report.versions.find((e) => e.version === report.shownVersion)?.at ?? report.updatedAt;
  const item = report.item_id ? (store.get("item", report.item_id)?.title ?? model.items.get(report.item_id)?.title ?? null) : null;
  const versions = [...report.versions].sort((a, b) => a.version - b.version);
  return (
    <article ref={article} class="report" data-size={size} data-testid="report" data-version={report.shownVersion}>
      {bar(report.title, <div class="report-tools">
        <div class="report-sizes" role="radiogroup" aria-label={REPORT_WORD.textSize}>
          {(["s", "m", "l"] as const).map((each) => <button key={each} type="button" role="radio" aria-checked={size === each} class="report-tool" data-size={each} onClick={() => choose(each)}>{REPORT_WORD.sizes[each]}</button>)}
        </div>
        <div class="report-versions" ref={versionBar} role="group" aria-label={REPORT_WORD.history} data-testid="report-versions">
          {versions.map((each) => (
            <button key={each.version} type="button" class="report-tool" aria-pressed={each.version === report.shownVersion} title={[dateClock(each.at), each.summary].filter(Boolean).join(SEP)} onClick={() => open({ kind: "report", id, ...(each.version === report.version ? {} : { version: each.version }) })}>
              {each.version === report.version ? REPORT_WORD.currentVersion(each.version) : REPORT_WORD.version(each.version)}
            </button>
          ))}
        </div>
      </div>)}
      <header class="report-head">
        {report.item_id ? <a class="report-goal" onClick={linkClick} href={href({ name: model.items.get(report.item_id)?.kind === "goal" ? "goal" : "item", id: report.item_id })} data-testid="report-goal">{[REPORT_WORD.goal, item ?? report.item_id].join(SEP)}</a> : null}
        {report.summary ? <p class="report-lead" data-testid="report-lead">{report.summary}</p> : null}
        <p class="report-meta">
          <AgentMark id={report.agent} /><span class="report-agent">{agentName(model, report.agent)}</span>{SEP}<time dateTime={new Date(shownAt * 1000).toISOString()} title={dateClock(shownAt)} data-testid="report-time">{`${REPORT_WORD.updated} ${ago(Math.max(0, now - shownAt))}`}</time>{SEP}
          <span>{REPORT_WORD.version(report.shownVersion)}</span>{SEP}<span data-testid="report-reading">{REPORT_WORD.readingTime(readingMinutes(report.body))}</span>
          {updated ? <button type="button" class="report-updated" data-testid="report-updated" onClick={() => setSeen(report.version)}>{REPORT_WORD.updatedNow}</button> : null}
        </p>
      </header>
      {version !== undefined ? <p class="report-older" data-testid="report-older">{REPORT_WORD.olderShown(report.shownVersion)}<button type="button" class="text-button" onClick={() => open({ kind: "report", id })}>{REPORT_WORD.newest}</button></p> : null}
      <ReportBody key={key} reportId={id} body={report.body} revision={`${report.shownVersion}:${report.updatedAt}:${store.reportChanges(id)}`} loadImage={(position, signal) => store.source.reportImage(id, position, report.shownVersion, signal)} />
    </article>
  );
}

export function useInspectorWidth(panes: { current: HTMLElement | null }, open: boolean): { width: number; fits: boolean; handle: ComponentChildren } {
  const [width, setWidth] = useState(savedWidth), [measured, setMeasured] = useState({ open, room: 0 }), dragging = useRef(false);
  useResize(() => panes.current?.parentElement, () => { const room = panes.current?.parentElement?.getBoundingClientRect().width; if (room !== undefined && (room !== measured.room || open !== measured.open)) setMeasured({ open, room }); }, [open]);
  // Opening a panel can fold the goal list, so the room measured before it says nothing about the room beside it.
  const room = measured.open === open ? measured.room : 0;
  const widest = () => {
    const chat = panes.current?.firstElementChild;
    if (!room || !chat) return Infinity;
    const line = getComputedStyle(chat);
    return Math.floor(room - CHAT_ROOM - (parseFloat(line.borderLeftWidth) || 0) - (parseFloat(line.borderRightWidth) || 0));
  };
  const max = widest(), clamp = (v: number) => Math.max(MIN_WIDTH, Math.min(Math.round(v), max)), shown = clamp(width);
  const keep = (v: number) => { const next = clamp(v); setWidth(next); writeStorage(WIDTH_KEY, String(next)); };
  const handle = <div class="side-resize" role="separator" aria-orientation="vertical" aria-label={W.resize} aria-valuenow={shown} aria-valuemin={MIN_WIDTH} aria-valuemax={Number.isFinite(max) ? max : undefined} tabIndex={0} data-testid="side-resize"
    onPointerDown={(e) => { dragging.current = true; (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId); e.preventDefault(); }}
    onPointerMove={(e) => { if (dragging.current && panes.current) keep(panes.current.getBoundingClientRect().right - e.clientX); }}
    onPointerUp={() => { dragging.current = false; }} onPointerCancel={() => { dragging.current = false; }}
    onKeyDown={(e) => { if (e.key === "ArrowLeft" || e.key === "ArrowRight") { e.preventDefault(); keep(shown + (e.key === "ArrowLeft" ? 32 : -32)); } }} />;
  return { width: shown, fits: max >= MIN_WIDTH, handle };
}

export function useSheetDrag(onClose: () => void, key: string): { height: "half" | "full"; offset: number; toggle: () => void; bar: Record<string, unknown> } {
  const [kept, setKept] = useState<{ key: string; height: "half" | "full" }>({ key, height: "half" }), height = kept.key === key ? kept.height : "half";
  const setHeight = (next: "half" | "full") => setKept({ key, height: next });
  useEffect(() => { if (!key && kept.key) setKept({ key: "", height: "half" }); }, [key]);
  const [offset, setOffset] = useState(0), start = useRef<{ y: number; size: number } | null>(null), reset = () => { start.current = null; setOffset(0); };
  const toggle = () => setHeight(height === "full" ? "half" : "full");
  return {
    height, offset, toggle,
    bar: {
      onPointerDown: (e: PointerEvent) => { if ((e.target as Element).closest("button")) return; start.current = { y: e.clientY, size: (e.currentTarget as HTMLElement).parentElement?.getBoundingClientRect().height ?? window.innerHeight }; (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId); },
      onPointerMove: (e: PointerEvent) => { if (start.current) setOffset(e.clientY - start.current.y); },
      onPointerUp: (e: PointerEvent) => { const from = start.current; reset(); if (!from) return; const moved = e.clientY - from.y; if (moved < -SWITCH_PX) setHeight("full"); else if (height === "full" && moved > SWITCH_PX) setHeight("half"); else if (height === "half" && moved > from.size * CLOSE_SHARE) onClose(); },
      onPointerCancel: reset, onDblClick: toggle,
    },
  };
}
