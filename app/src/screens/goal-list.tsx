import { createContext } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { conversationItems } from "../api/client";
import { readJson, writeJson } from "../data/storage";
import { goalCounts } from "../model/card";
import { readingOf, type GoalLine } from "../model/items";
import { href, linkClick, type Route } from "../router";
import { ChevronIcon, MenuIcon, PanelIcon } from "../ui/icons";
import { AgentMark, useApp } from "../ui/parts";
import { SEP, STATE_WORD, THREAD_WORD as T, W } from "../words";
import { GoalPlan } from "./goal-plan";
import "./goal-list.css";

const key = "lina-app:goal-list";
const defaults = { pinned: true, hidden: false, expanded: false, folded: [] as string[] };
export function useGoalNavigation() {
  const [prefs, setPrefs] = useState(() => readJson("local", key, defaults) ?? defaults);
  const [open, setOpen] = useState(!prefs.hidden || prefs.pinned);
  const [owner, setOwner] = useState<string | null>(null), [mine, setMine] = useState(false);
  const [solo, setSolo] = useState<string | null>(null), [fold, setFold] = useState(false);
  const top = useRef(0);
  const save = (patch: Partial<typeof defaults>) => {
    const next = { ...prefs, ...patch };
    writeJson("local", key, next); setPrefs(next);
  };
  const show = (visible: boolean) => { setOpen(visible); save({ hidden: !visible && !prefs.pinned }); };
  const filter = (id: string | null) => { setOwner(owner === id ? null : id); setFold(false); setSolo(null); top.current = 0; };
  return { prefs, save, open, show, owner, filter, mine, setMine, solo, setSolo, fold, setFold, top };
}
export const GoalNavigation = createContext<ReturnType<typeof useGoalNavigation> | null>(null);
export const useGoals = () => useContext(GoalNavigation)!;

export function GoalMenu() {
  const { wide } = useApp(), nav = useGoals();
  if (!wide) return <a class="goal-menu" aria-label={T.list} href={href({ name: "threads" })} onClick={linkClick}>{W.goals}</a>;
  const { expanded } = nav.prefs;
  return <div class="goal-menu">
    <button type="button" class="tool" aria-label={expanded ? T.collapse : T.expand} aria-expanded={expanded} onClick={() => nav.save({ expanded: !expanded })}><MenuIcon />{expanded && T.collapse}</button>
    {!nav.open && <button type="button" class="tool" aria-label={T.show} onClick={() => nav.show(true)}><PanelIcon />{expanded && W.goals}</button>}
  </div>;
}

const Icon = ({ d }: { d: string }) => <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d={d} /></svg>;
const toggle = (list: string[], id: string) => list.includes(id) ? list.filter(v => v !== id) : [...list, id];
export function goalProgress(item: GoalLine["item"]) {
  const { tasks_verified: done, tasks_planned: total } = goalCounts(item);
  return [STATE_WORD[readingOf(item).state], total ? `${done ?? 0}/${total}` : null].filter(Boolean).join(SEP);
}

function Row({ goal, decision, active, muted, preview }: { goal: GoalLine; decision: boolean; active: boolean; muted: boolean; preview: (id: string | null) => void }) {
  const { solo, setSolo } = useGoals(), { id, agent, title, item } = goal;
  const linked = solo === id, focus = () => setSolo(linked ? null : id);
  const timer = useRef(0), held = useRef(false);
  const cancel = () => window.clearTimeout(timer.current);
  const release = () => { cancel(); preview(null); };
  useEffect(() => {
    window.addEventListener("blur", cancel);
    return () => { cancel(); window.removeEventListener("blur", cancel); };
  }, []);
  return <div class="goal-row" data-goal={id} data-muted={muted || undefined}>
    <a href={href({ name: "thread", id, agent })} aria-current={active ? "page" : undefined} title={title}
      onPointerDown={e => {
        if (e.button !== 0 || !e.isPrimary) return;
        cancel(); held.current = false;
        const link = e.currentTarget, pointer = e.pointerId;
        timer.current = window.setTimeout(() => {
          if (!link.isConnected) return;
          held.current = true; link.setPointerCapture(pointer); preview(id);
        }, 500);
      }}
      onPointerUp={release} onPointerLeave={cancel} onPointerCancel={release} onLostPointerCapture={release}
      onDragStart={e => { cancel(); if (held.current) e.preventDefault(); }} onDragEnd={release}
      onContextMenu={e => { if (held.current) e.preventDefault(); }} onBlur={release}
      onKeyDown={e => { if (e.key === " ") { e.preventDefault(); if (!e.repeat) preview(id); } }}
      onKeyUp={e => { if (e.key === " ") { e.preventDefault(); release(); } }}
      onClick={e => { if (held.current && e.detail) { e.preventDefault(); held.current = false; } else linkClick(e); }}>
      <span>{title}</span><small class={decision ? "is-decision" : ""}>{decision ? T.decision : goalProgress(item)}</small>
    </a>
    <button type="button" aria-pressed={linked} aria-label={`${title}${SEP}${linked ? T.unsolo : T.solo}`} onClick={focus}><Icon d="M8 3H4v4m12-4h4v4M4 17v4h4m12-4h4v-4M16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0" /></button>
  </div>;
}

