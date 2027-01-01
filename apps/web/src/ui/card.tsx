import type { ComponentChildren } from "preact";
import { useEffect, useId, useState } from "preact/hooks";
import type { Item } from "../../../client/src/api/client";
import { Glass } from "../kit/glass";
import { cardOf, optionAnswer, type Card } from "../../../client/src/model/card";
import { assignedOther, displayGoal, itemOpen, ownTodo } from "../../../client/src/model/items";
import { heldQuestion } from "../../../client/src/model/todos";
import { dayLabel, dueLabel } from "../../../client/src/time";
import { DETAIL_WORD, PUSH_RECOMMEND, SEP, W } from "../../../client/src/words";
import { useActions } from "./actions";
import { KoreanInput } from "../korean-input";
import { SendButton } from "../screens/comments";
import { ResultFace } from "../screens/desk-revision";
import { agentColor, AgentMark, agentName, ErrorLine, Refused, refusedProps, useApp } from "./parts";
import { PreparedLines } from "./prepared";
import { useOpen } from "./side-nav";

export function useCards(): (item: Item) => Card {
  const { model, store } = useApp(), actions = useActions(), rows = store.listed();
  return (item) => cardOf(item, { rows, names: model.names, today: model.today, ticked: actions.ticked(item.id) });
}

const HelpMark = () => <svg class="item-card-help" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="10" /><path d="M9.1 9a3 3 0 0 1 5.8 1c0 2-3 3-3 3M12 17h.01" /></svg>;

/** The item a card in the chat stands for, read on its own when the lists do not hold it. */
export function useCardItem(id: string | undefined): Item | undefined {
  const { store } = useApp();
  const listed = store.listed().find((row) => row.id === id), read = Boolean(store.get("items") && store.final());
  useEffect(() => {
    if (id !== undefined && read && !listed) store.ensure([["item", id]]);
  }, [id, read, Boolean(listed)]);
  return listed ?? (id === undefined ? undefined : store.get("item", id));
}

/** `target`: a goal with no count shows the goal's own icon in place of the dash. */
export function CardMark({ card, target = false }: { card: Card; target?: boolean }) {
  const { model } = useApp();
  const actions = useActions(), why = useId();
  const { mark } = card;
  if (mark.kind === "checkbox") {
    return (
      <>
        <button type="button" class={`item-card-mark is-checkbox${mark.ticked ? " is-done" : ""}`} aria-pressed={mark.ticked} aria-label={W.markDone(card.title)} {...refusedProps(card.refused !== null, why)} onClick={() => { if (card.refused === null) actions.tick(card.id); }} />
        <Refused id={why} line={card.refused && W.answerRefused[card.refused]} />
      </>
    );
  }
  if (mark.kind === "ring") {
    const agent = model.agents.find((each) => each.id === card.agent);
    // No count draws no circle at all, so it reads neither as 0% nor as a question's dashed circle.
    if (mark.part === null) {
      if (target) return <svg class="item-card-ring is-unknown is-target" viewBox="0 0 24 24" role="img" aria-label={W.progressUnknown}><circle cx="12" cy="12" r="10" /><circle cx="12" cy="12" r="6" /><circle cx="12" cy="12" r="2" /></svg>;
      return <svg class="item-card-ring is-unknown" viewBox="0 0 20 20" role="img" aria-label={W.progressUnknown}><line x1="6" y1="10" x2="14" y2="10" class="item-card-ring-dash" /></svg>;
    }
    return (
      <svg class="item-card-ring" viewBox="0 0 20 20" role="img" aria-label={W.progressPercent(mark.part)} style={agent ? { "--dot": agentColor(agent) } : undefined}>
        <circle cx="10" cy="10" r="8" class="item-card-ring-track" />
        {mark.part ? <circle cx="10" cy="10" r="8" class="item-card-ring-fill" pathLength={1} stroke-dasharray={`${mark.part} 1`} transform="rotate(-90 10 10)" /> : null}
      </svg>
    );
  }
  if (mark.kind === "agent") return <span class="item-card-mark is-agent"><AgentMark id={card.agent} /></span>;
  return <span class={`item-card-mark is-${mark.kind === "task" ? `task is-${mark.step}` : mark.kind}`} aria-hidden="true" />;
}

