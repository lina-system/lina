import type { ComponentChildren } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { AgentTalkEvent, AgentTalkHistory, Approval, ApprovalDecision, Item, TalkEvent, ToolStep } from "../api/client";
import type { Source, TalkResult } from "../data/source";
import { KoreanInput } from "../korean-input";
import { Markdown, plainLine } from "../markdown";
import { type Arrival, flush, type Paced, pace } from "../model/pace";
import { approvalLabel } from "../model/todos";
import { messageParts, referencesAsSummaries } from "../report/reference";
import { DraftReportCard, ReportCard, reportLinkClick } from "../report/viewer";
import { href, linkClick } from "../router";
import { clock, clockAt } from "../time";
import { ApprovalCard, ItemCard } from "../ui/card";
import { PanelIcon } from "../ui/icons";
import { AgentMark, agentName, ErrorLine, SeenCtx, useApp } from "../ui/parts";
import { SEP, STATE_WORD, STEP_WORD, W } from "../words";
import { DoingLine } from "./doing-line";
import { useOpen, useSideNav } from "../ui/side-nav";

/**
 * One agent message of a turn. `message.started` opens it under `id`. The relay sends no `message.started`, so its
 * one bubble keeps `id` null and every delta and completion lands there.
 */
export interface TalkBubble {
  readonly id: string | null;
  readonly text: string;
  readonly open: boolean;
  /** A card this turn opened (`message.started` with `ref`). The line draws that card. */
  readonly ref?: MessageRef;
  /** A report being written (`report.card`, lina-app#415). The line draws its card. */
  readonly draft?: DraftReport;
  /** The `report` call whose draft card this stored card replaced, so the pacing takes the two for one card. */
  readonly call?: string;
}

/** The title and line so far of one `report` call. */
export interface DraftReport {
  readonly call: string;
  readonly title: string;
  readonly line: string;
}

/** The empty bubble a turn shows as soon as it streams, before the first frame, as a one-message turn does today. */
const OPEN_BUBBLE: TalkBubble = { id: null, text: "", open: true };

interface LiveQuestion {
  readonly requestId: string;
  readonly question: string;
  readonly choices: readonly string[];
  readonly recommend?: string;
}

/**
 * A question a call put to the person (lina-app#335): a `clarify` or `approval` entry of the history, or one the stream
 * asked. Open, it is the question's card; answered, the card folded to one line with the answer.
 */
interface Asked {
  readonly approval: boolean;
  readonly question: string;
  /** The core's words of the question: the title of the to-do it becomes when its wait runs out. */
  readonly content: string;
  readonly options: readonly string[];
  readonly recommend: string | null;
  readonly state: "open" | "answered" | "unanswered";
  /** The option, `approve` or `reject`, or the person's own words; null when none is kept. */
  readonly answer: string | null;
}

/** A live question's answer, drawn where it was given among the turn's bubbles. */
interface TalkAnswer {
  readonly before: number;
  readonly asked: Asked;
}

function askedOf(question: LiveQuestion): Asked {
  return { approval: false, question: question.question, content: question.question, options: question.choices, recommend: question.recommend ?? null, state: "open", answer: null };
}

function orderedChoices(choices: readonly string[], recommend: string | undefined): readonly string[] {
  if (recommend === undefined || !choices.includes(recommend)) return choices;
  return [recommend, ...choices.filter((choice) => choice !== recommend)];
}

function answerWord(asked: Asked): string | null {
  if (asked.approval && asked.answer === "approve") return W.approvalApprove;
  if (asked.approval && asked.answer === "reject") return W.approvalReject;
  return asked.answer;
}

/** A declined approval is closed but not done: its fold has a grey cross, neither the open question's ring nor the green tick (lina-app#443). */
function foldMark(asked: Asked): "done" | "declined" | "question" {
  if (asked.approval && asked.answer === "reject") return "declined";
  return asked.state === "answered" ? "done" : "question";
}

