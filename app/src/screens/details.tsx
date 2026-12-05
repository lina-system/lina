import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { Answer } from "../api/client";
import type { ItemDetail } from "../api/client";
import { KoreanInput } from "../korean-input";
import { chatHolding, storedTitle, goalCards, goalState, itemContext, itemLine, itemWords, todoState, type ItemLine, type Model } from "../model";
import { nowMayShow } from "../model/fold";
import { endable, ownTodo, stopResult } from "../model/items";
import { answerOf } from "../model/timeline";
import { plainText } from "../model/plain";
import { answerLabel } from "../model/todos";
import { WORK_ONLY } from "../mode";
import { back, baseOf, href, isFrame, navigate, openTodoPanel, parse, tabOf } from "../router";
import { ago, dayLabel } from "../time";
import { useActions } from "../ui/actions";
import { CardMark, useCards } from "../ui/card";
import { agentName, Box, CardRowView, ErrorLine, itemTime, Link, useApp } from "../ui/parts";
import { CRUMB, DETAIL_WORD, SEP, W } from "../words";
import { SendButton } from "./comments";
import { FinishedLine } from "../ui/rows";
import { StoryBoxes } from "./item-detail";
import { CardReports } from "../report/viewer";

function Missing() {
  return <p class="empty">{W.notFound}</p>;
}

function Loading() {
  return (
    <p class="empty" data-testid="detail-loading">
      {W.loading}
    </p>
  );
}

/**
 * A detail head. `line` is its second line when the head reads the two lines of the row that was pressed
 * (lina-app#157); it is no `.sub`, so the state line stays the head's first grey line.
 */
export function Header({ title, line, children }: { title: ComponentChildren; line?: string | null; children?: ComponentChildren }) {
  return (
    <header class="detail-head">
      <FrameClose />
      <h1 class="detail-title">{title}</h1>
      {line ? (
        <p class="head-line" data-testid="head-line">
          {line}
        </p>
      ) : null}
      {children}
    </header>
  );
}

/**
 * Closes the detail frame the way the phone sheet's 닫기 does, one step back (or to the screen under it when the frame
 * was opened directly), then puts focus back on the list row that opened it (lina-app#161). Every record opened in the
 * frame since it opened is one step: 닫기 goes back past them all, so the frame closes at once, and the list keeps the
 * scroll it has now (lina-app#166).
 */
function closeFrame() {
  const hash = window.location.hash || "#/";
  const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [hash];
  let frames = 0;
  while (frames < stack.length && isFrame(parse(stack[stack.length - 1 - frames]))) frames += 1;
  const list = document.querySelector<HTMLElement>(".list-pane");
  const scroll = list?.scrollTop ?? null;
  const focusRow = () => {
    if (isFrame(parse(window.location.hash || "#/"))) return;
    const pane = document.querySelector<HTMLElement>(".list-pane");
    if (pane && scroll !== null) pane.scrollTop = scroll;
    [...document.querySelectorAll<HTMLAnchorElement>(".list-pane a")].find((link) => link.getAttribute("href") === hash)?.focus({ preventScroll: true });
  };
  if (frames < stack.length) {
    window.addEventListener("popstate", () => setTimeout(focusRow), { once: true });
    if (frames === 1) back();
    else window.history.go(-frames);
  } else {
    navigate(baseOf(parse(hash), stack), { replace: true });
    setTimeout(focusRow);
  }
}

/**
 * 닫기 in the head of the desktop pane, and Esc, which close it (lina-app#161). The phone sheet has its own 닫기 in its bar,
 * and a detail opened in 대화 its back control to the agent's window, so neither draws one here. Esc typed while a Korean
 * syllable is being composed, or while the bell's list is open, is theirs.
 */
function FrameClose() {
  const { wide } = useApp();
  const shown = wide && isFrame(parse(window.location.hash || "#/")) && !talkWindowOpen(wide);
  useEffect(() => {
    if (!shown) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing || event.defaultPrevented || document.querySelector(".popover")) return;
      closeFrame();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [shown]);
  if (!shown) return null;
  return (
    <button type="button" class="text-button frame-close" onClick={closeFrame} data-testid="frame-close">
      {W.close}
    </button>
  );
}

