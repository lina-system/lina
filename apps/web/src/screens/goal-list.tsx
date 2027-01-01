import { createContext } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import { conversationItems } from "../../../client/src/api/client";
import { readJson, writeJson } from "../../../client/src/data/storage";
import { sidebarAgents, storedTitle, type Model } from "../../../client/src/model";
import { goalCounts } from "../../../client/src/model/card";
import { readingOf, type GoalLine } from "../../../client/src/model/items";
import { openTodos, todoTitle } from "../../../client/src/model/todos";
import { clockAt } from "../../../client/src/time";
import { KoreanInput } from "../korean-input";
import { back, currentPath, href, homeAgent, homeList, linkClick, navigate, pageOf, parse, relatedGoal, relatedHref, selectTab, type Route } from "../router";
import { ActionMenu, MenuEntry } from "../ui/action-menu";
import { useActions } from "../ui/actions";
import { askFocus } from "../ui/ask-focus";
import { BookmarkIcon, ChevronIcon, CloseIcon, DockIcon, DoneIcon, FunnelIcon, HelpIcon, LinkIcon, MoreIcon, PencilIcon, TrendIcon } from "../ui/icons";
import { waitingCount } from "../ui/list-filters";
import { AgentMark, agentName, ErrorLine, useApp, useResize } from "../ui/parts";
import { PageHeader } from "../ui/page-header";
import { PhonePage } from "../ui/phone-page";
import { useSideNav } from "../ui/side-nav";
import { READING_WORD, SEP, stateLabel, STATE_WORD, THREAD_WORD as T, W } from "../../../client/src/words";
import { GoalPlan, useGoalSteps } from "./goal-plan";
import { goalStatus, pointAtGoal, TalkPreview, useReplyWord } from "./talk";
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
  // A list that narrows with its card open gives that goal the phone's address; a page open over the list, as a search, stays.
  useEffect(() => {
    if (related) setKept(wide ? related : null);
    else if (!wide && kept && !pageOf(address) && homeList(parse(address))) navigate(relatedHref(kept));
  }, [related, wide]);
  const setSolo = (id: string | null) => {
    if (id && (related || !wide)) return navigate(relatedHref(id), { replace: !!related });
    setKept(id);
    if (!related) return;
    if (currentPath().length > 1) back(); else navigate({ name: "talks" }, { replace: true, direction: "pop" });
  };
  // Goals whose name is being changed, with the text typed so far. It outlives the list, which another screen draws anew.
  const [renaming, setRenaming] = useState<Readonly<Record<string, string | null>>>({});
  // Folding swaps the list for its strip, so the button that did it is redrawn there and takes the focus back.
  const top = useRef(0), refocus = useRef(false);
  // A side panel squeezes the list to its strip in a narrow window. The person can still unfold it until the panel closes.
  const [held, setHeld] = useState(false), squeezed = useRef(false);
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
  // In a squeeze the button decides only until the panel closes, so the kept choice stays.
  const setOpen = (open: boolean) => { refocus.current = true; if (squeezed.current) setHeld(open); else save({ open }); };
  return { prefs, save, open: prefs.open, setOpen, refocus, held, setHeld, squeezed, owner, filter, solo, setSolo, fold, setFold, top, renaming, setRenaming };
}
export const GoalNavigation = createContext<ReturnType<typeof useGoalNavigation> | null>(null);
export const useGoals = () => useContext(GoalNavigation)!;

// A finger held this long opens the row's menu, which a mouse opens with a right-click. On a phone a hold peeks at the related work. A pointer that moves further first is scrolling or dragging.
const HOLD_MS = 360, HOLD_SLOP_PX = 9;
const toggle = (list: string[], id: string) => list.includes(id) ? list.filter(v => v !== id) : [...list, id];
/** A goal's state and count, or that only checks are left. The record names no task that waits for another, so the
    checks must account for every task that is not proved. An open delivery is not in the record and is not named. */
