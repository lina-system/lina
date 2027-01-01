import type { ComponentChildren } from "preact";
import { useId, useState } from "preact/hooks";
import type { Item } from "../../../client/src/api/client";
import { WORK_ONLY } from "../mode";
import { chatHolding, localDay } from "../../../client/src/model";
import type { Card } from "../../../client/src/model/card";
import { answerRefused, assignedOther, reopening, type GoalLine, type TodoGroup, type TodoRow } from "../../../client/src/model/items";
import { currentPath, back, navigate, openTodoPanel, parse, type TodoPanel } from "../router";
import { dayLabel } from "../../../client/src/time";
import { CHECK_TOGETHER, useActions } from "../ui/actions";
import { ItemActions } from "../ui/canon/item-actions";
import { CardMark, ItemCard, useCards } from "../ui/card";
import { ChevronIcon, LockIcon } from "../ui/icons";
import { ListFilters } from "../ui/list-filters";
import { AgentMark, agentName, CloseButton, Empty, ErrorLine, useApp, useOutgoingSeen, Refused, refusedProps } from "../ui/parts";
import { PreparedLines } from "../ui/prepared";
import { QuickAddForm } from "../ui/quick-add";
import { DueDate, MoreRow } from "../ui/rows";
import { useOpen } from "../ui/side-nav";
import { DETAIL_WORD, ROUND9_WORD, SEP, STATE_WORD, W, WORK_GROUP } from "../../../client/src/words";
import { GoalScreen } from "./details";
import { AgentTalk, TalkHead } from "./talk";
import { ConnectionBanner } from "../ui/connection-banner";
import "./todo-list.css";

export const openChat = (agent: string, card?: string) => openTodoPanel(card ? { kind: "chat", agent, card } : { kind: "chat", agent });

export function closePanel(): void {
  const stack = currentPath(), below = stack.length > 1 ? parse(stack[stack.length - 2]) : null;
  if (below?.name === "todos" && !below.panel) back(); else navigate({ name: "todos" }, { replace: true });
}

const GROUP_WORD: Readonly<Record<TodoGroup["id"], string>> = { today: W.dueToday, week: W.dueWeek, later: W.todoLater };

function groupByGoal(rows: readonly TodoRow[]) {
  const groups = new Map<string | undefined, TodoRow[]>();
  for (const row of rows) {
    const key = row.goal?.id;
    const group = groups.get(key);
    if (group) group.push(row);
    else groups.set(key, [row]);
  }
  return Array.from(groups, ([id, rows]) => ({ id: id ? `goal-${id}` : "unlinked", title: rows[0].goal?.title ?? W.me, rows }));
}

function TodoItemRow({ testid, id, mark, title, goal, expanded, onClick, trail, error, children }: { testid: string; id: string; mark: ComponentChildren; title: string; goal?: string; expanded?: boolean; onClick: () => void; trail?: ComponentChildren; error?: string; children?: ComponentChildren }) {
  return (
    <li class="row todo-row" data-testid={testid} data-id={id}>
      <div class="todo-line">{mark}<button type="button" class="row-button" aria-expanded={expanded} onClick={onClick}>
        <span class="lines">
          <span class="title wrap-line">{title}</span>
          {goal && <span class="tag todo-goal" title={goal}>{goal}</span>}
        </span>
        {trail}
      </button></div>
      {error !== undefined ? <ErrorLine line={error} /> : null}{children}
    </li>
  );
}

