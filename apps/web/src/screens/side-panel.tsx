import type { ComponentChildren } from "preact";
import { PageHeader } from "../ui/page-header";
import { reportKey } from "../../../client/src/api/client";
import { ReportView, type useSheetDrag } from "../report/viewer";
import type { SideItem } from "../side";
import { useCards } from "../ui/card";
import { BackIcon, ExpandIcon } from "../ui/icons";
import { AgentMark, agentName, CloseButton, useApp, useDismiss } from "../ui/parts";
import { FromPanel, useOpen, useSideNav } from "../ui/side-nav";
import { AUTOMATION, REPORT_WORD, W } from "../../../client/src/words";
import { AgentSettingsScreen } from "./agent-settings";
import { Notebook } from "./notebook";
import { AgentWork, AutomationDetail, Automations } from "./agent-work";
import { ResultScreen } from "./results";
import { ItemScreen } from "./details";
import { CitedPassage } from "./source-link";
import { useTurnWord } from "./talk";

const KIND_WORD: Readonly<Record<string, string>> = { goal: W.goals, todo: W.todo, task: W.cards };

function useTitle(top: SideItem): string {
  const { store } = useApp();
  switch (top.kind) {
    case "agent": return "";
    case "entry":
    case "notebook": return W.notebook;
    case "agent-settings": return W.agentSettings;
    case "activity": return W.activity;
    case "source": return W.source;
    case "automations":
    case "automation": return AUTOMATION.title;
    case "item": return KIND_WORD[store.get("item", top.id)?.kind ?? ""] ?? "";
    case "report": return store.get("report", reportKey(top.id, top.version))?.title ?? REPORT_WORD.report;
    case "result": return top.path.slice(top.path.lastIndexOf("/") + 1);
  }
}

const screenOf = (top: SideItem) =>
  top.kind === "item" || top.kind === "report" || top.kind === "entry" || top.kind === "automation" || top.kind === "source" ? `${top.kind}:${top.id}` : top.kind === "result" ? `result:${top.run}:${top.path}` : top.kind;

function Activity({ agent }: { agent: string }) {
  const { model } = useApp(), cardFor = useCards(), open = useOpen(), turn = useTurnWord(agent), goals = model.agentGoals.find((e) => e.agent.id === agent)?.goals ?? [];
  return (
    <section class="side-activity" data-testid="side-activity">
      {turn ? <p class="side-turn" data-testid="side-turn">{turn}</p> : null}
      {goals.length ? (
        <ul class="rows group-card" aria-label={W.goals}>
          {goals.map((g) => (
            <li key={g.id} class="row todo-row" data-testid="side-goal" data-id={g.id}>
              <button type="button" class="row-button" onClick={() => open({ kind: "item", id: g.id })}><span class="lines"><span class="title wrap-line">{g.title}</span><span class="sub wrap-line">{cardFor(g.item).status}</span></span></button>
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}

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
    case "source": return <CitedPassage key={agent} agent={agent} span={top.id} />;
    case "item": return <ItemScreen id={top.id} />;
    case "report": return <ReportView id={top.id} version={top.version} head={false} />;
    case "result": return <ResultScreen run={top.run} path={top.path} head={false} />;
  }
}

export function SidePanel({ agent, form, drag, handle }: { agent: string; form: "aside" | "sheet" | "page"; drag?: ReturnType<typeof useSheetDrag>; handle?: ComponentChildren }) {
  const { model, wide, page } = useApp(), side = useSideNav(), stack = side.stackOf(agent), top = stack[stack.length - 1], title = useTitle(top ?? { kind: "agent" });
  useDismiss(Boolean(top), () => side.close(agent), { preventDefault: true, skip: (e) => Boolean((e.target as Element | null)?.closest?.("input, textarea, select") || document.querySelector(".popover, [data-testid=report-lightbox], [data-testid=search-palette]")) });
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
  if (form === "aside") return <aside class="pane side-panel" aria-label={title || agentName(model, agent)} data-testid="side-panel" data-form="aside" data-frame="panel">{handle}{content}</aside>;
  if (form === "page") return <section class="phone-page" inert={page === "search"} aria-label={title || agentName(model, agent)} data-testid="side-panel" data-form="page" data-frame="page">{content}</section>;
  return (
    <section class="side-sheet" role="dialog" aria-label={title || W.panel} data-testid="side-panel" data-form="sheet" data-frame="sheet" data-height={drag?.height} style={drag && drag.offset > 0 ? { transform: `translateY(${drag.offset}px)`, transition: "none" } : undefined}>
      <div class="side-grab" {...(drag ? drag.bar : {})} data-testid="side-grab"><span aria-hidden="true" /></div>{content}
    </section>
  );
}