export function goalProgress(item: GoalLine["item"]) {
  const { tasks_verified: done, tasks_planned: total } = goalCounts(item), waits = item.goal.waits ?? [];
  const checked = new Set(waits.map(({ task }) => task)).size;
  if ((item.state === "waiting" || item.state === "running") && checked && total && waits.every(({ kind }) => kind === "checks") && total - (done ?? 0) <= checked) return T.checkLeft;
  const { state, reason } = readingOf(item);
  return [reason === "ceiling" ? READING_WORD.ceiling : STATE_WORD[state], total ? `${done ?? 0}/${total}` : null].filter(Boolean).join(SEP);
}

const goalRow = (list: Element | null | undefined, id: string) => [...(list?.querySelectorAll<HTMLElement>("[data-goal]") ?? [])].find(each => each.dataset.goal === id);
/** The row's link, or its name field while the name is being changed. */
const rowFocus = (list: Element | null | undefined, id: string) => goalRow(list, id)?.querySelector<HTMLElement>("a, input");

type Held = { readonly id: string; readonly low: boolean };
const heldAt = (id: string, row: Element): Held => ({ id, low: row.getBoundingClientRect().top > window.innerHeight / 2 });

function Row({ goal, decision, active, related, menu, revealed, onReveal, onHide, preview, openMenu }: { goal: GoalLine; decision: boolean; active: boolean; related: boolean; menu: boolean; revealed: boolean; onReveal: () => void; onHide: () => void; preview: (held: Held | null) => void; openMenu: (id: string) => void }) {
  const { wide } = useApp(), { solo, setSolo } = useGoals(), { id, agent, title, item } = goal;
  const linked = wide && solo === id, focus = () => { if (!wide) onHide(); setSolo(linked ? null : id); };
  const relatedButton = useRef<HTMLButtonElement>(null);
  const timer = useRef(0), held = useRef(false), start = useRef({ x: 0, y: 0 });
  const cancel = () => window.clearTimeout(timer.current);
  const release = () => { cancel(); preview(null); };
  useEffect(() => {
    window.addEventListener("blur", cancel);
    return () => { cancel(); window.removeEventListener("blur", cancel); };
  }, []);
  return <div class="goal-row" data-goal={id} data-related={related || undefined} data-menu={menu || undefined} data-revealed={(!wide && revealed) || undefined}
    onContextMenu={e => { if (wide || held.current) e.preventDefault(); if (wide) openMenu(id); }}
    // WebKit still sends a click after a control+click has opened the menu. Any other press closes the menu first, so that click belongs to the press that opened it.
    onClickCapture={e => { if (menu && e.ctrlKey && e.detail) { e.preventDefault(); e.stopPropagation(); } }}>
    <a href={href({ name: "thread", id, agent })} aria-current={active ? "page" : undefined} title={title}
      aria-haspopup={wide ? "menu" : undefined} aria-keyshortcuts={wide ? "Shift+F10" : undefined}
      onPointerDown={e => {
        if (e.button !== 0 || !e.isPrimary) return;
        cancel(); held.current = false;
        if (wide && e.pointerType === "mouse") return;
        start.current = { x: e.clientX, y: e.clientY };
        const link = e.currentTarget, pointer = e.pointerId;
        timer.current = window.setTimeout(() => {
          if (!link.isConnected) return;
          held.current = true; link.setPointerCapture(pointer);
          if (wide) openMenu(id); else preview(heldAt(id, link));
        }, HOLD_MS);
      }}
      onPointerMove={e => { if (!held.current && Math.hypot(e.clientX - start.current.x, e.clientY - start.current.y) > HOLD_SLOP_PX) cancel(); }}
      onPointerUp={() => {
        release();
        if (held.current && !wide) {
          onReveal();
          relatedButton.current?.focus({ preventScroll: true });
        }
      }} onPointerLeave={cancel} onPointerCancel={release} onLostPointerCapture={release}
      // The mouse press a browser makes up from a lifted finger would take the focus back to this link.
      onTouchEnd={e => { if (held.current && e.cancelable) { e.preventDefault(); held.current = false; } }}
      onDragStart={e => { cancel(); if (held.current) e.preventDefault(); }} onDragEnd={release}
      // WebKit takes the focus off a pressed link, so a blur ends a preview but not the press.
      onBlur={() => preview(null)}
      onKeyDown={e => { if (wide && (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey))) { e.preventDefault(); openMenu(id); } else if (e.key === " ") { e.preventDefault(); if (!e.repeat) preview(heldAt(id, e.currentTarget)); } }}
      onKeyUp={e => { if (e.key === " ") { e.preventDefault(); release(); } }}
      onClick={e => { if (held.current && e.detail) { e.preventDefault(); held.current = false; } else linkClick(e, "home"); }}>
      <span class="wrap-line">{title}</span><small class="state-pill" data-tone={decision ? "mine" : PILL[readingOf(item).state]}>{decision ? T.decision : goalProgress(item)}</small>
    </a>
    <button ref={relatedButton} type="button" aria-pressed={wide ? linked : undefined} aria-label={`${title}${SEP}${linked ? T.unsolo : T.solo}`} onClick={focus}><LinkIcon /></button>
  </div>;
}

