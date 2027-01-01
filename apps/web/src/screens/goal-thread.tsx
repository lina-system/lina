import { useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { newMessageId, sentMessageId, type AgentTalkHistory, type GoalItem } from "../../../client/src/api/client";
import type { Store } from "../../../client/src/data/store";
import { Glass } from "../kit/glass";
import { displayGoal } from "../../../client/src/model/items";
import { duration } from "../../../client/src/time";
import { plainLine } from "../markdown";
import { referencesAsSummaries } from "../report/reference";
import { currentPath, href, linkClick, navigate, type Route } from "../router";
import { ActivityIcon, ChevronIcon } from "../ui/icons";
import { AgentMark, agentName, ErrorLine, useApp, useDismiss, useResize } from "../ui/parts";
import { SEP, THREAD_WORD as T, W } from "../../../client/src/words";
import { GoalTitle } from "./details";
import { goalProgress } from "./goal-list";
import { GoalPage } from "./goal-page";
import { failedLine, goalStatus, keptLines, talkError, TalkControls, Thread, threadLayout, withGoalSends, type GoalSend, type ReadingPosition } from "./talk";
import { hasAttached, NO_ATTACHED, partsOf, type Attached } from "./talk-attach";
import { TalkField, TalkSvg } from "./talk-field";
import type { Selection } from "./talk-quote";

const PENCIL = "M4 20l1-4.5L16.5 4a2.1 2.1 0 0 1 3 3L8 18.5zM14.5 6l3 3", MORE = "M6 12a1 1 0 1 1-2 0 1 1 0 0 1 2 0M13 12a1 1 0 1 1-2 0 1 1 0 0 1 2 0M20 12a1 1 0 1 1-2 0 1 1 0 0 1 2 0";
type Address = Extract<Route, { name: "thread" }>;
export function ThreadHead({ route: { id, agent } }: { route: Address }) {
  const { model, store, wide, now } = useApp(), item = store.item(id) ?? model.items.get(id), rename = useRef<() => void>(null), pencil = useRef<HTMLButtonElement>(null);
  if (item?.kind !== "goal" || item.agent !== agent) return <h1>{W.goals}</h1>;
  const ordinary = `${model.names.get(agent) ?? agent} ${T.ordinary}`, stands = [goalProgress(displayGoal(store.listed(), item)), duration(now - item.goal.since)];
  // The title, which a press renames, over its agent's face, its state and its start. The ways to its progress and
  // results and to its agent's ordinary chat stand in the menu, and on a phone in the header itself.
  return <div class="thread-head">
    <div class="thread-title"><h1><GoalTitle key={id} item={item} shown={item.title} bar opener={rename} returnTo={pencil} /></h1>
      <small>{wide && <AgentMark id={agent} />}<span class="one-line">{stands.join(SEP)}</span></small></div>
    {wide ? <>
      <button type="button" class="tool" ref={pencil} aria-label={T.rename} title={T.rename} onClick={() => rename.current?.()} data-testid="thread-rename"><TalkSvg d={PENCIL} /></button>
      <ThreadMenu id={id} agent={agent} ordinary={ordinary} />
    </> : <>
      <a class="tool" href={href({ name: "goal", id })} onClick={linkClick} aria-label={T.results} title={T.results} data-testid="thread-detail"><ActivityIcon /></a>
      <a class="thread-keeper" href={href({ name: "talk", id: agent })} onClick={linkClick} aria-label={ordinary} title={ordinary}><AgentMark id={agent} /></a>
    </>}
  </div>;
}

function ThreadMenu({ id, agent, ordinary }: { id: string; agent: string; ordinary: string }) {
  const [open, setOpen] = useState(false), menu = useRef<HTMLDivElement>(null), opener = useRef<HTMLButtonElement>(null);
  const close = () => { if (menu.current?.contains(document.activeElement)) opener.current?.focus(); setOpen(false); };
  // The header stays beside the detail a link opens, so following one closes the menu, as tabbing out of it does.
  const go = (event: MouseEvent) => { linkClick(event); close(); };
  useDismiss(open, close, { ref: menu, preventDefault: true });
  return <div class="thread-menu" ref={menu} onFocusOut={(event) => { const to = event.relatedTarget as Node | null; if (to && !event.currentTarget.contains(to)) setOpen(false); }}>
    <button type="button" class="tool" ref={opener} aria-label={T.menu} title={T.menu} aria-expanded={open} onClick={() => setOpen(!open)} data-testid="thread-menu"><TalkSvg d={MORE} /></button>
    {open && <div class="popover">
      <a href={href({ name: "goal", id })} onClick={go} data-testid="thread-detail"><ActivityIcon />{T.results}</a>
      <a href={href({ name: "talk", id: agent })} onClick={go}><AgentMark id={agent} />{ordinary}</a>
    </div>}
  </div>;
}

interface Mailbox {
  readonly position: ReadingPosition; /** How far down a wide window's page was read. */ page?: number;
  text: string; attached: Attached; selection?: Selection; reading: number; sends: GoalSend[]; error?: string;
  view?: { redraw(): void; refresh(): void };
}
// A late completion can update a reopened thread, never the view that replaced it.
const boxes = new WeakMap<Store, Map<string, Mailbox>>();
export const clearGoalDrafts = (store: Store) => boxes.delete(store);
export interface KeptGoalDraft extends Pick<Mailbox, "text" | "attached" | "selection" | "sends" | "error"> { readonly key: string; }
export const goalDraftsBusy = (store: Store) => [...(boxes.get(store)?.values() ?? [])].some((box) => box.reading > 0 || box.sends.some((s) => s.state === "sending"));
export const keptGoalDrafts = (store: Store): KeptGoalDraft[] => [...(boxes.get(store) ?? [])]
  .map(([key, { text, attached, selection, sends, error }]) => ({ key, text, attached, selection, error, sends: sends.filter((s) => s.state === "unsent") }))
  .filter((kept) => kept.text || hasAttached(kept.attached) || kept.sends.length > 0);
export const restoreGoalDrafts = (store: Store, kept: readonly KeptGoalDraft[]) =>
  boxes.set(store, new Map(kept.map(({ key, ...draft }) => [key, { ...draft, position: {}, reading: 0 }])));
function mailbox(store: Store, goal: GoalItem) {
  const key = JSON.stringify([goal.agent, goal.id, goal.conversation_id]);
  const all = boxes.get(store) ?? new Map<string, Mailbox>();
  boxes.set(store, all);
  const box: Mailbox = all.get(key) ?? { position: {}, text: "", attached: NO_ATTACHED, reading: 0, sends: [] };
  all.set(key, box);
  return box;
}

export function GoalThread({ route: { id, agent, talk } }: { route: Address }) {
  const { store } = useApp(), status = store.status("item", id), copied = useMemo(() => store.talkCopy(`goal:${id}`) !== undefined, [store, id]);
  // The list's row stands in for the goal until the core has answered, so a conversation kept on this device shows at once and stays without the core.
  const unanswered = copied && (status === "pending" || store.unreached("item", id)), goal = store.get("item", id) ?? (unanswered ? store.item(id) : undefined);
  if (status === "pending" && !goal) return <p class="empty">{W.loading}</p>;
  if (goal?.kind !== "goal" || goal.id !== id || goal.agent !== agent || !goal.conversation_id || (!unanswered && status !== "ok")) {
    return <p class="empty" role="status">{W.historyFailed} <button class="text-button" onClick={() => void store.invalidate([["item", id]])}>{W.retry}</button></p>;
  }
  return <Conversation key={goal.conversation_id} goal={displayGoal(store.listed(), goal)} open={talk === true} />;
}

/** The least width that holds the page and its conversation side by side; a narrower pane shows the open conversation alone. */
const BESIDE = 700;

/** A goal's page and its message field, with its conversation folded or, when its address says so, open beside the page. */
function Conversation({ goal, open }: { goal: GoalItem; open: boolean }) {
  const { id, agent, conversation_id } = goal, { model, store, wide, now } = useApp();
  const [history, setHistory] = useState<AgentTalkHistory | null>(null), [failed, setFailed] = useState(false);
  const copy = useMemo(() => { const kept = store.talkCopy(`goal:${id}`); return kept?.history.agent === agent && kept.history.session_id === conversation_id ? kept : undefined; }, [store, id, agent, conversation_id]);
  const [away, setAway] = useState(false), [, change] = useState(0), jumpSlot = useRef<HTMLDivElement>(null);
  const [box] = useState(() => mailbox(store, goal));
  const changes = store.talkWindowChanges(agent);
  useLayoutEffect(() => {
    let generation = 0, timer = 0;
    const refresh = async () => {
      const current = ++generation;
      window.clearTimeout(timer);
      const result = await store.readTalk(`goal:${id}`);
      if (current !== generation) return;
      setAway(result.kind === "failed" && result.offline);
      if (result.kind !== "data" || result.data.agent !== agent || result.data.session_id !== conversation_id) {
        if (result.kind === "failed" && result.denied) store.credentialRefused();
        setFailed(true); setHistory(null); return;
      }
      const data = result.data;
      const ids = new Set(data.messages.filter(m => m.role === "user").map(m => m.id));
      const confirmed = (s: GoalSend) => ids.has(sentMessageId(agent, s.key));
      if (box.sends.some(s => s.state === "unsent" && confirmed(s))) box.error = undefined;
      box.sends = box.sends.filter(s => !confirmed(s));
      setHistory(data); setFailed(false);
      // The core is back, so the goal that could not be read is read now.
      if (store.unreached("item", id)) void store.invalidate([["item", id]]);
      if (data.messages.some(m => m.state === "running" || m.state === "queued")) timer = window.setTimeout(refresh, 1200);
    };
    box.view = { redraw: () => change(n => n + 1), refresh };
    void refresh();
    return () => { generation++; window.clearTimeout(timer); box.view = undefined; };
  }, [box, store, changes]);

  const section = useRef<HTMLElement>(null), page = useRef<HTMLDivElement>(null), fold = useRef<HTMLButtonElement>(null), bar = useRef<HTMLAnchorElement>(null), was = useRef(open), pressed = useRef(false);
  const pageTo = { name: "thread", agent, id } as const, talkTo = { ...pageTo, talk: true } as const;
  useResize(() => section.current, () => { const el = section.current; if (el) el.dataset.pair = String(el.clientWidth >= BESIDE); }, []);
  // A late scroll event on a detached page reports zero. Save the visible page before it leaves instead.
  const keepPage = () => {
    const el = page.current;
    if (el?.getClientRects().length) box.page = el.scrollTop;
  };
  useLayoutEffect(() => {
    if (!wide) return; // The phone shell keeps its own place.
    if (page.current && box.page) page.current.scrollTop = box.page;
    return keepPage;
  }, [wide, box]);
  // The control that folds stands where the one that opens did not, so the focus goes from one to the other.
  useLayoutEffect(() => {
    if (was.current === open) return;
    was.current = open;
    if (wide && pressed.current) (open ? fold : bar).current?.focus({ preventScroll: true });
    pressed.current = false;
  }, [open]);
  const foldTalk = () => { pressed.current = true; navigate(pageTo, { replace: !currentPath().includes(href(pageTo)) }); };

  const writable = () => !!history && !store.denied && store.status("item", id) === "ok" && goalStatus(store, agent, id) === "open" &&
    store.get("items")?.items.some(item => item.id === id && item.conversation_id === conversation_id) &&
    store.get("item", id)?.conversation_id === conversation_id;
  const pending = () => box.sends.some(s => s.state === "sending");
  const update = (patch: Partial<Mailbox>) => { Object.assign(box, patch); box.view?.redraw(); };
  const deliver = async (sent: GoalSend) => {
    sent.state = "sending"; update({ error: undefined });
    const result = await store.source.talk(id, sent.request);
    if (!result.ok) {
      if (!box.sends.includes(sent)) return;
      // An earlier try of a message sent again may have reached the core, so a refused token leaves it its id.
      const refused = result.status === 401;
      if (refused || !result.status || result.status >= 500 || box.text || box.reading || hasAttached(box.attached)) {
        sent.state = "unsent";
      } else {
        box.sends = box.sends.filter(s => s !== sent);
        box.text = sent.message; box.attached = sent.attached;
      }
      update({ error: refused ? undefined : talkError(result) });
      if (refused) return store.credentialRefused();
      if (result.status === 409 || !result.status) box.view?.refresh();
      return;
    }
    sent.state = "sent"; box.view?.redraw();
    // The item history owns both sides of the exchange, including queued and duplicate deliveries.
    try {
      for await (const event of result.events) {
        if (event.event === "talk.started") box.view?.refresh();
        if (event.event === "error") update({ error: failedLine(event.data) });
        if (event.event === "run.failed" || event.event === "run.cancelled") update({ error: W.talkFailed });
      }
    } catch { update({ error: W.historyFailed }); }
    box.view?.refresh();
  };
  const send = () => {
    const message = box.text.trim(), attached = box.attached;
    if (!history || !box.view || !writable() || box.reading || pending() || (!message && !hasAttached(attached))) return;
    const key = newMessageId();
    const sent: GoalSend = { key, goal: id, message, attached, state: "sending", at: Date.now() / 1000, after: history.messages.at(-1)?.id ?? null,
      request: { id: key, expected_agent: agent, parts: partsOf(message, attached), after_this: false } };
    box.sends.push(sent); box.text = ""; box.attached = NO_ATTACHED;
    void deliver(sent);
    // What becomes of a message shows in the conversation, so sending one opens it.
    if (!open) navigate(talkTo);
  };
  const resend = (key: string) => {
    const sent = box.sends.find(s => s.key === key && s.state === "unsent");
    if (sent && writable() && !pending()) void deliver(sent);
  };
  const showsCopy = !history && copy !== undefined && (!failed || away), shown = history ?? (showsCopy ? copy.history : null);
  const unread = shown ? null : <p class="empty" role="status">{failed ? <>{W.historyFailed} <button class="text-button" onClick={() => box.view?.refresh()}>{W.retry}</button></> : W.loading}</p>;
  const lines = shown ? withGoalSends(keptLines(shown, showsCopy ? copy.skipped : 0), box.sends) : [], layout = threadLayout(lines, store, now);
  const unsent = box.sends.some((s) => s.state === "unsent"), last = lines.filter((line) => line.text.trim()).at(-1);
  const says = unsent ? W.talkUnsentTurn : last && [!last.mine && `${agentName(model, agent)}:`, plainLine(referencesAsSummaries(last.text))].filter(Boolean).join(" ");
  const composer = writable() ? <TalkField agent={agent} goal={id} className={wide ? "agent-talk-form" : "agent-talk-form glass"} placeholder={W.talkFieldGoal(goal.title)} text={box.text} attached={box.attached} reading={box.reading}
    onText={text => update({ text })} onAttached={change => update({ attached: change(box.attached) })} onFiles={() => change => update({ attached: change(box.attached) })}
    selection={box.selection} onSelection={(selection, shown) => { if (box.text === shown) box.selection = selection; }} onReading={delta => update({ reading: box.reading + delta })}
    onRefuse={error => update({ error })} posting={pending()} onSend={send} onEnter={send}
    open={false} streaming={false} afterThis={false} onAfterThis={() => {}} onStop={() => {}}>
    <p class="talk-target" data-testid="talk-target"><span class="talk-target-label">{W.sendTo}</span><span class="talk-target-name thread-to one-line">{goal.title}</span></p>
    <ErrorLine line={box.error} />{wide ? null : <Glass radius={20} />}
  </TalkField> : unread ?? (showsCopy ? <p class="empty" role="status" data-testid="talk-copy">{failed ? <>{W.talkCopyOnly} <button class="text-button" onClick={() => box.view?.refresh()}>{W.retry}</button></> : W.talkCopyFetching}</p> : <p class="empty" role="status">{T.unavailable}</p>);
  // A phone shows one of the two at a time, and Back leads from the conversation to the page.
  return <section class="agent-talk goal-screen" ref={section} aria-label={`${goal.title} ${W.talk}`} data-open={open || undefined} data-testid="goal-thread">
    {(wide || !open) && <div class="goal-page" ref={page} onScroll={wide ? keepPage : undefined}><GoalPage goal={goal} told={shown?.messages.filter((m) => m.role === "user").length ?? 0} /></div>}
    {open && wide && <div class="goal-talk-head"><h2>{T.talk}</h2><button type="button" class="text-button" ref={fold} aria-expanded="true" onClick={foldTalk} data-testid="goal-talk-fold">{T.foldTalk}</button></div>}
    {open && <div class="agent-talk-turns">
      {lines.length > 0 && <Thread lines={lines} position={box.position} historyPending={false} partial={showsCopy} layout={layout} jumpSlot={jumpSlot} agent={agent} onResend={resend} />}
    </div>}
    <TalkControls jumpSlot={jumpSlot} above={open}>
      {open ? layout.approval : <a class="goal-talk-bar" ref={bar} href={href(talkTo)} aria-expanded="false" onClick={(event) => { pressed.current = true; linkClick(event); }} data-testid="goal-talk-open">
        <strong>{T.talk}</strong><span class="one-line">{says}</span><ChevronIcon />
      </a>}
      {composer}
    </TalkControls>
  </section>;
}
