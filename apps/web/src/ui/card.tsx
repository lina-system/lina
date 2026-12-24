import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { Item } from "../../../client/src/api/client";
import { Glass } from "../kit/glass";
import { cardOf, optionAnswer, type Card } from "../../../client/src/model/card";
import { heldQuestion } from "../../../client/src/model/todos";
import { DETAIL_WORD, SEP, W } from "../../../client/src/words";
import { useActions } from "./actions";
import { AgentMark, ErrorLine, OutputFace, useApp } from "./parts";
import { PreparedLines } from "./prepared";
import { useOpen } from "./side-nav";

export function useCards(): (item: Item) => Card {
  const { model, store } = useApp(), actions = useActions(), rows = store.listed();
  return (item) => cardOf(item, { rows, names: model.names, today: model.today, ticked: actions.ticked(item.id) });
}

/** The item a card in the chat stands for, read on its own when the lists do not hold it. */
export function useCardItem(id: string | undefined): Item | undefined {
  const { store } = useApp();
  const listed = store.listed().find((row) => row.id === id), read = Boolean(store.get("items") && store.final());
  useEffect(() => {
    if (id !== undefined && read && !listed) store.ensure([["item", id]]);
  }, [id, read, Boolean(listed)]);
  return listed ?? (id === undefined ? undefined : store.get("item", id));
}

export function CardMark({ card }: { card: Card }) {
  const { model } = useApp();
  const actions = useActions();
  const { mark } = card;
  if (mark.kind === "checkbox") {
    return <button type="button" class={`item-card-mark is-checkbox${mark.ticked ? " is-done" : ""}`} aria-pressed={mark.ticked} aria-label={W.markDone(card.title)} onClick={() => actions.tick(card.id)} />;
  }
  if (mark.kind === "ring") {
    const agent = model.agents.find((each) => each.id === card.agent);
    // No count draws no circle at all, so it reads neither as 0% nor as a question's dashed circle.
    if (mark.part === null) {
      return <svg class="item-card-ring is-unknown" viewBox="0 0 20 20" role="img" aria-label={W.progressUnknown}><line x1="6" y1="10" x2="14" y2="10" class="item-card-ring-dash" /></svg>;
    }
    return (
      <svg class="item-card-ring" viewBox="0 0 20 20" role="img" aria-label={W.progressPercent(mark.part)} style={agent ? { "--dot": `var(--agent-${agent.index % 6})` } : undefined}>
        <circle cx="10" cy="10" r="8" class="item-card-ring-track" />
        {mark.part ? <circle cx="10" cy="10" r="8" class="item-card-ring-fill" pathLength={1} stroke-dasharray={`${mark.part} 1`} transform="rotate(-90 10 10)" /> : null}
      </svg>
    );
  }
  if (mark.kind === "agent") return <span class="item-card-mark is-agent"><AgentMark id={card.agent} /></span>;
  return <span class={`item-card-mark is-${mark.kind === "task" ? `task is-${mark.step}` : mark.kind}`} aria-hidden="true" />;
}

/**
 * A goal's card in its agent's chat offers to be quoted (lina#800): pressed, the chat's next message goes to that goal,
 * pressed again, it no longer does. Only the chat passes `quote`, so no other card, list or detail ever sets the target.
 */
export interface CardQuote { readonly quoted: boolean; readonly toggle: () => void }

export function ItemCard({ id, docked = false, dockLabel, selected = false, quote }: { id: string; docked?: boolean; dockLabel?: ComponentChildren; selected?: boolean; quote?: CardQuote }) {
  const [opened, setOpened] = useState<string | null>(null);
  const { now, wide } = useApp(), actions = useActions(), openItem = useOpen(), cardFor = useCards(), item = useCardItem(id);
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
  // The to-do list and an item's detail pass `selected` and draw the reason themselves.
  const reason = card.reason && !selected ? <span class="item-card-reason">{card.reason}</span> : null;
  const look = [card.folded && "is-folded", card.struck && "is-struck", asks && "is-question", card.approval && "is-approval", !asks && !card.folded && "is-row", docked && "is-docked", glass && "glass"].filter(Boolean).join(" ");
  return (
    <div class={look ? `item-card ${look}` : "item-card"} data-testid="item-card" data-item={id} role={card.folded ? "group" : undefined} aria-label={card.folded ? (card.status ? `${card.title}${SEP}${card.status}` : card.title) : undefined}>
      {glass ? <Glass radius={14} /> : null}
      <div class="item-card-row">
        {asks ? null : <CardMark card={card} />}
        <span class="item-card-text">
          {dockLabel}
          {card.above ? <span class="item-card-above one-line">{card.above}</span> : null}
          {selected ? <span class="item-card-title">{card.title}</span> : <button type="button" class="item-card-title" onClick={() => openItem({ kind: "item", id: item.id })}>{card.title}</button>}
          {asks ? null : reason}
          {card.approval?.line ? <span class={`item-card-command${card.approval.code ? " is-code" : ""}`}>{card.approval.line}</span> : null}
          {card.folded ? (
            card.status ? <span class="item-card-answer">{card.status}</span> : null
          ) : card.status || left !== null ? (
            <span class="item-card-status"><span class={card.approval?.wraps || left !== null ? undefined : "one-line"}>{[card.status, left !== null && W.approvalTime(left)].filter(Boolean).join(SEP)}</span></span>
          ) : null}
        </span>
        {quote && !docked && item.kind === "goal" && item.state !== "done" && item.state !== "dropped" ? (
          <button type="button" class="item-card-quote" aria-pressed={quote.quoted} aria-label={W.quoteGoal(card.title)} data-testid="goal-quote" onClick={quote.toggle}>{W.quote}</button>
        ) : null}
      </div>
      {card.options.length ? (
        <div class={`item-card-tiles${card.pictures ? " is-pictures" : ""}`} role="group" aria-label={card.title}>
          {card.options.map((option) => (
            <button key={option.value} type="button" class={`item-card-tile${option.recommended ? " is-recommended" : ""}`} disabled={busy || (left !== null && left <= 0 && option.value === "approve")} onClick={() => void actions.choose(id, optionAnswer(item, option.value))}>
              {option.picture ? <img src={option.picture} alt="" /> : null}
              <span class="item-card-word">
                {option.recommended ? <svg class="item-card-star" viewBox="0 0 24 24" aria-hidden="true"><path d="m12 3.5 2.6 5.3 5.9.9-4.3 4.1 1 5.8-5.2-2.7-5.2 2.7 1-5.8-4.3-4.1 5.9-.9z" /></svg> : null}
                {option.label}
              </span>
            </button>
          ))}
        </div>
      ) : null}
      {asks ? reason : null}
      {card.rest ? <button type="button" class="item-card-rest" disabled={busy} onClick={() => void actions.choose(id, { rest: "as_recommended" })}>{W.restAsRecommended}</button> : null}
      {card.spend ? (
        <div class="item-card-spend" data-testid="item-card-spend">
          {W.spend(card.spend)}
          {card.spend.results.map((result, at) => <span key={at}>{SEP}<a href={result.href} target="_blank" rel="noopener noreferrer">{result.label}</a></span>)}
        </div>
      ) : null}
      {item.kind === "todo" && !card.folded ? <PreparedLines item={item} class="prepared item-card-prepared" /> : null}
      {file ? (
        <button type="button" class="output-card item-card-file" onClick={() => openItem({ kind: "result", run: file.run, path: file.name })}><OutputFace name={file.name} /></button>
      ) : null}
      <ErrorLine line={actions.cardError(id)} />
    </div>
  );
}