/** A goal's name field in its row: Enter saves, Escape cancels, and leaving it saves a name not tried before. `typed` outlives the row, which a fold or a filter takes away. */
function RenameRow({ goal: { id, title, item }, typed, onText, onClose }: { goal: GoalLine; typed: string | null; onText: (text: string) => void; onClose: (refocus: boolean) => void }) {
  const actions = useActions(), key = `title:${id}`, from = storedTitle(item.title) ?? title, text = typed ?? from;
  const [holdFocus, setHoldFocus] = useState(typed === null), done = useRef(false);
  // Sending a refused name again on leaving would move the rows under the press, and could undo a name given elsewhere since.
  const tried = useRef(typed);
  const close = (refocus: boolean) => { done.current = true; actions.dismiss(key); onClose(refocus); };
  const save = async (fromEnter: boolean) => {
    if (done.current || actions.busy(key)) return;
    if (text === from || (!fromEnter && !text.trim())) { close(fromEnter); return; }
    if (!text.trim() || (!fromEnter && text === tried.current)) return;
    tried.current = text;
    setHoldFocus(fromEnter);
    if (await actions.rename(id, text)) close(fromEnter);
  };
  return <div class="goal-row is-renaming" data-goal={id}>
    <KoreanInput label={W.goalTitle} value={text} onValue={onText} onEnter={() => void save(true)} onEscape={() => close(true)} onBlur={() => void save(false)} autoFocus={holdFocus} disabled={actions.busy(key)} inline />
    <ErrorLine line={actions.error(key)?.line} />
  </div>;
}

function FoldButton({ open }: { open: boolean }) {
  const { setOpen, refocus } = useGoals(), button = useRef<HTMLButtonElement>(null), name = open ? T.hideList : T.showList;
  useLayoutEffect(() => { if (refocus.current) button.current?.focus({ preventScroll: true }); refocus.current = false; }, []);
  return <button ref={button} type="button" class="tool" title={name} aria-label={name} aria-expanded={open} data-testid="toggle-goals" onClick={() => setOpen(!open)}><DockIcon /></button>;
}

function TodoLink({ route, count, folded }: { route: Route; count: number; folded?: boolean }) {
  return <a class={folded ? "strip-cell" : "home-todos"} data-testid="home-todos" href={href({ name: "todos" })} onClick={event => linkClick(event, "home")}
    title={folded ? T.decision : undefined} aria-label={folded ? `${T.decision}${count ? ` ${count}` : ""}` : undefined} aria-current={route.name === "todos" ? "page" : undefined}>
    <DoneIcon />{!folded && <span>{T.decision}</span>}{count > 0 && <small>{count}</small>}
  </a>;
}