export function TodoListScreen() {
  const { model, store, wide } = useApp(), openItem = useOpen(), actions = useActions(), cardFor = useCards(), [opened, setOpened] = useState<string | null>(null);
  const { agents, finished } = model.todoList, [leftOut, setLeftOut] = useState<ReadonlySet<string>>(new Set());
  const [byGoal, setByGoal] = useState(false);
  const groups = model.todoList.groups;
  const mine = groups.flatMap((group) => group.rows);
  const sections = byGoal ? groupByGoal(mine) : groups.map((group) => ({ ...group, title: GROUP_WORD[group.id] }));
  const withEvidence = mine.filter((row) => row.item.todo.evidence && row.item.todo.endable && !answerRefused(row.item)).map((row) => row.id), picked = withEvidence.filter((id) => !leftOut.has(id));
  const pick = (id: string) => setLeftOut((left) => { const next = new Set(left); if (!next.delete(id)) next.add(id); return next; }), checkError = actions.error(CHECK_TOGETHER)?.line;
  if (store.version === 0 || store.unread()) return <Empty />;
  return (
    <div class="list todos">
      <section data-testid="screen-todos" aria-label={WORK_GROUP.todo}>
      <ConnectionBanner />
      <ul class="rows" aria-label={W.quickAdd}><li class="row quick-add-row" data-testid="todo-quick-add"><QuickAddForm /></li></ul>
      <div class="todo-head">
        <h2>{W.groupBy}</h2>
        {withEvidence.length ? <button type="button" class="todo-evidence-check" disabled={!picked.length || actions.busy(CHECK_TOGETHER)} onClick={() => void actions.checkTogether(picked)} data-testid="todo-evidence-check">{W.checkEvidence(picked.length)}</button> : null}
        <ListFilters name={W.groupBy} labels={[W.todoDate, W.goal]} active={byGoal ? 1 : 0} onPick={index => setByGoal(index === 1)} />
      </div>
      {withEvidence.length && checkError !== undefined ? <ErrorLine line={checkError} /> : null}
      {sections.map((group) => (
        <section key={group.id} class="todo-section" data-testid={`todo-group-${group.id}`}>
          <h3 class={group.id === "today" ? "is-orange" : undefined}>{group.title}</h3>
          <ul class="rows group-card" aria-label={group.title}>
            {group.rows.map((row) => <TodoRowView key={row.id} row={row} card={cardFor(row.item)} open={opened === row.id} onToggle={() => setOpened(opened === row.id ? null : row.id)} picked={withEvidence.includes(row.id) ? !leftOut.has(row.id) : undefined} onPick={() => pick(row.id)} />)}
          </ul>
        </section>
      ))}
      <FinishedFold cardFor={cardFor} onOpen={(id) => openItem({ kind: "item", id })} actions={actions} />
      {groups.length || (WORK_ONLY && agents.length) || finished.rows.length ? null : <Empty />}
      </section>
      {(wide || WORK_ONLY) && agents.length ? <h2>{W.agentWork}</h2> : null}
      {(wide || WORK_ONLY) && agents.map(({ agent, goals }) => (
        <section key={agent.id} class="todo-section todo-agent group-card" data-testid="todo-agent" data-agent={agent.id}>
          <h3 class="todo-agent-head"><button type="button" onClick={() => openChat(agent.id)} data-testid="todo-agent-open"><AgentMark id={agent.id} /><span class="one-line">{agent.name}</span><ChevronIcon /></button></h3>
          <ul class="rows" aria-label={agent.name}>
            {goals.map((g: GoalLine) => { const c = cardFor(g.item); return <TodoItemRow key={g.id} testid="goal-row" id={g.id} mark={<CardMark card={c} />} title={g.title} onClick={() => openItem({ kind: "item", id: g.item.id })} trail={<span class="sub one-line goal-status">{c.status}</span>} />; })}
          </ul>
        </section>
      ))}
    </div>
  );
}

function TodoRowView({ row, card, open, onToggle, picked, onPick }: { row: TodoRow; card: Card; open: boolean; onToggle: () => void; picked?: boolean; onPick: () => void }) {
  const { model } = useApp(), actions = useActions(), openItem = useOpen(), name = agentName(model, row.keeper), question = row.kind === "question", evidence = row.item.todo.evidence;
  const assigned = assignedOther(row.item), assignedName = agentName(model, assigned);
  const decision = card.mark.kind === "question";
  useOutgoingSeen("todo", open ? row.id : null);
  const talk = () => openChat(row.keeper, row.id);
  const mark = decision ? (
    <button type="button" class="todo-decision" aria-label={DETAIL_WORD.openDecision} aria-expanded={open} onClick={onToggle}>
      {card.approval ? <LockIcon /> : <CardMark card={card} />}
    </button>
  ) : <CardMark card={card} />;
  return (
    <TodoItemRow testid="todo-row" id={row.id} mark={mark} title={row.title} goal={row.goal?.title} expanded={question ? undefined : open} onClick={question ? talk : onToggle} error={open && decision ? undefined : actions.cardError(row.id)}
      trail={<>{decision ? <span class="todo-kind" data-testid="todo-kind">{card.approval ? W.approvalAsked : card.judgement ? W.judgement : W.ask}</span> : null}{row.due ? <DueDate day={row.due} /> : null}{assignedName ? <span class="todo-assigned" role="img" aria-label={W.preparer(assignedName)} data-testid="todo-assigned"><AgentMark id={assigned} /></span> : null}<AgentMark id={row.keeper} /></>}>
      {evidence && picked !== undefined ? <label class="sub" data-testid="todo-evidence"><input type="checkbox" checked={picked} onChange={onPick} aria-label={W.checkWith(row.title)} />{`${W.evidenceKind[evidence.kind]}${SEP}${evidence.line}`}</label> : null}
      {open ? (
        <div class="decision-panel" data-testid="todo-open">
          {!card.approval && row.note && !(card.options.length && card.reason) ? <p class="box-text">{row.note}</p> : null}
          {decision ? <ItemCard id={row.id} selected reasonShown={!card.options.length} /> : <PreparedLines item={row.item} class="prepared" />}
          <span class="sub">{W.kept(name)}</span>
          <ItemActions onOriginal={() => openItem({ kind: "item", id: row.id })} onDone={card.mark.kind === "checkbox" && !card.mark.ticked && card.refused === null ? () => actions.tick(row.id) : undefined} onReply={talk} replyLabel={ROUND9_WORD.talkWith(name)} />
        </div>
      ) : null}
    </TodoItemRow>
  );
}

