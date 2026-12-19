import { createContext } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { conversationItems } from "../api/client";
import { readJson, writeJson } from "../data/storage";
import { sidebarAgents } from "../model";
import { goalCounts } from "../model/card";
import { readingOf, type GoalLine } from "../model/items";
import { href, linkClick, type Route } from "../router";
import { ChevronIcon, CloseIcon, DockIcon, LinkIcon, PeopleIcon, TargetIcon } from "../ui/icons";
import { AgentMark, useApp } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";
import { READING_WORD, SEP, STATE_WORD, THREAD_WORD as T, W } from "../words";
import { GoalPlan } from "./goal-plan";
import { TalkNameLine, TalkPreview } from "./talk";
import "./goal-list.css";

const key = "lina-app:goal-list";
const defaults = { open: true, folded: [] as string[] };
export function useGoalNavigation() {
  const [prefs, setPrefs] = useState(() => {
    const saved = readJson("local", key, defaults);
    return { open: saved?.open !== false, folded: Array.isArray(saved?.folded) ? saved.folded : [] };
  });
  const [owner, setOwner] = useState<string | null>(null), [mine, setMine] = useState(false);
  const [solo, setSolo] = useState<string | null>(null), [fold, setFold] = useState(false);
  const top = useRef(0);
  const save = (patch: Partial<typeof defaults>) => {
    const next = { ...prefs, ...patch };
    writeJson("local", key, next); setPrefs(next);
  };
  const filter = (id: string | null) => { setOwner(owner === id ? null : id); setFold(false); setSolo(null); top.current = 0; };
  return { prefs, save, owner, filter, mine, setMine, solo, setSolo, fold, setFold, top };
}
export const GoalNavigation = createContext<ReturnType<typeof useGoalNavigation> | null>(null);
export const useGoals = () => useContext(GoalNavigation)!;

export function GoalMenu() {
  const { wide } = useApp(), nav = useGoals();
  if (!wide) return <a class="goal-menu" aria-label={T.list} title={T.list} href={href({ name: "threads" })} onClick={linkClick}><TargetIcon /><span>{W.goals}</span></a>;
  const { open } = nav.prefs, label = open ? T.collapse : T.expand;
  return <div class="goal-menu">
    <button type="button" aria-label={label} title={label} aria-expanded={open} onClick={() => { nav.setSolo(null); nav.save({ open: !open }); }}><span class="nav-icon"><DockIcon open={open} /></span></button>
  </div>;
}

// A press held this long peeks at the row's related work; a pointer that moves further first is scrolling or dragging.
const HOLD_MS = 360, HOLD_SLOP_PX = 9;
const toggle = (list: string[], id: string) => list.includes(id) ? list.filter(v => v !== id) : [...list, id];
export function goalProgress(item: GoalLine["item"]) {
  const { tasks_verified: done, tasks_planned: total } = goalCounts(item);
  return [STATE_WORD[readingOf(item).state], total ? `${done ?? 0}/${total}` : null].filter(Boolean).join(SEP);
}

type Held = { readonly id: string; readonly low: boolean };
const heldAt = (id: string, row: Element): Held => ({ id, low: row.getBoundingClientRect().top > window.innerHeight / 2 });