const goalsByAgent = (model: Model) => new Map(model.agentGoals.map(g => [g.agent.id, g.goals]));

/** The folded list: its button, the to-dos and one face per agent, each with its count. */
export function GoalStrip({ route }: { route: Route }) {
  const { model, page } = useApp(), side = useSideNav(), goals = goalsByAgent(model);
  return <nav class="goal-list is-folded" aria-label={W.goals} data-testid="goal-strip" inert={page === "search"}>
    <PageHeader kind="goals-head"><FoldButton open={false} /></PageHeader>
    <div class="strip-cells">
      <TodoLink route={route} count={waitingCount(model)} folded />
      {sidebarAgents(model).map(({ id, name }) => {
        const count = goals.get(id)?.length ?? 0, here = (route.name === "talk" && route.id === id) || (route.name === "thread" && route.agent === id);
        return <a key={id} class="strip-cell" href={href({ name: "talk", id, side: side.stackOf(id).at(-1) })} onClick={e => linkClick(e, "home")} title={name}
          aria-label={[`${name} ${W.talk}`, count ? W.goalCount(count) : ""].filter(Boolean).join(SEP)} aria-current={here ? "page" : undefined}>
          <AgentMark id={id} />{count > 0 && <small>{count}</small>}
        </a>;
      })}
    </div>
  </nav>;
}

function AgentState({ agent }: { agent: string }) {
  const { model } = useApp(), reply = useReplyWord(agent);
  const active = reply ?? (model.running.has(agent) ? STATE_WORD.in_progress : null);
  const waiting = model.todos.waitingSince.has(agent);
  return <>
    {active ? <span class="state-dot" data-tone="online" data-testid="talk-running" role="img" aria-label={active} />
      : <span class="state-dot" data-tone={waiting ? "away" : undefined} data-testid={waiting ? "talk-wait" : undefined} aria-hidden="true" />}
    <span class="goal-agent-state">{active ?? (waiting ? READING_WORD.ceiling : STATE_WORD.waiting)}</span>
  </>;
}

const PILL: Partial<Record<string, string>> = { in_progress: "active", waiting: "wait", stopped: "stopped" };

const linkedGoals = ({ goal }: GoalLine["item"]) => [...(goal.follows ? [[goal.follows, T.earlier]] : []), ...goal.followed_by.map(id => [id, T.later])];