function ReopenMark({ id, title, refused }: { id: string; title: string; refused: keyof typeof W.reopenRefused | null }) {
  const actions = useActions(), why = useId();
  return (
    <>
      <button type="button" class="item-card-mark is-checkbox is-done" aria-pressed={true} aria-label={W.reopen(title)} disabled={actions.cardBusy(id)} {...refusedProps(refused !== null, why)} onClick={() => { if (refused === null) void actions.reopen(id); }} />
      <Refused id={why} line={refused && W.reopenRefused[refused]} />
    </>
  );
}

function FinishedFold({ cardFor, onOpen, actions }: { cardFor: (item: Item) => Card; onOpen: (id: string) => void; actions: ReturnType<typeof useActions> }) {
  const { model, store } = useApp(), { rows, more } = model.todoList.finished, [open, setOpen] = useState(false), [reading, setReading] = useState(false), [failed, setFailed] = useState(false);
  if (!rows.length && !more) return null;
  const readMore = async () => { setReading(true); setFailed(false); const read = await store.readMoreFinal(); setReading(false); setFailed(!read); };
  return (
    <section class="list-section" data-testid="todo-finished">
      <h2 class="section-head"><button type="button" class="fold-toggle" aria-expanded={open} onClick={() => setOpen(!open)} data-testid="todo-finished-toggle">{`${W.done} ${more ? W.atLeast(rows.length) : rows.length}`}</button></h2>
      {open ? (
        <ul class="rows group-card" aria-label={W.done}>
          {rows.map((row) => <TodoItemRow key={row.id} testid="finished-row" id={row.id} title={row.title} onClick={() => onOpen(row.item.id)} error={actions.cardError(row.id)}
            mark={reopening(row.item) ? <ReopenMark id={row.id} title={row.title} refused={reopening(row.item)!.refused} /> : <CardMark card={cardFor(row.item)} />}
            trail={<><span class="trail" data-testid="finished-when"><span>{`${row.done ? W.done : STATE_WORD.stopped} ${dayLabel(localDay(row.at))}`}</span>{row.item.due ? <span>{`${W.due} ${dayLabel(row.item.due)}`}</span> : null}</span><AgentMark id={row.keeper} /></>} />)}
          {more ? <MoreRow title={W.done} hidden={0} line={W.readMore} loading={reading} onOpen={() => void readMore()} /> : null}
        </ul>
      ) : null}
      {failed ? <ErrorLine line={W.readFailed(W.done)} /> : null}
    </section>
  );
}

export function TodoPanelHead({ panel, bar = false }: { panel: TodoPanel; bar?: boolean }) {
  const { model } = useApp(), agent = panel.kind === "chat" ? panel.agent : chatHolding(model, panel.id), known = agent !== null && model.agents.some((e) => e.id === agent);
  const tools = <>{agent && known ? <button type="button" class="text-button" onClick={() => navigate({ name: "talk", id: agent })} data-testid="panel-wide">{W.panelWide}</button> : null}<CloseButton onClose={closePanel} testid="panel-close" /></>;
  if (bar) return <><TalkHead agent={agent ?? ""} />{tools}</>;
  return <div class="todo-panel-head"><div class="talk-head">{known ? <AgentMark id={agent} /> : null}<h2 class="one-line" data-testid="panel-name">{known ? agentName(model, agent) : W.talk}</h2></div>{tools}</div>;
}

export function TodoPanelBody({ panel }: { panel: TodoPanel }) {
  const { store } = useApp(), card = panel.kind === "chat" ? panel.card : undefined, kind = card && store.item(card)?.kind;
  useOutgoingSeen(kind === "goal" ? "goal" : "todo", card && (kind === "goal" || kind === "todo") ? card : null);
  return panel.kind === "chat" ? <AgentTalk key={panel.agent} agent={panel.agent} card={panel.card} /> : <GoalScreen key={panel.id} id={panel.id} />;
}
