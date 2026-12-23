import { createContext } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { conversationItems } from "../../../client/src/api/client";
import { readJson, writeJson } from "../../../client/src/data/storage";
import { sidebarAgents } from "../../../client/src/model";
import { goalCounts } from "../../../client/src/model/card";
import { readingOf, type GoalLine } from "../../../client/src/model/items";
import { back, currentPath, href, homeAgent, linkClick, navigate, relatedGoal, relatedHref, selectTab, type Route } from "../router";
import { ChevronIcon, CloseIcon, DoneIcon, LinkIcon, PeopleIcon } from "../ui/icons";
import { waitingCount } from "../ui/list-filters";
import { AgentMark, useApp } from "../ui/parts";
import { PageHeader } from "../ui/page-header";
import { PhonePage } from "../ui/phone-page";
import { useSideNav } from "../ui/side-nav";
import { READING_WORD, SEP, STATE_WORD, THREAD_WORD as T, W } from "../../../client/src/words";
import { GoalPlan } from "./goal-plan";
import { TalkNameLine, TalkPreview } from "./talk";
import "./goal-list.css";

const key = "lina-app:goal-list";
const defaults = { folded: [] as string[], open: true };
export function useGoalNavigation(wide: boolean) {
  const [prefs, setPrefs] = useState(() => {
    const saved = readJson("local", key, defaults);
    return { folded: Array.isArray(saved?.folded) ? saved.folded : [], open: saved?.open !== false };
  });
  const owner = homeAgent();
  const [kept, setKept] = useState<string | null>(null), [fold, setFold] = useState(false);
  const address = currentPath().at(-1)!, related = relatedGoal(address), solo = related ?? kept;
  // A phone's page is its address alone. A wide window keeps the goal, so its card stays while the address moves on.
  useEffect(() => { if (related) setKept(wide ? related : null); }, [related, wide]);
  const setSolo = (id: string | null) => {
    if (id && (related || !wide)) return navigate(relatedHref(id), { replace: !!related });
    setKept(id);
    if (!related) return;
    if (currentPath().length > 1) back(); else navigate({ name: "talks" }, { replace: true, direction: "pop" });
  };
  const top = useRef(0);
  const save = (patch: Partial<typeof defaults>) => {
    const next = { ...prefs, ...patch };
    writeJson("local", key, next); setPrefs(next);
  };
  const filter = (id: string | null) => {
    const agent = id === owner ? null : id;
    setFold(false); setKept(null); top.current = 0;
    const params = new URLSearchParams();
    if (agent) params.set("agent", agent);
    selectTab("home", `#/talk${params.size ? `?${params}` : ""}`);
  };
  const setOpen = (open: boolean) => save({ open });
  return { prefs, save, open: prefs.open, setOpen, owner, filter, solo, setSolo, fold, setFold, top };
}
export const GoalNavigation = createContext<ReturnType<typeof useGoalNavigation> | null>(null);
export const useGoals = () => useContext(GoalNavigation)!;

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
  const { wide } = useApp(), { solo, setSolo } = useGoals(), { id, agent, title, item } = goal;
  const linked = wide && solo === id, focus = () => setSolo(linked ? null : id);
  const relatedButton = useRef<HTMLButtonElement>(null);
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
      onPointerUp={() => {
        release();
        if (held.current) relatedButton.current?.focus({ preventScroll: true });
      }} onPointerLeave={cancel} onPointerCancel={release} onLostPointerCapture={release}
      onDragStart={e => { cancel(); if (held.current) e.preventDefault(); }} onDragEnd={release}
      onContextMenu={e => { if (held.current) e.preventDefault(); }} onBlur={release}
      onKeyDown={e => { if (e.key === " ") { e.preventDefault(); if (!e.repeat) preview(heldAt(id, e.currentTarget)); } }}
      onKeyUp={e => { if (e.key === " ") { e.preventDefault(); release(); } }}
      onClick={e => { if (held.current && e.detail) { e.preventDefault(); held.current = false; } else linkClick(e, "home"); }}>
      <span class="wrap-line">{title}</span><small class={decision ? "is-decision" : ""}>{decision ? T.decision : goalProgress(item)}</small>
    </a>
    <button ref={relatedButton} type="button" aria-pressed={wide ? linked : undefined} aria-label={`${title}${SEP}${linked ? T.unsolo : T.solo}`} onClick={focus}><LinkIcon /></button>
  </div>;
}