/** What a right-click on a row offers: its related work, a quote of the goal in its agent's chat and a new name. */
function GoalMenu({ goal, onClose, onRename }: { goal: GoalLine; onClose: () => void; onRename: () => void }) {
  const { store } = useApp(), { solo, setSolo } = useGoals(), side = useSideNav(), { id, agent, title } = goal, linked = solo === id;
  const menu = useRef<HTMLDivElement>(null), close = useRef(onClose);
  close.current = onClose;
  const list = () => menu.current!.closest(".goal-list")!;
  const toRow = () => { rowFocus(list(), id)?.focus({ preventScroll: true }); close.current(); };
  useLayoutEffect(() => {
    const el = menu.current!, body = list().querySelector(".goals-body")!, at = goalRow(list(), id)?.getBoundingClientRect().top ?? 0;
    el.style.top = `${Math.max(PANEL_INSET_PX, Math.min(at + MENU_DROP_PX, window.innerHeight - el.offsetHeight - PANEL_INSET_PX))}px`;
    const dismiss = () => { if (el.contains(document.activeElement)) toRow(); else close.current(); };
    window.addEventListener("blur", dismiss);
    window.addEventListener("resize", dismiss);
    body.addEventListener("scroll", dismiss);
    return () => {
      window.removeEventListener("blur", dismiss);
      window.removeEventListener("resize", dismiss);
      body.removeEventListener("scroll", dismiss);
    };
  }, [id]);
  const quote = () => {
    onClose();
    pointAtGoal(store, agent, id);
    navigate({ name: "talk", id: agent, side: side.stackOf(agent).at(-1) }, { pick: "home" });
    // Asked once the old screen is gone and the panel has its form: opening one can fold the list, which makes room a frame later.
    requestAnimationFrame(() => requestAnimationFrame(() => {
      // A side panel without room beside the chat covers it, so the quote needs the chat on its own.
      const covered = !!document.querySelector("[inert] .agent-talk-form");
      askFocus(!covered);
      if (covered) navigate({ name: "talk", id: agent }, { pick: "home" });
    }));
  };
  return <ActionMenu box={menu} label={title} testid="goal-menu" onClose={key => { if (key) toRow(); else onClose(); }} onContextMenu={e => e.preventDefault()}>
    <b class="one-line" aria-hidden="true">{title}</b>
    <MenuEntry icon={<LinkIcon />} name={linked ? T.unsolo : T.solo} act={() => { setSolo(linked ? null : id); toRow(); }} />
    {goalStatus(store, agent, id) === "open" && <MenuEntry icon={<BookmarkIcon />} name={T.quoteInChat} act={quote} />}
    <MenuEntry icon={<PencilIcon />} name={T.renameRow} act={onRename} />
  </ActionMenu>;
}

// How far below its row's top the menu starts.
const MENU_DROP_PX = 3;
// The panel's room to the window's edges, how far below its top the row's middle stands, and the tail's room to its foot.
const PANEL_INSET_PX = 16, PANEL_TAIL_PX = 28, PANEL_FOOT_PX = 20;

/** Keeps a panel level with its goal's row and inside the window. Its tail leaves when the row is folded away or scrolled out. */
function useBesideRow(id: string) {
  const panel = useRef<HTMLElement>(null), list = () => panel.current?.closest(".goals-body");
  const place = () => {
    const el = panel.current, body = list();
    if (!el || !body) return;
    const row = goalRow(body, id)?.getBoundingClientRect();
    const view = body.getBoundingClientRect(), at = row && row.top + row.height / 2;
    el.toggleAttribute("data-loose", at === undefined || at < view.top || at > view.bottom);
    if (at === undefined) return;
    const level = Math.max(view.top, Math.min(at, view.bottom)) - PANEL_TAIL_PX;
    const top = Math.max(PANEL_INSET_PX, Math.min(level, window.innerHeight - el.offsetHeight - PANEL_INSET_PX));
    el.style.top = `${top}px`;
    el.style.setProperty("--tail", `${Math.min(at - top, el.offsetHeight - PANEL_FOOT_PX)}px`);
  };
  // New goals can change the order of rows of one height.
  useLayoutEffect(place);
  // A fold or a longer row above moves the row without a scroll.
  useResize(() => [panel.current, list(), ...(list()?.querySelectorAll(".goal-group") ?? [])], place, [id]);
  useLayoutEffect(() => {
    const body = list();
    body?.addEventListener("scroll", place);
    return () => body?.removeEventListener("scroll", place);
  }, [id]);
  return panel;
}

