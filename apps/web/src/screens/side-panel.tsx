import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef } from "preact/hooks";
import { PageHeader } from "../ui/page-header";
import { reportKey } from "../../../client/src/api/client";
import { ReportView, type useSheetDrag } from "../report/viewer";
import type { SideItem } from "../side";
import { BackIcon, ExpandIcon } from "../ui/icons";
import { AgentMark, agentName, CloseButton, useApp, useDismiss } from "../ui/parts";
import { FromPanel, useSideNav } from "../ui/side-nav";
import { AUTOMATION, REPORT_WORD, W } from "../../../client/src/words";
import { Activity } from "./agent-activity";
import { AgentSettingsScreen } from "./agent-settings";
import { Notebook } from "./notebook";
import { AgentWork, AutomationDetail, Automations } from "./agent-work";
import { ResultScreen } from "./results";
import { ItemScreen } from "./details";

const KIND_WORD: Readonly<Record<string, string>> = { goal: W.goals, todo: W.todo, task: W.cards };

function useTitle(top: SideItem): string {
  const { store } = useApp();
  switch (top.kind) {
    case "agent": return "";
    case "entry":
    case "notebook": return W.notebook;
    case "agent-settings": return W.agentSettings;
    case "activity": return W.activity;
    case "automations":
    case "automation": return AUTOMATION.title;
    case "item": return KIND_WORD[store.get("item", top.id)?.kind ?? ""] ?? "";
    case "report": return store.get("report", reportKey(top.id, top.version))?.title ?? REPORT_WORD.report;
    case "result": return top.path.slice(top.path.lastIndexOf("/") + 1);
  }
}

const screenOf = (top: SideItem) =>
  top.kind === "item" || top.kind === "report" || top.kind === "entry" || top.kind === "automation" ? `${top.kind}:${top.id}` : top.kind === "result" ? `result:${top.run}:${top.path}` : top.kind;

function AgentHeading({ agent }: { agent: string }) {
  return <div class="side-agent" data-testid="side-agent"><AgentMark id={agent} /><h2 class="side-title one-line">{agentName(useApp().model, agent)}</h2></div>;
}

function Body({ agent, top }: { agent: string; top: SideItem }) {
  switch (top.kind) {
    case "agent": return <AgentWork agent={agent} />;
    case "notebook": return <Notebook key={agent} agent={agent} />;
    case "entry": return <Notebook key={agent} agent={agent} id={top.id} />;
    case "automations": return <Automations agent={agent} />;
    case "automation": return <AutomationDetail agent={agent} id={top.id} />;
    case "agent-settings": return <AgentSettingsScreen key={agent} agent={agent} />;
    case "activity": return <Activity agent={agent} />;
    case "item": return <ItemScreen id={top.id} />;
    case "report": return <ReportView id={top.id} version={top.version} head={false} />;
    case "result": return <ResultScreen run={top.run} path={top.path} head={false} />;
  }
}

/** What closes hands the focus back to what opened it. Opened by its address, or its opener gone, `stand` takes it. */
export function useReturnFocus(open: boolean, stand: string): void {
  // Read while the screen before this render is still drawn.
  const held = document.activeElement, opener = useRef<Element | null>(null);
  useLayoutEffect(() => {
    if (open) { opener.current = held; return; }
    const from = opener.current;
    opener.current = null;
    if (!from || document.activeElement !== document.body) return;
    const back = from !== document.body && from.isConnected ? from : document.querySelector(stand);
    (back as HTMLElement | null)?.focus({ preventScroll: true });
  }, [open]);
}

export function SidePanel({ agent, form, drag, handle }: { agent: string; form: "aside" | "sheet" | "page"; drag?: ReturnType<typeof useSheetDrag>; handle?: ComponentChildren }) {
  const { model, wide, page } = useApp(), side = useSideNav(), stack = side.stackOf(agent), top = stack[stack.length - 1], title = useTitle(top ?? { kind: "agent" });
  useDismiss(Boolean(top), () => side.close(agent), { preventDefault: true, skip: (e) => Boolean((e.target as Element | null)?.closest?.("input, textarea, select") || document.querySelector(".popover, [data-testid=report-lightbox], [data-testid=search-palette]")) });
  const panel = useRef<HTMLElement>(null), held = document.activeElement, screen = top && screenOf(top);
  useLayoutEffect(() => {
    // A step inside the panel redraws what held the focus, and a page covers it: the head's first button takes it,
    // unless the screen that closed gives it back to its own opener, which it does once this render is done.
    queueMicrotask(() => {
      const now = document.activeElement;
      if (now?.closest("[inert]") || (now === document.body && held !== now)) panel.current?.querySelector<HTMLElement>("button")?.focus({ preventScroll: true });
    });
  }, [screen, form]);
  if (!top) return null;
  const phone = !wide && form === "page", root = stack.length === 1;
  const content = (
    <>
      <PageHeader kind={phone ? "navbar" : "side-head"} testid="side-head">
        {(!root || phone) && <button type="button" class="tool side-back" aria-label={W.back} onClick={() => root ? side.close(agent) : side.back(agent)} data-testid={root ? "side-close" : "side-back"}><BackIcon /></button>}
        {top.kind === "agent" ? <AgentHeading agent={agent} /> : <h2 class="side-title one-line" data-testid="side-title">{title}</h2>}
        {form === "sheet" && drag ? <button type="button" class="tool" aria-label={drag.height === "full" ? W.sheetShorter : W.sheetTaller} onClick={drag.toggle} data-testid="side-expand"><ExpandIcon open={drag.height === "full"} /></button> : null}
        {(!phone || !root) && <CloseButton onClose={() => side.close(agent)} testid="side-close" />}
      </PageHeader>
      <FromPanel><div class="side-body" data-testid="side-body" key={screenOf(top)}>
        <Body agent={agent} top={top} />
      </div></FromPanel>
    </>
  );
  // One element for both forms, so a change of room keeps what is drawn, selected and focused.
  const beside = form === "aside";
  if (form !== "sheet") return <aside ref={panel} class={beside ? "pane side-panel" : "phone-page"} inert={!beside && page === "search"} aria-label={title || agentName(model, agent)} data-testid="side-panel" data-form={form} data-frame={beside ? "panel" : "page"}>{beside && handle}{content}</aside>;
  return (
    <section class="side-sheet" role="dialog" aria-label={title || W.panel} data-testid="side-panel" data-form="sheet" data-frame="sheet" data-height={drag?.height} style={drag && drag.offset > 0 ? { transform: `translateY(${drag.offset}px)`, transition: "none" } : undefined}>
      <div class="side-grab" {...(drag ? drag.bar : {})} data-testid="side-grab"><span aria-hidden="true" /></div>{content}
    </section>
  );
}