/**
 * An item's head title: its goal's name, then its own (itemContext), in every state, the line 1 its 결정 필요 row reads
 * (lina-app#157, #170); the record's title when neither may be drawn. The head never changes as a decision is answered.
 */
function itemHead(model: Model, detail: ItemDetail): string {
  return itemContext(model.items, detail) || detail.title;
}

/**
 * The 결정 필요 row an item's open decision is listed as in 수신함: the item's head reads that row's question as its second
 * line, under the name the row reads (itemHead), so the detail opens with the row that was pressed (lina-app#157).
 */
function useDecisionRow(id: string): { text: string } | null {
  const { model } = useApp();
  const answering = useAnswering();
  const pressed = useRef<{ id: string; row: { text: string } } | null>(null);
  const row = model.inbox.rows.find((each) => each.type === "decide" && each.target.kind === "item" && each.target.id === id);
  const shown = row?.type === "decide" ? { text: row.text } : null;
  if (shown) pressed.current = { id, row: shown };
  // The row leaves 수신함 as its answer is sent; the head keeps the line that was pressed (lina-app#166).
  return shown ?? (answering(`decide:${id}`) && pressed.current?.id === id ? pressed.current.row : null);
}

/**
 * A pending decision or a card's question, drawn the same way on a goal, a to-do or a work card. The head's state line is
 * the one place the state word is said (lina-app#161, #179, #395), so the box has no head and no state word.
 */
function DecisionBox({ text, agent, at }: { text: string | null; agent: string | null; at: number | null }) {
  const { model, now } = useApp();
  return (
    <Box testid="decision">
      {text ? <p class="box-text">{text}</p> : null}
      <span class="sub">{[agentName(model, agent), at ? ago(now - at) : null].filter(Boolean).join(SEP)}</span>
    </Box>
  );
}

/**
 * Where the owner answers, in the detail frame (lina-app#142): the choices, or a field with 보내기. The answer goes
 * the way it goes from 수신함 (Actions.answer, keyed as its 수신함 row), so the row leaves there too.
 */
function AnswerPlace({ answerKey, target, label, choices = [], labelOf = (choice) => choice, recommended = null, draft = null, onSend, testid }: { answerKey: string; target: { kind: "item" | "card"; id: string }; label: string; choices?: readonly string[]; labelOf?: (choice: string) => string; recommended?: string | null; draft?: string | null; onSend?: (answer: string) => void; testid: string }) {
  const actions = useActions();
  const error = actions.error(answerKey);
  const [text, setText] = useState(error?.text ?? draft ?? "");
  const busy = actions.busy(answerKey);
  const send = (answer: string) => {
    const body = answer.trim();
    if (!body || busy) return;
    onSend?.(body);
    const answered: Answer = choices.includes(body) ? { option: body } : { text: body };
    actions.answer(answerKey, target, answered);
  };
  return (
    <div class="answer-place" data-testid={testid}>
      {choices.length ? (
        <div class="choices" role="group" aria-label={label}>
          {/* The recommended choice first and filled, with no word, as the chat card's tiles (lina-app#430). */}
          {[...choices].sort((a, b) => Number(b === recommended) - Number(a === recommended)).map((choice) => (
            <button key={choice} type="button" class={`choice${choice === recommended ? " is-filled" : ""}`} disabled={busy} onClick={() => send(choice)}>
              {labelOf(choice)}
            </button>
          ))}
          {busy ? (
            <span class="send-why" data-testid="send-why">
              {W.sendWhyBusy}
            </span>
          ) : null}
        </div>
      ) : (
        <form
          class="comment-form"
          onSubmit={(event) => {
            event.preventDefault();
            send(text);
          }}
        >
          <KoreanInput label={label} value={text} onValue={setText} inline />
          <SendButton busy={busy} empty={!text.trim()} />
        </form>
      )}
      <ErrorLine line={error?.line} />
    </div>
  );
}

