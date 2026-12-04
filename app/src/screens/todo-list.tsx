import { useState } from "preact/hooks";
import type { Approval, Item } from "../api/client";
import { chatHolding, localDay } from "../model";
import { cardOf, type Card } from "../model/card";
import { approvalTitle } from "../model/todos";
import { reopenable, type FinishedRow, type GoalLine, type TodoGroup, type TodoRow } from "../model/items";
import { back, navigate, openTodoPanel, parse, type TodoPanel } from "../router";
import { dayLabel } from "../time";
import { useActions } from "../ui/actions";
import { CardMark, openDetail } from "../ui/card";
import { QuickAddForm } from "../ui/quick-add";
import { AgentMark, agentName, Empty, ErrorLine, useApp } from "../ui/parts";
import { ROUND9_WORD, STATE_WORD, W } from "../words";
import { GoalScreen } from "./details";
import { DueDate, MoreRow } from "../ui/rows";
import { AgentTalk, TalkHead } from "./talk";

/** An agent's chat in the panel, at the card of `card` when one is named, else at its newest line. */
export function openChat(agent: string, card?: string): void {
  openTodoPanel(card ? { kind: "chat", agent, card } : { kind: "chat", agent });
}

/** Each row's card (lina-app#293): its mark and status are the ones the same item's card in the chat draws. */
function useCards(): (item: Item) => Card {
  const { model, store } = useApp();
  const actions = useActions();
  const rows = [...(store.get("items")?.items ?? []), ...(store.final()?.items ?? [])];
  return (item) => cardOf(item, { rows, names: model.names, today: model.today, ticked: actions.ticked(item.id) });
}

/** Closes the panel: back to the list it was opened over, else the list alone in its place. */
export function closePanel(): void {
  const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [];
  const below = stack.length > 1 ? parse(stack[stack.length - 2]) : null;
  if (below?.name === "todos" && !below.panel) back();
  else navigate({ name: "todos" }, { replace: true });
}

const GROUP_WORD: Readonly<Record<TodoGroup["id"], string>> = { today: W.dueToday, week: W.dueWeek, later: W.todoLater };

/**
 * The to-do list (lina-app#295): one list for everything, rows and not cards. The quick-add row, the person's to-dos by
 * when, then each agent's open goals under its heading, then the finished rows folded. No agent has a list of its own;
 * a chat or a goal's detail opens in the panel beside it, and the list stays as it is.
 */
export function TodoListScreen() {
  const { model, store } = useApp();
  const [opened, setOpened] = useState<string | null>(null);
  const cardFor = useCards();
  const { agents, finished } = model.todoList;
  // A pending approval is an open question with no date: it stands under today, which it opens when no to-do does.
  const approvals = store.approvals();
  const listed = model.todoList.groups;
  const groups: readonly TodoGroup[] = approvals.length && !listed.some((group) => group.id === "today") ? [{ id: "today", rows: [] }, ...listed] : listed;
  if (store.version === 0 || store.unread()) return <Empty />;
  return (
    <div class="list" data-testid="screen-todos">
      <ul class="rows" aria-label={W.quickAdd}>
        <li class="row quick-add-row" data-testid="todo-quick-add">
          <QuickAddForm />
        </li>
      </ul>
      {groups.map((group) => (
        <section key={group.id} class="list-section" data-testid={`todo-group-${group.id}`}>
          <h2 class="section-head">
            <span>{GROUP_WORD[group.id]}</span>
          </h2>
          <ul class="rows" aria-label={GROUP_WORD[group.id]}>
            {group.id === "today" ? approvals.map((approval) => <ApprovalRowView key={approval.request_id} approval={approval} />) : null}
            {group.rows.map((row) => (
              <TodoRowView key={row.id} row={row} card={cardFor(row.item)} open={opened === row.id} onToggle={() => setOpened(opened === row.id ? null : row.id)} />
            ))}
          </ul>
        </section>
      ))}
      {agents.map(({ agent, goals }) => (
        <section key={agent.id} class="list-section" data-testid="todo-agent" data-agent={agent.id}>
          <h2 class="section-head todo-agent-head">
            <button type="button" onClick={() => openChat(agent.id)} data-testid="todo-agent-open">
              <AgentMark id={agent.id} />
              <span class="one-line">{agent.name}</span>
            </button>
          </h2>
          <ul class="rows" aria-label={agent.name}>
            {goals.map((goal) => (
              <GoalRowView key={goal.id} goal={goal} card={cardFor(goal.item)} />
            ))}
          </ul>
        </section>
      ))}
      <FinishedFold cardFor={cardFor} />
      {groups.length || agents.length || finished.rows.length ? null : <Empty />}
    </div>
  );
}