/** Where a question without options is answered. What was typed stays until the core has taken it. */
export function OwnAnswer({ card }: { card: Card }) {
  const actions = useActions(), busy = actions.cardBusy(card.id), why = useId(), [text, setText] = useState("");
  const refused = card.refused !== null, answer = text.trim();
  return (
    <>
      <form class="comment-form item-card-write" data-testid="own-answer" onSubmit={(event) => { event.preventDefault(); if (answer && !busy && !refused) void actions.choose(card.id, { text: answer }); }}>
        <KoreanInput label={W.answerField} value={text} onValue={setText} refusedWhy={refused ? why : undefined} inline />
        {/* The chat has a send button of its own on the same screen. */}
        <SendButton busy={busy} empty={refused || !answer} label={W.answerSend} />
      </form>
      <Refused id={why} line={card.refused && W.answerRefused[card.refused]} />
    </>
  );
}

/**
 * A goal's card in its agent's chat offers to be quoted (lina#800): pressed, the chat's next message goes to that goal,
 * pressed again, it no longer does. Only the chat passes `quote`, so no other card, list or detail ever sets the target.
 */
export interface CardQuote { readonly quoted: boolean; readonly toggle: () => void }

/** `attached` is given only by a thread: whether the card stands under its agent's words. `reasonShown`: the place around
 *  the card gives the question's reason itself. */