/** Whether an answer under this key waits for its toast: its decision leaves the frame as its row leaves 수신함. */
function useAnswering(): (key: string) => boolean {
  const actions = useActions();
  return (key) => actions.pending().hidden.has(key);
}

/**
 * An answered decision where its box stood (lina-app#153): the owner's answer; its question is the why above. `sent` is
 * an answer still waiting for its toast (lina-app#166): it shows at once, with no age yet.
 */
function AnsweredDecision({ detail, sent = null }: { detail: ItemDetail; sent?: string | null }) {
  const { model, now } = useApp();
  const answer = sent === null ? answerOf(detail) : { text: sent, at: null };
  if (!detail.decision) return null;
  return (
    <Box title={[detail.decision.kind === "ask" ? W.ask : W.act, W.answer].join(SEP)} testid="decision-answered">
      {answer ? <p class="box-text">{plainText(answer.text)}</p> : null}
      <span class="sub">{[agentName(model, detail.agent), W.answered, answer?.at ? ago(now - answer.at) : null].filter(Boolean).join(SEP)}</span>
    </Box>
  );
}

/** A to-do the person ticked, with no choices and no answer: nobody asked, so the detail draws no 질문 · 답 (lina-app#372). */
function tickedQuiet(detail: ItemDetail): boolean {
  const decision = detail.decision;
  return Boolean(decision?.answered && decision.choices.length === 0 && !answerOf(detail)?.text);
}

function ItemDecision({ detail }: { detail: ItemDetail }) {
  const { store } = useApp();
  const item = store.get("item", detail.id);
  const labelOf = (choice: string) => (item ? answerLabel(item, choice) : choice);
  const answering = useAnswering();
  const key = `decide:${detail.id}`;
  const [sent, setSent] = useState<string | null>(null);
  if (tickedQuiet(detail)) return null;
  if (detail.decision?.answered) return <AnsweredDecision detail={detail} />;
  if (!detail.decision) return null;
  // While the answer waits for its toast, the answer just sent stands where the box stood; 되돌리기
  // brings the box back with the answer in its field (lina-app#166).
  if (answering(key)) return <AnsweredDecision detail={detail} sent={sent === null ? null : labelOf(sent)} />;
  const waiting = detail.children.filter((child) => child.reason === "blocked_by_item").map((child) => child.title);
  return (
    <>
      <DecisionBox text={null} agent={detail.agent} at={null} />
      {waiting.length ? (
        <p class="sub waiting-on" data-testid="waiting-on">
          {W.waitingOn(waiting.join(", "))}
        </p>
      ) : null}
      <AnswerPlace key={key} answerKey={key} target={{ kind: "item", id: detail.id }} label={W.answerField} choices={detail.decision.choices} labelOf={labelOf} recommended={detail.decision.recommended} draft={sent} onSend={setSent} testid="decision-answer" />
    </>
  );
}

/**
 * A goal's or to-do's state line on its own page (itemLine): a goal reads the same fold of its cards as the work tab, a
 * stopped card makes it 중단됨 (lina-app#148); so does a to-do, of the cards its runs take it on in (lina-app#170). An open
 * decision dates it as its 수신함 row does, from when it was asked (lina-app#149, #179).
 */
function useItemLine(detail: ItemDetail): ItemLine {
  const { model } = useApp();
  // A goal's head reads the fold its rows read, the lists' one snapshot (lina-app#157, #231); only a goal no list holds
  // folds its detail's own cards.
  const goal = detail.kind === "goal" ? (model.goals.find((each) => each.id === detail.id) ?? goalState(model, detail, undefined)) : null;
  return itemLine(model, detail.id, goal ?? todoState(model, detail), detail.decision, detail.due);
}

/**
 * A goal's or to-do's state line with its time: its state words, 지남 when it is overdue (itemWords, lina-app#221). A goal
 * held at the judgement ceiling links to the to-dos that hold it (lina-app#511).
 */
function ItemState({ line, time }: { line: ItemLine; time: string }) {
  return (
    <span class="sub">
      <span class="state" data-state={line.state} data-testid="state">
        {line.reason === "ceiling" ? <Link href={href({ name: "todos" })}>{itemWords(line)}</Link> : itemWords(line)}
      </span>
      {time ? <span class="time">{`${SEP}${time}`}</span> : null}
    </span>
  );
}