/**
 * A to-do's row: its card's mark (lina-app#293: a question's dashed circle, else the checkbox it is ticked with), its
 * title, then its due day (marked today), its goal and its keeper's face. A question opens its keeper's chat at its
 * card, where it is answered; any other opens in place, with its note, who keeps it and the way to that chat.
 */
function TodoRowView({ row, card, open, onToggle }: { row: TodoRow; card: Card; open: boolean; onToggle: () => void }) {
  const { model } = useApp();
  const actions = useActions();
  const name = agentName(model, row.keeper);
  const question = row.kind === "question";
  return (
    <li class="row todo-row" data-testid="todo-row" data-id={row.id}>
      <div class="todo-line">
        <CardMark card={card} />
        <button type="button" class="row-button" aria-expanded={question ? undefined : open} onClick={question ? () => openChat(row.keeper, row.id) : onToggle}>
          <span class="lines">
            <span class="title wrap-line">{row.title}</span>
          </span>
          {row.due ? <DueDate day={row.due} /> : null}
          {row.goal ? <span class="tag todo-goal">{row.goal.title}</span> : null}
          <AgentMark id={row.keeper} />
        </button>
      </div>
      <ErrorLine line={actions.cardError(row.id)} />
      {open && !question ? (
        <div class="decision-panel" data-testid="todo-open">
          {row.note ? <p class="box-text">{row.note}</p> : null}
          <span class="sub">{W.kept(name)}</span>
          <div>
            <button type="button" class="text-button" onClick={() => openChat(row.keeper, row.id)} data-testid="todo-talk">
              {ROUND9_WORD.talkWith(name)}
            </button>
          </div>
        </div>
      ) : null}
    </li>
  );
}

/** A pending approval's row: a question's, opening its agent's chat at its card. */
function ApprovalRowView({ approval }: { approval: Approval }) {
  return (
    <li class="row todo-row" data-testid="todo-row" data-id={approval.request_id}>
      <div class="todo-line">
        <span class="item-card-mark is-question" aria-hidden="true" />
        <button type="button" class="row-button" onClick={() => openChat(approval.agent, approval.request_id)}>
          <span class="lines">
            <span class="title wrap-line">{approvalTitle(approval)}</span>
          </span>
          <AgentMark id={approval.agent} />
        </button>
      </div>
    </li>
  );
}

/** An agent's goal: its card's ring (empty before its plan), its title and its status; it opens the goal's detail. */
function GoalRowView({ goal, card }: { goal: GoalLine; card: Card }) {
  return (
    <li class="row todo-row" data-testid="goal-row" data-id={goal.id}>
      <div class="todo-line">
        <CardMark card={card} />
        <button type="button" class="row-button" onClick={() => openDetail(goal.item.id)}>
          <span class="lines">
            <span class="title wrap-line">{goal.title}</span>
          </span>
          <span class="sub one-line goal-status">{card.status}</span>
        </button>
      </div>
    </li>
  );
}

/**
 * The finished rows, folded under 완료 and their count. A full page may not be the last: the count says `n+` and the
 * fold's last row reads a page more (Store.readMoreFinal).
 */
