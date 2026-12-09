import { useState } from "preact/hooks";
import type { Item } from "../api/client";
import { chatHolding, localDay } from "../model";
import type { Card } from "../model/card";
import { reopenable, type FinishedRow, type GoalLine, type TodoGroup, type TodoRow } from "../model/items";
import { back, navigate, openTodoPanel, parse, type TodoPanel } from "../router";
import { dayLabel } from "../time";
import { useActions } from "../ui/actions";
import { CardMark, useCards } from "../ui/card";
import { useOpen } from "../ui/side-nav";
import { QuickAddForm } from "../ui/quick-add";
import { AgentMark, agentName, Empty, ErrorLine, useApp } from "../ui/parts";
import { ROUND9_WORD, STATE_WORD, W } from "../words";
import { GoalScreen } from "./details";
import { DueDate, MoreRow } from "../ui/rows";
import { AgentTalk, TalkHead } from "./talk";

export function openChat(agent: string, card?: string): void {
  openTodoPanel(card ? { kind: "chat", agent, card } : { kind: "chat", agent });
}

export function closePanel(): void {
  const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [];
  const below = stack.length > 1 ? parse(stack[stack.length - 2]) : null;
  if (below?.name === "todos" && !below.panel) back();
  else navigate({ name: "todos" }, { replace: true });
}

const GROUP_WORD: Readonly<Record<TodoGroup["id"], string>> = { today: W.dueToday, week: W.dueWeek, later: W.todoLater };

export function TodoListScreen() {
  const { model, store } = useApp();
  const [opened, setOpened] = useState<string | null>(null);
  const cardFor = useCards();
  const { agents, finished } = model.todoList;
  const groups: readonly TodoGroup[] = model.todoList.groups;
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
          <h2 class="section-head"><span>{GROUP_WORD[group.id]}</span></h2>
          <ul class="rows" aria-label={GROUP_WORD[group.id]}>
            {group.rows.map((row) => <TodoRowView key={row.id} row={row} card={cardFor(row.item)} open={opened === row.id} onToggle={() => setOpened(opened === row.id ? null : row.id)} />)}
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
          <ul class="rows" aria-label={agent.name}>{goals.map((goal) => <GoalRowView key={goal.id} goal={goal} card={cardFor(goal.item)} />)}</ul>
        </section>
      ))}
      <FinishedFold cardFor={cardFor} />
      {groups.length || agents.length || finished.rows.length ? null : <Empty />}
    </div>
  );
}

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
          <span class="lines"><span class="title wrap-line">{row.title}</span></span>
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

function GoalRowView({ goal, card }: { goal: GoalLine; card: Card }) {
  const open = useOpen();
  return (
    <li class="row todo-row" data-testid="goal-row" data-id={goal.id}>
      <div class="todo-line">
        <CardMark card={card} />
        <button type="button" class="row-button" onClick={() => open({ kind: "item", id: goal.item.id })}>
          <span class="lines">
            <span class="title wrap-line">{goal.title}</span>
          </span>
          <span class="sub one-line goal-status">{card.status}</span>
        </button>
      </div>
    </li>
  );
}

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

function FinishedRowView({ row, card }: { row: FinishedRow; card: Card }) {
  const actions = useActions();
  const open = useOpen();
  return (
    <li class="row todo-row" data-testid="finished-row" data-id={row.id}>
      <div class="todo-line">
        {reopenable(row.item) ? (
          <button type="button" class="item-card-mark is-checkbox is-done" aria-pressed={true} aria-label={W.reopen(row.title)} disabled={actions.cardBusy(row.id)} onClick={() => void actions.reopen(row.id)} />
        ) : (
          <CardMark card={card} />
        )}
        <button type="button" class="row-button" onClick={() => open({ kind: "item", id: row.item.id })}>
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

export function TodoPanelBody({ panel }: { panel: TodoPanel }) {
  if (panel.kind === "chat") return <AgentTalk key={panel.agent} agent={panel.agent} card={panel.card} />;
  return <GoalScreen key={panel.id} id={panel.id} />;
}
