import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { newMessageId, sentMessageId, type AgentTalkHistory, type GoalItem } from "../../../client/src/api/client";
import type { Store } from "../../../client/src/data/store";
import { Glass } from "../kit/glass";
import { displayGoal } from "../../../client/src/model";
import { goalCounts } from "../../../client/src/model/card";
import type { GoalStep } from "../../../client/src/model/goal-plan";
import { answerRefused, itemOpen, latestRun, readingOf } from "../../../client/src/model/items";
import { todoTitle } from "../../../client/src/model/todos";
import { clockAt, dateClock, duration } from "../../../client/src/time";
import { href, linkClick, type Route } from "../router";
import { CardMark, useCards } from "../ui/card";
import { ActivityIcon, ChevronIcon, DoneIcon, LockIcon } from "../ui/icons";
import { AgentMark, ErrorLine, useApp, useDismiss } from "../ui/parts";
import { AUTOMATION, READING_WORD, SEP, STATE_WORD, stateLabel, STOP_WAIT, THREAD_WORD as T, W } from "../../../client/src/words";
import { GoalTitle } from "./details";
import { goalProgress } from "./goal-list";
import { useGoalSteps } from "./goal-plan";
import { GoalOutputs } from "./results";
import { failedLine, goalStatus, keptLines, talkError, TalkControls, Thread, threadLayout, withGoalSends, type GoalSend, type ReadingPosition } from "./talk";
import { hasAttached, NO_ATTACHED, partsOf, type Attached } from "./talk-attach";
import { TalkField, TalkSvg } from "./talk-field";

const DISC = "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0";
const ASKS = `${DISC}M9.1 9a3 3 0 0 1 5.8 1c0 2-3 2.4-3 4M12 17.2v.1`, CLOCK = `${DISC}M12 7v5l3.5 2`, BARRED = `${DISC}M5.8 5.8l12.4 12.4`;
const UNDERWAY = "M21 12a9 9 0 1 1-6.2-8.6", PENCIL = "M4 20l1-4.5L16.5 4a2.1 2.1 0 0 1 3 3L8 18.5zM14.5 6l3 3", MORE = "M6 12a1 1 0 1 1-2 0 1 1 0 0 1 2 0M13 12a1 1 0 1 1-2 0 1 1 0 0 1 2 0M20 12a1 1 0 1 1-2 0 1 1 0 0 1 2 0";
type Address = Extract<Route, { name: "thread" }>;
export function ThreadHead({ route: { id, agent } }: { route: Address }) {
  const { model, store, wide, now } = useApp(), item = store.item(id) ?? model.items.get(id), rename = useRef<() => void>(null), pencil = useRef<HTMLButtonElement>(null);
  if (item?.kind !== "goal" || item.agent !== agent) return <h1>{W.goals}</h1>;
  const ordinary = `${model.names.get(agent) ?? agent} ${T.ordinary}`, stands = [goalProgress(displayGoal(model.goals, item)), duration(now - item.goal.since)];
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
  readonly position: ReadingPosition;
  text: string; attached: Attached; reading: number; sends: GoalSend[]; error?: string;
  view?: { redraw(): void; refresh(): void };
}
// A late completion can update a reopened thread, never the view that replaced it.
const boxes = new WeakMap<Store, Map<string, Mailbox>>();
export const clearGoalDrafts = (store: Store) => boxes.delete(store);
export interface KeptGoalDraft extends Pick<Mailbox, "text" | "attached" | "sends" | "error"> { readonly key: string; }
export const goalDraftsBusy = (store: Store) => [...(boxes.get(store)?.values() ?? [])].some((box) => box.reading > 0 || box.sends.some((s) => s.state === "sending"));
export const keptGoalDrafts = (store: Store): KeptGoalDraft[] => [...(boxes.get(store) ?? [])]
  .map(([key, { text, attached, sends, error }]) => ({ key, text, attached, error, sends: sends.filter((s) => s.state === "unsent") }))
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

export function GoalThread({ route: { id, agent } }: { route: Address }) {
  const { store, model } = useApp(), status = store.status("item", id), copied = useMemo(() => store.talkCopy(`goal:${id}`) !== undefined, [store, id]);
  // The list's row stands in for the goal until the core has answered, so a conversation kept on this device shows at once and stays without the core.
  const unanswered = copied && (status === "pending" || store.unreached("item", id)), goal = store.get("item", id) ?? (unanswered ? store.item(id) : undefined);
  if (status === "pending" && !goal) return <p class="empty">{W.loading}</p>;
  if (goal?.kind !== "goal" || goal.id !== id || goal.agent !== agent || !goal.conversation_id || (!unanswered && status !== "ok")) {
    return <p class="empty" role="status">{W.historyFailed} <button class="text-button" onClick={() => void store.invalidate([["item", id]])}>{W.retry}</button></p>;
  }
  return <Conversation key={goal.conversation_id} goal={displayGoal(model.goals, goal)} />;
}

