import type { ComponentChildren } from "preact";
import { useEffect } from "preact/hooks";
import { ReportView, type useSheetDrag } from "../report/viewer";
import type { SideItem } from "../side";
import { useCards } from "../ui/card";
import { BackIcon } from "../ui/icons";
import { AgentMark, agentName, useApp } from "../ui/parts";
import { FromPanel, useOpen, useSideNav } from "../ui/side-nav";
import { REPORT_WORD, W } from "../words";
import { DeskFileScreen } from "./desk-file";
import { ItemScreen } from "./details";
import { useTurnWord } from "./talk";

const KIND_WORD: Readonly<Record<string, string>> = { goal: W.goals, todo: W.todo, task: W.cards };

function useTitle(top: SideItem): string {
  const { store } = useApp();
  switch (top.kind) {
    case "agent":
      return "";
    case "activity":
      return W.activity;
    case "item":
      return KIND_WORD[store.get("item", top.id)?.kind ?? ""] ?? "";
    case "report":
      return REPORT_WORD.report;
    case "result":
      return top.path.slice(top.path.lastIndexOf("/") + 1);
  }
}

function screenOf(top: SideItem): string {
  switch (top.kind) {
    case "item":
    case "report":
      return `${top.kind}:${top.id}`;
    case "result":
      return `result:${top.run}:${top.path}`;
    default:
      return top.kind;
  }
}

function AgentPage({ agent }: { agent: string }) {
  const { model } = useApp();
  return (
    <section class="side-agent" data-testid="side-agent">
      <AgentMark id={agent} />
      <h2>{agentName(model, agent)}</h2>
    </section>
  );
}

function Activity({ agent }: { agent: string }) {
  const { model } = useApp();
  const cardFor = useCards();
  const open = useOpen();
  const turn = useTurnWord(agent);
  const goals = model.agentGoals.find((each) => each.agent.id === agent)?.goals ?? [];
  return (
    <section class="side-activity" data-testid="side-activity">
      {turn ? (
        <p class="side-turn" data-testid="side-turn">
          {turn}
        </p>
      ) : null}
      {goals.length ? (
        <ul class="rows" aria-label={W.goals}>
          {goals.map((goal) => (
            <li key={goal.id} class="row todo-row" data-testid="side-goal" data-id={goal.id}>
              <button type="button" class="row-button" onClick={() => open({ kind: "item", id: goal.id })}>
                <span class="lines">
                  <span class="title wrap-line">{goal.title}</span>
                  <span class="sub wrap-line">{cardFor(goal.item).status}</span>
                </span>
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}

function Body({ agent, top }: { agent: string; top: SideItem }) {
  switch (top.kind) {
    case "agent": return <AgentPage agent={agent} />;
    case "activity": return <Activity agent={agent} />;
    case "item": return <ItemScreen id={top.id} />;
    case "report": return <ReportView id={top.id} version={top.version} />;
    case "result": return <DeskFileScreen path={top.path} read={(source) => source.runFile(top.run, top.path)} />;
  }
}

export function SidePanel({ agent, form, drag, handle }: { agent: string; form: "aside" | "sheet"; drag?: ReturnType<typeof useSheetDrag>; handle?: ComponentChildren }) {
  const { model } = useApp();
  const side = useSideNav();
  const stack = side.stackOf(agent);
  const top = stack[stack.length - 1];
  const title = useTitle(top ?? { kind: "agent" });
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      if (event.key !== "Escape" || event.isComposing || event.defaultPrevented || target?.closest("input, textarea, select")) return;
      if (document.querySelector(".popover, [data-testid=report-lightbox], [data-testid=search-palette]")) return;
      event.preventDefault();
      side.close(agent);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [agent, side]);
  if (!top) return null;
  const content = (
    <>
      <header class="side-head" data-testid="side-head">
        {stack.length > 1 ? <button type="button" class="tool side-back" aria-label={W.back} onClick={() => side.back(agent)} data-testid="side-back"><BackIcon /></button> : null}
        <h2 class="side-title one-line" data-testid="side-title">{title}</h2>
        <button type="button" class="text-button side-close" onClick={() => side.close(agent)} data-testid="side-close">{W.close}</button>
      </header>
      <FromPanel>
        <div class="side-body" data-testid="side-body" key={screenOf(top)}><Body agent={agent} top={top} /></div>
      </FromPanel>
    </>
  );
  if (form === "aside") return <aside class="pane side-panel" aria-label={title || agentName(model, agent)} data-testid="side-panel" data-form="aside">{handle}{content}</aside>;
  return (
    <section class="side-sheet" role="dialog" aria-label={title || W.panel} data-testid="side-panel" data-form="sheet" data-height={drag?.height} style={drag && drag.offset > 0 ? { transform: `translateY(${drag.offset}px)`, transition: "none" } : undefined}>
      <div class="side-grab" {...(drag ? drag.bar : {})} data-testid="side-grab"><span aria-hidden="true" /></div>
      {content}
    </section>
  );
}
