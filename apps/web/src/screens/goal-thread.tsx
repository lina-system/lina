import { useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { newMessageId, sentMessageId, type AgentTalkHistory, type GoalItem } from "../../../client/src/api/client";
import type { Store } from "../../../client/src/data/store";
import { Glass } from "../kit/glass";
import { goalCounts } from "../../../client/src/model/card";
import { readingOf } from "../../../client/src/model/items";
import { href, linkClick, type Route } from "../router";
import { CardMark, useCards } from "../ui/card";
import { ActivityIcon, ChevronIcon } from "../ui/icons";
import { AgentMark, ErrorLine, useApp } from "../ui/parts";
import { SEP, STATE_WORD, THREAD_WORD as T, W } from "../../../client/src/words";
import { GoalTitle } from "./details";
import { goalProgress } from "./goal-list";
import { GoalOutputs } from "./results";
import { failedLine, goalStatus, keptLines, talkError, TalkControls, Thread, threadLayout, withGoalSends, type GoalSend, type ReadingPosition } from "./talk";
import { hasAttached, NO_ATTACHED, partsOf, type Attached } from "./talk-attach";
import { TalkField } from "./talk-field";

type Address = Extract<Route, { name: "thread" }>;
export function ThreadHead({ route: { id, agent } }: { route: Address }) {
  const { model, store } = useApp(), item = store.item(id) ?? model.items.get(id);
  if (item?.kind !== "goal" || item.agent !== agent) return <h1>{W.goals}</h1>;
  const name = model.names.get(agent) ?? agent;
  // The title, which a press renames, with the goal's state beside it; then the way to its progress and results and
  // the way to its agent's ordinary chat.
  return <div class="thread-head">
    <div class="thread-title"><h1><GoalTitle key={id} item={item} shown={item.title} bar /></h1><small class="one-line">{goalProgress(item)}</small></div>
    <a class="tool" href={href({ name: "goal", id })} onClick={linkClick} aria-label={T.results} title={T.results} data-testid="thread-detail"><ActivityIcon /></a>
    <a class="thread-keeper" href={href({ name: "talk", id: agent })} onClick={linkClick} aria-label={`${name} ${T.ordinary}`} title={`${name} ${T.ordinary}`}><AgentMark id={agent} /><span class="thread-label">{name}</span></a>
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
  const { store } = useApp(), status = store.status("item", id), copied = useMemo(() => store.talkCopy(`goal:${id}`) !== undefined, [store, id]);
  // The list's row stands in for the goal until the core has answered, so a conversation kept on this device shows at once and stays without the core.
  const unanswered = copied && (status === "pending" || store.unreached("item", id)), goal = store.get("item", id) ?? (unanswered ? store.item(id) : undefined);
  if (status === "pending" && !goal) return <p class="empty">{W.loading}</p>;
  if (goal?.kind !== "goal" || goal.id !== id || goal.agent !== agent || !goal.conversation_id || (!unanswered && status !== "ok")) {
    return <p class="empty" role="status">{W.historyFailed} <button class="text-button" onClick={() => void store.invalidate([["item", id]])}>{W.retry}</button></p>;
  }
  return <Conversation key={goal.conversation_id} goal={goal} />;
}

/**
 * What stands after a goal's latest answer: how far it is, with its ring, its count and what it is doing now, what
 * waits on the owner, then the goal it follows and those that follow it; under them its reports and files as cards.
 */
function ThreadContext({ goal }: { goal: GoalItem }) {
  const { model, store } = useApp(), cardFor = useCards(), { tasks_verified: done, tasks_planned: planned } = goalCounts(goal);
  const todos = model.todos.rows.filter((todo) => todo.goal_id === goal.id);
  const linked = [[goal.goal.follows, T.earlier], ...goal.goal.followed_by.map((id) => [id, T.later])]
    .flatMap(([id, word]) => { const item = id ? store.item(id) : undefined; return item?.kind === "goal" ? [{ item, word }] : []; });
  return <div class="thread-context">
    <ul class="talk-card">
      <li class="item-card is-row"><a class="item-card-row flat-row" href={href({ name: "goal", id: goal.id })} onClick={linkClick} data-testid="thread-progress">
        <CardMark card={cardFor(goal)} />
        <span class="flat-row-text"><strong>{planned ? W.progressOf(done ?? 0, planned) : STATE_WORD[readingOf(goal).state]}</strong>{goal.line && <small>{goal.line}</small>}</span>
        <ChevronIcon />
      </a></li>
      {todos.map((todo) => <li class="item-card is-row" key={todo.id}><a class="item-card-row flat-row" href={href({ name: "item", id: todo.id })} onClick={linkClick}>
        <span class={cardFor(todo).mark.kind === "question" ? "item-card-mark is-question" : "item-card-mark"} aria-hidden="true" />
        <span class="flat-row-text"><strong>{todo.title}</strong><small>{W.todos}</small></span>
        <ChevronIcon />
      </a></li>)}
      {linked.map(({ item, word }) => <li class="item-card is-row" key={item.id}><a class="item-card-row flat-row" href={href({ name: "thread", id: item.id, agent: item.agent })} onClick={linkClick} data-testid="thread-linked">
        <CardMark card={cardFor(item)} />
        <span class="flat-row-text"><strong>{item.title}</strong><small>{[word, goalProgress(item)].join(SEP)}</small></span>
        <ChevronIcon />
      </a></li>)}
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
        if (result.kind === "failed" && result.denied) { boxes.delete(store); store.credentialRefused(); }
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
      if (result.status === 401) { boxes.delete(store); store.credentialRefused(); return; }
      if (!box.sends.includes(sent)) return;
      if (!result.status || result.status >= 500 || box.text || box.reading || hasAttached(box.attached)) {
        sent.state = "unsent";
      } else {
        box.sends = box.sends.filter(s => s !== sent);
        box.text = sent.message; box.attached = sent.attached;
      }
      update({ error: talkError(result) });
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
    <p class="talk-target" data-testid="talk-target"><span class="talk-target-label">{W.sendTo}</span><span class="talk-target-name one-line">{goal.title}</span></p>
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