/** The head's state line, a goal's question, its due date and the agent it was handed to. */
function DoneHead({ detail }: { detail: ItemDetail }) {
  const answering = useAnswering();
  const { model, now, store } = useApp();
  const cardFor = useCards();
  const actions = useActions();
  const line = useItemLine(detail);
  // A stopped task's result from its runs, under its state; nothing when it has none (lina-app#406).
  const item = store.get("item", detail.id);
  const stopped = item?.kind === "task" && line.state === "stopped" && !line.reason;
  const result = stopped ? stopResult(item) : null;
  // An open task's current line, as its card page drew it, unless the result above already says it.
  const current = item?.kind === "task" && (line.state === "in_progress" || line.state === "waiting" || line.state === "stopped") && detail.why && detail.why !== result && nowMayShow(detail.why, true) ? detail.why : null;
  // An answered decision no longer waits on the owner: the head reads 답함 and when, until the item moves on (lina-app#153).
  // So does one whose answer waits for its toast (lina-app#166).
  const answered = (detail.decision?.answered || (detail.decision && answering(`decide:${detail.id}`))) && detail.state !== "done";
  const answer = answered && detail.decision?.answered ? answerOf(detail) : null;
  // A goal whose record disagrees with itself says how in one line under its state, as its rows do (lina-app#237, #242).
  const why = detail.kind === "goal" ? (model.goals.find((each) => each.id === detail.id)?.why ?? null) : null;
  // The person's own to-do is no decision: it reads its due day and its keeper, and ends by its checkbox (lina-app#386).
  // Nor is an agent's with nothing to decide, which ends here by its checkbox (lina-app#492, #495).
  const plain = item?.kind === "todo" && (ownTodo(item) || endable(item));
  const decision = !(plain && line.reason === "decision");
  const card = item?.kind === "todo" && endable(item) ? cardFor(item) : null;
  return (
    <>
      <div class="head-check">
        {card?.mark.kind === "checkbox" ? <CardMark card={card} /> : null}
        {answered ? (
          <span class="sub">
            <span class="state" data-testid="state">
              {W.answered}
            </span>
            {answer ? <span class="time">{`${SEP}${ago(now - answer.at)}`}</span> : null}
          </span>
        ) : decision ? (
          <ItemState line={line} time={itemTime(line, now)} />
        ) : null}
      </div>
      {card?.mark.kind === "checkbox" ? <ErrorLine line={actions.cardError(detail.id)} /> : null}
      {result ? <WholeReason text={result} /> : null}
      {current ? (
        <span class="sub" data-testid="task-line">
          {current}
        </span>
      ) : null}
      {/* The one sentence the agent wrote for the goal's state (lina-app#337). */}
      {detail.kind === "goal" && detail.why ? (
        <span class="sub" data-testid="goal-line">
          {detail.why}
        </span>
      ) : null}
      {why ? (
        <span class="sub" data-testid="goal-why">
          {why}
        </span>
      ) : null}
      {/* The due date its row shows, in the same colours (lina-app#161). */}
      {detail.due ? (
        <span class="sub item-due" data-testid="item-due">
          {`${W.due}${SEP}`}
          <span class={`due-date${detail.due < model.today ? " is-overdue" : detail.due === model.today ? " is-today" : ""}`}>{dayLabel(detail.due)}</span>
        </span>
      ) : null}
      {WORK_ONLY && detail.agent && model.agents.some((each) => each.id === detail.agent) ? (
        <span class="sub" data-testid="assigned-bot">
          {W.assignedBot(agentName(model, detail.agent))}
        </span>
      ) : null}
    </>
  );
}

/** The key a goal title's write and its line go under, as Actions.rename keys them. */
const titleKey = (id: string) => `title:${id}`;

/**
 * A goal's head title, changed in place (lina-app#412): Enter sends, Escape leaves it, and leaving the field sends a
 * changed title. An empty field sends nothing and stays open. A refusal keeps the field open with what was typed; the
 * app's line for the core's code stands under the head (lina-app#505).
 */