export function GoalList({ route }: { route: Route }) {
  const { model, wide, store } = useApp(), nav = useGoals(), { owner, mine, prefs, solo } = nav;
  // A held row temporarily overrides the solo button without changing its saved selection.
  const [preview, setPreview] = useState<string | null>(null);
  const scroll = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => { if (wide && scroll.current) scroll.current.scrollTop = nav.top.current; }, [wide, owner, mine]);
  const needs = new Set(model.todos.rows.map(todo => todo.goal_id));
  const decision = (g: GoalLine) => g.item.on_person || needs.has(g.id);
  const groups = model.agentGoals.filter(g => owner === null || owner === g.agent.id);
  const all = groups.flatMap(g => g.goals), waiting = all.filter(decision), shown = mine ? waiting : all;
  const pinned = shown.find(g => g.id === solo), held = shown.find(g => g.id === preview), selected = held ?? pinned;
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
    return <section key={temporary ? "preview" : "solo"} class="goal-solo" data-testid={covered ? undefined : "goal-solo"} data-preview={temporary || undefined} aria-hidden={covered || undefined}>
      {!temporary && <button type="button" onClick={() => nav.setSolo(null)}>{T.unsolo}</button>}<b>{goal.title}</b>
      <a href={href({ name: "goal", id: goal.id })} onClick={linkClick}>{T.results}</a>
      {[...related(goal)].map(link => link && link !== goal.id && model.items.has(link) && <a key={link} href={href({ name: "goal", id: link })} onClick={linkClick}>{model.items.get(link)?.title}</a>)}
      <GoalPlan item={goal.item} />
    </section>;
  };
  return <nav class="goal-list" aria-label={W.goals} data-testid="goal-list">
    {wide && <div class="goals-head"><h2>{W.goals}</h2>
      <button type="button" aria-label={prefs.pinned ? T.unpin : T.pin} aria-pressed={prefs.pinned} onClick={() => nav.save({ pinned: !prefs.pinned })}><Icon d="M15 3l6 6-2 1-4 4-1 5-9-9 5-1 4-4zM9 15l-6 6" /></button>
      <button type="button" aria-label={T.hide} onClick={() => nav.show(false)}><Icon d="M6 6l12 12M6 18 18 6" /></button>
    </div>}
    <div class="goal-filters">
      <button type="button" aria-pressed={owner === null} aria-label={T.agents} onClick={() => nav.filter(null)}><Icon d="M3 19v-2a5 5 0 0 1 10 0v2M11 7a3 3 0 1 1-6 0 3 3 0 0 1 6 0M15 5a3 3 0 0 1 0 6m1 1q5 0 5 7" /></button>
      {model.agents.map(a => <button key={a.id} type="button" aria-label={`${a.name} ${owner === a.id ? T.clear : T.filter}`} title={a.name} aria-pressed={owner === a.id} onClick={() => nav.filter(a.id)}><AgentMark id={a.id} /></button>)}
    </div>
    <div class="goal-tabs">{[false, true].map(value => <button type="button" aria-pressed={mine === value} onClick={() => { nav.setMine(value); nav.setSolo(null); nav.top.current = 0; }}>{value ? T.decision : T.all} <small>{(value ? waiting : all).length}</small></button>)}</div>
    <div class="goals-body" ref={scroll} onScroll={e => { if (wide) nav.top.current = e.currentTarget.scrollTop; }}>
      {owner && <button type="button" class="goal-reset" onClick={() => nav.filter(null)}>← {T.reset}</button>}
      {pinned && panel(pinned, false)}
      {held && panel(held, true)}
      {groups.map(({ agent: { id, name }, goals }) => {
        const rows = mine ? goals.filter(decision) : goals;
        if (!rows.length) return null;
        const folded = owner === id ? nav.fold : prefs.folded.includes(id);
        return <section key={id} class="goal-group">
          <div class="goal-agent"><button type="button" aria-expanded={!folded} aria-label={`${name} ${folded ? T.unfold : T.fold}`} onClick={() => owner === id ? nav.setFold(!folded) : nav.save({ folded: toggle(prefs.folded, id) })}><ChevronIcon /></button>
            <a href={href({ name: "talk", id })} onClick={linkClick} aria-label={`${name} ${W.talk}`} aria-current={route.name === "talk" && route.id === id ? "page" : undefined}><AgentMark id={id} /><b class="one-line">{name}</b><small>{rows.length}</small></a>
          </div>
          {!folded && rows.map(goal => <Row key={goal.id} goal={goal} preview={setPreview} muted={!!links && !links.has(goal.id)} decision={decision(goal)} active={route.name === "thread" && route.id === goal.id && route.agent === id} />)}
        </section>;
      })}
      {!(mine ? waiting : all).length && <p class="empty">{store.status("items") === "pending" ? W.loading : store.status("items") !== "ok" ? W.historyFailed : mine ? T.noDecision : T.noGoal}</p>}
    </div>
  </nav>;
}