function Row({ goal, decision, active, related, preview }: { goal: GoalLine; decision: boolean; active: boolean; related: boolean; preview: (held: Held | null) => void }) {
  const { solo, setSolo } = useGoals(), { id, agent, title, item } = goal;
  const linked = solo === id, focus = () => setSolo(linked ? null : id);
  const timer = useRef(0), held = useRef(false), start = useRef({ x: 0, y: 0 });
  const cancel = () => window.clearTimeout(timer.current);
  const release = () => { cancel(); preview(null); };
  useEffect(() => {
    window.addEventListener("blur", cancel);
    return () => { cancel(); window.removeEventListener("blur", cancel); };
  }, []);
  return <div class="goal-row" data-goal={id} data-related={related || undefined}>
    <a href={href({ name: "thread", id, agent })} aria-current={active ? "page" : undefined} title={title}
      onPointerDown={e => {
        if (e.button !== 0 || !e.isPrimary) return;
        cancel(); held.current = false; start.current = { x: e.clientX, y: e.clientY };
        const link = e.currentTarget, pointer = e.pointerId;
        timer.current = window.setTimeout(() => {
          if (!link.isConnected) return;
          held.current = true; link.setPointerCapture(pointer); preview(heldAt(id, link));
        }, HOLD_MS);
      }}
      onPointerMove={e => { if (!held.current && Math.hypot(e.clientX - start.current.x, e.clientY - start.current.y) > HOLD_SLOP_PX) cancel(); }}
      onPointerUp={release} onPointerLeave={cancel} onPointerCancel={release} onLostPointerCapture={release}
      onDragStart={e => { cancel(); if (held.current) e.preventDefault(); }} onDragEnd={release}
      onContextMenu={e => { if (held.current) e.preventDefault(); }} onBlur={release}
      onKeyDown={e => { if (e.key === " ") { e.preventDefault(); if (!e.repeat) preview(heldAt(id, e.currentTarget)); } }}
      onKeyUp={e => { if (e.key === " ") { e.preventDefault(); release(); } }}
      onClick={e => { if (held.current && e.detail) { e.preventDefault(); held.current = false; } else linkClick(e); }}>
      <span class="wrap-line">{title}</span><small class={decision ? "is-decision" : ""}>{decision ? T.decision : goalProgress(item)}</small>
    </a>
    <button type="button" aria-pressed={linked} aria-label={`${title}${SEP}${linked ? T.unsolo : T.solo}`} onClick={focus}><LinkIcon /></button>
  </div>;
}