function GoalTitle({ detail, shown }: { detail: ItemDetail; shown: string }) {
  const actions = useActions();
  const key = titleKey(detail.id);
  /** What the open field started from and reads now; null once closed, so the blur of a field that is going sends nothing. */
  const field = useRef<{ from: string; text: string } | null>(null);
  const [text, setText] = useState<string | null>(null);
  /** False after a send from leaving the field, so its refusal does not pull focus back. */
  const [holdFocus, setHoldFocus] = useState(true);
  const open = () => {
    const from = storedTitle(detail.title) ?? detail.title;
    actions.dismiss(key);
    field.current = { from, text: from };
    setHoldFocus(true);
    setText(from);
  };
  const close = () => {
    field.current = null;
    actions.dismiss(key);
    setText(null);
  };
  const send = async (fromEnter: boolean) => {
    if (!field.current || actions.busy(key) || !field.current.text.trim()) return;
    setHoldFocus(fromEnter);
    if (await actions.rename(detail.id, field.current.text)) close();
  };
  // A field disabled by its own send may blur: that send is already out.
  const leave = () => {
    if (!field.current || actions.busy(key)) return;
    if (field.current.text === field.current.from) close();
    else void send(false);
  };
  if (text === null) {
    return (
      <button type="button" class="detail-title-edit" aria-label={W.renameGoal(shown)} onClick={open}>
        {shown}
      </button>
    );
  }
  return (
    <KoreanInput
      label={W.goalTitle}
      value={text}
      onValue={(next) => {
        if (field.current) field.current.text = next;
        setText(next);
      }}
      onEnter={() => void send(true)}
      onEscape={close}
      onBlur={leave}
      autoFocus={holdFocus}
      disabled={actions.busy(key)}
      inline
    />
  );
}

function GoalBody({ detail }: { detail: ItemDetail }) {
  const { model } = useApp();
  const actions = useActions();
  const { cards } = goalCards(model, detail, undefined);
  const words = detail.basis.map((basis) => basis.text).filter((text, index, all) => Boolean(text) && all.indexOf(text) === index);
  const decisionRow = useDecisionRow(detail.id);
  return (
    <article class="detail" data-testid="screen-goal">
      <Header title={<GoalTitle key={detail.id} detail={detail} shown={itemHead(model, detail)} />} line={decisionRow?.text}>
        <ErrorLine line={actions.error(titleKey(detail.id))?.line} />
        <DoneHead detail={detail} />
        {WORK_ONLY ? null : <TodoKeeper detail={detail} />}
      </Header>
      <StoryBoxes id={detail.id} />
      <ItemDecision key={detail.id} detail={detail} />
      {words.length ? (
        <details class="box fold">
          <summary class="box-head">{W.ownerWords}</summary>
          {words.map((text) => (
            <p key={text} class="box-text">
              {text}
            </p>
          ))}
        </details>
      ) : null}
      {/* Every linked card, a stopped one too (`count` leaves those out): the rows the work tab shows (lina-app#170). */}
      {!WORK_ONLY && cards.rows.length ? (
        <Box title={W.cards}>
          <ul class="rows" aria-label={W.cards}>
            {/* The finished cards nothing names are one line, drawn as 완료 draws it (lina-app#242). */}
            {cards.rows.map((card) => (card.repeat ? <FinishedLine key={card.key} line={card} /> : <CardRowView key={card.key} card={card} />))}
          </ul>
        </Box>
      ) : null}
    </article>
  );
}

/** Whether the agent's own talk window stands beside the frame: a detail opened in 대화 on a wide window. */
function talkWindowOpen(wide: boolean): boolean {
  if (!wide) return false;
  const hash = window.location.hash || "#/";
  const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [hash];
  return tabOf(baseOf(parse(hash), stack)) === "talk";
}

/**
 * Who keeps a goal or a to-do and the one way to that agent's chat, opened at its card (lina-app#386, #430): in the 할 일 view
 * its panel's chat, else the agent's window. Beside that agent's window at 1280 the card is already there, so no way.
 */