/** Related work on a wide window: the goal's progress, its open questions, its plan and the goals it is linked with. */
function RelatedPopover({ goal, temporary, covered, onClose }: { goal: GoalLine; temporary: boolean; covered: boolean; onClose: () => void }) {
  const { model, store, now } = useApp(), { id, title, item } = goal;
  const { records, steps, unread } = useGoalSteps(item), panel = useBesideRow(id);
  const questions = openTodos(records).filter(todo => todo.goal_id === id);
  const linked = linkedGoals(item).flatMap(([other, word]) => { const found = model.items.get(other); return found ? [{ found, word }] : []; });
  return <section ref={panel} class="related-panel" aria-label={[title, T.relatedWork].join(SEP)} data-testid={covered ? undefined : "goal-solo"} data-preview={temporary || undefined} aria-hidden={covered || undefined}>
    <div class="related-body">
      <b class="related-title"><span>{title}</span><span>{SEP}{T.relatedWork}</span></b>
      <a class="related-row related-progress" href={href({ name: "goal", id })} onClick={linkClick}><TrendIcon /><span>{T.results}</span><ChevronIcon /></a>
      {!store.denied && <>
        {questions.map(todo => <a key={todo.id} class="related-row related-question" href={href({ name: "item", id: todo.id })} onClick={linkClick}>
          <HelpIcon /><span>{todoTitle(todo, title)}</span><small class="state-pill" data-tone="wait">{T.unanswered}</small>
        </a>)}
        <section class="related-part" data-testid="goal-plan">
          <h3>{W.plan}</h3>
          {steps.length ? <ol aria-label={W.plan}>{steps.map(({ item: step, state, reason, until }) => {
            const line = until !== null && until > now ? W.talkLimitUntil(clockAt(until, now)) : step.line;
            return <li key={step.id}><a class="related-row" href={href({ name: "item", id: step.id })} onClick={linkClick}>
              <span class="plan-mark" data-state={state} aria-hidden="true" />
              <span><strong>{step.title}</strong><small>{[agentName(model, step.doer ?? step.agent), line].filter(Boolean).join(SEP)}</small></span>
              <small class="state-pill" data-tone={PILL[state]}>{stateLabel(state, reason)}</small>
            </a></li>;
          })}</ol> : <p>{unread ?? W.noPlan}</p>}
        </section>
      </>}
      {linked.length > 0 && <section class="related-part">
        <h3>{T.linked}</h3>
        {linked.map(({ found, word }) => <a key={found.id} class="related-row" href={href({ name: "goal", id: found.id })} onClick={linkClick}><AgentMark id={found.agent} /><span>{found.title}</span><small>{word}</small></a>)}
      </section>}
    </div>
    {!temporary && <button type="button" aria-label={T.unsolo} title={T.unsolo} onClick={onClose}><CloseIcon /></button>}
  </section>;
}