export function GoalList({ route }: { route: Route }) {
  const { model, wide, store } = useApp(), nav = useGoals(), { owner, mine, prefs, solo } = nav;
  const side = useSideNav();
  // A held row temporarily overrides the solo button without changing its saved selection.
  const [preview, setPreview] = useState<Held | null>(null);
  const scroll = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => { if (wide && scroll.current) scroll.current.scrollTop = nav.top.current; }, [wide, owner, mine]);
  const needs = new Set(model.todos.rows.map(todo => todo.goal_id));
  const decision = (g: GoalLine) => g.item.on_person || needs.has(g.id);
  const goalsByAgent = new Map(model.agentGoals.map(g => [g.agent.id, g.goals]));
  const groups = sidebarAgents(model).filter(a => owner === null || owner === a.id)
    .map(agent => ({ agent, goals: goalsByAgent.get(agent.id) ?? [] }));
  const all = groups.flatMap(g => g.goals), waiting = all.filter(decision), shown = mine ? waiting : all;
  const pinned = shown.find(g => g.id === solo), held = shown.find(g => g.id === preview?.id), selected = held ?? pinned;
  const related = (goal: GoalLine) => new Set([goal.id, goal.item.goal.follows, ...goal.item.goal.followed_by]);
  const links = selected && related(selected);
  useEffect(() => {
    if (!selected) return;
    const conversation = selected.item.conversation_id;
    store.ensure([["reports", selected.id], ...(conversation ? [["items", conversationItems(conversation)] as const] : [])]);
  }, [selected?.id, selected?.item.conversation_id, store]);
  useLayoutEffect(() => {
    if (!solo && !preview) return;
    const release = () => setPreview(null);
    const close = (e: KeyboardEvent) => { if (e.key === "Escape") { if (preview) release(); else nav.setSolo(null); } };
    window.addEventListener("keydown", close);
    window.addEventListener("blur", release);
    return () => { window.removeEventListener("keydown", close); window.removeEventListener("blur", release); };
  }, [solo, preview]);
  const panel = (goal: GoalLine, temporary: boolean) => {
    const covered = !temporary && !!held;
    return <section key={temporary ? "preview" : "solo"} class="goal-solo" data-testid={covered ? undefined : "goal-solo"} data-preview={temporary || undefined} data-top={(temporary && preview?.low) || undefined} aria-hidden={covered || undefined}>
      {!temporary && <button type="button" aria-label={T.unsolo} title={T.unsolo} onClick={() => nav.setSolo(null)}><CloseIcon /></button>}<b>{goal.title}</b>
      <a href={href({ name: "goal", id: goal.id })} onClick={linkClick}>{T.results}</a>
      {[...related(goal)].map(link => link && link !== goal.id && model.items.has(link) && <a key={link} href={href({ name: "goal", id: link })} onClick={linkClick}>{model.items.get(link)?.title}</a>)}
      <GoalPlan item={goal.item} />
    </section>;
  };
  const tabs = <div class="goal-tabs">{[false, true].map(value => <button type="button" aria-pressed={mine === value} onClick={() => { nav.setMine(value); nav.setSolo(null); nav.top.current = 0; }}>{value ? T.decision : T.all} <small>{(value ? waiting : all).length}</small></button>)}</div>;
  return <nav class="goal-list" aria-label={W.goals} data-testid="goal-list">
    {wide ? <div class="goals-head"><h2>{W.goals}</h2>{tabs}</div> : tabs}
    <div class="goal-filters">
      <button type="button" class="goal-everyone" aria-pressed={owner === null} aria-label={T.agents} title={T.agents} onClick={() => nav.filter(null)}><PeopleIcon /></button>
      {model.agents.map(a => <button key={a.id} type="button" aria-label={`${a.name} ${owner === a.id ? T.clear : T.filter}`} title={a.name} aria-pressed={owner === a.id} onClick={() => nav.filter(a.id)}><AgentMark id={a.id} /></button>)}
    </div>
    <div class="goals-body" ref={scroll} onScroll={e => { if (wide) nav.top.current = e.currentTarget.scrollTop; }}>
      {pinned && panel(pinned, false)}
      {held && panel(held, true)}
      {groups.map(({ agent: { id, name, index }, goals }) => {
        const rows = mine ? goals.filter(decision) : goals;
        const folded = owner === id ? nav.fold : prefs.folded.includes(id);
        const top = wide ? side.stackOf(id).at(-1) : undefined;
        const running = model.running.has(id), waiting = model.todos.waitingSince.has(id);
        return <section key={id} class="goal-group">
          <div class="goal-agent" data-testid={`goal-talk-${index}`}>
            <button type="button" class="goal-fold" aria-expanded={!folded} aria-label={`${name} ${folded ? T.unfold : T.fold}`} onClick={() => owner === id ? nav.setFold(!folded) : nav.save({ folded: toggle(prefs.folded, id) })}><ChevronIcon /></button>
            <a href={href({ name: "talk", id, side: top })} onClick={linkClick} aria-label={`${name} ${W.talk}`} aria-current={route.name === "talk" && route.id === id ? "page" : undefined}>
              <AgentMark id={id} />
              <span class="lines">
                <span class="goal-agent-title">
                  <TalkNameLine name={name} nameClass="goal-agent-name" waiting={waiting} running={running} />
                  <span class="goal-agent-state">{running ? STATE_WORD.in_progress : waiting ? READING_WORD.ceiling : STATE_WORD.waiting}</span>
                  <small>{rows.length}</small>
                </span>
                <TalkPreview agent={id} unseen={model.unseen.has(id)} />
              </span>
            </a>
          </div>
          {!folded && <div class="goal-branch">{rows.map(goal => <Row key={goal.id} goal={goal} preview={setPreview} related={!!links && links.has(goal.id)} decision={decision(goal)} active={route.name === "thread" && route.id === goal.id && route.agent === id} />)}</div>}
        </section>;
      })}
      {!(mine ? waiting : all).length && <p class="empty">{store.status("items") === "pending" ? W.loading : store.status("items") !== "ok" ? W.historyFailed : mine ? T.noDecision : T.noGoal}</p>}
    </div>
  </nav>;
}