export function ItemCard({ id, docked = false, dockLabel, selected = false, reasonShown = false, attached, quote }: { id: string; docked?: boolean; dockLabel?: ComponentChildren; selected?: boolean; reasonShown?: boolean; attached?: boolean; quote?: CardQuote }) {
  const [opened, setOpened] = useState<string | null>(null);
  const { model, store, now, wide } = useApp(), actions = useActions(), openItem = useOpen(), cardFor = useCards(), item = useCardItem(id), why = useId();
  // The docked card is glass only on a phone, where the thread scrolls under it; on a wide window it is a flat panel.
  const glass = docked && !wide;
  if (!item) return null;
  if (heldQuestion(item) && !selected && opened !== id) {
    return <button type="button" class="text-button" data-item={id} data-testid="open-question" onClick={() => setOpened(id)}>{DETAIL_WORD.openQuestion}</button>;
  }
  const card = cardFor(item);
  const { file } = card;
  const busy = actions.cardBusy(id);
  const deadline = item.kind === "todo" && card.approval ? item.todo.approval?.data?.valid_until : undefined;
  const left = deadline === undefined ? null : typeof deadline === "number" ? Math.ceil(deadline - now) : 0;
  // An open question or approval is a card of words and buttons with no mark; every other card is a row behind its mark.
  const asks = card.mark.kind === "question";
  // The person's own to-do. Under its agent's words it is a light part of them, unless it carries what was prepared.
  const own = item.kind === "todo" && ownTodo(item), light = own && attached && !assignedOther(item) && !item.todo.prepared;
  const line = own && wide;
  // Only an open to-do is late; a finished one keeps its day.
  const late = Boolean(item.due && item.due < model.today && !card.struck), day = item.due && (card.struck ? dayLabel(item.due) : dueLabel(item.due, model.today));
  const tone = card.struck ? "" : late ? " is-overdue" : day === W.dueToday || day === W.dueTomorrow ? " is-today" : "";
  const goal = line && item.kind === "todo" && item.goal_id ? store.listed().find((row) => row.id === item.goal_id)?.title : undefined;
  const face = (item.kind === "todo" && assignedOther(item)) || item.agent;
  // In a wide thread a question with nothing to choose from is one row.
  const plain = asks && wide && attached !== undefined && !card.options.length && !card.approval;
  const reason = card.reason && !reasonShown ? <span class="item-card-reason">{card.reason}</span> : null;
  const look = [card.folded && "is-folded", card.struck && "is-struck", asks && "is-question", card.approval && "is-approval", !asks && !card.folded && "is-row", own && "is-todo", item.kind === "goal" && "is-goal", plain && "is-plain", light && "is-attached", docked && "is-docked", glass && "glass"].filter(Boolean).join(" ");
  return (
    <div class={look ? `item-card ${look}` : "item-card"} data-testid="item-card" data-item={id} role={card.folded ? "group" : undefined} aria-label={card.folded ? (card.status ? `${card.title}${SEP}${card.status}` : card.title) : undefined}>
      {glass ? <Glass radius={14} /> : null}
      <div class="item-card-row">
        {plain ? <HelpMark /> : asks ? null : <CardMark card={card} target={wide && attached !== undefined} />}
        <span class="item-card-text">
          {dockLabel}
          {card.above && !plain ? <span class={`item-card-above one-line${card.judgement ? " is-judgement" : ""}`}><HelpMark />{card.above}</span> : null}
          {selected ? <span class="item-card-title">{card.title}</span> : <button type="button" class="item-card-title" onClick={() => openItem({ kind: "item", id: item.id })}>{card.title}</button>}
          {card.above && plain ? <span class="item-card-above one-line">{card.above}</span> : null}
          {asks && !plain ? null : reason}
          {card.approval?.line ? <span class={`item-card-command${card.approval.code ? " is-code" : ""}`}>{card.approval.line}</span> : null}
          {card.folded ? (
            card.status ? <span class="item-card-answer">{card.status}</span> : null
          ) : line ? null : card.status || left !== null ? (
            <span class="item-card-status"><span class={card.approval?.wraps || left !== null ? undefined : "one-line"}>{[card.status, left !== null && W.approvalTime(left)].filter(Boolean).join(SEP)}</span></span>
          ) : null}
        </span>
        {goal ? <span class="item-card-goal one-line" title={goal}>{goal}</span> : null}
        {line ? <span class="item-card-due">{day ? <span class={`due-date${tone}`}>{day}</span> : null}<span role="img" aria-label={agentName(model, face)}><AgentMark id={face} /></span></span> : null}
        {quote && !docked && item.kind === "goal" && itemOpen(displayGoal(store.listed(), item)) ? (
          <button type="button" class="item-card-quote" aria-pressed={quote.quoted} aria-label={W.quoteGoal(card.title)} data-testid="goal-quote" onClick={quote.toggle}>{W.quote}</button>
        ) : null}
      </div>
      {card.options.length ? (
        <div class={`item-card-tiles${card.pictures ? " is-pictures" : ""}`} role="group" aria-label={card.title}>
          {card.options.map((option) => (
            <button key={option.value} type="button" class={`item-card-tile${option.recommended ? " is-recommended" : ""}`} disabled={busy || (left !== null && left <= 0 && option.value === "approve")} {...refusedProps(!option.accepted, why)} onClick={() => { if (option.accepted) void actions.choose(id, optionAnswer(item, option.value)); }}>
              {option.picture ? <img src={option.picture} alt="" /> : null}
              <span class="item-card-word">
                {option.label}
                {option.recommended ? <>{" "}<span class="item-card-pick">{PUSH_RECOMMEND}</span></> : null}
              </span>
            </button>
          ))}
        </div>
      ) : null}
      {asks && !plain ? reason : null}
      {card.writes ? <OwnAnswer key={id} card={card} /> : null}
      {card.rest ? <button type="button" class="item-card-rest" disabled={busy} {...refusedProps(card.refused !== null, why)} onClick={() => { if (card.refused === null) void actions.choose(id, { rest: "as_recommended" }); }}>{W.restAsRecommended}</button> : null}
      {card.options.length || card.rest ? <Refused id={why} line={card.refused && W.answerRefused[card.refused]} /> : null}
      {card.spend ? (
        <div class="item-card-spend" data-testid="item-card-spend">
          {W.spend(card.spend)}
          {card.spend.results.map((result, at) => <span key={at}>{SEP}<a href={result.href} target="_blank" rel="noopener noreferrer">{result.label}</a></span>)}
        </div>
      ) : null}
      {item.kind === "todo" && !card.folded ? <PreparedLines item={item} class="prepared item-card-prepared" /> : null}
      {file ? (
        <button type="button" class="output-card item-card-file" onClick={() => openItem({ kind: "result", run: file.run, path: file.name })}><ResultFace run={file.run} name={file.name} /></button>
      ) : null}
      <ErrorLine line={actions.cardError(id)} />
    </div>
  );
}
