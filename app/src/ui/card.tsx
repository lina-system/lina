import { useEffect } from "preact/hooks";
import type { Approval, ApprovalDecision, Item } from "../api/client";
import { cardOf, type Card } from "../model/card";
import { approvalData, approvalLabel, approvalTitle } from "../model/todos";
import { navigate, openTodoPanel, parse } from "../router";
import { SEP, W } from "../words";
import { useActions } from "./actions";
import { AgentMark, agentName, ErrorLine, useApp } from "./parts";

/** Each row's card (lina-app#293): its mark and status are the ones the same item's card in the chat draws. */
export function useCards(): (item: Item) => Card {
  const { model, store } = useApp();
  const actions = useActions();
  const rows = [...(store.get("items")?.items ?? []), ...(store.final()?.items ?? [])];
  return (item) => cardOf(item, { rows, names: model.names, today: model.today, ticked: actions.ticked(item.id) });
}

/**
 * Opens an item's detail by its id (lina-app#96): the one entry for a card's row, a link in a detail and the to-do list.
 * In the to-do list the main area never switches: the detail opens in its panel (lina-app#295).
 */
export function openDetail(id: string): void {
  if (parse(window.location.hash).name === "todos") return openTodoPanel({ kind: "detail", id });
  navigate({ name: "item", id });
}

/**
 * A card's mark, for its card in the chat and its row in a list alike. Only the checkbox is a control: a tap shows the
 * tick, and a second tap before its answer goes takes it back (Actions.tick).
 */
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

/**
 * The item `id` as one card (lina-app#293): a full-width row with its mark, its title and one status line, a question's
 * tiles under it, and a done card's file. It is drawn from the item as the store holds it, the open rows, the final rows
 * or one read of the item, so a change of the item redraws it in place. Nothing until the item is read.
 */
export function ItemCard({ id }: { id: string }) {
  const { model, store } = useApp();
  const actions = useActions();
  const open = store.get("items");
  const final = store.final();
  const rows = [...(open?.items ?? []), ...(final?.items ?? [])];
  const listed = rows.find((row) => row.id === id);
  const read = Boolean(open && final);
  useEffect(() => {
    if (read && !listed) store.ensure([["item", id]]);
  }, [id, read, Boolean(listed)]);
  const item = listed ?? store.get("item", id);
  if (!item) return null;
  const card = cardOf(item, { rows, names: model.names, today: model.today, ticked: actions.ticked(id) });
  const { file } = card;
  const busy = actions.cardBusy(id);
  const look = [card.folded && "is-folded", card.struck && "is-struck", card.mark.kind === "question" && "is-question"].filter(Boolean).join(" ");
  return (
    <div class={look ? `item-card ${look}` : "item-card"} data-testid="item-card" data-item={id} role={card.folded ? "group" : undefined} aria-label={card.folded ? (card.status ? `${card.title}${SEP}${card.status}` : card.title) : undefined}>
      <div class="item-card-row">
        <CardMark card={card} />
        <span class="item-card-text">
          <button type="button" class="item-card-title" onClick={() => openDetail(item.id)}>
            {card.title}
          </button>
          {card.folded ? (
            card.status ? (
              <span class="item-card-answer">
                <span class="item-card-sep">{SEP}</span>
                {card.status}
              </span>
            ) : null
          ) : (
            <span class="item-card-status">
              <AgentMark id={card.agent} />
              <span class="one-line">{card.status}</span>
            </span>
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
      {card.rest ? (
        <button type="button" class="item-card-rest" disabled={busy} onClick={() => void actions.choose(id, { rest: "as_recommended" })}>
          {W.restAsRecommended}
        </button>
      ) : null}
      {file ? (
        <button type="button" class="item-card-file" onClick={() => navigate({ name: "result", run: file.run, path: file.name })}>
          {file.name}
        </button>
      ) : null}
      <ErrorLine line={actions.cardError(id)} />
    </div>
  );
}

/**
 * A pending approval as a question's card (lina-app#334): the command whole, under its rule's label when there is one,
 * and two options, declining first, neither recommended. The decision goes to the chat (`onDecide`), which folds the card
 * at once and sends it (lina-app#409).
 */
export function ApprovalCard({ approval, onDecide }: { approval: Approval; onDecide: (decision: ApprovalDecision["decision"]) => void }) {
  const { model } = useApp();
  const label = approvalLabel(approval);
  const data = approvalData(approval);
  return (
    <div class="item-card is-question is-approval" data-testid="approval-card" data-item={approval.request_id}>
      <div class="item-card-row">
        <span class="item-card-mark is-question" aria-hidden="true" />
        <span class="item-card-text">
          <span class="item-card-title">{label ?? approval.target}</span>
          {label ? <span class="item-card-command">{data.title ?? approval.target}</span> : null}
          <span class="item-card-status">
            <AgentMark id={approval.agent} />
            <span class={data.beside.length ? undefined : "one-line"}>{[agentName(model, approval.agent) || approval.agent, ...data.beside].join(SEP)}</span>
          </span>
        </span>
      </div>
      <div class="item-card-tiles" role="group" aria-label={approvalTitle(approval)}>
        <button type="button" class="item-card-tile" onClick={() => onDecide("reject")}>
          {W.approvalReject}
        </button>
        <button type="button" class="item-card-tile" onClick={() => onDecide("approve")}>
          {W.approvalApprove}
        </button>
      </div>
    </div>
  );
}