export function GoalList({ route }: { route: Route }) {
  const { model, wide, store, page } = useApp(), nav = useGoals(), { owner, prefs, solo } = nav;
  const side = useSideNav();
  // A held row temporarily overrides the solo button without changing its saved selection.
  const [preview, setPreview] = useState<Held | null>(null);
  // Keep a phone row's related-work button revealed after a hold even if the browser drops focus or skips :active on touch.
  const [revealed, setRevealed] = useState<string | null>(null);
  const { renaming, setRenaming } = nav, [menu, setMenu] = useState<string | null>(null), renamed = useRef<string | null>(null);
  useEffect(() => { if (wide && revealed) setRevealed(null); }, [wide, revealed]);
  useEffect(() => {
    if (!revealed) return;
    const dismiss = (e: Event) => {
      const target = e.target as Element | null;
      const row = target?.closest?.("[data-goal]") as HTMLElement | null;
      if (row?.dataset.goal !== revealed || !target?.closest?.("button")) setRevealed(null);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape" && !e.defaultPrevented) setRevealed(null); };
    document.addEventListener("pointerdown", dismiss, true);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", dismiss, true);
      window.removeEventListener("keydown", onKey);
    };
  }, [revealed]);
  const scroll = useRef<HTMLDivElement>(null);
  // One name field per goal: a slow or refused save of one leaves the others alone. A field gives its row back, and the focus with it unless that has moved on.
  useLayoutEffect(() => {
    if (!renamed.current) return;
    if (document.activeElement === document.body) rowFocus(scroll.current, renamed.current)?.focus({ preventScroll: true });
    renamed.current = null;
  }, [renaming]);
  useLayoutEffect(() => { if (wide && scroll.current) scroll.current.scrollTop = nav.top.current; }, [wide, owner]);
  const needs = new Set(model.todos.rows.map(todo => todo.goal_id));
  const decision = (g: GoalLine) => g.item.on_person || needs.has(g.id);
  const byAgent = goalsByAgent(model);
  const groups = sidebarAgents(model).filter(a => owner === null || owner === a.id)
    .map(agent => ({ agent, goals: byAgent.get(agent.id) ?? [] }));
  const shown = groups.flatMap(g => g.goals);
  const hidden = owner === null ? [] : sidebarAgents(model).map(agent => ({ agent, goals: byAgent.get(agent.id) ?? [] })).filter(g => g.agent.id !== owner && g.goals.length);
  const chosen = (wide ? shown : [...byAgent.values()].flat()).find(g => g.id === solo), held = shown.find(g => g.id === preview?.id), selected = held ?? chosen;
  const related = (goal: GoalLine) => new Set([goal.id, ...linkedGoals(goal.item).map(([id]) => id)]);
  // A phone shows the chosen goal on its own page, so its list marks only what a held row links.
  const links = (wide || held) && selected && related(selected);
  useEffect(() => {
    if (!selected) return;
    const conversation = selected.item.conversation_id;
    store.ensure([...(wide ? [] : [["reports", selected.id] as const]), ...(conversation ? [["items", conversationItems(conversation)] as const] : [])]);
  }, [selected?.id, selected?.item.conversation_id, store, wide]);
  // The panel takes its focused link or button along, so the row gets the focus.
  const closeRelated = () => {
    if (solo && document.activeElement?.closest(".related-panel")) rowFocus(scroll.current, solo)?.focus({ preventScroll: true });
    nav.setSolo(null);
  };
  useLayoutEffect(() => {
    if (!solo && !preview) return;
    const release = () => setPreview(null);
    const close = (e: KeyboardEvent) => { if (e.key === "Escape" && !e.defaultPrevented) { if (preview) release(); else if (wide) closeRelated(); } };
    window.addEventListener("keydown", close);
    window.addEventListener("blur", release);
    return () => { window.removeEventListener("keydown", close); window.removeEventListener("blur", release); };
  }, [solo, preview, wide]);
  const connections = (goal: GoalLine) => <>
    <b>{goal.title}</b>
    <a href={href({ name: "goal", id: goal.id })} onClick={linkClick}>{T.results}</a>
    {[...related(goal)].map(link => link !== goal.id && model.items.has(link) && <a key={link} href={href({ name: "goal", id: link })} onClick={linkClick}>{model.items.get(link)?.title}</a>)}
    <GoalPlan item={goal.item} />
  </>;
  // A phone shows only a held row's sheet over the list; the chosen goal has its own page there.
  const panel = (goal: GoalLine, temporary: boolean) => wide
    ? <RelatedPopover key={temporary ? "preview" : "solo"} goal={goal} temporary={temporary} covered={!temporary && !!held} onClose={closeRelated} />
    : <section key="preview" class="goal-solo" data-testid="goal-solo" data-preview data-top={preview?.low || undefined}>{connections(goal)}</section>;
  const nothing = <p class="empty">{store.status("items") === "pending" ? W.loading : store.status("items") !== "ok" ? W.historyFailed : T.noGoal}</p>;
  const unread = store.status("items") === "pending" ? <p class="empty">{W.loading}</p>
    : store.status("items") === "ok" ? <p class="empty">{W.notFound}</p>
    : <p class="empty" role="status">{W.readFailed()} <button type="button" class="text-button" onClick={() => void store.invalidate([["items"]])}>{W.retry}</button></p>;
  const count = waitingCount(model), menuGoal = wide ? shown.find(g => g.id === menu) : undefined;
  const faces = <div class="goal-filters">
      <button type="button" class="goal-everyone" aria-pressed={owner === null} aria-label={T.agents} title={T.agents} onClick={() => nav.filter(null)}><MoreIcon /></button>
      {model.agents.map(a => <button key={a.id} type="button" aria-label={`${a.name} ${owner === a.id ? T.clear : T.filter}`} title={a.name} aria-pressed={owner === a.id} onClick={() => nav.filter(a.id)}><AgentMark id={a.id} /></button>)}
    </div>;
  return <nav class="goal-list" aria-label={W.goals} data-testid="goal-list" inert={page === "search"}>
    {wide && <PageHeader kind="goals-head"><h2>{W.home}</h2><FoldButton open /></PageHeader>}
    {faces}
    <TodoLink route={route} count={count} />
    {menuGoal && <GoalMenu key={menuGoal.id} goal={menuGoal} onClose={() => setMenu(null)} onRename={() => { setMenu(null); setRenaming(open => ({ ...open, [menuGoal.id]: null })); }} />}
    <div class="goals-body" ref={scroll} onScroll={e => { if (wide) nav.top.current = e.currentTarget.scrollTop; }}>
      {wide && chosen && panel(chosen, false)}
      {held && panel(held, true)}
      {groups.map(({ agent: { id, name, index }, goals: rows }) => {
        const folded = owner === id ? nav.fold : prefs.folded.includes(id);
        const top = wide ? side.stackOf(id).at(-1) : undefined;
        return <section key={id} class="goal-group">
          <div class="goal-agent" data-testid={`goal-talk-${index}`}>
            <button type="button" class="goal-fold" aria-expanded={!folded} aria-label={`${name} ${folded ? T.unfold : T.fold}`} onClick={() => owner === id ? nav.setFold(!folded) : nav.save({ folded: toggle(prefs.folded, id) })}><ChevronIcon /></button>
            <a href={href({ name: "talk", id, side: top })} onClick={e => linkClick(e, "home")} aria-label={`${name} ${W.talk}`} aria-current={route.name === "talk" && route.id === id ? "page" : undefined}>
              <AgentMark id={id} />
              <span class="goal-agent-title" data-testid="talk-name-line">
                <span class="goal-agent-name one-line">{name}</span>
                <AgentState agent={id} />
                <small>{rows.length}</small>
              </span>
              <TalkPreview agent={id} unseen={model.unseen.has(id)} />
            </a>
          </div>
          {!folded && <div class="goal-branch">{rows.map(goal => goal.id in renaming ? <RenameRow key={goal.id} goal={goal} typed={renaming[goal.id]} onText={text => setRenaming(open => ({ ...open, [goal.id]: text }))} onClose={refocus => { if (refocus) renamed.current = goal.id; setRenaming(({ [goal.id]: _, ...open }) => open); }} /> : <Row key={goal.id} goal={goal} preview={setPreview} openMenu={setMenu} menu={menu === goal.id} revealed={revealed === goal.id} onReveal={() => setRevealed(goal.id)} onHide={() => setRevealed(cur => cur === goal.id ? null : cur)} related={!!links && links.has(goal.id)} decision={decision(goal)} active={route.name === "thread" && route.id === goal.id && route.agent === id} />)}</div>}
        </section>;
      })}
      {!shown.length && nothing}
      {wide && hidden.length > 0 && <div class="goals-hidden" data-testid="goals-hidden">
        <FunnelIcon /><span>{T.hidden(hidden.map(g => g.agent.name), hidden.flatMap(g => g.goals).length)}</span>
        <button type="button" onClick={e => { e.currentTarget.closest(".goal-list")?.querySelector<HTMLElement>(".goal-everyone")?.focus(); nav.filter(null); }}>{T.clear}</button>
      </div>}
    </div>
    {!wide && page === "related" && <PhonePage title={T.related} testid="goal-related" onBack={() => nav.setSolo(null)}><div class="goal-related">{chosen ? connections(chosen) : unread}</div></PhonePage>}
  </nav>;
}
