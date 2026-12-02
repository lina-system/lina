import { useState } from "preact/hooks";
import { chatHolding, localDay } from "../model";
import type { FinishedRow, GoalLine, TodoGroup, TodoRow } from "../model/items";
import { back, navigate, parse, type TodoPanel } from "../router";
import { dayLabel } from "../time";
import { QuickAddForm } from "../ui/quick-add";
import { AgentMark, agentName, Dial, Empty, ErrorLine, useApp } from "../ui/parts";
import { ROUND9_WORD, SEP, STATE_WORD, W } from "../words";
import { CardScreen, GoalScreen } from "./details";
import { DueDate, MoreRow } from "./lists";
import { AgentTalk, TalkHead } from "./talk";

/**
 * Opens the panel beside the to-do list (lina-app#295). Opened over the list alone it is a step of its own, so back
 * closes it (on a phone, where it is the whole screen); a panel already open gives way to the next in place.
 */
function openPanel(panel: TodoPanel): void {
  const shown = parse(window.location.hash);
  navigate({ name: "todos", panel }, { replace: shown.name === "todos" && shown.panel !== undefined });
}

/** An agent's chat in the panel, at the card of `card` when one is named, else at its newest line. */
export function openChat(agent: string, card?: string): void {
  openPanel(card ? { kind: "chat", agent, card } : { kind: "chat", agent });
}

/** A goal's detail in the panel: the one way the list opens one. */
export function openDetail(id: string): void {
  openPanel({ kind: "detail", id });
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
  const { groups, agents, finished } = model.todoList;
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
            {group.rows.map((row) => (
              <TodoRowView key={row.id} row={row} open={opened === row.id} onToggle={() => setOpened(opened === row.id ? null : row.id)} />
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
              <GoalRowView key={goal.id} goal={goal} />
            ))}
          </ul>
        </section>
      ))}
      <FinishedFold />
      {groups.length || agents.length || finished.rows.length ? null : <Empty />}
    </div>
  );
}

/**
 * A to-do's row: its circle (a question's dashed), its title, then its due day (marked today), its goal and its keeper's
 * face. A question opens its keeper's chat at its card, where it is answered; any other opens in place, with its note,
 * who keeps it and the way to that chat.
 */
function TodoRowView({ row, open, onToggle }: { row: TodoRow; open: boolean; onToggle: () => void }) {
  const { model } = useApp();
  const name = agentName(model, row.keeper);
  const question = row.kind === "question";
  return (
    <li class="row todo-row" data-testid="todo-row" data-id={row.id}>
      <button type="button" class="row-button" aria-expanded={question ? undefined : open} onClick={question ? () => openChat(row.keeper, row.id) : onToggle}>
        <span class={question ? "check todo-mark is-question" : "check todo-mark"} aria-hidden="true" />
        <span class="lines">
          <span class="title wrap-line">{row.title}</span>
        </span>
        {row.due ? <DueDate day={row.due} /> : null}
        {row.goal ? <span class="tag todo-goal">{row.goal.title}</span> : null}
        <AgentMark id={row.keeper} />
      </button>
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

/** An agent's goal: its ring (empty before its plan), its title and its status; it opens the goal's detail in the panel. */
function GoalRowView({ goal }: { goal: GoalLine }) {
  return (
    <li class="row" data-testid="goal-row" data-id={goal.id}>
      <button type="button" class="row-button" onClick={() => openDetail(goal.id)}>
        <Dial done={goal.done} totalCount={goal.total} />
        <span class="lines">
          <span class="title wrap-line">{goal.title}</span>
        </span>
        <span class="sub one-line goal-status">{goal.status}</span>
      </button>
    </li>
  );
}

/**
 * The finished rows, folded under 완료 and their count. A full page may not be the last: the count says `n+` and the
 * fold's last row reads a page more (Store.readMoreFinal).
 */
function FinishedFold() {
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
            <FinishedRowView key={row.id} row={row} />
          ))}
          {more ? <MoreRow title={W.done} hidden={0} line={W.readMore} loading={reading} onOpen={() => void readMore()} /> : null}
        </ul>
      ) : null}
      {failed ? <ErrorLine line={W.readFailed(W.done)} /> : null}
    </section>
  );
}

/** A finished row: done (checked) or dropped, the day it closed and whose it was; it opens its detail in the panel. */
function FinishedRowView({ row }: { row: FinishedRow }) {
  return (
    <li class={row.done ? "row is-checked" : "row"} data-testid="finished-row" data-id={row.id}>
      <button type="button" class="row-button" onClick={() => openDetail(row.id)}>
        <span class={row.done ? "check todo-mark is-done" : "check todo-mark"} aria-hidden="true" />
        <span class="lines">
          <span class="title wrap-line">{row.title}</span>
        </span>
        <span class="sub">{[row.done ? "" : STATE_WORD.stopped, dayLabel(localDay(row.at))].filter(Boolean).join(SEP)}</span>
        <AgentMark id={row.keeper} />
      </button>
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
      {panel.kind === "detail" && agent && known ? (
        <button type="button" class="text-button" onClick={() => openChat(agent, panel.id)} data-testid="panel-chat">
          {W.talk}
        </button>
      ) : null}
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

/**
 * What the panel holds: the agent's chat, at the card it names, or the detail openDetail opens: a task's card page, with
 * its result and runs, else the goal's or the to-do's page.
 */
export function TodoPanelBody({ panel }: { panel: TodoPanel }) {
  const { store } = useApp();
  if (panel.kind === "chat") return <AgentTalk key={panel.agent} agent={panel.agent} card={panel.card} />;
  return store.get("item", panel.id)?.kind === "task" ? <CardScreen key={panel.id} id={panel.id} /> : <GoalScreen key={panel.id} id={panel.id} />;
}
