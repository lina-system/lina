import { Fragment, type ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { Answer } from "../api/client";
import type { ItemDetail, WorkState } from "../api/client";
import { KoreanInput } from "../korean-input";
import { cardNow, doneFor, foldTitle, goalCards, goalState, itemContext, itemLine, itemWords, ownTitle, todoState, waitsOnOwner, wholeTitle, type CardRow, type CardSummary, type ItemLine, type Model, type StopReasonText } from "../model";
import { foldReason, wholeText } from "../model/fold";
import { plainText } from "../model/plain";
import { stopReason } from "../model/stop-reason";
import { answerOf, decisionHistory, goalHistory, historyLines, ownerWrote } from "../model/timeline";
import type { CardKind } from "../model/kind";
import type { Store } from "../data/store";
import { WORK_ONLY } from "../mode";
import { back, baseOf, href, isFrame, navigate, parse, tabOf, type Route } from "../router";
import { ago, clockAt, dayLabel } from "../time";
import { useActions } from "../ui/actions";
import { agentName, Box, CardRowView, ErrorLine, itemTime, KindMark, Link, Progress, StateTime, cardTime, cardTook, stateWords, useApp } from "../ui/parts";
import { CRUMB, DETAIL_WORD, reasonWord, ROUND11_WORD, ROUND9_WORD, SEP, STATE_WORD, W, waitWord } from "../words";
import { FoldLine, SendButton } from "./comments";
import { FinishedLine } from "./lists";
import { Talk } from "./talk";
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
function Header({ title, line, children }: { title: ComponentChildren; line?: string | null; children?: ComponentChildren }) {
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
 * and a detail opened in 대화 its back control to the agent's card, so neither draws one here. Esc typed while a Korean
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
 * The item with its comments' markdown markers out (plainText), the owner's left as saved (lina-app#226): a comment that
 * was only markers and spaces, with no reply, is no comment at all, never an empty or folded row (lina-app#166).
 */
function plainItem(detail: ItemDetail, owner: string | null | undefined): ItemDetail {
  const plain = <T extends { readonly text: string; readonly by: string }>(entries: readonly T[]) => entries.map((entry) => ({ ...entry, text: ownerWrote(entry.by, owner) ? (entry.text.trim() ? entry.text : "") : plainText(entry.text) }));
  return { ...detail, comments: plain(detail.comments).map((comment) => ({ ...comment, replies: plain(comment.replies).filter((reply) => reply.text) })).filter((comment) => comment.text || comment.replies.length) };
}

/**
 * A pending decision or a card's question, drawn the same way on a goal, a to-do or a work card. A goal's or a to-do's
 * head already says 결정 필요 and when it was asked, and its question when it reads the decision row's two lines: that
 * box has no head, no age, no state word and no sentence the head shows (lina-app#161, #179: the head's state line is the
 * word its 수신함 row reads). A card's question names the decision's wait, as its 수신함 row does.
 */
function DecisionBox({ text, agent, at, word = ROUND11_WORD.decisionWait, title = W.decide }: { text: string | null; agent: string | null; at: number | null; word?: string | null; title?: string | null }) {
  const { model, now } = useApp();
  return (
    <Box title={title ?? undefined} testid="decision">
      {text ? <p class="box-text">{text}</p> : null}
      <span class="sub">{[agentName(model, agent), word, at ? ago(now - at) : null].filter(Boolean).join(SEP)}</span>
    </Box>
  );
}

/**
 * Where the owner answers, in the detail frame (lina-app#142): the choices, or a field with 보내기. The answer goes
 * the way it goes from 수신함 (Actions.answer, keyed as its 수신함 row), so the row leaves there too.
 */
function AnswerPlace({ answerKey, target, label, choices = [], recommended = null, draft = null, onSend, testid }: { answerKey: string; target: { kind: "item" | "card"; id: string }; label: string; choices?: readonly string[]; recommended?: string | null; draft?: string | null; onSend?: (answer: string) => void; testid: string }) {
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
          {choices.map((choice) => (
            <button key={choice} type="button" class="choice" disabled={busy} aria-label={choice === recommended ? `${choice}${SEP}${W.recommended}` : choice} onClick={() => send(choice)}>
              {choice}
              {choice === recommended ? <span class="tag">{W.recommended}</span> : null}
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
 * An answered decision where its box stood (lina-app#153): its question and the owner's answer together. `sent` is an
 * answer still waiting for its toast (lina-app#166): it shows at once, with no age yet, and its question is not said
 * again when the head's second line (`headLine`) still reads it.
 */
function AnsweredDecision({ detail, headLine = null, sent = null }: { detail: ItemDetail; headLine?: string | null; sent?: string | null }) {
  const { model, now } = useApp();
  const answer = sent === null ? answerOf(detail) : { text: sent, at: null };
  if (!detail.decision) return null;
  return (
    <Box title={[detail.decision.kind === "ask" ? W.ask : W.act, W.answer].join(SEP)} testid="decision-answered">
      {headLine ? null : <p class="box-text">{plainText(detail.decision.text)}</p>}
      {answer ? <p class="box-text">{plainText(answer.text)}</p> : null}
      <span class="sub">{[agentName(model, detail.agent), W.answered, answer?.at ? ago(now - answer.at) : null].filter(Boolean).join(SEP)}</span>
    </Box>
  );
}

function ItemDecision({ detail, headLine }: { detail: ItemDetail; headLine?: string | null }) {
  const answering = useAnswering();
  const key = `decide:${detail.id}`;
  const [sent, setSent] = useState<string | null>(null);
  if (detail.decision?.answered) return <AnsweredDecision detail={detail} />;
  if (!detail.decision) return null;
  // While the answer waits for its toast, the question and the answer just sent stand where the box stood; 되돌리기
  // brings the box back with the answer in its field (lina-app#166).
  if (answering(key)) return <AnsweredDecision detail={detail} headLine={headLine} sent={sent} />;
  const waiting = detail.children.filter((child) => child.reason === "blocked_by_item").map((child) => child.title);
  return (
    <>
      <DecisionBox text={headLine ? null : plainText(detail.decision.text)} agent={detail.agent} at={null} word={null} title={null} />
      {waiting.length ? (
        <p class="sub waiting-on" data-testid="waiting-on">
          {W.waitingOn(waiting.join(", "))}
        </p>
      ) : null}
      <AnswerPlace key={key} answerKey={key} target={{ kind: "item", id: detail.id }} label={W.answerField} choices={detail.decision.choices} recommended={detail.decision.recommended} draft={sent} onSend={setSent} testid="decision-answer" />
    </>
  );
}

/** A history (기록) row: `time · one sentence` on one line (lina-app#123). */
function HistoryLine({ at, text, kind, who }: { at: number; text: string; kind?: string; who?: string }) {
  const { now } = useApp();
  return (
    <li class="history-row one-line" data-testid="history-row" data-kind={kind} title={who || undefined}>
      {[clockAt(at, now), text].join(SEP)}
    </li>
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

/** A goal's or to-do's state line with its time: its state words, 지남 when it is overdue (itemWords, lina-app#221). */
function ItemState({ line, time }: { line: ItemLine; time: string }) {
  return (
    <span class="sub">
      <span class="state" data-state={line.state} data-testid="state">
        {itemWords(line)}
      </span>
      {time ? <span class="time">{`${SEP}${time}`}</span> : null}
    </span>
  );
}

/** The head's state line, a goal's question, its due date and the agent it was handed to. */
function DoneHead({ detail }: { detail: ItemDetail }) {
  const answering = useAnswering();
  const { model, now } = useApp();
  const line = useItemLine(detail);
  // An answered decision no longer waits on the owner: the head reads 답함 and when, until the item moves on (lina-app#153).
  // So does one whose answer waits for its toast (lina-app#166).
  const answered = (detail.decision?.answered || (detail.decision && answering(`decide:${detail.id}`))) && detail.state !== "done";
  const answer = answered && detail.decision?.answered ? answerOf(detail) : null;
  // A goal whose record disagrees with itself says how in one line under its state, as its rows do (lina-app#237, #242).
  const why = detail.kind === "goal" ? (model.goals.find((each) => each.id === detail.id)?.why ?? null) : null;
  return (
    <>
      <div class="head-check">
        {answered ? (
          <span class="sub">
            <span class="state" data-testid="state">
              {W.answered}
            </span>
            {answer ? <span class="time">{`${SEP}${ago(now - answer.at)}`}</span> : null}
          </span>
        ) : (
          <ItemState line={line} time={itemTime(line, now)} />
        )}
      </div>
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

function GoalBody({ detail }: { detail: ItemDetail }) {
  const { model, wide } = useApp();
  const { cards, evidence } = goalCards(model, detail, undefined);
  const words = [detail.why, ...detail.basis.map((basis) => basis.text)].filter((text, index, all): text is string => Boolean(text) && all.indexOf(text) === index);
  // Its merges (the finished cards' evidence), question, runs, comments and close, one line each. An open
  // question is the box and the head above, so it is no history line until it is answered (lina-app#161).
  const open = detail.decision && !detail.decision.answered;
  const plain = plainItem(detail, undefined);
  const history = goalHistory(open ? { ...plain, decision: null } : plain, evidence, undefined);
  const decisionRow = useDecisionRow(detail.id);
  // The sentence its row draws under its name, by the one rule (wholeTitle, lina-app#231): no issue reference shows.
  const condition = wholeTitle(detail.doneCondition);
  return (
    <article class="detail" data-testid="screen-goal">
      <Header title={itemHead(model, detail)} line={decisionRow?.text}>
        <DoneHead detail={detail} />
      </Header>
      <ItemDecision key={detail.id} detail={detail} headLine={decisionRow?.text} />
      {condition ? (
        <Box title={W.doneCondition}>
          <p class="box-text">{condition}</p>
        </Box>
      ) : null}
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
      {history.length ? (
        <Box title={W.record} testid="goal-history">
          <ul class="history-rows" aria-label={W.record}>
            {history.map((row, index) =>
              row.held.length ? (
                <li key={`${row.at}:${index}`} class="history-row" data-testid="history-row" data-kind={row.kind}>
                  <FoldLine label={row.text} held={row.held} at={row.at} />
                </li>
              ) : (
                <HistoryLine key={`${row.at}:${index}`} at={row.at} text={row.text} kind={row.kind} />
              ),
            )}
          </ul>
        </Box>
      ) : null}
      {WORK_ONLY || talkWindowOpen(wide) ? null : <Talk key={detail.id} detail={detail} />}
    </article>
  );
}

/**
 * Whether the agent's own talk window stands beside the frame: a detail opened in 대화 on a wide window. The detail
 * then has no talk box of its own, so there is one place to talk to the agent (lina-app#153).
 */
function talkWindowOpen(wide: boolean): boolean {
  if (!wide) return false;
  const hash = window.location.hash || "#/";
  const stack = (window.history.state as { stack?: readonly string[] } | null)?.stack ?? [hash];
  return tabOf(baseOf(parse(hash), stack)) === "talk";
}

function TodoBody({ detail }: { detail: ItemDetail }) {
  const { model, wide } = useApp();
  const parent = !WORK_ONLY && detail.parent ? model.items.get(detail.parent) : null;
  const parentTitle = parent?.kind === "goal" ? foldTitle(parent.title) : null;
  const ownName = foldTitle(detail.title) ?? detail.title;
  const title = parent && parentTitle ? (
    <><Link href={href({ name: "goal", id: parent.id })}>{parentTitle}</Link>{ownName && `${CRUMB}${ownName}`}</>
  ) : itemHead(model, detail);
  const cards = detail.workCards.flatMap((id) => model.cards.get(id) ?? []);
  // An answered decision's question and answer are history (lina-app#153); an open one is its box above.
  const plain = plainItem(detail, undefined);
  const history = detail.decision?.answered ? historyLines(decisionHistory(plain)) : [];
  const decisionRow = useDecisionRow(detail.id);
  return (
    <article class="detail" data-testid="screen-item">
      <Header title={title} line={decisionRow?.text}>
        <DoneHead detail={detail} />
        {parent?.kind === "goal" && !parentTitle && <Link href={href({ name: "goal", id: parent.id })}>{W.agentGoals}</Link>}
      </Header>
      <ItemDecision key={detail.id} detail={detail} headLine={decisionRow?.text} />
      {detail.doneCondition ? (
        <Box title={W.doneCondition}>
          <p class="box-text">{detail.doneCondition}</p>
        </Box>
      ) : null}
      {!WORK_ONLY && cards.length ? (
        <Box title={W.runs}>
          <ul class="rows" aria-label={W.cards}>
            {cards.map((card) => <CardRowView key={card.id} card={card} />)}
          </ul>
        </Box>
      ) : null}
      {history.length ? (
        <Box title={W.record} testid="item-history">
          <ul class="history-rows" aria-label={W.record}>
            {history.map((row, index) => (
              <HistoryLine key={`${row.at}:${index}`} at={row.at} text={row.text ?? DETAIL_WORD.earlierRecords(row.folded)} kind={row.kind} />
            ))}
          </ul>
        </Box>
      ) : null}
      {WORK_ONLY || talkWindowOpen(wide) ? null : <Talk key={detail.id} detail={detail} />}
    </article>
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

/**
 * A work card's head: its kind icon and word, its name (the name its row reads, else the checked title or the card's
 * own title, lina-app#153) and its state line. The kind is never the title (lina-app#149): with no title at all the
 * head reads 제목 없음 in grey. The core serves no kind of a card, and `code` is what cardKind reads when nothing
 * names one: a kind not known shows no kind, never 코드 (lina-app#153).
 */
function CardHead({ work, title, untitled, children }: { work: CardKind; title: string | null; untitled?: string; children: ComponentChildren }) {
  return (
    <header class="detail-head">
      <FrameClose />
      {work === "code" ? null : <KindMark work={work} word />}
      <h1 class={title ? "detail-title" : "detail-title is-kind"}>{title ?? untitled ?? W.untitled}</h1>
      {children}
    </header>
  );
}

/**
 * Where to answer a read-only card that waits on the owner (lina-app#171): the 대화 of the agent that owns it, when the card
 * names one the app knows. Text and a link only: a read-only card has no write control at all (lina-app#149), so no line
 * says it cannot be changed (G138).
 */
function AnswerWhere({ agent = null }: { agent?: string | null }) {
  const { model } = useApp();
  const owner = model.agents.find((each) => each.id === agent);
  return owner ? (
    <span class="sub answer-where" data-testid="answer-where">
      {`${ROUND9_WORD.answerWhere}${SEP}`}
      <Link href={href({ name: "talk", id: owner.id })}>{ROUND9_WORD.talkWith(owner.name)}</Link>
    </span>
  ) : null;
}

/** What a card does now as its 지금 box says it (cardNow): none on a stopped card whose head already says the same words. */
function nowShown(text: string | null | undefined, state: WorkState, stop: CardRow["stop"]): string | null {
  if (!text) return null;
  return state === "stopped" && [stop?.words, stop?.reason?.text].some((said) => said?.includes(text)) ? null : text;
}

/**
 * The cards a folded line stands for (lina-app#171), in the detail it opens: one `time · state · sentence` line each, the
 * opened card first, then newest first, each the link to its own card. The sentence is its result line, else the first
 * sentence of its latest note a person may read, else its own name. The cards nothing names, when they are several
 * agents', say how many each agent has instead, each the link to that agent's 완료 (lina-app#237).
 */
function FoldMembers({ id, fold, byAgent }: { id: string; fold: readonly CardRow[] | undefined; byAgent: boolean }) {
  const { model, store, now } = useApp();
  if (!fold) return null;
  if (byAgent) {
    const counts = new Map<string, number>();
    for (const card of fold) counts.set(card.agent ?? "", (counts.get(card.agent ?? "") ?? 0) + 1);
    return (
      <Box title={ROUND9_WORD.foldMembers(fold.length)} testid="fold-members">
        <ul class="history-rows" aria-label={ROUND9_WORD.foldMembers(fold.length)}>
          {[...counts].sort((a, b) => b[1] - a[1]).map(([agent, count]) => (
            <li key={agent} class="history-row" data-testid="fold-agent">
              <Link href={href(agent ? { name: "done", agent } : { name: "done" })}>{[agentName(model, agent), W.cardsCount(count)].filter(Boolean).join(SEP)}</Link>
            </li>
          ))}
        </ul>
      </Box>
    );
  }
  const note = (cardId: string) => wholeText(store.record()?.cards.cards.find((card) => card.id === cardId)?.now);
  const cards = [...fold.filter((card) => card.id === id), ...fold.filter((card) => card.id !== id)];
  // A card nothing names has no sentence of its own: its line is its time and state, never the kind word (lina-app#242).
  return (
    <Box title={ROUND9_WORD.foldMembers(cards.length)} testid="fold-members">
      <ul class="history-rows" aria-label={ROUND9_WORD.foldMembers(cards.length)}>
        {cards.map((card) => {
          const at = card.endedAt ?? card.stateAt ?? card.startedAt;
          const line = [at === null ? "" : clockAt(at, now), stateWords(card.state, card.reason, card.stop), card.result ?? note(card.id) ?? card.own ?? (card.title === null ? "" : card.name)].filter(Boolean).join(SEP);
          return (
            <li key={card.id} class="history-row" data-testid="fold-member">
              <Link href={card.href}>{line}</Link>
            </li>
          );
        })}
      </ul>
    </Box>
  );
}

/**
 * The line of the cards nothing names that a group's address names (lina-app#244): the one its list draws with that
 * card newest, from that list (every agent's 완료, one agent's, or a goal's work list), never another list's.
 */
export function groupOf(route: Extract<Route, { name: "group" }>, model: Model, store: Store): CardRow | undefined {
  const goal = route.goal ? store.itemDetail(route.goal) : undefined;
  const rows = route.goal
    ? goal
      ? goalCards(model, goal, undefined).cards.rows
      : []
    : route.agent
      ? doneFor(model, route.agent)
      : model.home.finished.rows;
  return rows.find((line) => line.title === null && line.id === route.id && line.fold);
}

/**
 * The detail of a line of the cards nothing names, opened from that line (lina-app#242) at its own address (lina-app#244):
 * it speaks of the line, never of the one card it opens first. Its head is the line's name (how many cards), 완료 with
 * the newest card's time said as such, and how many agents' cards it holds (or the one agent's name); under it the cards
 * by agent (FoldMembers).
 */
export function GroupScreen({ route }: { route: Extract<Route, { name: "group" }> }) {
  const { model, store, now } = useApp();
  const line = groupOf(route, model, store);
  // A list read only in part, or a goal not read yet, may still hold the line.
  if (!line?.fold) return !model.finished.all || (route.goal && store.status("item", route.goal) === "pending") ? <Loading /> : <Missing />;
  const fold = line.fold;
  const agents = new Set(fold.map((card) => card.agent)).size;
  return (
    <article class="detail" data-testid="screen-card">
      <Header title={line.name}>
        <span class="sub" data-testid="group-head">
          <span class="state" data-state="done">
            {STATE_WORD.done}
          </span>
          {line.endedAt === null ? null : <span class="time">{`${SEP}${W.newest(ago(now - line.endedAt))}`}</span>}
        </span>
        <span class="sub" data-testid="group-agents">
          {agents > 1 ? W.agentsCount(agents) : agentName(model, line.agent)}
        </span>
      </Header>
      <FoldMembers id={line.id} fold={fold} byAgent={agents > 1} />
    </article>
  );
}

/** The card's own title under its head's state line when the head reads another name, its row's (lina-app#153). */
function OwnTitleLine({ own, title }: { own: string | null; title: string | null }) {
  if (!own || own === title) return null;
  return (
    <span class="sub one-line" data-testid="card-own-title">
      {own}
    </span>
  );
}

/**
 * A detail head's state line: a stopped one reads the words and the time its list row reads (stopReason, cardTime).
 * A read-only card has no place to answer, so it makes no claim that the owner must act: the state word alone
 * (lina-app#153).
 */
/** Whether the state line already says why a stopped card stopped: its row's stop words follow 중단됨 there (lina-app#156). */
function stateSaysWhy(state: WorkState, reason: string | null, row: CardRow | undefined, readOnly: boolean): boolean {
  return state === "stopped" && Boolean(row?.stop) && !(readOnly && waitsOnOwner(state, reason, row));
}

function HeadState({ state, reason, row, time, readOnly = false }: { state: WorkState; reason: string | null; row: CardRow | undefined; time: string; readOnly?: boolean }) {
  if (readOnly && waitsOnOwner(state, reason, row)) return <StateTime state={state} time={time} />;
  // A reason longer than the row says is said whole under the state line, which keeps the words before it (lina-app#171).
  const stop = state === "stopped" && row?.stop ? { ...row.stop, words: row.stop.reason?.lead ?? stopReason(row).word } : undefined;
  return <StateTime state={state} reason={reason} stop={stop} time={time} />;
}

/**
 * Why a stopped card stopped, one line under its state line (lina-app#157): what it waits for by the core's reason
 * (결정 대기, 피드백 대기, else the reason's own word) and its ask; 이유 없음 when the card gives neither. A reason longer
 * than its row says (`whole`) is said once, all of it, wrapped, under the words before it (lina-app#171).
 */
function StopWhy({ reason, words, whole = null, carried, stoppedAt, card }: { reason: string | null; words: string | null | undefined; whole?: StopReasonText | null; carried: boolean; stoppedAt: number | null; card?: CardRow }) {
  const word = waitWord(reason) ?? reasonWord(reason);
  return (
    <>
      {carried ? null : (
        <span class="sub" data-testid="stop-why">
          {whole?.lead || words || word || DETAIL_WORD.noReason}
        </span>
      )}
      {whole?.folded ? <FoldLine label={DETAIL_WORD.foldedReason} held={[{ at: stoppedAt, by: card?.agent ?? null, text: whole.text }]} /> : whole ? <WholeReason text={whole.text} /> : null}
    </>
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

/** The words of a run's state (work-client.yaml Run.state). */
const RUN_WORD: Readonly<Record<string, string>> = {
  queued: STATE_WORD.planned,
  running: STATE_WORD.in_progress,
  checking: STATE_WORD.in_progress,
  reviewing: STATE_WORD.in_progress,
  unjudged: W.outcome.ended,
  proven: W.outcome.ended,
  accepted: W.outcome.accepted,
  rejected: W.outcome.rejected,
  cancelled: W.outcome.stopped,
};

export function CardScreen({ id }: { id: string }) {
  const { model, store, now } = useApp();
  const answering = useAnswering();
  const detail = store.cardDetail(id);
  const row = model.cards.get(id);
  // The work tab's row of the card: one of several under one title, in its group or another, leads with its own name
  // (lina-app#242), so the head reads that name and its goal's title is the 목표 line under it. A finished card reads
  // the 완료 line it stands in.
  const listed =
    [...model.running.rows, ...model.home.planned.rows, ...model.home.waiting.rows, ...model.home.review.rows.flatMap((each) => (each.type === "review" ? [each.card] : []))].find((card) => card.id === id) ??
    model.home.finished.rows.find((line) => line.title !== null && (line.fold ?? [line]).some((card) => card.id === id));
  const led = listed && listed.title !== null && listed.name !== listed.title ? { name: listed.name, goal: listed.title } : null;
  if (!detail) {
    if (store.status("item", id) === "missing") return <Missing />;
    if (!row) return <Loading />;
    // The card's detail is read only now that it is open: its list row's head and now line show while it comes.
    return (
      <article class="detail" data-testid="screen-card">
        <CardHead work={row.work} title={led?.name ?? row.title}>
          <HeadState state={row.state} reason={row.reason} row={row} time={[cardTime(row, now), cardTook(row)].filter(Boolean).join(SEP)} readOnly={row.readOnly} />
          {row.state === "stopped" ? <StopWhy reason={row.reason} words={row.stop?.words} whole={row.stop?.reason} carried={stateSaysWhy(row.state, row.reason, row, Boolean(row.readOnly))} stoppedAt={row.stateAt} card={row} /> : null}
          <OwnTitleLine own={row.own} title={led?.name ?? row.title} />
          {led ? (
            <span class="sub" data-testid="card-goal">
              {[W.goals, led.goal].join(SEP)}
            </span>
          ) : null}
          {row.readOnly && waitsOnOwner(row.state, row.reason, row) ? <AnswerWhere agent={row.agent} /> : null}
        </CardHead>
        {nowShown(row.now, row.state, row.stop) ? (
          <Box title={W.now} testid="card-now">
            <p class="box-text">{row.now}</p>
          </Box>
        ) : null}
        <Loading />
      </article>
    );
  }
  // Every question the card has, answered or not yet. Only a wait on the person can be answered, with one of its
  // options or in words (`POST /work/items/{id}/answer`); a stopped task has no place to answer.
  const everyQuestion = (store.record()?.inbox.questions ?? []).filter((question) => question.cardId === id);
  const questions = everyQuestion.filter((question) => !answering(`question:${id}:${question.commentId}`));
  const item = store.get("item", id);
  const wait = item?.kind === "wait" ? item.wait : null;
  // The goal (project) the card serves, in its head; a goal title that would show raw text is left out.
  const goal = store.record()?.goals.goals.find((candidate) => candidate.workCards.some((card) => card.id === id));
  const goalLine = (goal && !foldReason(goal.title) ? goal.title : null) ?? led?.goal ?? null;
  // A card from a board the core only reads (lina#481) has no place to answer and no other write (lina-app#149).
  const readOnly = Boolean(detail.readOnly || row?.readOnly);
  // The head reads the name of the row that was tapped (its goal's title when the row leads with it); the card's own
  // title is the line under it when it differs (lina-app#153), read by its row's rule (ownTitle).
  const own = ownTitle(detail) ?? row?.own ?? null;
  // A card opened by its address before the list holds its row: its name is the row's, so the head reads 불러오는 중 until
  // the list is read, never 제목 없음 (lina-app#253), which stays for a card the board does not know.
  const unlisted = !row && store.status("items") === "pending";
  const title = unlisted ? null : (led?.name ?? row?.title ?? own);
  // The head reads the state of the row that was pressed, the list's snapshot, until the next refresh moves both; the
  // detail read later may already say another (lina-app#157). A card with no row reads its detail's.
  const state = row?.state ?? detail.state;
  const reason = row ? row.reason : detail.reason;
  const foldLine = model.home.finished.rows.find((line) => line.fold?.some((card) => card.id === id));
  const fold = foldLine?.fold;
  // What the card does now (G138), from the one function its row reads too: the 지금 box.
  const summary = store.record()?.cards.cards.find((card) => card.id === id) as CardSummary | undefined;
  const doing = cardNow({ state, plain: detail.plain, reason, waitingOn: summary?.waitingOn, retry: summary?.retry }, everyQuestion.length > 0);
  const nowLine = nowShown(doing?.text, state, row?.stop);
  // The runs the core lists for the task, newest first: when each began, its tool, how it stands and why it ended.
  const runs = [...detail.runs].sort((a, b) => b.startedAt - a.startedAt);
  const nothing = cardShowsNothing({ fold: Boolean(fold), questions: questions.length, now: Boolean(nowLine), result: Boolean(detail.plain.result), runs: runs.length });
  return (
    <article class="detail" data-testid="screen-card">
      <CardHead work={row?.work ?? "code"} title={title} untitled={unlisted ? W.loading : undefined}>
        <HeadState state={state} reason={reason} row={row} time={row ? [cardTime(row, now), cardTook(row)].filter(Boolean).join(SEP) : ""} readOnly={readOnly} />
        {state === "stopped" ? <StopWhy reason={reason} words={row?.stop?.words} whole={row?.stop?.reason} carried={stateSaysWhy(state, reason, row, readOnly)} stoppedAt={row?.stateAt ?? null} card={row} /> : null}
        {unlisted ? null : <OwnTitleLine own={own} title={title} />}
        {goalLine && goalLine !== title ? (
          <span class="sub" data-testid="card-goal">
            {[W.goals, goalLine].join(SEP)}
          </span>
        ) : null}
        {state === "in_progress" && detail.todoProgress.total > 0 ? <Progress done={detail.todoProgress.done} total={detail.todoProgress.total} word /> : null}
        {readOnly && waitsOnOwner(state, reason, row) ? <AnswerWhere agent={row?.agent ?? detail.agent} /> : null}
      </CardHead>
      <FoldMembers id={id} fold={fold} byAgent={foldLine?.title === null && new Set(fold?.map((card) => card.agent)).size > 1} />
      {WORK_ONLY ? null : <CardReports id={id} />}
      {/* Each question with the place to answer it, keyed as its 수신함 row, so answering here hides that row too. */}
      {questions.map((question) => (
        <Fragment key={question.commentId}>
          <DecisionBox text={plainText(question.body)} agent={question.agent} at={question.askedAt} />
          {readOnly ? null : <AnswerPlace key={question.commentId} answerKey={`question:${id}:${question.commentId}`} target={{ kind: "card", id }} label={W.answerField} choices={wait?.options ?? []} recommended={wait?.recommend || null} testid="decision-answer" />}
        </Fragment>
      ))}
      {nowLine ? (
        <Box title={W.now} testid="card-now">
          <p class="box-text">{nowLine}</p>
        </Box>
      ) : null}
      {detail.plain.result ? (
        <Box title={W.doneSoFar} testid="card-done-so-far">
          <p class="box-text">{detail.plain.result}</p>
        </Box>
      ) : null}
      {nothing ? (
        <p class="empty" data-testid="card-nothing">
          {ROUND11_WORD.nothingYet}
        </p>
      ) : null}
      {runs.length ? (
        <Box title={W.record} testid="card-runs">
          <ul class="history-rows" aria-label={W.record}>
            {runs.map((run) => (
              <HistoryLine key={run.id} at={run.startedAt} text={[run.profile, RUN_WORD[run.status] ?? run.status, run.summary].filter(Boolean).join(SEP)} kind="run" />
            ))}
          </ul>
        </Box>
      ) : null}
    </article>
  );
}

/**
 * Whether a card has nothing of its own to show yet (lina-app#179), the one place its 아직 기록 없음 line is decided: no
 * folded line, question, now or result line or run.
 */
function cardShowsNothing(card: { readonly fold: boolean; readonly questions: number; readonly now: boolean; readonly result: boolean; readonly runs: number }): boolean {
  return !card.fold && !card.questions && !card.now && !card.result && !card.runs;
}
