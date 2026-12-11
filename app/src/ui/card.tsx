import { useEffect } from "preact/hooks";
import type { Item } from "../api/client";
import { cardOf, type Card } from "../model/card";
import { openTodos } from "../model/todos";
import { SEP, W } from "../words";
import { useActions } from "./actions";
import { AgentMark, ErrorLine, useApp } from "./parts";
import { useOpen } from "./side-nav";

export function useCards(): (item: Item) => Card {
  const { model, store } = useApp(), actions = useActions(), rows = store.listed();
  return (item) => cardOf(item, { rows, names: model.names, today: model.today, ticked: actions.ticked(item.id) });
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
    return (
      <svg class="item-card-ring" viewBox="0 0 28 28" aria-hidden="true" style={agent ? { "--dot": `var(--agent-${agent.index % 6})` } : undefined}>
        <circle cx="14" cy="14" r="12" class="item-card-ring-track" />
        {mark.part > 0 ? <circle cx="14" cy="14" r="12" class="item-card-ring-fill" pathLength={1} stroke-dasharray={`${mark.part} 1`} transform="rotate(-90 14 14)" /> : null}
      </svg>
    );
  }
  if (mark.kind === "agent") return <span class="item-card-mark is-agent"><AgentMark id={card.agent} /></span>;
  return <span class={`item-card-mark is-${mark.kind === "task" ? `task is-${mark.step}` : mark.kind}`} aria-hidden="true" />;
}

// The newest approval still waiting on the owner docks above the chat's composer (docs/design/chat.md).
const latestApproval = (rows: readonly Item[]) => openTodos(rows).filter((row) => row.todo.approval).sort((a, b) => b.since - a.since || (a.id < b.id ? 1 : -1))[0]?.id;

export function ItemCard({ id }: { id: string }) {
  const { model, store } = useApp(), actions = useActions(), openItem = useOpen();
  const rows = store.listed(), listed = rows.find((row) => row.id === id), read = Boolean(store.get("items") && store.final());
  useEffect(() => {
    if (read && !listed) store.ensure([["item", id]]);
  }, [id, read, Boolean(listed)]);
  const item = listed ?? store.get("item", id);
  if (!item) return null;
  const card = cardOf(item, { rows, names: model.names, today: model.today, ticked: actions.ticked(id) });
  const { file } = card;
  const busy = actions.cardBusy(id);
  const docked = card.approval !== null && !card.folded && latestApproval(rows) === id;
  const look = [card.folded && "is-folded", card.struck && "is-struck", card.mark.kind === "question" && "is-question", card.approval && "is-approval", docked && "is-docked"].filter(Boolean).join(" ");
  return (
    <div class={look ? `item-card ${look}` : "item-card"} data-testid="item-card" data-item={id} role={card.folded ? "group" : undefined} aria-label={card.folded ? (card.status ? `${card.title}${SEP}${card.status}` : card.title) : undefined}>
      <div class="item-card-row">
        <CardMark card={card} />
        <span class="item-card-text">
          <button type="button" class="item-card-title" onClick={() => openItem({ kind: "item", id: item.id })}>{card.title}</button>
          {card.approval?.line ? <span class="item-card-command">{card.approval.line}</span> : null}
          {card.folded ? (
            card.status ? <span class="item-card-answer"><span class="item-card-sep">{SEP}</span>{card.status}</span> : null
          ) : (
            <span class="item-card-status"><AgentMark id={card.agent} /><span class={card.approval?.wraps ? undefined : "one-line"}>{card.status}</span></span>
          )}
        </span>
      </div>
      {card.options.length ? (
        <div class={`item-card-tiles${card.pictures ? " is-pictures" : ""}`} role="group" aria-label={card.title}>
          {card.options.map((option) => (
            <button key={option.value} type="button" class={`item-card-tile${option.recommended ? " is-recommended" : ""}`} disabled={busy} onClick={() => void actions.choose(id, { option: option.value })}>
              {option.picture ? <img src={option.picture} alt="" /> : null}
              <span>{option.label}</span>
            </button>
          ))}
        </div>
      ) : null}
      {card.rest ? <button type="button" class="item-card-rest" disabled={busy} onClick={() => void actions.choose(id, { rest: "as_recommended" })}>{W.restAsRecommended}</button> : null}
      {file ? <button type="button" class="item-card-file" onClick={() => openItem({ kind: "result", run: file.run, path: file.name })}>{file.name}</button> : null}
      <ErrorLine line={actions.cardError(id)} />
    </div>
  );
}