/** One row of the card after a thread's latest answer: a mark on a tint, a title over a small line, and the way in. */
function ThreadRow({ to, testid, tone, mark, title, line }: { to: Route; testid?: string; tone?: "asks" | "lost"; mark: ComponentChildren; title: string; line: string }) {
  return <li><a class="flat-row" href={href(to)} onClick={linkClick} data-testid={testid}>
    <span class="thread-mark" data-tone={tone}>{mark}</span>
    <span class="flat-row-text"><strong>{title}</strong>{line && <small>{line}</small>}</span>
    <ChevronIcon />
  </a></li>;
}

/** A goal's ring, or the mark of work under way while a running goal has no count to draw. */
function GoalMark({ goal }: { goal: GoalItem }) {
  const cardFor = useCards(), { tasks_verified: done, tasks_planned: planned } = goalCounts(goal);
  return !(done !== null && planned) && readingOf(goal).state === "in_progress" ? <TalkSvg d={UNDERWAY} /> : <CardMark card={cardFor(goal)} />;
}

/** What a goal does next: its first unfinished step with how it stands, else the line its agent wrote. */
function nextLine(goal: GoalItem, steps: readonly GoalStep[], names: ReadonlyMap<string, string>, now: number): string {
  const { waits } = goal.goal, step = itemOpen(goal) ? steps.find(({ item, state }) => state !== "done" && item.state !== "dropped") : undefined;
  const limit = waits.find(({ kind, task, until }) => kind === "queued" && !task && until !== undefined && until > now)?.until ?? step?.until;
  const held = limit && limit > now ? W.talkLimitUntil(clockAt(limit, now)) : null;
  if (!step) return [held, goal.line].filter(Boolean).join(SEP);
  const review = latestRun(step.item)?.review_deadline;
  if (!held && review && review > now) return [step.item.title, READING_WORD.verifying, T.until(clockAt(review, now))].join(SEP);
  const taker = names.get(waits.find(({ kind, task }) => kind === "handed" && task === step.item.title)?.doer ?? "");
  return [step.item.title, held ?? (taker ? W.preparer(taker) : stateLabel(step.state, step.reason))].join(SEP);
}

/**
 * The follow-ups the agent keeps for this goal, its steps and its to-dos (lina#2215): while the goal is open, one still
 * waiting says why and when it looks again; one that ended as unattainable says so with its evidence and what could be
 * done instead, also once the goal has ended. A list that could not be read says that.
 */
function GoalChecks({ goal }: { goal: GoalItem }) {
  const { store } = useApp(), { id, agent } = goal, { records } = useGoalSteps(goal), status = store.status("automations", agent);
  const own = new Set([`goal:${id}`, ...[...records, ...store.listed()].filter((item) => item.goal_id === id).map((item) => `${item.kind}:${item.id}`)]);
  const checks = (store.get("automations", agent)?.automations ?? []).filter((each) => each.kind === "follow_up" && own.has(`${each.target_kind}:${each.target_id}`));
  return <>
    {checks.map((check) => {
      const lost = check.end_reason === "unattainable";
      if (!lost && !(check.state === "waiting" && itemOpen(goal))) return null;
      const line = lost ? [T.unattainable, check.end_evidence, check.end_alternatives?.length && T.alternatives(check.end_alternatives)]
        : [check.external_wait_reason ?? AUTOMATION.waiting, check.next_run !== null && `${AUTOMATION.next} ${dateClock(check.next_run)}`];
      return <ThreadRow key={check.id} to={{ name: "talk", id: agent, side: { kind: "automation", id: check.id } }} testid="thread-check" tone={lost ? "lost" : undefined}
        mark={<TalkSvg d={lost ? BARRED : CLOCK} />} title={check.name} line={line.filter(Boolean).join(SEP)} />;
    })}
    {status !== "ok" && status !== "pending" && <li class="flat-row" role="status" data-testid="thread-checks-unread">
      <span class="thread-mark"><TalkSvg d={CLOCK} /></span>
      <span class="flat-row-text"><strong>{AUTOMATION.follow_up}</strong><small>{W.readFailed()}</small></span>
      <button type="button" class="text-button" onClick={() => void store.invalidate([["automations", agent]])}>{W.retry}</button>
    </li>}
  </>;
}

/**
 * What stands after a goal's latest answer, as rows of one card: how far it is and its next step, what waits on the
 * owner, what is being followed up, then the goals linked to it. Its reports and files stand under it as cards.
 */