function TodoKeeper({ detail }: { detail: ItemDetail }) {
  const { model, wide } = useApp();
  // A row in no loaded list (a dropped goal, a finished one past the first page) falls back to its record's agent.
  const keeper = chatHolding(model, detail.id) ?? (model.agents.some((agent) => agent.id === detail.agent) ? detail.agent : null);
  if (!keeper) return null;
  const name = agentName(model, keeper);
  const route = parse(window.location.hash || "#/");
  const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [window.location.hash || "#/"];
  const base = baseOf(route, stack);
  const beside = wide && base.name === "talk" && base.id === keeper;
  const go = () => (route.name === "todos" ? openTodoPanel({ kind: "chat", agent: keeper, card: detail.id }) : navigate({ name: "talk", id: keeper, card: detail.id }));
  return (
    <>
      <span class="sub" data-testid="item-keeper">
        {W.kept(name)}
      </span>
      {beside ? null : (
        <div>
          <button type="button" class="text-button" onClick={go} data-testid="item-chat">
            {W.talkTo(name)}
          </button>
        </div>
      )}
    </>
  );
}

function TodoBody({ detail }: { detail: ItemDetail }) {
  const { model } = useApp();
  const parent = !WORK_ONLY && detail.parent ? model.items.get(detail.parent) : null;
  const parentTitle = parent?.kind === "goal" ? storedTitle(parent.title) : null;
  const ownName = storedTitle(detail.title) ?? detail.title;
  const title = parent && parentTitle ? (
    <><Link href={href({ name: "goal", id: parent.id })}>{parentTitle}</Link>{ownName && `${CRUMB}${ownName}`}</>
  ) : itemHead(model, detail);
  const cards = detail.workCards.flatMap((id) => model.cards.get(id) ?? []);
  const decisionRow = useDecisionRow(detail.id);
  return (
    <article class="detail" data-testid="screen-item">
      <Header title={title} line={decisionRow?.text}>
        <DoneHead detail={detail} />
        {WORK_ONLY ? null : <TodoKeeper detail={detail} />}
        {parent?.kind === "goal" && !parentTitle && <Link href={href({ name: "goal", id: parent.id })}>{W.agentGoals}</Link>}
      </Header>
      <StoryBoxes id={detail.id} />
      {/* The work install has no chat: its to-do is answered here (lina-app#386 keeps it). */}
      {WORK_ONLY ? <ItemDecision key={detail.id} detail={detail} /> : null}
      {/* A task's reports, as its card page shows them (lina-app#50): a task opened from the chat keeps them. */}
      {WORK_ONLY ? null : <CardReports id={detail.id} />}
      {!WORK_ONLY && cards.length ? (
        <Box title={W.runs}>
          <ul class="rows" aria-label={W.cards}>
            {cards.map((card) => <CardRowView key={card.id} card={card} />)}
          </ul>
        </Box>
      ) : null}
    </article>
  );
}

/**
 * A stop's reason that the one gate passes, all of it (lina-app#241): three lines at most until 더 보기 opens it, so the
 * question it asks the owner is always in it or one tap away; 더 보기 shows only when the three lines cut it.
 */
function WholeReason({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  const [cut, setCut] = useState(false);
  const reason = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const measure = () => setCut(Boolean(reason.current && reason.current.scrollHeight > reason.current.clientHeight + 1));
    if (!open) measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [text, open]);
  return (
    <>
      <span ref={reason} class={open ? "sub wrap-line stop-reason" : "sub wrap-line stop-reason is-clamped"} data-testid="stop-reason">
        {text}
      </span>
      {cut || open ? (
        <button type="button" class="fold-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
          {open ? DETAIL_WORD.close : DETAIL_WORD.more}
        </button>
      ) : null}
    </>
  );
}

export function ItemScreen({ id }: { id: string }) {
  const { store } = useApp();
  const detail = store.itemDetail(id);
  const status = store.status("item", id);
  if (!detail) return status === "missing" ? <Missing /> : <Loading />;
  return detail.kind === "goal" ? <GoalBody detail={detail} /> : <TodoBody detail={detail} />;
}

export const GoalScreen = ItemScreen;