/** A question as a card in the chat: open, its tiles, the recommended one first; else one line with its answer. */
function AskedCard({ asked, onChoose }: { asked: Asked; onChoose?: (choice: string) => void }) {
  if (asked.state !== "open") {
    const answer = answerWord(asked);
    return (
      <div class="item-card is-folded" data-testid="talk-answered" role="group" aria-label={answer ? `${asked.question}${SEP}${answer}` : asked.question}>
        <div class="item-card-row">
          <span class={`item-card-mark is-${foldMark(asked)}`} aria-hidden="true" />
          <span class="item-card-text">
            <span class="item-card-title">{asked.question}</span>
            {answer ? (
              <span class="item-card-answer">
                {SEP}
                {answer}
              </span>
            ) : null}
          </span>
        </div>
      </div>
    );
  }
  const options = orderedChoices(asked.options, asked.recommend ?? undefined);
  return (
    <div class="item-card is-question" data-testid="talk-question">
      <div class="item-card-row">
        <span class="item-card-mark is-question" aria-hidden="true" />
        <span class="item-card-text">
          <span class="item-card-title">{asked.question}</span>
        </span>
      </div>
      {options.length ? (
        <div class="item-card-tiles" role="group" aria-label={asked.question}>
          {options.map((option) => (
            <button key={option} type="button" class={`item-card-tile${option === asked.recommend ? " is-recommended" : ""}`} disabled={!onChoose} onClick={() => onChoose?.(option)}>
              {option}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

function bubbleAt(bubbles: readonly TalkBubble[], messageId: string): number {
  const keyed = bubbles.findIndex((bubble) => bubble.id !== null && bubble.id === messageId);
  return keyed >= 0 ? keyed : bubbles.findIndex((bubble) => bubble.id === null && !bubble.draft);
}

function withoutDrafts(bubbles: readonly TalkBubble[]): readonly TalkBubble[] {
  return bubbles.filter((bubble) => !bubble.draft);
}

/** Puts `next` in the place of an empty bubble that waits for the turn's first words, else after the others. */
function openedAfter(bubbles: readonly TalkBubble[], next: TalkBubble): readonly TalkBubble[] {
  const last = bubbles.at(-1);
  if (last && last.id === null && last.text === "" && !last.draft) return [...bubbles.slice(0, -1), next];
  return [...bubbles, next];
}

/**
 * Opens one bubble per `message.started` and changes only the bubble that frame's message id names. `report.card`
 * keeps one draft bubble per call, which the call's `message.started` replaces and its `tool.failed` drops.
 */
export function applyAssistantFrame(bubbles: readonly TalkBubble[], event: TalkEvent | AgentTalkEvent): readonly TalkBubble[] {
  if (event.event === "report.card") {
    const { call_id: call, title, line } = event.data;
    const next: TalkBubble = { id: null, text: "", open: true, draft: { call, title, line } };
    if (bubbles.some((bubble) => bubble.draft?.call === call)) return bubbles.map((bubble) => (bubble.draft?.call === call ? next : bubble));
    return openedAfter(bubbles, next);
  }
  if (event.event === "message.started") {
    const id = event.data.message.id;
    const ref = event.data.message.ref;
    const call = event.data.message.ref?.kind === "report" && "call_id" in event.data ? event.data.call_id : undefined;
    const opened: TalkBubble = { id, text: "", open: true, ...(ref ? { ref } : {}) };
    if (call !== undefined && bubbles.some((bubble) => bubble.draft?.call === call)) return bubbles.map((bubble) => (bubble.draft?.call === call ? { ...opened, call } : bubble));
    return openedAfter(bubbles, opened);
  }
  if (event.event === "tool.failed") {
    const call = "call_id" in event.data ? event.data.call_id : undefined;
    return call !== undefined && bubbles.some((bubble) => bubble.draft?.call === call) ? bubbles.filter((bubble) => bubble.draft?.call !== call) : bubbles;
  }
  if (event.event !== "assistant.delta" && event.event !== "assistant.completed") return bubbles;
  const index = bubbleAt(bubbles, event.data.message_id);
  if (index < 0) return bubbles;
  const bubble = bubbles[index];
  const next = event.event === "assistant.delta" ? { ...bubble, text: bubble.text + event.data.delta } : { ...bubble, text: event.data.content, open: false };
  return bubbles.map((each, at) => (at === index ? next : each));
}

function bubblesDone(bubbles: readonly TalkBubble[]): boolean {
  return bubbles.length > 0 && bubbles.every((bubble) => !bubble.open);
}

/** The reply is finished when every bubble is closed and one of them is the text, not only a card the turn opened. */
function replySettled(bubbles: readonly TalkBubble[]): boolean {
  return bubblesDone(bubbles) && bubbles.some((bubble) => !bubble.ref && !bubble.draft);
}

/** A bubble still taking deltas types. A closed one is done, unless the turn broke off or the owner stopped it. */
function shownState(open: boolean, turnState: "sending" | "streaming" | "queued" | "done" | "failed" | "stopped"): ThreadLine["state"] {
  if (turnState === "stopped") return "stopped";
  if (open && turnState === "streaming") return "streaming";
  return turnState === "failed" ? "failed" : "done";
}

type TalkDelivery = "steered" | "queued" | "answered";

/** `delivery` on `talk.started`, when the core sent one. The relay's item talk has no field for it. */
function deliveryOf(event: TalkEvent | AgentTalkEvent): TalkDelivery | undefined {
  if (event.event !== "talk.started" || !("delivery" in event.data)) return undefined;
  const delivery = event.data.delivery;
  return delivery === "steered" || delivery === "queued" || delivery === "answered" ? delivery : undefined;
}

/** The one line a failed turn shows for its `error` frame's cause; a cause the app does not know reads as the general line. */
export function failedLine(frame: { readonly cause: string; readonly resets_at?: number }): string {
  if (frame.cause === "limit" && frame.resets_at !== undefined) return W.talkLimitUntil(clockAt(frame.resets_at, Date.now() / 1000));
  return W.talkFailedCause[frame.cause] ?? W.talkFailed;
}

/**
 * The one line a refused turn shows; the message stays in the field. `no_owning_agent` is the core's own and comes
 * only from a to-do's conversation; any other 409 is the agent gateway's (`admission_conflict` and others) and, like
 * its 429, means the agent is busy (lina-app#158).
 */
export function talkError(result: Extract<TalkResult, { ok: false }>): string {
  // The core's own words for the refusal (`error.message`) are the line; the table below is for a refusal that carries none.
  if (result.message) return result.message;
  if (result.code === "unknown_agent") return W.talkUnknownAgent;
  if (result.code === "no_owning_agent") return W.talkNoAgent;
  switch (result.status) {
    case 502:
      return W.talkRefusedKey;
    case 429:
    case 409:
      return W.talkBusy;
    case 503:
      return W.talkDown;
    case 413:
      return W.talkTooLong;
    case 404:
      return W.notFound;
    case 0:
      return W.offline;
    default:
      return W.saveFailed;
  }
}

/** One message as a 대화 window draws it. `at`: when it was written, in seconds; null when the core gave no time. */
export interface ThreadLine {
  readonly key: string;
  readonly mine: boolean;
  readonly text: string;
  readonly at: number | null;
  readonly state: "kept" | "sending" | "streaming" | "done" | "failed" | "stopped";
  /** Who wrote an agent line, when one window holds lines of more than one agent; else the window's agent. */
  readonly agent?: string;
  /** The core's id of a history line (lina#753); an older core sends none. */
  readonly id?: string;
  /** What a card message stands for (lina-app#293): an item, or a report with the agent's line in `text`. */
  readonly ref?: MessageRef;
  /** A report being written (lina-app#415). */
  readonly draft?: DraftReport;
  /** A question a call put to the person, open or answered (lina-app#335). */
  readonly asked?: Asked;
  /**
   * A bubble of a turn this page streams, paced by `key` (lina-app#464). `ready`: its text is complete, because it is
   * closed, the next message of its turn has started, or the turn's stream has ended.
   */
  readonly pace?: { readonly key: string; readonly ready: boolean };
  /** Shown by the pacing after the window opened: it pops in. */
  readonly arrived?: boolean;
}

type MessageRef = NonNullable<AgentTalkHistory["messages"][number]["ref"]>;

/** A date between days, a run of one sender's messages (its time is the last message's), or a card of its own. */
export type ThreadPart =
  | { readonly kind: "day"; readonly key: string; readonly label: string }
  | { readonly kind: "group"; readonly key: string; readonly mine: boolean; readonly agent: string | undefined; readonly lines: readonly ThreadLine[]; readonly at: number | null }
  | { readonly kind: "card"; readonly key: string; readonly line: ThreadLine & { readonly ref: MessageRef } }
  | { readonly kind: "asked"; readonly key: string; readonly line: ThreadLine; readonly asked: Asked }
  | { readonly kind: "draft"; readonly key: string; readonly line: ThreadLine; readonly draft: DraftReport };

/** A pause longer than this starts a new group, as a chat app does. */
const GROUP_GAP_S = 5 * 60;

function dayOf(seconds: number): string {
  return new Date(seconds * 1000).toDateString();
}

function dayWord(at: number, now: number): string {
  if (dayOf(at) === dayOf(now)) return W.today;
  if (dayOf(at) === dayOf(now - 86_400)) return W.yesterday;
  const date = new Date(at * 1000);
  return W.talkDate(date.getMonth() + 1, date.getDate(), date.getFullYear() === new Date(now * 1000).getFullYear() ? null : date.getFullYear());
}

/** A line drawn as a card of its own: one that stands for an item or a report, with no words of the person's (lina-app#336). */
function drawnAsCard(line: ThreadLine): line is ThreadLine & { readonly ref: MessageRef } {
  return line.ref !== undefined && !(line.mine && line.text.trim());
}

/**
 * A question whose wait ran out is the to-do it became, one card (lina-app#429). The core writes the to-do's card after
 * the question, so each card of a to-do takes the earliest question before it with its words that no card took yet: the
 * card stands where that question was asked and draws nothing at its own place. A question no card took stays as it is.
 */
export function lapsedInPlace(lines: readonly ThreadLine[], itemOf: (id: string) => Item | undefined): readonly ThreadLine[] {
  const taken = new Map<number, string>();
  const moved = new Set<number>();
  lines.forEach((line, index) => {
    const item = drawnAsCard(line) && line.ref.kind === "item" ? itemOf(line.ref.id) : undefined;
    if (item?.kind !== "todo") return;
    const asked = lines.findIndex((each, at) => at < index && !taken.has(at) && each.asked?.state === "unanswered" && each.asked.content === item.title);
    if (asked < 0) return;
    taken.set(asked, item.id);
    moved.add(index);
  });
  return lines.flatMap((line, index): ThreadLine[] => {
    if (moved.has(index)) return [];
    const id = taken.get(index);
    return id === undefined ? [line] : [{ key: line.key, mine: false, text: "", at: line.at, state: "kept", ...(line.agent ? { agent: line.agent } : {}), ref: { kind: "item", id } }];
  });
}

/**
 * The window's messages as a chat app lays them out (lina-app#187): a date before each day's first message, and the
 * consecutive messages of one sender (of one agent, for the agent's) in one group unless more than GROUP_GAP_S passed. A message with no time joins
 * the group before it. A card message stands on its own, between groups (lina-app#293). The person's own
 * message keeps their words when it points at an item (lina-app#336).
 */
export function threadOf(lines: readonly ThreadLine[], now: number): ThreadPart[] {
  const parts: ThreadPart[] = [];
  let day: string | null = null;
  let group: { kind: "group"; key: string; mine: boolean; agent: string | undefined; lines: ThreadLine[]; at: number | null } | null = null;
  for (const line of lines) {
    if (line.at !== null && dayOf(line.at) !== day) {
      day = dayOf(line.at);
      parts.push({ kind: "day", key: `day-${line.key}`, label: dayWord(line.at, now) });
      group = null;
    }
    if (line.asked) {
      parts.push({ kind: "asked", key: `asked-${line.key}`, line, asked: line.asked });
      group = null;
      continue;
    }
    if (line.draft) {
      parts.push({ kind: "draft", key: `draft-${line.key}`, line, draft: line.draft });
      group = null;
      continue;
    }
    if (drawnAsCard(line)) {
      parts.push({ kind: "card", key: `card-${line.key}`, line });
      group = null;
      continue;
    }
    // An answer whose card is already in the chat ends the turn before it and draws nothing (lina-app#380).
    if (line.mine && !line.text) continue;
    const joins = group && group.mine === line.mine && group.agent === line.agent && (line.at === null || group.at === null || line.at - group.at <= GROUP_GAP_S);
    if (!group || !joins) {
      group = { kind: "group", key: `group-${line.key}`, mine: line.mine, agent: line.agent, lines: [], at: null };
      parts.push(group);
    }
    group.lines.push(line);
    group.at = line.at ?? group.at;
  }
  return parts;
}

/** Further from the end than this, the window is being read up: a new message does not pull it down. */
const END_PX = 48;

/** The box a window's messages scroll in: the nearest scrolling ancestor, else the page. */
function scrollerOf(element: Element): HTMLElement {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    const overflow = getComputedStyle(parent).overflowY;
    if (overflow === "auto" || overflow === "scroll") return parent;
  }
  return (document.scrollingElement as HTMLElement | null) ?? document.documentElement;
}

function DownIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M12 5v14M5 12l7 7 7-7" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

function UpIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <path d="M12 19V5M5 12l7-7 7 7" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}

/** 보내기 as a round icon, dim while there is nothing to send or a post is still in flight (lina-app#187). */
function SendButton({ disabled, onSend }: { disabled: boolean; onSend: () => void }) {
  return (
    <button type="button" class="talk-send" aria-label={W.send} disabled={disabled} onClick={onSend}>
      <UpIcon />
    </button>
  );
}

function StopIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      <rect x="7" y="7" width="10" height="10" rx="1" fill="currentColor" />
    </svg>
  );
}

/** A phone: its keyboard would rise over the chat, so opening a chat does not focus the field there (lina-app#465). */
function coarsePointer(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches;
}

/** Nothing the chat's field would take the focus from: a field, a dialog, or a detail beside the chat (lina-app#465). */
function focusFree(field: Element): boolean {
  const held = document.activeElement;
  if (!held || held === document.body) return true;
  if (held.closest("input, textarea, select, [contenteditable], [role=dialog], dialog")) return false;
  const pane = held.closest(".card-pane, .detail-pane");
  return !pane || pane.contains(field);
}

/**
 * The field, 보내기, and, while a turn is in flight, 중단. 이 다음에 shows only once a reply is streaming and the
 * field has text: the next send steers unless it is pressed.
 */
function TalkField({
  className,
  text,
  onText,
  onEnter,
  posting,
  streaming,
  open,
  afterThis,
  onAfterThis,
  onSend,
  onStop,
  children,
}: {
  className?: string;
  text: string;
  onText: (value: string) => void;
  onEnter: () => void;
  posting: boolean;
  streaming: boolean;
  /** A turn is in flight: posting, streaming, or waiting behind one. */
  open: boolean;
  afterThis: boolean;
  onAfterThis: () => void;
  onSend: () => void;
  onStop: () => void;
  children?: ComponentChildren;
}) {
  const canSteer = streaming && !posting && text.trim().length > 0;
  const form = useRef<HTMLDivElement>(null);
  const focusField = () => form.current?.querySelector("textarea")?.focus();
  // The chat opens with the focus in its field, so the person types at once (lina-app#465).
  useEffect(() => {
    if (form.current && !coarsePointer() && focusFree(form.current)) focusField();
  }, []);
  return (
    <div ref={form} class={className ? `comment-form talk-form ${className}` : "comment-form talk-form"}>
      <KoreanInput label={W.talkField} value={text} onValue={onText} onEnter={onEnter} inline multiline />
      {canSteer ? (
        <button type="button" class="talk-after" aria-pressed={afterThis} data-testid="after-this" onClick={onAfterThis}>
          {W.afterThis}
        </button>
      ) : null}
      {open ? (
        <button type="button" class="talk-stop" aria-label={W.talkStop} data-testid="talk-stop" onClick={onStop}>
          <StopIcon />
        </button>
      ) : null}
      <SendButton
        disabled={posting || !text.trim()}
        onSend={() => {
          onSend();
          focusField();
        }}
      />
      {children}
    </div>
  );
}

/**
 * An agent's message: its markdown in bubbles, and each report reference line as one report card between them, never
 * the report's body (lina-app#50). A report's page address in the words opens the viewer on a plain click.
 */
function AgentLine({ text, streaming }: { text: string; streaming: boolean }) {
  const open = useOpen();
  const parts = messageParts(text);
  const typing = streaming ? (
    <span class="talk-typing" role="img" aria-label={W.replying} data-testid="talk-live">
      <span />
      <span />
      <span />
    </span>
  ) : null;
  const last = parts.at(-1);
  return (
    <>
      {parts.map((part, index) =>
        part.kind === "report" ? (
          <ReportCard key={index} id={part.reference.id} reference={part.reference} />
        ) : (
          <div key={index} class="talk-bubble" onClick={(event) => reportLinkClick(event, open)}>
            <Markdown text={part.text} />
            {part === last ? typing : null}
          </div>
        ),
      )}
      {typing && last?.kind !== "text" ? <div class="talk-bubble">{typing}</div> : null}
    </>
  );
}

/**
 * A window's messages: the owner's on the right, plain text; the agent's on the left under its mark and name, its
 * markdown drawn; a date between days. A new message keeps the window at the bottom, and the owner's own always goes
 * there; read up, the window stays put and 맨 아래로 counts what came in (lina-app#187). `after` draws one line under
 * the group that holds the message it names. `mark` names the item whose card the window opens at, brought into view
 * and marked briefly once it is drawn (lina-app#295). The pending approvals' cards close the window (lina-app#334).
 * `inPage`: the messages are part of a detail that opens at its top, so earlier turns arriving leave the page where it is.
 */
function Thread({ lines, agent, after, mark, ask, onAnswer, approvals = [], onDecide = () => {}, inPage = false }: { lines: readonly ThreadLine[]; agent: string | null; after?: { readonly key: string; readonly line: ComponentChildren }; mark?: string; ask?: { readonly anchor: string; readonly question: LiveQuestion; readonly onChoose: (choice: string) => void }; onAnswer?: (text: string) => void; approvals?: readonly Approval[]; onDecide?: (approval: Approval, decision: ApprovalDecision["decision"]) => void; inPage?: boolean }) {
  const { model, now, store } = useApp();
  const list = useRef<HTMLOListElement>(null);
  const atEnd = useRef(true);
  /** Where the window last stood, as the window moved it or as a scroll told: only a move above it is someone reading up. */
  const lastTop = useRef(0);
  const seen = useRef<{ lines: readonly ThreadLine[]; lastMine: string | null; question: string | null; approvals: readonly string[] }>({ lines: [], lastMine: null, question: null, approvals: [] });
  /** The message at the window's top edge, and how far under that edge it starts: kept through a resize (lina-app#514). */
  const topMessage = useRef<{ element: Element; gap: number } | null>(null);
  const [away, setAway] = useState(false);
  const [unseen, setUnseen] = useState(0);
  const name = agentName(model, agent) || "";
  const listed = [...(store.get("items")?.items ?? []), ...(store.final()?.items ?? [])];
  const itemOf = (id: string) => listed.find((row) => row.id === id) ?? store.get("item", id);

  const toEnd = () => {
    const scroller = list.current && scrollerOf(list.current);
    if (scroller) {
      scroller.scrollTop = scroller.scrollHeight;
      lastTop.current = scroller.scrollTop;
    }
    atEnd.current = true;
    setAway(false);
    setUnseen(0);
  };

  /** Notes which message stands at the top edge of the window, so a resize can put it back where it was. */
  const noteTop = () => {
    const scroller = list.current && scrollerOf(list.current);
    if (!scroller || !list.current) return;
    const edge = scroller === document.scrollingElement ? 0 : scroller.getBoundingClientRect().top;
    const element = [...list.current.children].find((child) => child.getBoundingClientRect().bottom > edge + 1);
    topMessage.current = element ? { element, gap: element.getBoundingClientRect().top - edge } : null;
  };

  useEffect(() => {
    const scrolled = (event: Event) => {
      const scroller = list.current && scrollerOf(list.current);
      if (!scroller || (event.target === document ? document.scrollingElement : event.target) !== scroller) return;
      noteTop();
      const up = scroller.scrollTop < lastTop.current;
      lastTop.current = scroller.scrollTop;
      const end = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= END_PX;
      // Only a move up leaves the end. The window's own move there is heard a frame later, and by then the lines or the
      // field's bar may have grown: that is no one reading up, and the window must go on following the end.
      if (!end && !up) return;
      atEnd.current = end;
      setAway(!end);
      if (end) setUnseen(0);
    };
    document.addEventListener("scroll", scrolled, true);
    return () => document.removeEventListener("scroll", scrolled, true);
  }, []);

  // The field's bar grows (the line above the field, lina-app#467) and the window shrinks, on a phone the bar covers
  // more of it, or a drawn line grows after it was drawn: at its end, the window stays there.
  useEffect(() => {
    const scroller = list.current && scrollerOf(list.current);
    if (!scroller || typeof ResizeObserver !== "function") return;
    const observer = new ResizeObserver(() => {
      if (atEnd.current) {
        scroller.scrollTop = scroller.scrollHeight;
        lastTop.current = scroller.scrollTop;
      } else if (topMessage.current?.element.isConnected) {
        // Read elsewhere: the same message stays at the same place under the top edge, though its column rewraps.
        const edge = scroller === document.scrollingElement ? 0 : scroller.getBoundingClientRect().top;
        scroller.scrollTop += topMessage.current.element.getBoundingClientRect().top - edge - topMessage.current.gap;
      }
    });
    observer.observe(scroller);
    if (list.current) observer.observe(list.current);
    const bar = list.current?.closest(".agent-talk")?.querySelector(".agent-talk-form");
    if (bar) observer.observe(bar);
    return () => observer.disconnect();
  }, []);

  const last = lines.at(-1);
  // The owner's newest message sent from this window, wherever it stands: a send adds it together with the agent's empty
  // reply after it. A history line is not one: when a read confirms the send the line changes key (`t…-mine` to `h…`)
  // though nothing new was sent, and that must not pull a window read up back down.
  let lastMine: string | null = null;
  for (const line of lines) if (line.mine && line.state !== "kept") lastMine = line.key;
  const questionKey = ask?.question.requestId ?? null;
  const approvalIds = approvals.map((approval) => approval.request_id);
  const approvalKey = approvalIds.join(" ");
  useLayoutEffect(() => {
    const before = seen.current;
    const questionArrived = questionKey !== null && questionKey !== before.question;
    const approvalsArrived = approvalIds.filter((id) => !before.approvals.includes(id)).length;
    seen.current = { lines, lastMine, question: questionKey, approvals: approvalIds };
    if (!lines.length && !approvalIds.length) return;
    if (inPage && before.lines.length === 0 && lastMine === null) atEnd.current = false;
    else if (atEnd.current || before.lines.length === 0 || (lastMine !== null && lastMine !== before.lastMine)) toEnd();
    else {
      const arrived = arrivedAfter(before.lines, lines) + (questionArrived ? 1 : 0) + approvalsArrived;
      if (arrived) setUnseen((count) => count + arrived);
    }
    // A card that takes the typing bubble's place keeps its key and has no words: its ref is what changed (lina-app#474).
  }, [lines.length, last?.key, last?.text, last?.ref?.id, last?.draft, lastMine, questionKey, approvalKey]);

  // Read elsewhere, the message at the top edge is noted again once the lines change.
  useLayoutEffect(() => {
    if (!atEnd.current) noteTop();
  }, [lines.length, last?.key, last?.text, last?.ref?.id]);

  // After the move to the end above: the card the window opens at, once, when its message is drawn.
  const marked = useRef<string | null>(null);
  useLayoutEffect(() => {
    // Opened with no card (an agent's heading), the window forgets the last one, so that card can be opened at again.
    if (!mark) marked.current = null;
    if (!mark || marked.current === mark) return;
    const card = [...(list.current?.querySelectorAll<HTMLElement>("[data-item]") ?? [])].find((each) => each.dataset.item === mark);
    if (!card) return;
    marked.current = mark;
    card.scrollIntoView?.({ block: "center" });
    // Brought into view, the window is no longer at its end, so a later change of size leaves the card where it is.
    const scroller = list.current && scrollerOf(list.current);
    if (scroller) {
      atEnd.current = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= END_PX;
      setAway(!atEnd.current);
    }
    card.classList.remove("is-marked");
    void card.offsetWidth;
    card.classList.add("is-marked");
  }, [mark, lines.length, approvalKey]);

  return (
    <>
      <ol class="talk" aria-label={W.talk} ref={list}>
        {threadOf(lapsedInPlace(lines, itemOf), now).flatMap((part) => [
          part.kind === "day" ? (
            <li key={part.key} class="talk-day" data-testid="talk-day">
              <span>{part.label}</span>
            </li>
          ) : part.kind === "card" ? (
            <li key={part.key} class={`talk-card${part.line.arrived ? " is-arrived" : ""}`}>
              {part.line.ref.kind === "item" ? <ItemCard id={part.line.ref.id} /> : <ReportCard id={part.line.ref.id} action={part.line.text} />}
            </li>
          ) : part.kind === "draft" ? (
            <li key={part.key} class={`talk-card${part.line.arrived ? " is-arrived" : ""}`}>
              <DraftReportCard title={part.draft.title} line={part.draft.line} agent={part.line.agent ?? agent ?? undefined} />
            </li>
          ) : part.kind === "asked" ? (
            <li key={part.key} class="talk-card">
              <AskedCard asked={part.asked} onChoose={onAnswer} />
            </li>
          ) : (
            <li key={part.key} class={`talk-group ${part.mine ? "is-mine" : "is-agent"}`} data-testid="talk-group">
              {part.mine ? null : <AgentMark id={part.agent ?? agent} />}
              <div class="talk-lines">
                {part.mine ? null : (
                  <span class="talk-name" data-testid="talk-name">
                    {part.agent ? agentName(model, part.agent) : name}
                  </span>
                )}
                {part.lines.map((line) =>
                  line.mine ? (
                    <div key={line.key} class="talk-turn is-mine" data-testid="talk-mine" data-state={line.state === "sending" || line.state === "stopped" ? line.state : undefined}>
                      <div class="talk-bubble">{line.text}</div>
                      {line.state === "stopped" ? (
                        <span class="sub" data-testid="talk-stopped-turn">
                          {STATE_WORD.stopped}
                        </span>
                      ) : null}
                    </div>
                  ) : (
                    <div key={line.key} class={`talk-turn is-agent${line.arrived ? " is-arrived" : ""}`} data-testid="talk-reply" aria-busy={line.state === "streaming" ? "true" : undefined}>
                      <AgentLine text={line.text} streaming={line.state === "streaming"} />
                    </div>
                  ),
                )}
                {part.at === null ? null : (
                  <time class="talk-time" data-testid="talk-time" dateTime={new Date(part.at * 1000).toISOString()}>
                    {clock(part.at)}
                  </time>
                )}
                {after && part.lines.some((line) => line.key === after.key) ? after.line : null}
              </div>
            </li>
          ),
          ask && (part.kind === "group" ? part.lines.some((line) => line.key === ask.anchor) : part.kind === "asked" && part.line.key === ask.anchor) ? (
            <li key="live-question" class="talk-card">
              <AskedCard asked={askedOf(ask.question)} onChoose={ask.onChoose} />
            </li>
          ) : null,
        ])}
        {approvals.map((approval) => (
          <li key={approval.request_id} class="talk-card">
            <ApprovalCard approval={approval} onDecide={(decision) => onDecide(approval, decision)} />
          </li>
        ))}
      </ol>
      {away ? (
        <div class="talk-jump-bar">
          <button type="button" class="talk-jump" data-testid="talk-jump" aria-label={W.toLatest(unseen)} onClick={toEnd}>
            <DownIcon />
            {unseen ? <span class="talk-jump-count">{unseen}</span> : null}
          </button>
        </div>
      ) : null}
    </>
  );
}

/**
 * How many of `lines` came after the newest line of `before` that they still hold: by its key, else its history id,
 * else its sender and words (a read that confirms a sent turn gives it a new key). Earlier turns a read draws above
 * are not new, and a read that holds none of `before` brings nothing new (lina-app#340).
 */
function arrivedAfter(before: readonly ThreadLine[], lines: readonly ThreadLine[]): number {
  const same: ((line: ThreadLine, old: ThreadLine) => boolean)[] = [(line, old) => line.key === old.key, (line, old) => old.id !== undefined && line.id === old.id, (line, old) => line.mine === old.mine && line.text === old.text];
  for (let back = before.length - 1; back >= 0; back -= 1) {
    for (const match of same) {
      for (let at = lines.length - 1; at >= 0; at -= 1) if (match(lines[at], before[back])) return lines.length - 1 - at;
    }
  }
  return 0;
}

/**
 * The core puts "[LINA app]" on the first line of the owner's turns in this window, then a blank line
 * (`[LINA app]\n\n<message>`); the owner typed neither, so neither draws (lina-app#150).
 */
export function ownText(content: string): string {
  return content.replace(/^\[LINA app\][^\n]*\n*/, "");
}

function firstLine(text: string): string {
  return text.split("\n").map((line) => line.trim()).find(Boolean) ?? "";
}

/**
 * The first line of each agent's last message, for its row in the agent list (lina-app#143): "" when it has none.
 * A row reads it on mount; an open window keeps it current as turns go out and replies settle.
 */
const lastLines = new WeakMap<Source, Map<string, string>>();
const lastLineWatchers = new Set<() => void>();

function lastLinesOf(source: Source): Map<string, string> {
  let lines = lastLines.get(source);
  if (!lines) lastLines.set(source, (lines = new Map()));
  return lines;
}

/** A history whose latest turn is still open, per source and agent. A page ignores it while one of its own turns has the flight. */
const historyGoing = new WeakMap<Source, Map<string, boolean>>();

function historyGoingOf(source: Source, agent: string): boolean {
  return historyGoing.get(source)?.get(agent) ?? false;
}

function keepHistoryGoing(source: Source, agent: string, going: boolean) {
  let agents = historyGoing.get(source);
  if (!agents) historyGoing.set(source, (agents = new Map()));
  if (agents.get(agent) === going) return;
  agents.set(agent, going);
  tellRows();
}

function tellRows() {
  for (const watcher of lastLineWatchers) watcher();
}

/** How many times each agent's preview was published: a read that began before a newer preview must not overwrite it. */
const lastLineRevisions = new WeakMap<Source, Map<string, number>>();

function revisionOf(source: Source, agent: string): number {
  return lastLineRevisions.get(source)?.get(agent) ?? 0;
}

/** The line the row would read if its chat were closed: the newest the stream or a read gave while it is open. The row reads it once the window closes. */
const heldLines = new WeakMap<Source, Map<string, string | undefined>>();

function heldLinesOf(source: Source): Map<string, string | undefined> {
  let lines = heldLines.get(source);
  if (!lines) heldLines.set(source, (lines = new Map()));
  return lines;
}

/** A row's line. While its chat is open, the window alone moves it, to the last message it has shown (lina-app#485). */
function keepLastLine(source: Source, agent: string, line: string | undefined, fromWindow = false) {
  let revisions = lastLineRevisions.get(source);
  if (!revisions) lastLineRevisions.set(source, (revisions = new Map()));
  if (!fromWindow) {
    // A read that began before this line is older than it, held or not.
    revisions.set(agent, revisionOf(source, agent) + 1);
    if (outboxes.get(source)?.get(agent)?.window) {
      heldLinesOf(source).set(agent, line);
      return;
    }
    heldLinesOf(source).delete(agent);
  }
  showLine(source, agent, line);
}

function showLine(source: Source, agent: string, line: string | undefined) {
  if (line === undefined) lastLinesOf(source).delete(agent);
  else lastLinesOf(source).set(agent, line);
  tellRows();
}

/** The window closed: its row reads the held line. It counted as new when it was held, so it bumps no revision now. */
function releaseHeld(source: Source, agent: string) {
  const held = heldLinesOf(source);
  if (!held.has(agent)) return tellRows();
  const line = held.get(agent);
  held.delete(agent);
  showLine(source, agent, line);
}

function lastLineOf(history: AgentTalkHistory, brokenOff: readonly string[] = []): string {
  // The agent's last message, without its markdown marks (lina-app#187). An owner's message after it is a turn still
  // going, sent from another device, and the row does not read it (lina-app#190); a turn of this page's that broke off
  // (`brokenOff`) is read as the owner's words. A card message with no words of its own is passed over (lina-app#293).
  for (let at = history.messages.length - 1; at >= 0; at -= 1) {
    const message = history.messages[at];
    if (message.ref && !message.content.trim()) continue;
    // An approval is the card. Its history row is the danger class, not the last line (lina-app#334).
    if (approvalRow(message)) continue;
    if (message.role !== "user") return plainLine(referencesAsSummaries(message.content));
    if (brokenOff.includes(ownText(message.content))) return firstLine(ownText(message.content));
  }
  return "";
}

/**
 * How many agent rows read their history at once (lina-app#162). A browser keeps 6 connections to one host and a
 * gateway that does not answer holds each read about 30 s: the live hub's 9 rows reading at once left none for the
 * change stream and the store, so the head read 갱신 지연 until they gave up. The open window's own read does not wait.
 */
const PREVIEW_READS = 2;

const previewQueues = new WeakMap<Source, { reading: number; waiting: (() => void)[] }>();

/** Starts a row's read when fewer than PREVIEW_READS are out; the returned function drops it if it has not started. */
function queuePreviewRead(source: Source, read: () => Promise<unknown>): () => void {
  let queue = previewQueues.get(source);
  if (!queue) previewQueues.set(source, (queue = { reading: 0, waiting: [] }));
  const reads = queue;
  const run = () => {
    reads.reading += 1;
    void read().finally(() => {
      reads.reading -= 1;
      reads.waiting.shift()?.();
    });
  };
  if (reads.reading < PREVIEW_READS) {
    run();
    return () => undefined;
  }
  reads.waiting.push(run);
  return () => {
    const at = reads.waiting.indexOf(run);
    if (at >= 0) reads.waiting.splice(at, 1);
  };
}

/** An agent row's first line: the name, a dot when that agent waits on the person, and a mark while one of its goals runs (lina-app#514). */
export function TalkNameLine({ name, nameClass, waiting, running = false }: { name: string; nameClass: string; waiting: boolean; running?: boolean }) {
  return (
    <span class="talk-name-line" data-testid="talk-name-line">
      <span class={`${nameClass} one-line`}>{name}</span>
      {running ? <span class="talk-running" data-testid="talk-running" role="img" aria-label={STATE_WORD.in_progress} /> : null}
      {waiting ? <span class="talk-wait" data-testid="talk-wait" aria-hidden="true" /> : null}
    </span>
  );
}

/**
 * An agent row's second line: the first line of its last message; nothing until read, and nothing when there is no
 * line. While a turn goes in a chat that is not open it reads the word that chat's line would (lina-app#190, #485):
 * neither the owner's own message nor what the core holds mid-turn. `unseen` adds a dot at the line's right end: the
 * conversation has a message newer than the last this device showed (lina-app#514).
 */
export function TalkPreview({ agent, unseen = false }: { agent: string; unseen?: boolean }) {
  const { store } = useApp();
  const [, redraw] = useState(0);
  // A turn added elsewhere (another device, lina-app#205) is read again when the stream says so.
  const changes = store.talkChanges(agent);
  useEffect(() => {
    let live = true;
    const watch = () => redraw((count) => count + 1);
    lastLineWatchers.add(watch);
    const drop = queuePreviewRead(store.source, () => {
      const revision = revisionOf(store.source, agent);
      return store.source.agentTalkHistory(agent).then((result) => {
        // A turn sent or a reply taken meanwhile is newer than this snapshot.
        if (!live || result.kind !== "data" || revisionOf(store.source, agent) !== revision) return;
        const brokenOff = outboxes.get(store.source)?.get(agent)?.turns.filter((turn) => turn.state === "failed").map((turn) => turn.message);
        const flight = historyFlight(result.data);
        keepHistoryGoing(store.source, agent, flight.streaming || flight.queued);
        keepLastLine(store.source, agent, lastLineOf(result.data, brokenOff));
      });
    });
    return () => {
      live = false;
      drop();
      lastLineWatchers.delete(watch);
    };
  }, [agent, store, changes]);
  const line = lastLinesOf(store.source).get(agent);
  const box = outboxes.get(store.source)?.get(agent);
  const pageTurns = box?.turns;
  // The open chat says its turn on the line above its field; its row keeps what the window has shown (lina-app#485).
  const going = !box?.window && (pageTurns?.some((turn) => turn.state === "sending" || turn.state === "streaming" || turn.state === "queued") || (!outboxOwns(pageTurns ?? []) && historyGoingOf(store.source, agent)));
  const text = going ? doingWord(pageTurns ?? []) : line;
  if (!text && !unseen) return null;
  return (
    <span class="talk-preview-line">
      {text ? (
        <span class="sub one-line talk-preview" data-testid="talk-preview">
          {text}
        </span>
      ) : null}
      {unseen ? <span class="talk-unseen" data-testid="talk-unseen" aria-hidden="true" /> : null}
    </span>
  );
}

/**
 * The step of the turn going in this agent's chat, the words the chat's line above its field reads, else null
 * (lina-app#514): what the sidebar's activity shows while a turn goes. It redraws when a row's lines do.
 */
export function useTurnWord(agent: string): string | null {
  const { store } = useApp();
  const [, redraw] = useState(0);
  useEffect(() => {
    const watch = () => redraw((count) => count + 1);
    lastLineWatchers.add(watch);
    return () => void lastLineWatchers.delete(watch);
  }, []);
  const turns = outboxes.get(store.source)?.get(agent)?.turns ?? [];
  const going = turns.some((turn) => turn.state === "sending" || turn.state === "streaming" || turn.state === "queued") || (!outboxOwns(turns) && historyGoingOf(store.source, agent));
  return going ? doingWord(turns) : null;
}

/** A history row of an approval: never the last line. Open, the pending approval's card stands for it (lina-app#334); answered, it is folded (lina-app#335). */
function approvalRow(message: { readonly role: string }): boolean {
  return message.role === "approval";
}

/** A turn the history still has open (lina#1568). Absent when every owner's message has ended. */
interface HistoryFlight {
  readonly streaming: boolean;
  readonly queued: boolean;
}

const NO_FLIGHT: HistoryFlight = { streaming: false, queued: false };

/** A steer the core took is `done` with no bubble until the running turn ends or this message opens. It has not taken that turn (lina-app#353). */
function outboxOwns(turns: readonly { state: string; bubbles: readonly unknown[] }[]): boolean {
  return turns.some((turn) => turn.state !== "done" || turn.bubbles.length > 0);
}

/** `running` is a reply still coming. `queued` waits behind one. Any other state, and any row that is not the owner's, has ended. */
function historyFlight(history: AgentTalkHistory): HistoryFlight {
  let streaming = false;
  let queued = false;
  for (const message of history.messages) {
    if (message.role !== "user") continue;
    if (message.state === "running") streaming = true;
    else if (message.state === "queued") queued = true;
  }
  return { streaming, queued };
}

/** An approval's words, open or folded: its rule's label, else its command; the core's summary never. */
function approvalWords(approval: Approval | undefined): string {
  if (!approval) return W.approvalAsked;
  return approvalLabel(approval) ?? (approval.target || W.approvalAsked);
}

function historyApprovalWords(entry: { readonly code?: string; readonly target?: string }): string {
  return approvalLabel(entry) ?? (entry.target || W.approvalAsked);
}

/**
 * The earlier turns the core's history holds, as lines. An interrupted turn's message keeps 중단됨 (lina-app#353). The
 * message of a to-do's answer turn is that to-do's folded card (lina-app#374), the owner's line, so the turn before it ends
 * there. It draws nothing when a card of the to-do is already in the chat; a text message of the person's is not one (lina-app#380).
 */
export function keptLines(history: AgentTalkHistory): ThreadLine[] {
  const lines = history.messages.map((message, index): ThreadLine => {
    if (message.answers) return { key: `h${index}`, mine: true, text: "", at: message.timestamp, state: "kept", ...(typeof message.id === "string" ? { id: message.id } : {}), ref: { kind: "item", id: message.answers } };
    const { question } = message;
    const words = message.role === "approval" ? historyApprovalWords(message) : message.content;
    const asked: Asked | null = question && (message.role === "clarify" || message.role === "approval") ? { approval: message.role === "approval", question: words, content: message.content, options: question.options, recommend: question.recommend, state: question.state, answer: question.answer } : null;
    return { key: `h${index}`, mine: message.role === "user", text: message.role === "user" ? ownText(message.content) : words, at: message.timestamp, state: message.role === "user" && message.state === "interrupted" ? "stopped" : "kept", ...(typeof message.id === "string" ? { id: message.id } : {}), ...(message.ref ? { ref: message.ref } : {}), ...(asked ? { asked } : {}) };
  });
  const carded = new Set(lines.flatMap((line, index) => (!history.messages[index].answers && drawnAsCard(line) && line.ref.kind === "item" ? [line.ref.id] : [])));
  const kept = lines.map((line, index) => {
    if (!history.messages[index].answers || !line.ref || !carded.has(line.ref.id)) return line;
    const { ref: _shown, ...answer } = line;
    return answer;
  });
  return withRunningReply(kept, history);
}

/**
 * A running turn's reply so far (lina-app#368). `messages` hides it until the turn is stored. It is drawn under the
 * message that opened the turn. A page that is streaming that turn draws its stream instead (`withTurns`).
 */
function withRunningReply(lines: ThreadLine[], history: AgentTalkHistory): ThreadLine[] {
  const seen = new Set(lines.flatMap((line) => (line.id === undefined ? [] : [line.id])));
  const pending = (history.reply ?? []).filter((item) => item.content !== "" && !seen.has(item.id));
  if (!pending.length) return lines;
  const extra = pending.map((item): ThreadLine => ({ key: `r-${item.id}`, mine: false, text: item.content, at: null, state: "streaming", id: item.id }));
  const at = runningEnd(lines, history);
  return [...lines.slice(0, at), ...extra, ...lines.slice(at)];
}

/**
 * The draft report card the tab kept, for a page that did not stream the turn (a reload, lina-app#415): the history
 * has no `report.card`. It goes after the running turn's reply so far, until the history shows a report written since.
 * A history with no turn running, or with that report, ends the kept card.
 */
function withKeptDraft(lines: ThreadLine[], history: AgentTalkHistory, agent: string): ThreadLine[] {
  const kept = keptDraft(agent);
  if (!kept) return lines;
  if (!historyFlight(history).streaming || lines.some((line) => !line.mine && line.ref?.kind === "report" && line.at !== null && line.at >= kept.at)) {
    keepDraft(agent, null);
    return lines;
  }
  const { at: _since, ...draft } = kept;
  const at = runningEnd(lines, history);
  return [...lines.slice(0, at), { key: `d-${draft.call}`, mine: false, text: "", at: null, state: "streaming", draft }, ...lines.slice(at)];
}

/** A page that streams a turn draws that stream's draft card, not the one the tab kept. */
function drawsOwnDraft(turns: readonly Sent[]): boolean {
  return turns.some((turn) => turn.state === "streaming" || turn.bubbles.some((bubble) => bubble.draft));
}

/** Where the running turn's reply ends in the history's lines. */
function runningEnd(lines: readonly ThreadLine[], history: AgentTalkHistory): number {
  for (let index = history.messages.length - 1; index >= 0; index -= 1) {
    const message = history.messages[index];
    if (message.role === "user" && message.state === "running") {
      // A card the turn already stored stays above the text still streaming (lina-app#352).
      let at = index + 1;
      while (at < lines.length && !lines[at].mine) at += 1;
      return at;
    }
  }
  return lines.length;
}

/** How often a window that is not streaming the turn reads its reply again (lina-app#368). */
const RUNNING_READ_MS = 300;

/** One turn sent from an agent's window. It lives outside the window, so leaving the window neither cancels nor drops it (lina-app#127). */
export interface Sent {
  readonly key: string;
  readonly message: string;
  /** The line for how the turn failed, from its `error` frame's cause (`failedLine`); none until it fails that way. */
  error?: string;
  /** The agent's messages, in arrival order. Empty until the send is answered; then one bubble, more when the core opens them. */
  bubbles: readonly TalkBubble[];
  /** `sending` until the core answers the send (lina-app#154): the message shows at once, the reply after. `queued` waits behind the running turn. */
  state: "sending" | "streaming" | "queued" | "done" | "failed" | "stopped";
  /** The id the owner's message has in the history, from the send's `talk.started` (null: an older core, or not sent yet). */
  id: string | null;
  /** The id of the newest history line this page had applied when the turn went out (null: none, or an older core). */
  readonly after: string | null;
  /**
   * The id of the turn this page sent just before, still in the outbox when this one went out (null: none, or an older
   * core). Its read may not have landed yet, so `after` can lie before it; where the history holds it, this turn goes
   * after its replies.
   */
  readonly prior: string | null;
  /**
   * How many messages the core's history held at the newest read this page had applied when the turn went out (null:
   * none applied yet). The history holds the turn only from there on, so an earlier exchange that reads the same is
   * never taken for it.
   */
  readonly base: number | null;
  /**
   * The number of the first history read that began after the core took the turn (null: not taken yet). A read from
   * before that can still hold the turn when the history line has its id (lina-app#365). Without an id, only a read
   * from here on can, so an earlier or another device's exchange that reads the same is never taken for it.
   */
  from: number | null;
  /** When the message went out and when its reply last moved, in seconds. */
  readonly at: number;
  replyAt: number;
  /** A failed turn the open window has said so about already: a later window does not say it again. */
  told: boolean;
  /**
   * A steer taken at the next step owns the reply that follows it, so this turn's bubbles stop before that reply.
   * A history read that holds only this message can drop the turn (lina-app#317).
   */
  replyTaken?: boolean;
  question?: LiveQuestion | null;
  /** The approval this turn's stream asked for and still waits on (lina-app#334). */
  approval?: string;
  answers?: readonly TalkAnswer[];
  absorbed?: boolean;
  /** Its stream has ended: a turn that took an answer is `done` between messages while it still runs. */
  ended?: boolean;
  /** The core's tools this stream started and has not ended, oldest first, by call (lina-app#467). */
  tools?: readonly { readonly call: string; readonly step: string }[];
  /** A steer an earlier load of this tab sent (`KeptSteer`). */
  restored?: boolean;
}

/** The window open on an agent now: it redraws a streaming turn, says so when a reply broke off, and shows a refusal. */
interface TalkWindow {
  redraw(): void;
  /** The turn broke off: `line` says why, when its `error` frame named a cause. */
  failed(line?: string): void;
  /** Reads the history again, from now. */
  reread(): void;
  /** The core refused the turn: its words, shown in the window, and the message back in an empty field. */
  refused(error: string, message: string): void;
}

/**
 * The turns this page sent to one agent that the core's history has not shown yet, and the window open on it. A turn
 * stays here until a history read holds it (`withTurns`), so a read can never take a turn away, whatever the order
 * of the read, the turn's end and the stream's events.
 */
interface Outbox {
  readonly turns: Sent[];
  window: TalkWindow | null;
  /** The size of the newest history this page applied, which a turn sent next is read from (`Sent.base`), and its last line's id (`Sent.after`). */
  known: number | null;
  last: string | null;
  /** How many history reads began, and the number of the newest one applied (`Sent.from`). */
  started: number;
  applied: number;
  /** A refusal that came while no window was open, shown by the next one. */
  refusal: { readonly line: string; readonly message: string } | null;
  /** The answers sent to open questions of the history, by the entry's id, drawn until a read holds them. */
  readonly picked: Map<string, string>;
}

const outboxes = new WeakMap<Source, Map<string, Outbox>>();
/** The steer that takes the next assistant message of a running turn (lina-app#317). A later steer replaces it and waits for the next `message.started` (lina-app#323). */
const replyFor = new WeakMap<Sent, Sent>();
const liveOwner = new WeakMap<Sent, Sent>();
/** Running turns that have handed off the assistant message that started after the steer. */
const handedOff = new WeakSet<Sent>();
let sentKeys = 0;

/**
 * A steer the core took waits in its memory, not in the history, until the running turn's next step. The tab keeps it
 * until a history holds it, so a reload still draws it where it was sent (lina-app#371).
 */
interface KeptSteer {
  readonly id: string;
  readonly message: string;
  readonly at: number;
}

const steersKey = (agent: string) => `lina-app:steers:${agent}`;

function keptSteers(agent: string): KeptSteer[] {
  try {
    return JSON.parse(sessionStorage.getItem(steersKey(agent)) ?? "[]") as KeptSteer[];
  } catch {
    return [];
  }
}

function keepSteers(agent: string, steers: readonly KeptSteer[]) {
  try {
    if (steers.length) sessionStorage.setItem(steersKey(agent), JSON.stringify(steers));
    else sessionStorage.removeItem(steersKey(agent));
  } catch {
    // A tab that keeps nothing draws the steer until it is closed or reloaded.
  }
}

/** The latest draft report card of an agent's running turn, kept by the tab for a reload (lina-app#415). `at`: its first frame's time. */
type KeptDraft = DraftReport & { readonly at: number };

const draftKey = (agent: string) => `lina-app:report-draft:${agent}`;

function keptDraft(agent: string): KeptDraft | null {
  try {
    return JSON.parse(sessionStorage.getItem(draftKey(agent)) ?? "null") as KeptDraft | null;
  } catch {
    return null;
  }
}

function keepDraft(agent: string, draft: KeptDraft | null) {
  try {
    if (draft) sessionStorage.setItem(draftKey(agent), JSON.stringify(draft));
    else sessionStorage.removeItem(draftKey(agent));
  } catch {
    // A tab that keeps nothing draws no draft card after a reload.
  }
}

/** Keeps what a frame says of the draft card: a `report.card` writes it; the call's stored message or failure ends it. */
function keepDraftFrame(agent: string, event: AgentTalkEvent) {
  const kept = keptDraft(agent);
  if (event.event === "report.card") {
    const { call_id: call, title, line, ts } = event.data;
    keepDraft(agent, { call, title, line, at: kept?.call === call ? kept.at : ts });
  } else if (kept && (event.event === "message.started" || event.event === "tool.failed") && "call_id" in event.data && event.data.call_id === kept.call) keepDraft(agent, null);
}

/** A turn that ended in `error` or `run.cancelled` stored no report: its draft cards go. */
function dropDrafts(agent: string, turns: readonly (Sent | undefined)[]) {
  for (const turn of turns) {
    if (!turn) continue;
    const kept = keptDraft(agent);
    if (kept && turn.bubbles.some((bubble) => bubble.draft?.call === kept.call)) keepDraft(agent, null);
    turn.bubbles = withoutDrafts(turn.bubbles);
  }
}

function outbox(source: Source, agent: string): Outbox {
  let agents = outboxes.get(source);
  if (!agents) outboxes.set(source, (agents = new Map()));
  let box = agents.get(agent);
  if (!box) {
    const turns = keptSteers(agent).map((steer): Sent => ({ key: `t${++sentKeys}`, message: steer.message, bubbles: [], state: "done", id: steer.id, after: null, prior: null, base: null, from: null, at: steer.at, replyAt: steer.at, told: true, ended: true, restored: true }));
    agents.set(agent, (box = { turns, window: null, known: null, last: null, started: 0, applied: 0, refusal: null, picked: new Map() }));
  }
  return box;
}

function bubbleLine(turn: Sent, bubble: TalkBubble, index: number): ThreadLine {
  return {
    key: turn.bubbles.length === 1 ? turn.key : `${turn.key}-${bubble.id ?? index}`,
    mine: false,
    text: bubble.text,
    at: turn.replyAt,
    state: shownState(bubble.open, turn.state),
    ...(bubble.ref ? { ref: bubble.ref } : {}),
    ...(bubble.draft ? { draft: bubble.draft } : {}),
    // A turn stopped or broken off shows what it has at once.
    ...(turn.state === "stopped" || turn.state === "failed" ? {} : { pace: { key: `${turn.key}:${bubble.draft?.call ?? bubble.call ?? bubble.id ?? index}`, ready: !bubble.open || bubble.draft !== undefined || index < turn.bubbles.length - 1 } }),
  };
}

function sentLines(turn: Sent): ThreadLine[] {
  if (turn.absorbed) return [];
  const mine: ThreadLine = { key: `${turn.key}-mine`, mine: true, text: turn.message, at: turn.at, state: turn.state === "sending" ? "sending" : turn.state === "stopped" ? "stopped" : "done" };
  if (turn.state === "sending") return [mine];
  const lines: ThreadLine[] = [mine];
  let from = 0;
  for (const [index, answer] of (turn.answers ?? []).entries()) {
    const at = Math.min(answer.before, turn.bubbles.length);
    for (let cursor = from; cursor < at; cursor += 1) lines.push(bubbleLine(turn, turn.bubbles[cursor], cursor));
    lines.push({ key: `${turn.key}-answer-${index}`, mine: false, text: "", at: turn.replyAt, state: "done", asked: answer.asked });
    from = at;
  }
  for (let cursor = from; cursor < turn.bubbles.length; cursor += 1) lines.push(bubbleLine(turn, turn.bubbles[cursor], cursor));
  return lines;
}

function questionAnchor(turn: Sent): string {
  const lines = sentLines(turn).filter((line) => line.mine || line.text || line.asked || line.state === "streaming");
  return (lines.filter((line) => !line.mine).at(-1) ?? lines.at(-1))?.key ?? `${turn.key}-mine`;
}

/**
 * The assistant lines that follow `from`, stopping at the next message of the owner or one another turn holds. A card
 * the turn did not open stays where the history has it (lina-app#293). A card this turn opened, the line whose id is
 * one of `opened`, is part of the run, so it counts with the reply and is not drawn again under it (lina-app#352).
 */
function assistantRun(kept: readonly ThreadLine[], from: number, used: ReadonlySet<number>, opened: ReadonlySet<string>): number[] {
  const indexes: number[] = [];
  for (let index = from; index < kept.length; index += 1) {
    const line = kept[index];
    if (line.mine || used.has(index)) break;
    if (line.ref && (line.id === undefined || !opened.has(line.id))) continue;
    indexes.push(index);
  }
  return indexes;
}

function openedIds(turn: Sent): ReadonlySet<string> {
  return new Set(turn.bubbles.flatMap((bubble) => (bubble.id ? [bubble.id] : [])));
}

/**
 * Where the history holds the turn: the owner's message and the assistant messages after it (indexes into `kept`),
 * or null. With the core's ids (lina#753) it is the line with the turn's id, whichever read returned it: a read that
 * left before the send can come back holding it (lina-app#365). Without ids, the read must have begun after the core
 * took the turn, and the same words from `base` on are the turn, so a same-worded message another device added is not
 * it. The replies are not compared: the core may keep them in other marks than it streamed.
 */
function holdOf(kept: readonly ThreadLine[], read: number, turn: Sent, used: ReadonlySet<number>): readonly number[] | null {
  if (turn.id !== null && kept.some((line) => line.id !== undefined)) {
    const own = kept.findIndex((line, index) => line.id === turn.id && !used.has(index));
    if (own < 0) return null;
    return [own, ...assistantRun(kept, own + 1, used, openedIds(turn))];
  }
  if (turn.from === null || read < turn.from) return null;
  for (let own = kept.length - 1; own >= (turn.base ?? 0); own -= 1) {
    const line = kept[own];
    if (used.has(own) || !line.mine || line.text !== turn.message) continue;
    const answer = kept[own + 1];
    if (answer && !answer.mine && used.has(own + 1)) continue;
    return [own, ...assistantRun(kept, own + 1, used, openedIds(turn))];
  }
  return null;
}

/** Whether a history read could hold `turn`, yet began before the core took it, with no base to tell it by. */
function unsure(kept: readonly ThreadLine[], read: number, turn: Sent): boolean {
  if (turn.base !== null || turn.from === null || read >= turn.from) return false;
  return kept.some((line) => line.mine && line.text === turn.message);
}

/**
 * Where a turn drawn from the page goes in a history with the core's ids (lina-app#210), as the index of the line it goes
 * before, or null: after the history. A turn the history holds by its id goes at its own message; one that broke off
 * and that the history does not hold (the gateway did not keep it) goes after the line that was newest when it went
 * out, so a later turn the history holds stays after it.
 */
function placeOf(kept: readonly ThreadLine[], turn: Sent, held: readonly number[] | undefined): number | null {
  if (held) return turn.id !== null ? held[0] : null;
  if (turn.state !== "failed" || turn.base === null) return null;
  const anchor = turn.after === null ? (turn.base === 0 ? 0 : null) : kept.findIndex((line) => line.id === turn.after) + 1 || null;
  // The turn sent just before, where the history holds it: this one is after its reply, not before it.
  const prior = turn.prior === null ? -1 : kept.findIndex((line) => line.id === turn.prior);
  if (prior < 0) return anchor;
  let end = prior + 1;
  while (end < kept.length && !kept[end].mine) end += 1;
  return Math.max(anchor ?? 0, end);
}

/**
 * What the window draws: the core's history `kept` and the turns it does not hold yet, after it or, with the core's
 * ids, where they were sent (`placeOf`). A turn still going, or one that failed, is drawn from the page (the core holds
 * its message at most, or a reply that may differ), so the lines the core has for it are left out. A turn the core
 * holds whole and that is done or failed is drawn from the history and `confirmed`: the outbox drops it.
 */
export function withTurns(kept: readonly ThreadLine[], read: number, turns: readonly Sent[], pacing: (turn: Sent) => boolean = () => false): { readonly lines: ThreadLine[]; readonly confirmed: Sent[] } {
  const used = new Set<number>();
  const left = new Set<number>();
  const confirmed: Sent[] = [];
  const holds = new Map<Sent, readonly number[]>();
  for (let at = turns.length - 1; at >= 0; at -= 1) {
    const turn = turns[at];
    const held = holdOf(kept, read, turn, used);
    if (!held) continue;
    for (const index of held) used.add(index);
    const assistants = held.slice(1).filter((index) => !kept[index].asked).length;
    const settled = turn.state !== "sending" && turn.state !== "streaming" && turn.state !== "queued" && turn.state !== "stopped";
    // A taken steer leaves the running turn with no bubble of its own. The history holds that message and nothing after it.
    // A steer whose reply this page did not stream, after a reload, is drawn from the history's reply (lina-app#371).
    const covered = assistants >= turn.bubbles.length && (assistants > 0 || turn.replyTaken === true);
    // The history holds each answer in its question's entry (lina-app#335), once the turn's stream has ended.
    // A turn whose bubbles are still arriving one at a time is drawn from the page until the last one shows (lina-app#464).
    if (settled && covered && (!turn.answers?.length || turn.ended) && !pacing(turn)) confirmed.push(turn);
    else {
      for (const index of held) left.add(index);
      holds.set(turn, held);
    }
  }
  const ids = kept.some((line) => line.id !== undefined);
  // The turns keep the order they were sent in: one the history does not hold goes no earlier than where the turn
  // before it ends (`placeOf` looks that up only for a turn the history holds), so consecutive turns the gateway did
  // not keep stay in send order, whichever read has landed.
  let floor = 0;
  const drawn: { turn: Sent; at: number }[] = [];
  for (const turn of turns) {
    if (confirmed.includes(turn)) continue;
    const held = holds.get(turn);
    const own = (ids ? placeOf(kept, turn, held) : null) ?? kept.length;
    const at = held ? own : Math.max(own, floor);
    drawn.push({ turn, at });
    floor = Math.max(floor, held ? held[held.length - 1] + 1 : at);
  }
  const sentAt = (index: number) => drawn.filter((each) => each.at === index).flatMap((each) => sentLines(each.turn));
  const lines = kept.flatMap((line, index) => [...sentAt(index), ...(left.has(index) ? [] : [line])]);
  return { lines: [...lines, ...sentAt(kept.length)], confirmed };
}

/** A live question's or approval's card: it takes its place among the turn's bubbles (lina-app#464). */
const cardPace = (id: string) => `card:${id}`;

/**
 * The bubbles and cards of the turns this page streams, in the order they arrive (lina-app#464). The approvals' cards
 * stand at the end of the chat, so they come after every bubble.
 */
function arrivalsOf(lines: readonly ThreadLine[], turns: readonly Sent[], approvals: readonly Approval[]): Arrival[] {
  const arrivals = lines.flatMap((line): Arrival[] => (line.pace ? [{ key: line.pace.key, ready: line.pace.ready, size: line.text.length }] : []));
  for (const turn of turns) if (turn.question) arrivals.push({ key: cardPace(turn.question.requestId), ready: true, size: turn.question.question.length });
  for (const approval of approvals) arrivals.push({ key: cardPace(approval.request_id), ready: true, size: approval.action_summary.length });
  return arrivals;
}

/** The live turns' lines the pacing has shown, then one typing bubble for the rest (lina-app#464). */
function pacedLines(lines: readonly ThreadLine[], queue: readonly Arrival[], shown: ReadonlySet<string>, atOpen: ReadonlySet<string>): ThreadLine[] {
  let typing = false;
  const drawn = lines.flatMap((line): ThreadLine[] => {
    if (line.pace === undefined) return [line];
    // Shown, a bubble is complete: it has no dots of its own, even while its message is not closed yet.
    if (shown.has(line.pace.key)) return [{ ...line, state: line.state === "streaming" ? "done" : line.state, ...(atOpen.has(line.pace.key) ? {} : { arrived: true }) }];
    if (typing) return [];
    typing = true;
    return [{ key: line.key, mine: false, text: "", at: line.at, state: "streaming" }];
  });
  if (typing || queue.every((arrival) => shown.has(arrival.key))) return drawn;
  return [...drawn, { key: "pace-typing", mine: false, text: "", at: lines.at(-1)?.at ?? null, state: "streaming" }];
}

/** The newest tool still running in a stream of this page's (lina-app#467). A step the app has no word for reads 작업 중. */
function doingWord(turns: readonly Sent[]): string {
  const running = turns.flatMap((turn) => turn.tools ?? []).at(-1)?.step;
  return running === undefined ? W.replying : Object.hasOwn(STEP_WORD, running) ? STEP_WORD[running as ToolStep] : STEP_WORD.other;
}

/** A turn's stream has ended, done or failed: the window draws it as it is now; it leaves the outbox when a read holds it. */
function settle(box: Outbox, turn: Sent) {
  if (box.window) {
    turn.told = true;
    if (turn.state === "failed") box.window.failed(turn.error);
  }
  box.window?.redraw();
}

/**
 * Who the window talks with, as a chat app's head shows it (lina-app#191): the agent's mark and name, the screen's one
 * title, in the bar over the window (the phone's navbar, the wide window's toolbar), so it never scrolls away. Before
 * the agents are read, and for an address no agent has, it reads the tab's word. In a chat the mark and name are one
 * button that opens the agent's page in its sidebar (lina-app#514).
 */
export function TalkHead({ agent }: { agent: string }) {
  const { model } = useApp();
  const side = useSideNav();
  const known = model.agents.some((each) => each.id === agent);
  const parts = (
    <>
      {known ? <AgentMark id={agent} /> : null}
      <h1 class="one-line" data-testid="screen-title">
        <span data-testid={known ? "agent-talk-name" : undefined}>{known ? agentName(model, agent) : W.talk}</span>
      </h1>
    </>
  );
  if (!known || side.agent !== agent) return <div class="talk-head">{parts}</div>;
  return (
    <button type="button" class="talk-head talk-head-open" onClick={() => side.open(agent, { kind: "agent" }, "chat")} data-testid="talk-head-open">
      {parts}
    </button>
  );
}

/** The chat head's panel button (lina-app#514): pressed while the sidebar is open; opens the agent's page, or closes the sidebar. */
export function TalkPanelButton({ agent }: { agent: string }) {
  const side = useSideNav();
  if (side.agent !== agent) return null;
  const open = side.stackOf(agent).length > 0;
  return (
    <button type="button" class="tool panel-button" aria-label={W.panel} aria-pressed={open} onClick={() => (open ? side.close(agent) : side.open(agent, { kind: "agent" }, "chat"))} data-testid="talk-panel">
      <PanelIcon />
    </button>
  );
}

/**
 * The owner's own window on one agent (lina#482): the earlier turns read from the core, then this page's turns, the
 * reply streaming in under the agent's mark. It is the agent's app conversation, not its messenger chat. Its head is
 * TalkHead, in the bar above it. `card`: the item whose card it opens at (lina-app#295).
 */
export function AgentTalk({ agent, card }: { agent: string; card?: string }) {
  const { model, store } = useApp();
  /** The core's history as last read; null until the first read lands. This page's own turns are drawn after it (`withTurns`). */
  const [lines, setLines] = useState<readonly ThreadLine[] | null>(null);
  const [flight, setFlight] = useState(NO_FLIGHT);
  const [historyError, setHistoryError] = useState(false);
  /** A history read has landed in this window: an empty one is a conversation with no message, not one still unread. */
  const [loaded, setLoaded] = useState(false);
  const drew = useContext(SeenCtx);
  useEffect(() => {
    if (loaded) drew(agent);
  }, [loaded, agent, drew]);
  const [text, setText] = useState("");
  const [afterThis, setAfterThis] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [deciding, setDeciding] = useState<readonly string[]>([]);
  const [, redraw] = useState(0);
  /**
   * What this window has shown of the live turns (lina-app#464). What was complete when it opened is shown at once
   * (`atOpen`); the rest arrives one at a time. `queue` is the order as last drawn.
   */
  const pacing = useRef<{ agent: string; atOpen: ReadonlySet<string>; paced: Paced; queue: readonly Arrival[] } | null>(null);
  /** A read held a whole turn that was still arriving: it reads again once the last bubble shows, so the history takes it. */
  const heldByPace = useRef(false);
  /** The stream's count of changes to this conversation that the newest read began at (lina-app#205). */
  const talkChanges = store.talkWindowChanges(agent);
  const readAt = useRef(talkChanges);
  // The number of the newest read begun and of the newest applied: a read that lands after a newer one was applied is
  // older than it and dropped. `opened` counts the windows, so a read of an earlier window is dropped too.
  const readSeq = useRef(0);
  const readApplied = useRef(0);
  const opened = useRef(0);
  const name = agentName(model, agent) || "";
  const box = outbox(store.source, agent);
  const posting = box.turns.some((turn) => turn.state === "sending");
  const owns = outboxOwns(box.turns);
  const streaming = box.turns.some((turn) => turn.state === "streaming") || (!owns && flight.streaming);
  const doing = doingWord(box.turns);
  const queued = box.turns.some((turn) => turn.state === "queued") || (!owns && flight.queued);
  // An address naming no agent the core lists (lina-app#154); unknown until the agents are read.
  const missing = store.status("items") === "ok" && !model.agents.some((each) => each.id === agent);

  const stillPacing = (turn: Sent) => sentLines(turn).some((line) => line.pace !== undefined && (line.text || line.ref) && !pacing.current?.paced.shown.has(line.pace.key));

  /** The person sent a message or pressed stop: every complete bubble shows at once (lina-app#464). */
  const showComplete = () => {
    const current = pacing.current;
    if (current) pacing.current = { ...current, paced: flush(current.queue, current.paced, Date.now()) };
  };

  /**
   * Reads the history and draws it in place of the one before. A read can start at any time, a turn of this page going
   * or not: the turns stay in the outbox, drawn after it, until a history holds them (`withTurns`).
   */
  const read = (first: boolean) => {
    const box = outbox(store.source, agent);
    const token = ++readSeq.current;
    const number = ++box.started;
    const gen = opened.current;
    readAt.current = store.talkWindowChanges(agent);
    return store.source.agentTalkHistory(agent).then((result) => {
      if (gen !== opened.current || token < readApplied.current) return;
      if (result.kind !== "data") {
        // Only the first read has something to say: a later one that fails leaves the history as it was.
        if (first) {
          setLines((shown) => shown ?? []);
          if (result.kind === "failed") setHistoryError(true);
        }
        return;
      }
      const kept = keptLines(result.data);
      // A history that began before the core took a turn this page sent, with no earlier history to tell by, may hold
      // the turn or an earlier exchange that reads the same, and nothing says which: it is not applied, the read the
      // turn started when the core took it is (`Sent.from`).
      if (box.turns.some((turn) => unsure(kept, number, turn))) return;
      readApplied.current = token;
      setHistoryError(false);
      setLoaded(true);
      const flight = historyFlight(result.data);
      const ids = new Set(kept.flatMap((line) => (line.id === undefined ? [] : [line.id])));
      // A kept steer that a history with no turn in flight does not hold was never stored: the core dropped it.
      const dropped = flight.streaming || flight.queued ? [] : box.turns.filter((turn) => turn.restored && turn.id !== null && !ids.has(turn.id));
      for (const turn of dropped) box.turns.splice(box.turns.indexOf(turn), 1);
      keepSteers(agent, keptSteers(agent).filter((steer) => !ids.has(steer.id) && !dropped.some((turn) => turn.id === steer.id)));
      const confirmed = withTurns(kept, number, box.turns, stillPacing).confirmed;
      heldByPace.current = withTurns(kept, number, box.turns).confirmed.length > confirmed.length;
      for (const turn of confirmed) box.turns.splice(box.turns.indexOf(turn), 1);
      box.known = kept.length;
      box.last = kept.at(-1)?.id ?? null;
      box.applied = number;
      setFlight(flight);
      setLines(drawsOwnDraft(box.turns) ? kept : withKeptDraft(kept, result.data, agent));
      if (!box.turns.length) keepLastLine(store.source, agent, lastLineOf(result.data));
    });
  };

  useEffect(() => {
    const box = outbox(store.source, agent);
    const open: TalkWindow = {
      redraw: () => redraw((count) => count + 1),
      failed: (line) => setError(line ?? W.talkFailed),
      reread: () => read(box.applied === 0),
      refused(line, message) {
        setError(line);
        setText((typed) => (typed.trim() ? typed : message));
      },
    };
    box.window = open;
    tellRows();
    opened.current += 1;
    if (box.refusal) {
      open.refused(box.refusal.line, box.refusal.message);
      box.refusal = null;
    }
    // A reply that broke off while no window was open is told once, by the first window that opens after.
    if (box.turns.some((turn) => turn.state === "failed" && !turn.told)) {
      const broken = box.turns.filter((turn) => turn.state === "failed");
      for (const turn of broken) turn.told = true;
      open.failed(broken.find((turn) => turn.error)?.error);
    }
    read(true);
    // Leaving the window does not cancel the turn the owner sent; it stays in the outbox for the next window (lina-app#127).
    return () => {
      if (box.window === open) box.window = null;
      if (!box.window) releaseHeld(store.source, agent);
      else tellRows();
      opened.current += 1;
    };
  }, [agent, store]);

  // A turn added elsewhere (another device, lina-app#205): the earlier turns are read again and replace what the window
  // drew from the core. This page's own turns are not in that: they stay in the outbox until a history holds them.
  useEffect(() => {
    if (readAt.current !== talkChanges) read(false);
  }, [agent, store, talkChanges]);

  // The page that opened the turn already has its stream. A reload does not: the reply so far is in the history, and
  // the words after it arrive as that reply grows. The next read waits until this one settles (lina-app#162).
  const pageStreams = box.turns.some((turn) => turn.state === "streaming" || turn.state === "sending");
  useEffect(() => {
    if (!flight.streaming || pageStreams) return;
    let live = true;
    let timer = 0;
    const again = () => {
      if (!live) return;
      void read(false).finally(() => {
        if (live) timer = window.setTimeout(again, RUNNING_READ_MS);
      });
    };
    timer = window.setTimeout(again, RUNNING_READ_MS);
    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [agent, store, flight.streaming, pageStreams]);

  /** Sends the field, or `typed`: a tile of an open question of the history, which the core takes as its answer. */
  const send = async (typed?: string) => {
    const message = (typed ?? text).trim();
    const queue = typed === undefined && afterThis;
    const boxNow = outbox(store.source, agent);
    if (!message || boxNow.turns.some((turn) => turn.state === "sending")) return;
    showComplete();
    setError(null);
    if (typed === undefined) {
      setText("");
      setAfterThis(false);
    }
    // The turn is in the outbox before anything is awaited, so a window opened meanwhile sees it going and does not
    // offer a second send while this post is in flight. It goes out at once, not behind the history read (a gateway
    // that does not answer holds that read for 30 s, lina-app#154); a read still out may then hold it, which
    // `withTurns` finds.
    const box = boxNow;
    const sentAt = Date.now() / 1000;
    const turn: Sent = { key: `t${++sentKeys}`, message, bubbles: [], state: "sending", id: null, after: box.last, prior: box.turns.at(-1)?.id ?? null, base: box.known, from: null, at: sentAt, replyAt: sentAt, told: false, question: null, absorbed: false };
    const approvals = store.approvals(agent);
    const asking = box.turns.find((other) => other.question || approvals.some((approval) => approval.request_id === other.approval));
    const pendingQuestion = asking?.question ?? null;
    const pendingApproval = asking?.approval;
    let placed: TalkAnswer | null = null;
    if (asking) {
      asking.bubbles = asking.bubbles.filter((bubble) => bubble.text !== "").map((bubble) => ({ ...bubble, open: false }));
      const approval = approvals.find((each) => each.request_id === asking.approval);
      const asked: Asked = asking.question ? askedOf(asking.question) : { approval: true, question: approvalWords(approval), content: approval?.action_summary ?? "", options: [], recommend: null, state: "open", answer: null };
      placed = { before: asking.bubbles.length, asked: { ...asked, state: "answered", answer: message } };
      asking.answers = [...(asking.answers ?? []), placed];
      asking.question = null;
      asking.approval = undefined;
      turn.absorbed = true;
    }
    box.turns.push(turn);
    box.window?.redraw();
    const held = heldLinesOf(store.source);
    const before = held.has(agent) ? held.get(agent) : lastLinesOf(store.source).get(agent);
    keepLastLine(store.source, agent, firstLine(message));
    const rowAt = revisionOf(store.source, agent);
    const result = await store.source.agentTalk(agent, { message, after_this: queue, images: [] });
    if (!result.ok) {
      box.turns.splice(box.turns.indexOf(turn), 1);
      if (asking && placed) {
        asking.answers = (asking.answers ?? []).filter((answer) => answer !== placed);
        asking.question = pendingQuestion;
        asking.approval = pendingApproval;
        if (asking.state === "streaming" && !asking.bubbles.some((bubble) => bubble.open)) asking.bubbles = [...asking.bubbles, OPEN_BUBBLE];
      }
      // A refused turn is not the last message: the row goes back to what it showed before the send, unless a newer line came meanwhile.
      if (revisionOf(store.source, agent) === rowAt) keepLastLine(store.source, agent, before);
      const refusal = talkError(result);
      if (box.window) box.window.refused(refusal, message);
      else box.refusal = { line: refusal, message };
      box.window?.redraw();
      return;
    }
    // The core holds the message from here. A turn of its own shows the reply placeholder at once, as it did before
    // a follow-up could be sent (lina-app#154). A steer or a queue has no reply yet, so it waits for the first frame.
    turn.from = box.started + 1;
    if (!box.turns.some((other) => other !== turn && (other.state === "streaming" || other.state === "queued"))) {
      turn.state = "streaming";
      turn.bubbles = [OPEN_BUBBLE];
    }
    box.window?.reread();
    let failed = false;
    let cancelled = false;
    let delivery: TalkDelivery | undefined;
    const openReply = () => {
      if (turn.bubbles.length === 0) turn.bubbles = [OPEN_BUBBLE];
      if (turn.state !== "done" && turn.state !== "stopped") turn.state = "streaming";
    };
    try {
      for await (const event of result.events) {
        switch (event.event) {
          case "talk.started":
            turn.id = event.data.message_id ?? turn.id;
            delivery = deliveryOf(event);
            if (delivery === "steered" && turn.id !== null) keepSteers(agent, [...keptSteers(agent), { id: turn.id, message, at: turn.at }]);
            if (turn.absorbed && delivery !== "answered") {
              turn.absorbed = false;
              if (asking && placed) asking.answers = (asking.answers ?? []).filter((answer) => answer !== placed);
            }
            if (approvals.length) void store.invalidate([["approvals"]]);
            // An answer to the open question (lina-app#293) has no reply of its own: the question's card folds instead.
            // The core keeps no message for it; the question's entry in the history holds it (lina-app#335).
            if (delivery === "steered" || delivery === "answered") {
              turn.state = "done";
              turn.bubbles = [];
              if (delivery === "answered") {
                const open = [...(lines ?? [])].reverse().find((line) => line.asked?.state === "open");
                if (!turn.absorbed && open?.id !== undefined) box.picked.set(open.id, message);
                const index = box.turns.indexOf(turn);
                if (index >= 0 && (turn.absorbed || open?.id !== undefined)) box.turns.splice(index, 1);
              }
            } else if (delivery === "queued") {
              turn.state = "queued";
              turn.bubbles = [];
            } else openReply();
            box.window?.redraw();
            break;
          case "run.started":
            // A steer opens this turn when the running reply is already final (lina-app#317).
            if (delivery === "queued" || delivery === "steered") {
              if (turn.bubbles.length === 0) turn.bubbles = [OPEN_BUBBLE];
              turn.state = "streaming";
            }
            box.window?.redraw();
            break;
          case "done":
            // Taken at the next step: this `done` is after the tool and before the answer, which belongs under this message (lina-app#317).
            if (delivery === "steered" && turn.state !== "streaming" && !turn.bubbles.some((bubble) => bubble.text)) {
              const running = box.turns.find((other) => other !== turn && other.state === "streaming");
              if (running) replyFor.set(running, turn);
            }
            break;
          case "clarify.request":
            turn.question = { requestId: event.data.request_id, question: event.data.question, choices: event.data.choices, ...(event.data.recommend !== undefined ? { recommend: event.data.recommend } : {}) };
            turn.bubbles = turn.bubbles.filter((bubble) => bubble.text !== "").map((bubble) => ({ ...bubble, open: false }));
            box.window?.redraw();
            break;
          case "approval.request": {
            // The generated stream type gives this frame the gateway's envelope alone; its data is an Approval too.
            const approval = event.data as unknown as Approval;
            turn.approval = approval.request_id;
            store.approvalAsked(approval);
            turn.bubbles = turn.bubbles.filter((bubble) => bubble.text !== "").map((bubble) => ({ ...bubble, open: false }));
            box.window?.redraw();
            break;
          }
          case "report.card":
          case "message.started":
          case "assistant.delta":
          case "assistant.completed": {
            keepDraftFrame(agent, event);
            const next = replyFor.get(turn);
            const live = liveOwner.get(turn);
            if ((live || next) && (event.event === "message.started" || handedOff.has(turn))) {
              if (event.event === "message.started") {
                if (!handedOff.has(turn)) {
                  handedOff.add(turn);
                  turn.bubbles = turn.bubbles.filter((bubble) => bubble.text !== "");
                  if (next) liveOwner.set(turn, next);
                } else if (next && live && next !== live) {
                  if (live.state === "streaming") {
                    live.state = "done";
                    live.bubbles = live.bubbles.map((bubble) => ({ ...bubble, open: false }));
                  }
                  liveOwner.set(turn, next);
                }
              }
              const owner = liveOwner.get(turn);
              if (owner) {
                if (owner.bubbles.length === 0) owner.bubbles = [OPEN_BUBBLE];
                if (owner.state !== "stopped") owner.state = "streaming";
                owner.bubbles = applyAssistantFrame(owner.bubbles, event);
                owner.replyAt = Date.now() / 1000;
                if (event.event === "assistant.completed" && replySettled(owner.bubbles)) {
                  owner.state = "done";
                  settle(box, owner);
                  keepLastLine(store.source, agent, plainLine(referencesAsSummaries(owner.bubbles.at(-1)?.text ?? "")));
                } else box.window?.redraw();
                break;
              }
            }
            openReply();
            turn.bubbles = applyAssistantFrame(turn.bubbles, event);
            turn.replyAt = Date.now() / 1000;
            if (event.event === "assistant.completed" && replySettled(turn.bubbles)) {
              turn.state = "done";
              settle(box, turn);
              keepLastLine(store.source, agent, plainLine(referencesAsSummaries(turn.bubbles.at(-1)?.text ?? "")));
            } else box.window?.redraw();
            break;
          }
          case "tool.started":
          case "tool.completed":
          case "tool.failed": {
            // The model's text before its tools is complete; each message's `assistant.completed` comes only at the turn's end (lina-app#478).
            // A relay's bubble has no id and takes the text after the tools too, so it stays open.
            const fed = liveOwner.get(turn) ?? turn;
            if (event.event === "tool.failed") {
              keepDraftFrame(agent, event);
              for (const each of new Set([turn, fed])) each.bubbles = applyAssistantFrame(each.bubbles, event);
              box.window?.redraw();
            }
            if (event.event === "tool.started" && fed.state === "streaming") {
              const closed = fed.bubbles.map((bubble) => (bubble.text && bubble.id !== null ? { ...bubble, open: false } : bubble));
              fed.bubbles = closed.some((bubble) => bubble.open) ? closed : [...closed, OPEN_BUBBLE];
              box.window?.redraw();
            }
            // The core's frame carries the tool's step; the relay's has none and moves no line.
            if ("step" in event.data) {
              const call = event.data.call_id;
              const others = (turn.tools ?? []).filter((tool) => tool.call !== call);
              turn.tools = event.event === "tool.started" ? [...others, { call, step: event.data.step }] : others;
              box.window?.redraw();
              tellRows();
            }
            break;
          }
          case "error":
            failed = true;
            turn.error = failedLine(event.data);
            dropDrafts(agent, [turn, liveOwner.get(turn)]);
            break;
          case "run.failed":
            failed = true;
            dropDrafts(agent, [turn, liveOwner.get(turn)]);
            break;
          case "run.cancelled":
            cancelled = true;
            dropDrafts(agent, [turn, liveOwner.get(turn)]);
            break;
        }
      }
    } catch (reason) {
      failed = true;
      console.warn("agent talk stream ended early", reason);
    }
    turn.ended = true;
    turn.tools = [];
    // No draft card outlives its stream. The tab's copy stays: a reload ends the stream while the turn still runs.
    for (const fed of [turn, liveOwner.get(turn)]) if (fed) fed.bubbles = withoutDrafts(fed.bubbles);
    // A row that read the history mid-turn holds it going; the end of a stream that carried the reply is the history's
    // (lina-app#423). A steer or an answer with no reply of its own ends while the turn it joined still runs.
    if (turn.bubbles.length > 0 || handedOff.has(turn)) keepHistoryGoing(store.source, agent, false);
    turn.question = null;
    // A turn that ended may have withdrawn what it asked.
    if (turn.approval !== undefined) {
      turn.approval = undefined;
      void store.invalidate([["approvals"]]);
    }
    if (cancelled) {
      turn.state = "stopped";
      turn.bubbles = turn.bubbles.map((bubble) => ({ ...bubble, open: false }));
      const owner = liveOwner.get(turn);
      if (owner && owner.state === "streaming") {
        owner.state = "done";
        owner.bubbles = owner.bubbles.map((bubble) => ({ ...bubble, open: false }));
      }
      turn.told = true;
      box.window?.redraw();
      keepLastLine(store.source, agent, firstLine(message));
    } else if (handedOff.has(turn)) {
      turn.replyTaken = true;
      turn.bubbles = turn.bubbles.filter((bubble) => bubble.text !== "");
      if (turn.state === "streaming" || turn.state === "sending") turn.state = "done";
      const owner = liveOwner.get(turn);
      if (owner && (failed || owner.state === "streaming")) {
        // A card's own completion does not settle the turn. A stream that ends with that card closed still finished.
        if (!failed && bubblesDone(owner.bubbles)) owner.state = "done";
        else {
          owner.state = "failed";
          owner.error = turn.error ?? owner.error;
        }
        owner.bubbles = owner.bubbles.map((bubble) => ({ ...bubble, open: false }));
        settle(box, owner);
      } else box.window?.redraw();
    } else if (turn.state === "streaming" || turn.state === "sending") {
      if (!failed && bubblesDone(turn.bubbles)) turn.state = "done";
      else {
        turn.state = "failed";
        // The row's 답하는 중 goes; the owner's message is the last one.
        keepLastLine(store.source, agent, firstLine(message));
      }
      settle(box, turn);
    } else if (failed) box.window?.failed(turn.error);
    // The stream has ended, so each bubble it fed holds all its words: the last one can arrive too (lina-app#464).
    for (const fed of [turn, liveOwner.get(turn)]) if (fed) fed.bubbles = fed.bubbles.map((bubble) => (bubble.open ? { ...bubble, open: false } : bubble));
    box.window?.redraw();
  };

  const stop = () => {
    showComplete();
    redraw((count) => count + 1);
    void store.source.stopAgentTalk(agent);
  };

  const choose = async (askingTurn: Sent, choice: string) => {
    const pending = askingTurn.question;
    if (!pending) return;
    askingTurn.bubbles = askingTurn.bubbles.filter((bubble) => bubble.text !== "").map((bubble) => ({ ...bubble, open: false }));
    const placed: TalkAnswer = { before: askingTurn.bubbles.length, asked: { ...askedOf(pending), state: "answered", answer: choice } };
    askingTurn.answers = [...(askingTurn.answers ?? []), placed];
    askingTurn.question = null;
    box.window?.redraw();
    const result = await store.source.answerClarify(pending.requestId, choice);
    if (result.ok) return;
    askingTurn.answers = (askingTurn.answers ?? []).filter((answer) => answer !== placed);
    askingTurn.question = pending;
    if (askingTurn.state === "streaming" && !askingTurn.bubbles.some((bubble) => bubble.open)) askingTurn.bubbles = [...askingTurn.bubbles, OPEN_BUBBLE];
    box.window?.failed(result.detail ?? W.talkFailed);
    box.window?.redraw();
  };

  /** A tap on 거절 or 승인 folds the approval's card where it stands at once, and sends the decision (lina-app#409). */
  const decide = async (approval: Approval, decision: ApprovalDecision["decision"]) => {
    const id = approval.request_id;
    setError(null);
    setDeciding((now) => [...now, id]);
    const asking = box.turns.find((turn) => turn.approval === id);
    const open = [...(lines ?? [])].reverse().find((line) => line.asked?.approval && line.asked.state === "open" && line.id !== undefined);
    let placed: TalkAnswer | undefined;
    if (asking) {
      asking.bubbles = asking.bubbles.filter((bubble) => bubble.text !== "").map((bubble) => ({ ...bubble, open: false }));
      placed = { before: asking.bubbles.length, asked: { approval: true, question: approvalWords(approval), content: approval?.action_summary ?? "", options: [], recommend: null, state: "answered", answer: decision } };
      asking.answers = [...(asking.answers ?? []), placed];
      asking.approval = undefined;
    } else if (open?.id !== undefined) box.picked.set(open.id, decision);
    box.window?.redraw();
    const result = await store.resolveApproval(approval, decision);
    if (result.ok) return;
    setDeciding((now) => now.filter((each) => each !== id));
    if (asking && placed) {
      asking.answers = (asking.answers ?? []).filter((answer) => answer !== placed);
      asking.approval = id;
      if (asking.state === "streaming" && !asking.bubbles.some((bubble) => bubble.open)) asking.bubbles = [...asking.bubbles, OPEN_BUBBLE];
    } else if (open?.id !== undefined) box.picked.delete(open.id);
    setError(result.detail ?? (result.status === 0 ? W.offline : W.saveFailed));
    box.window?.redraw();
  };

  // An answer sent to an open question of the history folds it until a read holds the answer.
  const ownDraft = drawsOwnDraft(box.turns);
  const kept = (lines ?? []).filter((line) => !(ownDraft && line.draft)).map((line) => {
    const answer = line.asked?.state === "open" && line.id !== undefined ? box.picked.get(line.id) : undefined;
    return answer === undefined || !line.asked ? line : { ...line, asked: { ...line.asked, state: "answered" as const, answer } };
  });
  // A reply that broke off before its first word leaves no bubble; a card has no words and stays. An open approval is
  // the pending approval's card at the end.
  const all = withTurns(kept, box.applied, box.turns, stillPacing).lines.filter((line) => (line.asked ? !(line.asked.approval && line.asked.state === "open") : line.mine || line.text || line.state === "streaming" || line.ref || line.draft || line.pace?.ready === false));
  const now = Date.now();
  const pending = store.approvals(agent).filter((approval) => !deciding.includes(approval.request_id));
  const queue = arrivalsOf(all, box.turns, pending);
  if (pacing.current?.agent !== agent) {
    const opened = flush(queue, { shown: new Set(), at: now }, now);
    pacing.current = { agent, atOpen: opened.shown, paced: opened, queue };
  }
  const step = pace(queue, pacing.current.paced, now);
  pacing.current = { ...pacing.current, paced: step.paced, queue };
  const arrived = (id: string) => step.paced.shown.has(cardPace(id)) || !queue.some((arrival) => arrival.key === cardPace(id));
  const shown = pacedLines(all, queue, step.paced.shown, pacing.current.atOpen);
  // The row follows the window: it changes when a new bubble shows here (lina-app#485).
  const newest = shown.filter((line) => line.text && !line.asked).at(-1);
  const newestLine = newest ? (newest.mine ? firstLine(newest.text) : plainLine(referencesAsSummaries(newest.text))) : "";
  useLayoutEffect(() => {
    if (newestLine || loaded) keepLastLine(store.source, agent, newestLine, true);
  }, [agent, loaded, newestLine]);
  useEffect(() => {
    if (step.wake === null) return;
    const timer = window.setTimeout(() => redraw((count) => count + 1), step.wake - Date.now());
    return () => window.clearTimeout(timer);
  }, [step.wake]);
  useEffect(() => {
    if (step.wake !== null || !heldByPace.current || queue.some((arrival) => arrival.ready && !step.paced.shown.has(arrival.key))) return;
    heldByPace.current = false;
    void read(false);
  });
  const askingTurn = box.turns.find((turn) => turn.question && arrived(turn.question.requestId));
  const approvals = pending.filter((approval) => arrived(approval.request_id));
  const ask = askingTurn?.question ? { anchor: questionAnchor(askingTurn), question: askingTurn.question, onChoose: (choice: string) => void choose(askingTurn, choice) } : undefined;

  if (missing) {
    return (
      <section class="agent-talk" aria-label={W.talkMissing} data-testid="talk-missing">
        <p class="empty">
          {W.talkMissing}
          <br />
          <a class="text-button" href={href({ name: "talks" })} onClick={linkClick}>
            {W.talk}
          </a>
        </p>
      </section>
    );
  }

  return (
    <section class="agent-talk" aria-label={`${name} ${W.talk}`} data-testid="agent-talk">
      <div class="agent-talk-turns">
        {lines === null ? (
          <p class="empty" data-testid="talk-loading">
            {W.loading}
          </p>
        ) : null}
        {shown.length || (lines !== null && approvals.length) ? (
          <Thread lines={shown} agent={agent} mark={card} ask={ask} onAnswer={(choice) => void send(choice)} approvals={approvals} onDecide={(approval, decision) => void decide(approval, decision)} />
        ) : historyError ? (
          <p class="empty" data-testid="no-turns">
            {W.historyFailed}
          </p>
        ) : null}
      </div>
      <TalkField
        className="agent-talk-form"
        text={text}
        onText={setText}
        onEnter={() => void send()}
        posting={posting}
        streaming={streaming}
        open={posting || streaming || queued}
        afterThis={afterThis}
        onAfterThis={() => setAfterThis((on) => !on)}
        onSend={() => void send()}
        onStop={stop}
      >
        {/* Inside the field's bar: on a phone the bar is sticky and would cover a line drawn after it (lina-app#158). */}
        <DoingLine agent={agent} turn={streaming ? doing : posting ? W.sendWhyBusy : null} />
        <ErrorLine line={error ?? undefined} />
      </TalkField>
    </section>
  );
}
