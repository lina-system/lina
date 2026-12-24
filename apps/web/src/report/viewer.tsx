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
  useEffect(() => { if (!known) store.ensure([["report", id]]); }, [id, Boolean(known)]);
  const report = store.get("report", id) ?? known, title = report?.summary || report?.title || reference?.summary || REPORT_WORD.report;
  // Under a summary the line names the report as well; a card whose title is the report's name does not repeat it.
  const line = action || [report ? agentName(model, report.agent) : "", report?.summary ? report.title : ""].filter(Boolean).join(SEP);
  return (
    <a class="report-card" href={href({ name: "report", id })} data-testid="report-card" data-report={id} onClick={(e) => { if (!plainClick(e)) return; e.preventDefault(); open({ kind: "report", id }); }}>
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

/**
 * A report, read. `head` is its own bar with the title and the close button; a frame that names the report in a bar of
 * its own (the chat's side panel, the phone sheet) turns it off.
 */
export function ReportView({ id, version, onClose, onEscape, head = true }: { id: string; version?: number; onClose?: () => void; onEscape?: () => void; head?: boolean }) {
  const { model, store, now } = useApp(), open = useOpen(), linkClick = useLinkClick();
  const key = reportKey(id, version), report = store.denied ? undefined : store.get("report", key), status = store.status("report", key);
  const [size, setSize] = useState<TextSize>(savedSize), [seen, setSeen] = useState<number | null>(null);
  const versionBar = useRef<HTMLDivElement>(null);
  useEscape(onEscape ?? onClose);
  useOutgoingSeen("report", report ? id : null);
  useLayoutEffect(() => {
    const box = versionBar.current, shown = box?.querySelector<HTMLElement>("[aria-pressed=true]");
    if (box && shown) box.scrollLeft = shown.offsetLeft - (box.clientWidth - shown.offsetWidth) / 2;
  }, [report?.shownVersion, report?.versions.length]);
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
    <article class="report" data-size={size} data-testid="report" data-version={report.shownVersion}>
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

export function useInspectorWidth(panes: { current: HTMLElement | null }): { width: number; fits: boolean; handle: ComponentChildren } {
  const [width, setWidth] = useState(savedWidth), [room, setRoom] = useState(0), dragging = useRef(false);
  useResize(() => panes.current?.parentElement, () => { const box = panes.current?.parentElement; if (box) setRoom(box.getBoundingClientRect().width); });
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