function ThreadContext({ goal }: { goal: GoalItem }) {
  const { model, store, now } = useApp(), cardFor = useCards(), { steps, unread } = useGoalSteps(goal);
  const { tasks_verified: done, tasks_planned: planned } = goalCounts(goal), counted = done !== null && planned;
  const stopped = goal.state === "stopped";
  const todos = model.todos.rows.filter((todo) => todo.goal_id === goal.id);
  // A goal the core does not give this person has no item, so it leaves no row and no word that it exists.
  const children = goal.goal.finish?.delegated.map((part) => part.goal) ?? [];
  useEffect(() => store.ensure(children.map((id) => ["item", id])), [store, children.join()]);
  const linked = [[goal.goal.follows, T.earlier], ...children.map((id) => [id, T.child]), ...goal.goal.followed_by.map((id) => [id, T.later])]
    .flatMap(([id, word]) => { const item = id ? store.item(id) : undefined; return item?.kind === "goal" ? [{ item: displayGoal(model.goals, item), word }] : []; });
  return <div class="thread-context">
    <ul class="thread-rows">
      <ThreadRow to={{ name: "goal", id: goal.id }} testid="thread-progress" mark={<GoalMark goal={goal} />}
        title={stopped ? goalProgress(goal) : counted ? W.progressOf(done, planned) : STATE_WORD[readingOf(goal).state]}
        line={stopped ? "" : (planned && unread) || nextLine(goal, counted || !goal.line ? steps : [], model.names, now)} />
      {todos.map((todo) => {
        // A wait that only a read can end takes no answer, so its row does not call it a question (lina#856).
        const approval = Boolean(todo.todo.approval), asks = answerRefused(todo) !== "no_answer" && (approval || cardFor(todo).mark.kind === "question");
        return <ThreadRow key={todo.id} to={{ name: "item", id: todo.id }} tone={asks ? "asks" : undefined} mark={approval ? <LockIcon /> : asks ? <TalkSvg d={ASKS} /> : <DoneIcon />}
          title={todoTitle(todo, goal.title)} line={asks ? [W.todos, approval ? STOP_WAIT.feedback : T.asked].join(SEP) : W.todos} />;
      })}
      <GoalChecks goal={goal} />
      {linked.map(({ item, word }) => <ThreadRow key={item.id} to={{ name: "thread", id: item.id, agent: item.agent }} testid="thread-linked" mark={<GoalMark goal={item} />}
        title={item.title} line={[word, goalProgress(item)].join(SEP)} />)}
    </ul>
    <GoalOutputs item={goal} />
  </div>;
}

function Conversation({ goal }: { goal: GoalItem }) {
  const { id, agent, conversation_id } = goal, { store, wide, now } = useApp();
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
  };
  const resend = (key: string) => {
    const sent = box.sends.find(s => s.key === key && s.state === "unsent");
    if (sent && writable() && !pending()) void deliver(sent);
  };
  const showsCopy = !history && copy !== undefined && (!failed || away), shown = history ?? (showsCopy ? copy.history : null);
  if (!shown) return <p class="empty" role="status">{failed ? <>{W.historyFailed} <button class="text-button" onClick={() => box.view?.refresh()}>{W.retry}</button></> : W.loading}</p>;
  const lines = withGoalSends(keptLines(shown, showsCopy ? copy.skipped : 0), box.sends), layout = threadLayout(lines, store, now);
  const composer = writable() ? <TalkField agent={agent} goal={id} className={wide ? "agent-talk-form" : "agent-talk-form glass"} placeholder={W.talkFieldGoal(goal.title)} text={box.text} attached={box.attached} reading={box.reading}
    onText={text => update({ text })} onAttached={attached => update({ attached })} onReading={delta => update({ reading: box.reading + delta })}
    onRefuse={error => update({ error })} posting={pending()} onSend={send} onEnter={send}
    open={false} streaming={false} afterThis={false} onAfterThis={() => {}} onStop={() => {}}>
    <p class="talk-target" data-testid="talk-target"><span class="talk-target-label">{W.sendTo}</span><span class="talk-target-name thread-to one-line">{goal.title}</span></p>
    <ErrorLine line={box.error} />{wide ? null : <Glass radius={20} />}
  </TalkField> : showsCopy ? <p class="empty" role="status" data-testid="talk-copy">{failed ? <>{W.talkCopyOnly} <button class="text-button" onClick={() => box.view?.refresh()}>{W.retry}</button></> : W.talkCopyFetching}</p> : <p class="empty" role="status">{T.unavailable}</p>;
  return <section class="agent-talk" aria-label={`${goal.title} ${W.talk}`} data-testid="goal-thread">
    <div class="agent-talk-turns">
      {lines.length > 0 && <Thread lines={lines} position={box.position} historyPending={false} partial={showsCopy} layout={layout} jumpSlot={jumpSlot} agent={agent} onResend={resend} />}
      <ThreadContext goal={goal} />
    </div>
    <TalkControls jumpSlot={jumpSlot}>{layout.approval}{composer}</TalkControls>
  </section>;
}