export function GoalList({ route }: { route: Route }) {
  const { model, wide, store, page } = useApp(), nav = useGoals(), { owner, prefs, solo } = nav;
  const side = useSideNav();
  // A held row temporarily overrides the solo button without changing its saved selection.
  const [preview, setPreview] = useState<Held | null>(null);
  const scroll = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => { if (wide && scroll.current) scroll.current.scrollTop = nav.top.current; }, [wide, owner]);
  const needs = new Set(model.todos.rows.map(todo => todo.goal_id));
  const decision = (g: GoalLine) => g.item.on_person || needs.has(g.id);
  const goalsByAgent = new Map(model.agentGoals.map(g => [g.agent.id, g.goals]));
  const groups = sidebarAgents(model).filter(a => owner === null || owner === a.id)
    .map(agent => ({ agent, goals: goalsByAgent.get(agent.id) ?? [] }));
  const shown = groups.flatMap(g => g.goals);
  const chosen = (wide ? shown : [...goalsByAgent.values()].flat()).find(g => g.id === solo), held = shown.find(g => g.id === preview?.id), selected = held ?? chosen;
  const related = (goal: GoalLine) => new Set([goal.id, goal.item.goal.follows, ...goal.item.goal.followed_by]);
  // A phone shows the chosen goal on its own page, so its list marks only what a held row links.
  const links = (wide || held) && selected && related(selected);
  useEffect(() => {
    if (!selected) return;
    const conversation = selected.item.conversation_id;
    store.ensure([["reports", selected.id], ...(conversation ? [["items", conversationItems(conversation)] as const] : [])]);
  }, [selected?.id, selected?.item.conversation_id, store]);
  useLayoutEffect(() => {
    if (!solo && !preview) return;
    const release = () => setPreview(null);
    const close = (e: KeyboardEvent) => { if (e.key === "Escape" && !e.defaultPrevented) { if (preview) release(); else if (wide) nav.setSolo(null); } };
    window.addEventListener("keydown", close);
    window.addEventListener("blur", release);
    return () => { window.removeEventListener("keydown", close); window.removeEventListener("blur", release); };
  }, [solo, preview, wide]);
  const connections = (goal: GoalLine) => <>
    <b>{goal.title}</b>
    <a href={href({ name: "goal", id: goal.id })} onClick={linkClick}>{T.results}</a>
    {[...related(goal)].map(link => link && link !== goal.id && model.items.has(link) && <a key={link} href={href({ name: "goal", id: link })} onClick={linkClick}>{model.items.get(link)?.title}</a>)}
    <GoalPlan item={goal.item} />
  </>;
  const panel = (goal: GoalLine, temporary: boolean) => {
    const covered = !temporary && !!held;
    return <section key={temporary ? "preview" : "solo"} class="goal-solo" data-testid={covered ? undefined : "goal-solo"} data-preview={temporary || undefined} data-top={(temporary && preview?.low) || undefined} aria-hidden={covered || undefined}>
      {!temporary && <button type="button" aria-label={T.unsolo} title={T.unsolo} onClick={() => nav.setSolo(null)}><CloseIcon /></button>}
      {connections(goal)}
    </section>;
  };
  const nothing = <p class="empty">{store.status("items") === "pending" ? W.loading : store.status("items") !== "ok" ? W.historyFailed : T.noGoal}</p>;
  const count = waitingCount(model);
  const faces = <div class="goal-filters">
      <button type="button" class="goal-everyone" aria-pressed={owner === null} aria-label={T.agents} title={T.agents} onClick={() => nav.filter(null)}><PeopleIcon /></button>
      {model.agents.map(a => <button key={a.id} type="button" aria-label={`${a.name} ${owner === a.id ? T.clear : T.filter}`} title={a.name} aria-pressed={owner === a.id} onClick={() => nav.filter(a.id)}><AgentMark id={a.id} /></button>)}
    </div>;
  return <nav class="goal-list" aria-label={W.goals} data-testid="goal-list" inert={page === "search"}>
    {wide && <PageHeader kind="goals-head"><h2>{W.home}</h2></PageHeader>}
    {faces}
    <a class="home-todos" data-testid="home-todos" href={href({ name: "todos" })} onClick={event => linkClick(event, "home")}
      aria-current={route.name === "todos" ? "page" : undefined}>
      <DoneIcon /><span>{T.decision}</span>{count > 0 && <small>{count}</small>}
    </a>
    <div class="goals-body" ref={scroll} onScroll={e => { if (wide) nav.top.current = e.currentTarget.scrollTop; }}>
      {wide && chosen && panel(chosen, false)}
      {held && panel(held, true)}
      {groups.map(({ agent: { id, name, index }, goals: rows }) => {
        const folded = owner === id ? nav.fold : prefs.folded.includes(id);
        const top = wide ? side.stackOf(id).at(-1) : undefined;
        const running = model.running.has(id), waiting = model.todos.waitingSince.has(id);
        return <section key={id} class="goal-group">
          <div class="goal-agent" data-testid={`goal-talk-${index}`}>
            <button type="button" class="goal-fold" aria-expanded={!folded} aria-label={`${name} ${folded ? T.unfold : T.fold}`} onClick={() => owner === id ? nav.setFold(!folded) : nav.save({ folded: toggle(prefs.folded, id) })}><ChevronIcon /></button>
            <a href={href({ name: "talk", id, side: top })} onClick={e => linkClick(e, "home")} aria-label={`${name} ${W.talk}`} aria-current={route.name === "talk" && route.id === id ? "page" : undefined}>
              <AgentMark id={id} />
              <span class="goal-agent-title">
                <TalkNameLine name={name} nameClass="goal-agent-name" waiting={waiting} running={running} />
                <span class="goal-agent-state">{running ? STATE_WORD.in_progress : waiting ? READING_WORD.ceiling : STATE_WORD.waiting}</span>
                <small>{rows.length}</small>
              </span>
              <TalkPreview agent={id} unseen={model.unseen.has(id)} />
            </a>
          </div>
          {!folded && <div class="goal-branch">{rows.map(goal => <Row key={goal.id} goal={goal} preview={setPreview} related={!!links && links.has(goal.id)} decision={decision(goal)} active={route.name === "thread" && route.id === goal.id && route.agent === id} />)}</div>}
        </section>;
      })}
      {!shown.length && nothing}
    </div>
    {!wide && page === "related" && <PhonePage title={T.related} testid="goal-related" onBack={() => nav.setSolo(null)}><div class="goal-related">{chosen ? connections(chosen) : nothing}</div></PhonePage>}
  </nav>;
}