function FinishedFold({ cardFor }: { cardFor: (item: Item) => Card }) {
  const { model, store } = useApp();
  const { rows, more } = model.todoList.finished;
  const [open, setOpen] = useState(false);
  const [reading, setReading] = useState(false);
  const [failed, setFailed] = useState(false);
  if (!rows.length && !more) return null;
  const readMore = async () => {
    setReading(true);
    setFailed(false);
    const read = await store.readMoreFinal();
    setReading(false);
    setFailed(!read);
  };
  return (
    <section class="list-section" data-testid="todo-finished">
      <h2 class="section-head">
        <button type="button" class="fold-toggle" aria-expanded={open} onClick={() => setOpen(!open)} data-testid="todo-finished-toggle">
          {`${W.done} ${more ? W.atLeast(rows.length) : rows.length}`}
        </button>
      </h2>
      {open ? (
        <ul class="rows" aria-label={W.done}>
          {rows.map((row) => (
            <FinishedRowView key={row.id} row={row} card={cardFor(row.item)} />
          ))}
          {more ? <MoreRow title={W.done} hidden={0} line={W.readMore} loading={reading} onOpen={() => void readMore()} /> : null}
        </ul>
      ) : null}
      {failed ? <ErrorLine line={W.readFailed(W.done)} /> : null}
    </section>
  );
}

/**
 * A finished row: its card's mark, done or dropped, the day it closed and whose it was; it opens its detail. The mark of a
 * to-do the person ended opens it again (lina-app#398).
 */
function FinishedRowView({ row, card }: { row: FinishedRow; card: Card }) {
  const actions = useActions();
  return (
    <li class="row todo-row" data-testid="finished-row" data-id={row.id}>
      <div class="todo-line">
        {reopenable(row.item) ? (
          <button type="button" class="item-card-mark is-checkbox is-done" aria-pressed={true} aria-label={W.reopen(row.title)} disabled={actions.cardBusy(row.id)} onClick={() => void actions.reopen(row.id)} />
        ) : (
          <CardMark card={card} />
        )}
        <button type="button" class="row-button" onClick={() => openDetail(row.item.id)}>
          <span class="lines">
            <span class="title wrap-line">{row.title}</span>
          </span>
          <span class="trail" data-testid="finished-when">
            <span>{`${row.done ? W.done : STATE_WORD.stopped} ${dayLabel(localDay(row.at))}`}</span>
            {row.item.due ? <span>{`${W.due} ${dayLabel(row.item.due)}`}</span> : null}
          </span>
          <AgentMark id={row.keeper} />
        </button>
      </div>
      <ErrorLine line={actions.cardError(row.id)} />
    </li>
  );
}

/**
 * The panel's head: the face and name of the agent whose chat or goal it holds, then, for a goal, the way to that
 * agent's chat in the panel; that chat in the main area; and 닫기. On a phone it is the bar's (`bar`), where the name is
 * the screen's title.
 */
export function TodoPanelHead({ panel, bar = false }: { panel: TodoPanel; bar?: boolean }) {
  const { model } = useApp();
  const agent = panel.kind === "chat" ? panel.agent : chatHolding(model, panel.id);
  const known = agent !== null && model.agents.some((each) => each.id === agent);
  const tools = (
    <>
      {agent && known ? (
        <button type="button" class="text-button" onClick={() => navigate({ name: "talk", id: agent })} data-testid="panel-wide">
          {W.panelWide}
        </button>
      ) : null}
      <button type="button" class="text-button" onClick={closePanel} data-testid="panel-close">
        {W.close}
      </button>
    </>
  );
  if (bar)
    return (
      <>
        <TalkHead agent={agent ?? ""} />
        {tools}
      </>
    );
  return (
    <div class="todo-panel-head">
      <div class="talk-head">
        {known ? <AgentMark id={agent} /> : null}
        <h2 class="one-line" data-testid="panel-name">
          {known ? agentName(model, agent) : W.talk}
        </h2>
      </div>
      {tools}
    </div>
  );
}

/** What the panel holds: the agent's chat, at the card it names, or the item's detail that openDetail opens. */
export function TodoPanelBody({ panel }: { panel: TodoPanel }) {
  if (panel.kind === "chat") return <AgentTalk key={panel.agent} agent={panel.agent} card={panel.card} />;
  return <GoalScreen key={panel.id} id={panel.id} />;
}
