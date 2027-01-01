import type { ComponentChildren, RefObject } from "preact";
import { createPortal } from "preact/compat";
import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import { type AgentTalkEvent, type AgentTalkHistory, type Item, newMessageId, sentMessageId, type TalkRequest } from "../../../client/src/api/client";
import { HttpSource } from "../../../client/src/data/http-source";
import type { Source, TalkResult } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { readJson, readStorage, storageOf, writeJson, writeStorage } from "../../../client/src/data/storage";
import { SIGN_IN_KEY } from "../../../client/src/data/token";
import { Markdown, plainLine } from "../markdown";
import { storedTitle } from "../../../client/src/model";
import { currentGoals, displayGoal, itemOpen } from "../../../client/src/model/items";
import { type Arrival, flush, type Paced, pace } from "../../../client/src/model/pace";
import { answerLabel, openTodos } from "../../../client/src/model/todos";
import { messageParts, referencesAsSummaries } from "../report/reference";
import { DraftReportCard, ReportCard, reportLinkClick } from "../report/viewer";
import { ViewCard } from "../views/view-route";
import { href, linkClick, navigate, openedAgain, type MessageTarget } from "../router";
import { clock, clockAt } from "../../../client/src/time";
import { type CardQuote, ItemCard, useCardItem, useCards } from "../ui/card";
import { PanelIcon, TargetIcon } from "../ui/icons";
import { AgentMark, agentName, ErrorLine, SeenCtx, useApp, useResize } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { MonitorCard } from "./agent-work";
import { GoalSourcePicker } from "./goal-sources";
import { clearTalkTargets, setTalkTarget, talkTarget, type TalkTarget, useTalkTarget } from "../ui/talk-target";
import { SEP, STATE_WORD, W } from "../../../client/src/words";
import { DoingLine } from "./doing-line";
import { type Attached, hasAttached, NO_ATTACHED, partsOf, SentAttachments, type Shown, shownOfHistory, shownOfSent } from "./talk-attach";
import { TalkField, TalkSvg } from "./talk-field";
import { afterRefusal, attachAt, type Draft, EMPTY_DRAFT, layerOf, type Quoted, type QuoteControl, type ReplyTo, restore, usePickerDismiss, withQuote } from "./talk-quote";
import { useStickToBottom } from "../kit/stick-to-bottom";
import { Glass } from "../kit/glass";
import { doingStep, keptStep, NOTE_TOOL, type StepView, ToolSteps, turnSteps, withStep } from "../kit/steps";

export interface TalkBubble { readonly id: string | null; readonly text: string; readonly open: boolean; readonly ref?: MessageRef; readonly draft?: DraftReport; readonly call?: string; readonly steps?: readonly StepView[]; readonly label?: string; }
export interface DraftReport { readonly call: string; readonly title: string; readonly line: string; }
const OPEN_BUBBLE: TalkBubble = { id: null, text: "", open: true };
const GROUP_GAP_S = 5 * 60, END_PX = 48, PREVIEW_READS = 2, RUNNING_KEY = "r-running", RUNNING_READ_MS = 300;
export const APP_FIRST_LINE = "[LINA app]";

interface Asked { readonly approval: boolean; readonly question: string; readonly content: string; readonly state: "open" | "answered" | "unanswered"; readonly answer: string | null; readonly answeredAt: number | null; /** The item whose card this entry stands for, when the history has one. */ readonly item?: string; }
const answerWord = (asked: Asked) => (asked.approval && asked.answer === "approve" ? W.approvalApprove : asked.approval && asked.answer === "reject" ? W.approvalReject : asked.answer);

function AskedCard({ asked }: { asked: Asked }) {
  const answer = answerWord(asked), mark = asked.approval && asked.answer === "reject" ? "declined" : asked.state === "answered" ? "done" : "question";
  // The history keeps the question and its answer; the reason is the item's.
  const cardFor = useCards(), item = useCardItem(asked.approval ? undefined : asked.item), reason = item ? cardFor(item).reason : null;
  return (
    <div class="item-card is-folded" data-testid="talk-answered" role="group" aria-label={answer ? `${asked.question}${SEP}${answer}` : asked.question}>
      <div class="item-card-row"><span class={`item-card-mark is-${mark}`} aria-hidden="true" /><span class="item-card-text"><span class="item-card-title">{asked.question}</span>{reason ? <span class="item-card-reason">{reason}</span> : null}{answer ? <span class="item-card-answer">{answer}</span> : null}</span></div>
    </div>
  );
}

const bubbleAt = (bubbles: readonly TalkBubble[], messageId: string) => {
  const keyed = bubbles.findIndex((b) => b.id !== null && b.id === messageId);
  return keyed >= 0 ? keyed : bubbles.findIndex((b) => b.id === null && !b.draft);
};
const openedAfter = (bubbles: readonly TalkBubble[], next: TalkBubble) => {
  const last = bubbles.at(-1);
  if (!last || last.id !== null || last.text !== "" || last.draft) return [...bubbles, next];
  if (!last.steps?.length) return [...bubbles.slice(0, -1), next];
  // The steps go with the next words; a card that comes first is drawn before them, where the history puts it.
  return next.ref || next.draft ? [...bubbles.slice(0, -1), next, last] : [...bubbles.slice(0, -1), { ...next, steps: last.steps }];
};

export function applyAssistantFrame(bubbles: readonly TalkBubble[], event: AgentTalkEvent): readonly TalkBubble[] {
  if (event.event === "report.card") {
    const { call_id: call, title, line } = event.data, next: TalkBubble = { id: null, text: "", open: true, draft: { call, title, line } };
    return bubbles.some((b) => b.draft?.call === call) ? bubbles.map((b) => (b.draft?.call === call ? next : b)) : openedAfter(bubbles, next);
  }
  if (event.event === "message.started") {
    const { id, ref, kind_label: label } = event.data.message, call = ref?.kind === "report" && "call_id" in event.data ? event.data.call_id : undefined;
    const opened: TalkBubble = { id, text: "", open: true, ...(ref ? { ref } : {}), ...(label ? { label } : {}) };
    return call !== undefined && bubbles.some((b) => b.draft?.call === call) ? bubbles.map((b) => (b.draft?.call === call ? { ...opened, call } : b)) : openedAfter(bubbles, opened);
  }
  if (event.event === "tool.failed") {
    const call = "call_id" in event.data ? event.data.call_id : undefined;
    return call !== undefined && bubbles.some((b) => b.draft?.call === call) ? bubbles.filter((b) => b.draft?.call !== call) : bubbles;
  }
  if (event.event !== "assistant.delta" && event.event !== "assistant.completed") return bubbles;
  const index = bubbleAt(bubbles, event.data.message_id);
  if (index < 0) return bubbles;
  const bubble = bubbles[index], next = event.event === "assistant.delta" ? { ...bubble, text: bubble.text + event.data.delta } : { ...bubble, text: event.data.content, open: false };
  return bubbles.map((each, at) => (at === index ? next : each));
}

const bubblesDone = (bubbles: readonly TalkBubble[]) => bubbles.length > 0 && bubbles.every((b) => !b.open);
const replySettled = (bubbles: readonly TalkBubble[]) => bubblesDone(bubbles) && bubbles.some((b) => !b.ref && !b.draft);
const shownState = (open: boolean, turnState: Sent["state"]): ThreadLine["state"] =>
  turnState === "stopped" ? "stopped" : open && turnState === "streaming" ? "streaming" : turnState === "failed" ? "failed" : "done";

type TalkDelivery = "steered" | "queued" | "duplicate" | "routed";
const deliveryOf = (event: AgentTalkEvent): TalkDelivery | undefined =>
  event.event === "talk.started" && "delivery" in event.data && (event.data.delivery === "steered" || event.data.delivery === "queued" || event.data.delivery === "duplicate" || event.data.delivery === "routed") ? event.data.delivery : undefined;
export const failedLine = (frame: { readonly cause: string; readonly resets_at?: number }) =>
  frame.cause === "limit" && frame.resets_at !== undefined ? W.talkLimitUntil(clockAt(frame.resets_at, Date.now() / 1000)) : (W.talkFailedCause[frame.cause] ?? W.talkFailed);

const TALK_ERR: Record<number, string> = { 429: W.talkBusy, 409: W.talkBusy, 503: W.talkDown, 413: W.talkTooLong, 404: W.notFound, 0: W.offline };
export const talkError = (result: Extract<TalkResult, { ok: false }>) =>
  result.code === "source_unavailable" ? W.talkQuoteGone : result.code === "references_too_large" ? W.talkFilesTooLong : result.message || (result.code === "unknown_agent" ? W.talkUnknownAgent : result.code === "no_owning_agent" ? W.talkNoAgent : (TALK_ERR[result.status] ?? W.saveFailed));

export interface ThreadLine {
  readonly key: string; readonly mine: boolean; readonly text: string; readonly at: number | null;
  readonly state: "kept" | "sending" | "unsent" | "streaming" | "done" | "failed" | "stopped";
  readonly agent?: string; readonly id?: string; readonly ref?: MessageRef; readonly draft?: DraftReport;
  readonly asked?: Asked; readonly pace?: { readonly key: string; readonly ready: boolean }; readonly arrived?: boolean;
  readonly steps?: readonly StepView[]; readonly label?: string; readonly attached?: readonly Shown[];
  /** The person's message to one of the agent's goals (lina#793): no turn of the chat. */
  readonly toGoal?: true;
  readonly outcome?: AgentTalkHistory["messages"][number]["outcome"];
}
type MessageRef = NonNullable<AgentTalkHistory["messages"][number]["ref"]>;
export type ThreadPart =
  | { readonly kind: "day"; readonly key: string; readonly label: string }
  | { readonly kind: "group"; readonly key: string; readonly mine: boolean; readonly agent: string | undefined; readonly lines: readonly ThreadLine[]; readonly at: number | null }
  | { readonly kind: "card"; readonly key: string; readonly line: ThreadLine & { readonly ref: MessageRef } }
  | { readonly kind: "asked"; readonly key: string; readonly line: ThreadLine; readonly asked: Asked }
  | { readonly kind: "draft"; readonly key: string; readonly line: ThreadLine; readonly draft: DraftReport };

const dayOf = (seconds: number) => new Date(seconds * 1000).toDateString();
function dayWord(at: number, now: number): string {
  if (dayOf(at) === dayOf(now)) return W.today;
  if (dayOf(at) === dayOf(now - 86_400)) return W.yesterday;
  const date = new Date(at * 1000);
  return W.talkDate(date.getMonth() + 1, date.getDate(), date.getFullYear() === new Date(now * 1000).getFullYear() ? null : date.getFullYear());
}
// The person's own line to a goal, with words or only attachments, is their message, not the goal's card.
const drawnAsCard = (line: ThreadLine): line is ThreadLine & { readonly ref: MessageRef } => line.ref !== undefined && !(line.mine && (line.text.trim() || line.attached?.length));

export function lapsedInPlace(lines: readonly ThreadLine[], itemOf: (id: string) => Item | undefined): readonly ThreadLine[] {
  const taken = new Map<number, string>(), closed = new Map<number, { readonly item: string | undefined; readonly label: string | undefined }>(), moved = new Set<number>();
  lines.forEach((line, index) => {
    if (!drawnAsCard(line) || line.ref.kind !== "item") return;
    const item = itemOf(line.ref.id);
    if (item && item.kind !== "todo") return;
    const itemTitle = item ? storedTitle(item.title) : null;
    const open = lines.flatMap((each, at) => (at >= index || taken.has(at) || closed.has(at) || moved.has(at) || !each.asked ? [] : itemTitle ? (storedTitle(each.asked.content) === itemTitle ? [at] : []) : (each.asked.state === "answered" && line.mine ? [at] : [])));
    // The core lists the card of a call at the approval floor before the call's own entry (lina#312): with none above
    // it, the card takes the next entry that carries the core's words for this approval (lina#323), whatever the item
    // list says of it meanwhile, since the history and the list are read apart. No other card takes an entry below it:
    // a to-do no call asked keeps its card when a question of its title is answered later (lina#551).
    const own = (entry: Asked) => entry.approval && item?.kind === "todo" && entry.question === item.todo.approval?.words.text;
    const asked = open.find((at) => lines[at].asked?.state !== "answered") ?? (!item || !item.on_person ? open[0] : undefined)
      ?? lines.findIndex((each, at) => at > index && !closed.has(at) && !moved.has(at) && each.asked !== undefined && own(each.asked));
    if (asked < 0) return;
    // A question that went ahead on its recommendation is drawn as its card, still answerable, and so is one whose card
    // holds another answer than the history kept, the person's correction of that default (lina#709).
    const live = item?.kind === "todo" && !item.todo.approval && (item.todo.went_ahead || (item.todo.answer !== null && item.todo.answer !== lines[asked].asked?.answer));
    // The entry that stands for its card keeps the kind label the core put on the card (lina#522).
    if (lines[asked].asked?.state === "answered" && !live) {
      // Several entries may match, and the card of one may be missing or not read yet, so the entry then names no item.
      closed.set(asked, { item: open.length > 1 ? undefined : line.ref.id, label: line.label });
    }
    // A card above its entry stays where the history lists it, with its kind label.
    else if (asked > index) { moved.add(asked); return; }
    else taken.set(asked, line.ref.id);
    moved.add(index);
  });
  return lines.flatMap((line, index): ThreadLine[] => {
    if (moved.has(index)) return [];
    const id = taken.get(index), stood = closed.get(index);
    if (id === undefined) return [stood && line.asked ? { ...line, asked: { ...line.asked, ...(stood.item ? { item: stood.item } : {}) }, ...(stood.label ? { label: stood.label } : {}) } : line];
    return [{ key: line.key, mine: false, text: "", at: line.at, state: "kept", ...(line.agent ? { agent: line.agent } : {}), ref: { kind: "item", id } }];
  });
}

/**
 * An answered card stands after what its agent said in that turn before the answer: "a card for it is waiting" is
 * stored after the call that opened the card. What the agent said once it had the answer stays below.
 */
export function afterAnnouncement(lines: readonly ThreadLine[]): readonly ThreadLine[] {
  const out = [...lines];
  for (let at = out.length - 1; at >= 0; at -= 1) {
    const { asked } = out[at];
    if (asked?.state !== "answered" || asked.answeredAt === null) continue;
    let to = at;
    for (let next = at + 1; next < out.length && (!out[next].mine || out[next].toGoal); next += 1) {
      const said = out[next];
      if (!said.mine && said.text && !said.asked && !said.ref && said.at !== null && said.at < asked.answeredAt) to = next;
    }
    if (to > at) out.splice(to, 0, ...out.splice(at, 1));
  }
  return out;
}

export function threadOf(lines: readonly ThreadLine[], now: number): ThreadPart[] {
  const parts: ThreadPart[] = [];
  let day: string | null = null, group: { kind: "group"; key: string; mine: boolean; agent: string | undefined; lines: ThreadLine[]; at: number | null } | null = null;
  for (const line of lines) {
    if (line.at !== null && dayOf(line.at) !== day) { day = dayOf(line.at); parts.push({ kind: "day", key: `day-${line.key}`, label: dayWord(line.at, now) }); group = null; }
    if (line.asked || line.draft || drawnAsCard(line)) {
      parts.push(line.asked ? { kind: "asked", key: `asked-${line.key}`, line, asked: line.asked } : line.draft ? { kind: "draft", key: `draft-${line.key}`, line, draft: line.draft } : { kind: "card", key: `card-${line.key}`, line: line as ThreadLine & { readonly ref: MessageRef } });
      group = null; continue;
    }
    if (line.mine && !line.text && !line.attached?.length) { group = null; continue; }
    if (!group || group.mine !== line.mine || group.agent !== line.agent || (line.at !== null && group.at !== null && line.at - group.at > GROUP_GAP_S)) {
      parts.push((group = { kind: "group", key: `group-${line.key}`, mine: line.mine, agent: line.agent, lines: [], at: null }));
    }
    group.lines.push(line); group.at = line.at ?? group.at;
  }
  return parts;
}

function scrollerOf(element: Element): HTMLElement {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    const overflow = getComputedStyle(parent).overflowY;
    if (overflow === "auto" || overflow === "scroll") return parent;
  }
  return (document.scrollingElement as HTMLElement | null) ?? document.documentElement;
}
const scrollerEdge = (scroller: HTMLElement) => (scroller === document.scrollingElement ? 0 : scroller.getBoundingClientRect().top);

// The kind of request the agent took on, above what it committed to; display only (docs/design/cards.md, Kind label).
const KindLabel = ({ text }: { text: string }) => <span class="kind-label" data-testid="kind-label">{text}</span>;

function AgentLine({ text, streaming, steps }: { text: string; streaming: boolean; steps?: readonly StepView[] }) {
  const open = useOpen(), parts = messageParts(text).filter((part) => streaming || part.kind !== "text" || part.text);
  const typing = streaming ? <span class="talk-typing" role="img" aria-label={W.replying} data-testid="talk-live"><span /><span /><span /></span> : null;
  const last = parts.at(-1);
  return (
    <>
      {steps?.length ? <ToolSteps steps={steps} /> : null}
      {parts.map((part, index) => part.kind === "report" ? <ReportCard key={index} id={part.reference.id} reference={part.reference} /> : (
        <div key={index} class="talk-bubble" onClick={(event) => reportLinkClick(event, open)}><Markdown text={part.text} />{part === last ? typing : null}</div>
      ))}
      {typing && last?.kind !== "text" ? <div class="talk-bubble">{typing}</div> : null}
    </>
  );
}

/** Widths the chat's layout turns on: the composer's short of one row, the docked card's with room beside its words, and the thread's with room for the face beside a full column. */
const ROOM = { narrow: 404, beside: 520, gutter: 792 } as const;

/**
 * The controls under a thread: the place of the button back to the latest, the docked approval and the composer. From
 * here the chat reads how much room it has and says so on itself (`data-room`), for what follows the room: the face in
 * the gutter, the docked card's buttons beside its words, the field on a row of its own. A size container would ask
 * that in CSS, but Safari lays a container out once without what a render has just put in it. A top line that changed
 * left the page shorter for that pass, the window held at its end moved up, and that read as the owner reading up.
 */
export function TalkControls({ jumpSlot, above, children }: { jumpSlot: RefObject<HTMLDivElement | null>; /** Changes when something else comes to stand above the controls. */ above?: unknown; children: ComponentChildren }) {
  const controls = useRef<HTMLDivElement>(null);
  // A goal's page stands in the thread's place while its conversation is folded.
  const turnsOf = () => { const chat = controls.current?.closest(".agent-talk"); return chat?.querySelector<HTMLElement>(".agent-talk-turns") ?? chat?.querySelector<HTMLElement>(".goal-page"); };
  useResize(() => [controls.current, turnsOf()], () => {
    const el = controls.current, chat = el?.closest<HTMLElement>(".agent-talk"), turns = turnsOf();
    if (!el || !chat || !turns) return;
    // The scrollport must clear the whole stack, including the jump while reading up.
    document.documentElement.style.setProperty("--chat-controls-height", `${el.offsetHeight}px`);
    chat.style.setProperty("--chat-sb", `${(turns.offsetWidth - turns.clientWidth) / 2}px`);
    const pad = getComputedStyle(turns), thread = turns.clientWidth - parseFloat(pad.paddingLeft) - parseFloat(pad.paddingRight);
    const room = [el.clientWidth <= ROOM.narrow ? "narrow" : "", el.clientWidth >= ROOM.beside ? "beside" : "", thread >= ROOM.gutter ? "gutter" : ""].filter(Boolean).join(" ");
    if (chat.dataset.room !== room) chat.dataset.room = room;
  }, [above]);
  useLayoutEffect(() => () => { document.documentElement.style.removeProperty("--chat-controls-height"); }, []);
  return <div class="talk-controls" ref={controls}><div class="talk-jump-bar" ref={jumpSlot} />{children}</div>;
}

export function threadLayout(lines: readonly ThreadLine[], store: Store, now: number) {
  const listed = store.listed(), itemOf = (id: string) => listed.find((row) => row.id === id) ?? store.get("item", id);
  const parts = threadOf(afterAnnouncement(lapsedInPlace(lines, itemOf)), now);
  const waiting = parts.flatMap((part) => {
    if (part.kind !== "card" || part.line.ref.kind !== "item") return [];
    const item = itemOf(part.line.ref.id);
    return item?.kind === "todo" && item.todo.approval && openTodos([item]).length ? [{ item, label: part.line.label }] : [];
  }).sort((a, b) => b.item.since - a.item.since || (a.item.id < b.item.id ? 1 : -1))[0];
  const docked = waiting?.item.id;
  const approval = docked ? <div class="talk-dock" data-testid="talk-dock">
    <ItemCard id={docked} docked dockLabel={waiting.label ? <KindLabel text={waiting.label} /> : null} />
  </div> : null;
  return { parts, docked, itemOf, approval };
}

export interface ReadingPosition { reading?: { key: string; gap: number } }

export function Thread({ lines, historyPending, partial = false, layout, jumpSlot, agent, position, after, mark, message, inPage = false, onResend, onReply, quote }: { position?: ReadingPosition; lines: readonly ThreadLine[]; historyPending: boolean; partial?: boolean; layout: ReturnType<typeof threadLayout>; jumpSlot: RefObject<HTMLDivElement | null>; agent: string | null; after?: { readonly key: string; readonly line: ComponentChildren }; mark?: string; message?: MessageTarget; inPage?: boolean; onResend?: (key: string) => void; onReply?: (reply: ReplyTo) => void; quote?: { readonly goal: string | null; readonly toggle: (goal: string) => void } }) {
  const { model, wide, store } = useApp(), list = useRef<HTMLOListElement>(null), atEnd = useRef(true), lastTop = useRef(0), sized = useRef<{ height: number; view: number; thread: number } | null>(null);
  const box = position ?? (agent && !inPage ? outbox(store.source, agent) : null);
  const seen = useRef<{ lines: readonly ThreadLine[]; lastMine: string | null }>({ lines: [], lastMine: null });
  const topMessage = useRef<{ element: Element; gap: number } | null>(null), [away, setAway] = useState(false), [unseen, setUnseen] = useState(0);
  const name = agentName(model, agent) || "", { parts, docked, itemOf } = layout;
  // Stands at the end until the full history brings the saved reading place.
  const waiting = useRef(false);
  const lastPad = useRef<number | null>(null), padOf = () => parseFloat(getComputedStyle(list.current!.parentElement!).paddingBottom) || 0;
  const endTop = (scroller: HTMLElement) => Math.max(0, scroller.scrollHeight - scroller.clientHeight);
  const atEndOf = (scroller: HTMLElement, grown = 0) => {
    const gap = endTop(scroller) - scroller.scrollTop;
    return gap <= END_PX + grown && gap >= -1;
  };
  const noteSize = (scroller: HTMLElement) => { sized.current = { height: scroller.scrollHeight, view: scroller.clientHeight, thread: list.current!.offsetHeight }; };
  const pin = (scroller: HTMLElement) => { scroller.scrollTop = endTop(scroller); lastTop.current = scroller.scrollTop; lastPad.current = padOf(); noteSize(scroller); };
  // A thread that gets shorter, or a window that gets taller, makes the browser lower a window that stood at its end. The
  // sizes before and after say how far that can go, but for a pixel of rounding; further up counts as the owner's.
  const loweredByLayout = (scroller: HTMLElement) => {
    const was = sized.current;
    return atEnd.current && was !== null && scroller.scrollTop < lastTop.current && scroller.scrollTop + 1 >= Math.min(was.height, scroller.scrollHeight) - Math.max(was.view, scroller.clientHeight);
  };
  // When new words show at the end while the owner is there, the ported use-stick-to-bottom's spring carries the window
  // down to them; reading up stops it. The window decides when to follow, as before: the kit only moves it. Opening the
  // chat, the owner's own message, a card and the button back to the latest move at once.
  const follow = useStickToBottom({ initial: "instant", resize: "smooth", followResize: false, targetScrollTop: (_target, { scrollElement }) => endTop(scrollElement) }), springing = useRef(false);
  useLayoutEffect(() => {
    if (!list.current) return;
    follow.scrollRef(scrollerOf(list.current)); follow.contentRef(list.current);
    return () => { follow.stopScroll(); follow.scrollRef(null); follow.contentRef(null); };
  }, []);
  const toEnd = () => {
    const scroller = list.current && scrollerOf(list.current);
    if (box) box.reading = undefined;
    springing.current = false; if (scroller) pin(scroller); atEnd.current = true; setAway(false); setUnseen(0);
  };
  const noteTop = () => {
    const scroller = list.current && scrollerOf(list.current);
    if (!scroller || !list.current) return;
    const edge = scrollerEdge(scroller), el = [...list.current.children].find((child) => child.getBoundingClientRect().bottom > edge + 1);
    topMessage.current = el ? { element: el, gap: el.getBoundingClientRect().top - edge } : null;
  };
  const readingPosition = () => {
    const top = topMessage.current, key = top?.element.getAttribute("data-thread-key");
    return top && key ? { key, gap: top.gap } : undefined;
  };
  // Brings the message being read back to its place. Where the page is too short for it the window stands at its end, and
  // the thread follows again. Only a place just restored waits, until the controls under the thread have their full size.
  // A kept copy has no composer yet, which can leave the page too short, so there the place waits for the full history.
  const restoring = useRef(false), settling = useRef(false);
  const settlePlace = (scroller: HTMLElement) => {
    settling.current = true;
    requestAnimationFrame(() => requestAnimationFrame(() => { settling.current = restoring.current = false; if (list.current && !atEnd.current) keepPlace(scroller); }));
  };
  const keepPlace = (scroller: HTMLElement) => {
    const top = topMessage.current;
    if (!top?.element.isConnected) return;
    const off = () => top.element.getBoundingClientRect().top - scrollerEdge(scroller) - top.gap;
    scroller.scrollTop += off();
    // The scroll event can arrive after the panel changes width again. Keep the same message through both reflows.
    lastTop.current = scroller.scrollTop; noteSize(scroller);
    if (off() > 1 && !restoring.current && atEndOf(scroller)) { atEnd.current = true; lastPad.current = padOf(); setAway(false); setUnseen(0); }
  };
  // Where the owner has scrolled, read from the scroller itself: a size change can be handled before the scroll event
  // that moved it, and must not take the old place for the owner's (lina#745).
  const moved = (scroller: HTMLElement) => {
    // A delayed restore event can arrive after reflow but before the new layout mounts.
    const changed = scroller.scrollTop !== lastTop.current;
    const pending = box?.reading && !seen.current.lines.length;
    if (pending && !changed) return;
    // A page grown too short for the place read moves the window up to its end by itself, which is not the owner reading up.
    const furthest = scroller.scrollHeight - scroller.clientHeight;
    if (!atEnd.current && furthest < lastTop.current && scroller.scrollTop + 1 >= furthest) { keepPlace(scroller); return; }
    if (!topMessage.current || changed) noteTop();
    // The offer of a new build makes room below the chat, which is no distance the owner scrolled from its end.
    const pad = padOf(), end = atEndOf(scroller, atEnd.current && lastPad.current !== null ? Math.max(0, pad - lastPad.current) : 0);
    lastPad.current = pad;
    if (pending && !(waiting.current && end)) { waiting.current = false; box.reading = end ? undefined : readingPosition(); }
    const up = !loweredByLayout(scroller) && (scroller.scrollTop < lastTop.current || (!end && scroller.scrollTop <= 0));
    const past = !end && scroller.scrollTop > endTop(scroller) && scroller.scrollTop > lastTop.current;
    lastTop.current = scroller.scrollTop; noteSize(scroller);
    if (up || past) { follow.stopScroll(); springing.current = false; }
    // Only a move reaches the end: an event for a place already set can find the end nearer in the middle of a reflow.
    if (end ? !changed : !up && !past && !pending) return;
    atEnd.current = end; setAway(!end && scroller.scrollTop < endTop(scroller)); if (end || past) setUnseen(0);
  };
  useLayoutEffect(() => {
    const scrolled = (event: Event) => {
      const scroller = list.current && scrollerOf(list.current);
      if (!scroller || (event.target === document ? document.scrollingElement : event.target) !== scroller) return;
      moved(scroller);
    };
    // A window that grows and shrinks again before the scroll event leaves a lowered place that looks like the owner's own.
    const resized = () => { if (waiting.current && list.current) pin(scrollerOf(list.current)); };
    document.addEventListener("scroll", scrolled, true);
    window.addEventListener("resize", resized);
    return () => {
      document.removeEventListener("scroll", scrolled, true);
      window.removeEventListener("resize", resized);
      if (box && seen.current.lines.length) box.reading = atEnd.current ? undefined : readingPosition();
    };
  }, []);
  const reconcile = () => {
    const scroller = list.current && scrollerOf(list.current);
    if (!scroller || !(seen.current.lines.length || waiting.current)) return;
    // Only a move up counts as the owner reading up: a move down is the layout's, and the anchor below brings it back.
    if (scroller.scrollTop < lastTop.current) moved(scroller);
    if (!atEnd.current) keepPlace(scroller);
    else if (!springing.current) pin(scroller);
  };
  useResize(() => {
    const scroller = list.current && scrollerOf(list.current);
    const chat = list.current?.closest(".agent-talk");
    return scroller ? [scroller, list.current, wide ? chat?.querySelector(".agent-talk-form") : chat, !wide ? list.current?.parentElement : null] : [];
  }, reconcile, [wide]);
  // A thread that shrinks lowers scrollTop by itself. If it grows again before the scroll event, that reads as the owner
  // scrolling up. When a DOM change in the chat shrinks it and a separate, later one grows it, the lowered place is noted
  // here in between, while it is still the end. Following the end stays with the size observer above (lina#2043).
  useLayoutEffect(() => {
    const chat = list.current?.closest(".agent-talk");
    if (!list.current || !chat) return;
    let waitingBar = wide ? null : chat.querySelector(".talk-waiting");
    const observer = new MutationObserver(() => {
      if (!wide) {
        const next = chat.querySelector(".talk-waiting");
        if (next !== waitingBar) { waitingBar = next; reconcile(); return; }
      }
      const scroller = list.current && scrollerOf(list.current);
      if (!scroller || !(seen.current.lines.length || waiting.current) || !atEnd.current) return;
      if (scroller.scrollTop < lastTop.current && atEndOf(scroller)) moved(scroller);
    });
    observer.observe(chat, { subtree: true, childList: true, characterData: true, attributes: true });
    return () => observer.disconnect();
  }, [wide]);
  // Lines already drawn when the window opens never play an arrival; only a line that arrives while it is open does.
  const opened = useRef<ReadonlySet<string> | null>(null);
  if (opened.current === null && lines.length) opened.current = new Set(lines.map((line) => line.key));
  const fresh = (line: ThreadLine) => line.arrived === true && opened.current !== null && !opened.current.has(line.key);
  const last = lines.at(-1);
  let lastMine: string | null = null;
  for (const line of lines) if (line.mine && line.state !== "kept") lastMine = line.key;
  useLayoutEffect(() => {
    const before = seen.current;
    if (!lines.length) return;
    const reading = !before.lines.length && !mark && !message ? box?.reading : undefined;
    const row = reading && list.current && [...list.current.children].find((el) => el.getAttribute("data-thread-key") === reading.key);
    if (reading && historyPending) return;
    // A reading place above what a copy keeps waits for the full history.
    waiting.current = !!reading && partial && !row;
    if (waiting.current) { if (list.current) pin(scrollerOf(list.current)); return; }
    seen.current = { lines, lastMine };
    if (reading && row) {
      const scroller = scrollerOf(row);
      scroller.scrollTop += row.getBoundingClientRect().top - scrollerEdge(scroller) - reading.gap;
      lastTop.current = scroller.scrollTop; noteSize(scroller);
      // A place is kept only while reading up. The page can still grow after this pass, so measuring the end here can
      // find it too near and send the window there.
      atEnd.current = false;
      setAway(true);
      // The page may be too short to reach the place yet: keep the place itself, and the next resize goes on to it. The
      // controls have their size once the next frame is drawn.
      topMessage.current = { element: row, gap: reading.gap };
      restoring.current = true;
    }
    else if (inPage && before.lines.length === 0 && lastMine === null) atEnd.current = false;
    else if (atEnd.current && smoothly() && last && fresh(last) && wordsCame(before.lines, lines)) {
      springing.current = true; setUnseen(0);
      void Promise.resolve(follow.scrollToBottom("smooth")).finally(() => { springing.current = false; });
    }
    else if (before.lines.length === 0 || (lastMine !== null && lastMine !== before.lastMine) || atEnd.current) toEnd();
    else {
      const arrived = arrivedAfter(before.lines, lines), scroller = scrollerOf(list.current!);
      if (arrived) setUnseen((c) => c + arrived);
      // The full history can put older lines above the copy's, which must not become the place read.
      // A move of the owner's that no scroll event has told yet is taken first, up or down.
      if (scroller.scrollTop !== lastTop.current) moved(scroller);
      if (!atEnd.current) keepPlace(scroller);
    }
    if (restoring.current && !partial && !settling.current) settlePlace(scrollerOf(list.current!));
    if (!atEnd.current && !restoring.current) noteTop();
    // A card that takes the typing bubble's place keeps its key and has no words: its ref is what changed (lina-app#474).
  }, [historyPending, partial, lines.length, last?.key, last?.text, last?.ref?.id, last?.draft, lastMine, mark, message]);
  // A redraw can change the sizes around the thread. The word of that comes with a later frame, on a busy machine seconds
  // later, so a window that stood at its end is put there at once. With the same sizes it is left alone: the owner may
  // have begun to scroll up, in steps too small to count as leaving the end. What grows below the thread, such as a goal's
  // report cards, does not count either: the latest answer stays in view (lina#2043). The room kept for the controls does.
  useLayoutEffect(() => {
    if (!list.current || !(seen.current.lines.length || waiting.current) || !atEnd.current) return;
    const scroller = scrollerOf(list.current), was = sized.current;
    if (was && was.thread === list.current.offsetHeight && was.view === scroller.clientHeight && lastPad.current === padOf()) return;
    if (scroller.scrollTop < lastTop.current) moved(scroller);
    if (atEnd.current && !springing.current) pin(scroller);
  });
  const marked = useRef<string | MessageTarget | undefined>(undefined), again = openedAgain(), lastAgain = useRef(again);
  // The card is drawn only once its item is read, which can land after the lines (lina#33): its arrival moves to it too.
  const markDrawn = mark !== undefined && itemOf(mark) !== undefined;
  useLayoutEffect(() => {
    const target = message ?? mark;
    if (!target || again !== lastAgain.current) marked.current = undefined;
    lastAgain.current = again;
    if (!target || marked.current === target || !list.current) return;
    const element = message ? list.current.querySelector<HTMLElement>("[data-search-hit]")
      : [...(list.current.closest(".agent-talk")?.querySelectorAll<HTMLElement>("[data-item]") ?? [])].find((each) => each.dataset.item === mark);
    if (!element) return;
    marked.current = target;
    const scroller = scrollerOf(list.current);
    follow.stopScroll();
    element.scrollIntoView?.({ block: "center" });
    lastTop.current = scroller.scrollTop; noteSize(scroller);
    atEnd.current = atEndOf(scroller); setAway(!atEnd.current && scroller.scrollTop < endTop(scroller)); noteTop();
    element.classList.remove("is-marked"); void element.offsetWidth; element.classList.add("is-marked");
  }, [mark, message, lines.length, markDrawn, again]);
  const jump = away ? <button type="button" class="talk-jump" data-testid="talk-jump" aria-label={W.toLatest(unseen)} onClick={toEnd}><TalkSvg d="M12 5v14M5 12l7 7 7-7" />{unseen ? <span class="talk-jump-count">{unseen}</span> : null}</button> : null;
  const replyButton = ({ id, text, state, agent: author }: ThreadLine) => onReply && id && text && (state === "kept" || state === "done") && (
    <button type="button" class="talk-reply-button" onClick={() => onReply({ id, text: plainLine(referencesAsSummaries(text)), agent: author ?? agent ?? undefined })}>
      {W.talkReply}
    </button>
  );
  // Whether the part being drawn stands under its agent's words: a card there belongs to them.
  let under = false;
  return (
    <>
      <ol class="talk" aria-label={W.talk} ref={list}>
        {parts.map((part) => {
          if (part.kind === "day" || part.kind === "group") under = part.kind === "group" && !part.mine;
          if (part.kind === "day") return <li key={part.key} data-thread-key={part.key} class="talk-day" data-testid="talk-day"><span>{part.label}</span></li>;
          if (part.kind === "card" && part.line.ref.kind === "item" && part.line.ref.id === docked) return null;
          if (part.kind !== "group") {
            const arrived = part.kind !== "asked" && fresh(part.line) ? " is-arrived" : "";
            const body = part.kind === "asked" ? <AskedCard asked={part.asked} /> : part.kind === "draft" ? <DraftReportCard title={part.draft.title} line={part.draft.line} agent={part.line.agent ?? agent ?? undefined} /> : part.line.ref.kind === "item" ? <ItemCard id={part.line.ref.id} attached={under} {...(quote ? { quote: quoteOf(quote, part.line.ref.id) } : {})} /> : part.line.ref.kind === "view" ? <ViewCard id={part.line.ref.id} title={part.line.ref.title} line={part.line.text} /> : part.line.ref.kind === "monitor" ? <MonitorCard agent={part.line.agent ?? agent ?? ""} id={part.line.ref.id} title={part.line.ref.title} line={part.line.text} /> : <ReportCard id={part.line.ref.id} action={part.line.text} />;
            return <li key={part.key} data-thread-key={part.line.id ?? part.key} class={`talk-card${arrived}`}>{part.line.label ? <KindLabel text={part.line.label} /> : null}{body}</li>;
          }
          return (
            <li key={part.key} data-thread-key={part.lines[0].id ?? part.key} class={`talk-group ${part.mine ? "is-mine" : "is-agent"}`} data-testid="talk-group">
              {!part.mine && <AgentMark id={part.agent ?? agent} />}
              <div class="talk-lines">
                {!part.mine && (
                  <div class="talk-by">
                    <span class="talk-name" data-testid="talk-name">{part.agent ? agentName(model, part.agent) : name}</span>
                    {part.at !== null && <time class="talk-time" data-testid="talk-time" dateTime={new Date(part.at * 1000).toISOString()}>{clock(part.at)}</time>}
                    {replyButton(part.lines[0])}
                  </div>
                )}
                {part.lines.map((line, index) => line.mine ? (
                  <div key={line.key} class="talk-turn is-mine" data-testid="talk-mine" data-search-hit={message && line.id === message.id ? "" : undefined} data-state={line.state === "sending" || line.state === "stopped" || line.state === "unsent" ? line.state : undefined} role={line.state === "unsent" ? "group" : undefined} aria-label={line.state === "unsent" ? W.talkUnsentTurn : undefined}>
                    {line.text ? <div class="talk-bubble">{line.text}</div> : null}
                    {line.attached?.length ? <SentAttachments agent={agent} shown={line.attached} /> : null}
                    {line.state === "unsent" && <div class="talk-unsent" data-testid="talk-unsent"><span class="sub">{W.talkUnsent}</span><button type="button" class="text-button" data-testid="talk-resend" disabled={!!line.toGoal && (!agent || line.ref?.kind !== "item" || goalStatus(store, agent, line.ref.id) !== "open")} onClick={() => onResend?.(line.key)}>{W.talkResend}</button></div>}
                    {line.state === "stopped" && <span class="sub" data-testid="talk-stopped-turn">{STATE_WORD.stopped}</span>}
                    {line.ref?.kind === "item" ? <GoalPointer id={line.ref.id} /> : null}
                    {line.toGoal && line.outcome?.delivery && <GoalDelivery outcome={line.outcome} />}
                  </div>
                ) : (
                  <div key={line.key} class={`talk-turn is-agent${fresh(line) ? " is-arrived" : ""}`} data-testid="talk-reply" data-message={line.id} data-search-hit={message && line.id === message.id ? "" : undefined} aria-busy={line.state === "streaming" ? "true" : undefined}>
                    {line.label ? <KindLabel text={line.label} /> : null}
                    <AgentLine text={line.text} streaming={line.state === "streaming"} steps={line.steps} />
                    {index > 0 && replyButton(line)}
                  </div>
                ))}
                {after && part.lines.some((line) => line.key === after.key) ? after.line : null}
              </div>
            </li>
          );
        })}
      </ol>
      {jump && jumpSlot.current ? createPortal(jump, jumpSlot.current) : null}
    </>
  );
}

// The same lines as before, only the last one has more words that arrived while the window was open: a reply's words
// showing at the end. What the window draws as it opens is not one of them.
const wordsCame = (before: readonly ThreadLine[], lines: readonly ThreadLine[]) =>
  before.length === lines.length && before.at(-1)?.key === lines.at(-1)?.key && !lines.at(-1)?.mine &&
  (lines.at(-1)?.text.length ?? 0) > (before.at(-1)?.text.length ?? 0);
// The spring needs animation frames and a real layout; jsdom has neither, and there the window pins at once.
const smoothly = () => typeof ResizeObserver === "function" && typeof matchMedia === "function" && !matchMedia("(prefers-reduced-motion: reduce)").matches;

function arrivedAfter(before: readonly ThreadLine[], lines: readonly ThreadLine[]): number {
  const same: ((line: ThreadLine, old: ThreadLine) => boolean)[] = [(a, b) => a.key === b.key, (a, b) => b.id !== undefined && a.id === b.id, (a, b) => a.mine === b.mine && a.text === b.text];
  for (let back = before.length - 1; back >= 0; back -= 1) {
    for (const match of same) for (let at = lines.length - 1; at >= 0; at -= 1) if (match(lines[at], before[back])) return lines.length - 1 - at;
  }
  return 0;
}

const ownText = (content: string) => content.replace(/^\[LINA app\][^\n]*\n*/, "");
/** What a user entry says: the forwarded text with its source, else the words the owner typed (`text`, which holds nothing the core added), else the content without its first line. Never the quoted block the model reads. */
export const userText = (m: AgentTalkHistory["messages"][number]) => m.forwarded ? m.forwarded.map((f) => `${W.forwardedFrom(f.from)}\n${f.text}`).join("\n\n") : (m.text ?? ownText(m.content));
const firstLine = (text: string) => text.split("\n").map((line) => line.trim()).find(Boolean) ?? "";
const lastLineWatchers = new Set<() => void>(), tellRows = () => { for (const w of lastLineWatchers) w(); };
function useLastLineRedraw(): void {
  const [, redraw] = useState(0), bump = () => redraw((c) => c + 1);
  useEffect(() => { lastLineWatchers.add(bump); return () => void lastLineWatchers.delete(bump); }, []);
}
function keepHistoryGoing(source: Source, agent: string, flight: HistoryFlight) {
  const going = flight.streaming ? "streaming" : flight.queued ? "queued" : false;
  const box = outbox(source, agent);
  if (box.historyGoing !== going) { box.historyGoing = going; tellRows(); }
}
function keepLastLine(source: Source, agent: string, line: string | undefined, fromWindow = false) {
  const box = outbox(source, agent);
  if (!fromWindow) {
    box.revision += 1;
    if (box.window) { box.heldLine = line; box.hasHeld = true; return; }
    box.hasHeld = false;
  }
  box.lastLine = line; tellRows();
}
export function clearPreviews(source: Source, agent?: string) {
  for (const [id, box] of outboxes.get(source) ?? []) {
    if (agent !== undefined && id !== agent) continue;
    box.revision += 1;
    box.hasHeld = false;
    box.heldLine = box.lastLine = undefined;
  }
  tellRows();
}
function releaseHeld(source: Source, agent: string) {
  const box = outbox(source, agent);
  if (box.hasHeld) { box.hasHeld = false; box.lastLine = box.heldLine; }
  tellRows();
}
function lastLineOf(history: AgentTalkHistory, brokenOff: readonly string[] = []): string {
  for (let at = history.messages.length - 1; at >= 0; at -= 1) {
    const m = history.messages[at];
    if ((m.ref && !m.content.trim()) || m.role === "approval") continue;
    if (m.role !== "user") return plainLine(referencesAsSummaries(m.content));
    if (brokenOff.includes(userText(m))) return firstLine(userText(m));
  }
  return "";
}

const previewQueues = new WeakMap<Source, { reading: number; waiting: (() => void)[] }>();
function queuePreviewRead(source: Source, read: () => Promise<unknown>): () => void {
  let reads = previewQueues.get(source);
  if (!reads) previewQueues.set(source, (reads = { reading: 0, waiting: [] }));
  const run = () => { reads!.reading += 1; void read().finally(() => { reads!.reading -= 1; reads!.waiting.shift()?.(); }); };
  if (reads.reading < PREVIEW_READS) { run(); return () => undefined; }
  reads.waiting.push(run);
  return () => { const at = reads!.waiting.indexOf(run); if (at >= 0) reads!.waiting.splice(at, 1); };
}

const boxGoing = (box: Outbox, ignoreOpenWindow = false) =>
  !(ignoreOpenWindow && box.window) && (box.turns.some((t) => t.state === "sending" || t.state === "streaming" || t.state === "queued") || (!outboxOwns(box.turns) && !!box.historyGoing));

export function TalkPreview({ agent, unseen = false }: { agent: string; unseen?: boolean }) {
  const { store } = useApp(), changes = store.talkChanges(agent);
  useLastLineRedraw();
  useEffect(() => {
    let live = true;
    const drop = queuePreviewRead(store.source, () => {
      const revision = outbox(store.source, agent).revision;
      return store.readTalk(`agent:${agent}`).then((result) => {
        if (!live || result.kind !== "data" || outbox(store.source, agent).revision !== revision) return;
        const brokenOff = outbox(store.source, agent).turns.filter((t) => t.state === "failed").map((t) => t.message);
        const flight = historyFlight(result.data);
        keepHistoryGoing(store.source, agent, flight);
        keepLastLine(store.source, agent, lastLineOf(result.data, brokenOff));
      });
    });
    return () => { live = false; drop(); };
  }, [agent, store, changes]);
  const box = outbox(store.source, agent), text = boxGoing(box, true) ? doingWord(box.turns) : box.lastLine;
  if (!text && !unseen) return null;
  return <span class="talk-preview-line">{text && <span class="sub talk-preview" data-testid="talk-preview" title={text}>{text}</span>}{unseen && <span class="talk-unseen" data-testid="talk-unseen" aria-hidden="true" />}</span>;
}

/** A sent or queued message alone is not evidence that the agent is answering. */
export function useReplyWord(agent: string) {
  const box = outbox(useApp().store.source, agent);
  useLastLineRedraw();
  const replying = box.turns.some((t) => t.state === "streaming") || (!outboxOwns(box.turns) && box.historyGoing === "streaming");
  return replying ? doingWord(box.turns) : null;
}

/** The step of the turn that is going, null when none is, undefined while no history has said. */
export function useTurnWord(agent: string): string | null | undefined {
  const { store } = useApp(), box = outbox(store.source, agent);
  useLastLineRedraw();
  return boxGoing(box) ? doingWord(box.turns) : box.historyGoing === null ? undefined : null;
}

interface HistoryFlight { readonly streaming: boolean; readonly opening?: string; readonly queued: boolean; readonly waiting?: string; readonly failure?: string; }
const NO_FLIGHT: HistoryFlight = { streaming: false, queued: false };
// A message nobody answered holds no turn of this page: what the core runs for it shows from the history.
const outboxOwns = (turns: readonly { state: string; bubbles: readonly unknown[] }[]) => turns.some((t) => (t.state !== "done" && t.state !== "unsent") || t.bubbles.length > 0);
function historyFlight(history: AgentTalkHistory): HistoryFlight {
  // Later user messages in this turn are steers and share its running state.
  const first = history.messages.find((m) => m.role === "user" && m.state === "running");
  const last = history.messages.at(-1);
  const failure = last?.role === "user" && last.state === "failed" && last.cause ? failedLine({ cause: last.cause, resets_at: last.resets_at }) : undefined;
  return { streaming: !!first, opening: first?.id, waiting: history.awaiting_reset, failure, queued: history.messages.some((m) => m.role === "user" && m.state === "queued") };
}

/** `skipped` older messages left out of a stored copy keep their numbers, so a line has one key in the copy and in the full history. */
export function keptLines(history: AgentTalkHistory, skipped = 0): ThreadLine[] {
  const lines = history.messages.map((m, index): ThreadLine => {
    const id = typeof m.id === "string" ? { id: m.id } : {};
    if (m.answers) return { key: `h${index + skipped}`, mine: true, text: "", at: m.timestamp, state: "kept", ...id, ref: { kind: "item", id: m.answers } };
    const words = m.role === "approval" ? m.words?.text ?? (m.target || W.approvalAsked) : m.content;
    const asked: Asked | null = m.question && (m.role === "clarify" || m.role === "approval") ? { approval: m.role === "approval", question: words, content: m.content, state: m.question.state, answer: m.question.answer, answeredAt: m.question.answered_at } : null;
    const steps = m.role === "assistant" && m.tools?.length ? { steps: m.tools.map(keptStep) } : {};
    const label = m.role !== "user" && m.kind_label ? { label: m.kind_label } : {};
    const shown = m.role === "user" ? shownOfHistory(m) : [], attached = shown.length ? { attached: shown } : {};
    // A message to a goal keeps one key from send to history: its row holds the goal's button, and a redraw drops a press.
    return { key: m.to_goal && m.id ? m.id : `h${index + skipped}`, mine: m.role === "user", text: m.role === "user" ? userText(m) : words, at: m.timestamp, state: m.role === "user" && m.state === "interrupted" ? "stopped" : "kept", ...id, ...(m.ref ? { ref: m.ref } : {}), ...(m.to_goal ? { toGoal: true as const, outcome: m.outcome } : {}), ...(asked ? { asked } : {}), ...steps, ...label, ...attached };
  });
  const carded = new Set(lines.flatMap((line, i) => (!history.messages[i].answers && drawnAsCard(line) && line.ref.kind === "item" ? [line.ref.id] : [])));
  const kept = lines.map((line, i) => {
    if (!history.messages[i].answers || !line.ref || !carded.has(line.ref.id)) return line;
    const { ref: _shown, ...answer } = line;
    return answer;
  });
  return withRunningReply(withTurnSteps(kept), history);
}

/** Draws each turn's steps and kind labels as `turnSteps` reads them. A turn's replies lie between two messages of the person. */
function withTurnSteps(lines: readonly ThreadLine[]): ThreadLine[] {
  const out = [...lines];
  for (let from = 0; from < out.length;) {
    let to = from + 1;
    while (to < out.length && (!out[to].mine || out[to].toGoal)) to += 1;
    const turn = out.slice(from, to), { shown, idle } = turnSteps(turn.map((line) => line.steps ?? []));
    turn.forEach((line, index) => { out[from + index] = seenLine(line, shown[index], idle); });
    from = to;
  }
  return out;
}

function seenLine({ steps: _steps, label, ...line }: ThreadLine, shown: readonly StepView[], idle: boolean): ThreadLine {
  // A goal's card and an approval's are commitments of their own and keep their label.
  return { ...line, ...(shown.length ? { steps: shown } : {}), ...(label && !(idle && !line.ref && !line.asked) ? { label } : {}) };
}

function insertAtRunning(lines: ThreadLine[], history: AgentTalkHistory, extra: readonly ThreadLine[]): ThreadLine[] {
  let at = lines.length;
  for (let i = history.messages.length - 1; i >= 0; i -= 1) {
    if (history.messages[i].role === "user" && history.messages[i].state === "running") {
      at = i + 1;
      while (at < lines.length && !lines[at].mine) at += 1;
      break;
    }
  }
  return [...lines.slice(0, at), ...extra, ...lines.slice(at)];
}

function withRunningReply(lines: ThreadLine[], history: AgentTalkHistory): ThreadLine[] {
  const seen = new Set(lines.flatMap((l) => (l.id === undefined ? [] : [l.id]))), pending = (history.reply ?? []).filter((item) => item.content !== "" && !seen.has(item.id));
  if (!pending.length && !historyFlight(history).streaming) return lines;
  return insertAtRunning(lines, history, pending.length ? pending.map((i) => ({ key: `r-${i.id}`, mine: false, text: i.content, at: null, state: "streaming", id: i.id })) : [{ key: RUNNING_KEY, mine: false, text: "", at: null, state: "streaming" }]);
}

function withKeptDraft(lines: ThreadLine[], history: AgentTalkHistory, agent: string): ThreadLine[] {
  const kept = keptDraft(agent);
  if (!kept) return lines;
  if (!historyFlight(history).streaming || lines.some((l) => !l.mine && l.ref?.kind === "report" && l.at !== null && l.at >= kept.at)) { keepDraft(agent, null); return lines; }
  const { at: _since, ...draft } = kept;
  return insertAtRunning(lines, history, [{ key: `d-${draft.call}`, mine: false, text: "", at: null, state: "streaming", draft }]);
}

const drawsOwnDraft = (turns: readonly Sent[]) => turns.some((t) => t.state === "streaming" || t.bubbles.some((b) => b.draft));

export interface Sent {
  readonly replyTo?: ReplyTo;
  readonly question?: string;
  readonly key: string; readonly message: string; readonly attached?: Attached; error?: string; bubbles: readonly TalkBubble[];
  state: "sending" | "unsent" | "streaming" | "queued" | "done" | "failed" | "stopped";
  /** The id the history gives this message. It is known before the send: the history can hold the message before the send is answered. */
  id: string | null;
  readonly after: string | null; readonly prior: string | null; readonly base: number | null; from: number | null; readonly quote?: Quoted; readonly overPrior?: true;
  readonly at: number; replyAt: number; told: boolean; replyTaken?: boolean; routed?: boolean;
  tools?: readonly { readonly call: string; readonly step: string; readonly tool: string }[]; restored?: boolean;
  /** The body this message posts, with the id made once for it. A send again posts it unchanged; only a refused id is replaced. */
  request?: TalkRequest;
}
interface Refusal { readonly replyTo?: ReplyTo; readonly question?: string; readonly line: string; readonly message: string; readonly attached: Attached; readonly quote: Quoted | null; readonly overPrior?: true; readonly goal?: TalkTarget; }
interface TalkWindow { closed(question: string): void; redraw(): void; failed(line?: string): void; reread(): void; refused(refusal: Refusal): void; }
interface Outbox extends ReadingPosition { readingPictures: number; draft: Draft; readonly turns: Sent[]; window: TalkWindow | null; known: number | null; last: string | null; started: number; applied: number; refusal: Refusal | null; lastLine?: string; heldLine?: string; hasHeld: boolean; historyGoing: "streaming" | "queued" | false | null; revision: number; goalSends: GoalSend[]; }
const outboxes = new WeakMap<Source, Map<string, Outbox>>(), replyFor = new WeakMap<Sent, Sent>(), liveOwner = new WeakMap<Sent, Sent>(), handedOff = new WeakSet<Sent>();
let sentKeys = 0;

/** Unsent words, what they were addressed to and what this window kept of them belong to the person who is signed in (lina#832). */
export function clearTalkDrafts(store: Store) {
  outboxes.delete(store.source);
  clearTalkTargets(store);
  dropKeptWords();
}
function dropKeptWords() {
  const session = storageOf("session");
  for (const key of Object.keys(session ?? {})) if (key.startsWith(STEERS_KEY) || key.startsWith(REPORT_DRAFT_KEY)) session?.removeItem?.(key);
}
/** Words this window kept under another sign-in are dropped before anything draws them. */
export function claimKeptWords() {
  const session = storageOf("session"), signIn = readStorage(SIGN_IN_KEY);
  if (readStorage(SIGN_IN_KEY, session) === signIn) return;
  dropKeptWords();
  writeStorage(SIGN_IN_KEY, signIn, session);
}

interface KeptSteer { readonly id: string; readonly message: string; readonly at: number; }
type KeptDraft = DraftReport & { readonly at: number };
const STEERS_KEY = "lina-app:steers:", REPORT_DRAFT_KEY = "lina-app:report-draft:";
const keptSteers = (agent: string) => readJson<KeptSteer[]>("session", STEERS_KEY + agent, []);
const keepSteers = (agent: string, steers: readonly KeptSteer[]) => writeJson("session", STEERS_KEY + agent, steers.length ? steers : null);
const draftKey = (agent: string) => REPORT_DRAFT_KEY + agent, keptDraft = (agent: string) => readJson<KeptDraft | null>("session", draftKey(agent), null), keepDraft = (agent: string, draft: KeptDraft | null) => writeJson("session", draftKey(agent), draft);

/** A stream can outlast its sign-in: once that one's drafts are cleared or its token is replaced, no frame may keep words here. */
const keepsWords = (source: Source, agent: string, box: Outbox) => outboxes.get(source)?.get(agent) === box && (!(source instanceof HttpSource) || source.current);

function keepDraftFrame(source: Source, agent: string, box: Outbox, event: AgentTalkEvent) {
  if (!keepsWords(source, agent, box)) return;
  const kept = keptDraft(agent);
  if (event.event === "report.card") { const { call_id: call, title, line, ts } = event.data; keepDraft(agent, { call, title, line, at: kept?.call === call ? kept.at : ts }); }
  else if (kept && (event.event === "message.started" || event.event === "tool.failed") && "call_id" in event.data && event.data.call_id === kept.call) keepDraft(agent, null);
}
function dropDrafts(agent: string, turns: readonly (Sent | undefined)[]) {
  const kept = keptDraft(agent);
  for (const turn of turns) if (turn) { if (kept && turn.bubbles.some((b) => b.draft?.call === kept.call)) keepDraft(agent, null); turn.bubbles = turn.bubbles.filter((b) => !b.draft); }
}

function outbox(source: Source, agent: string): Outbox {
  let agents = outboxes.get(source);
  if (!agents) outboxes.set(source, (agents = new Map()));
  let box = agents.get(agent);
  if (!box) {
    const turns = keptSteers(agent).map((s): Sent => ({ key: `t${++sentKeys}`, message: s.message, bubbles: [], state: "done", id: s.id, after: null, prior: null, base: null, from: null, at: s.at, replyAt: s.at, told: true, restored: true }));
    agents.set(agent, (box = { readingPictures: 0, draft: EMPTY_DRAFT, turns, window: null, known: null, last: null, started: 0, applied: 0, refusal: null, hasHeld: false, historyGoing: null, revision: 0, goalSends: [] }));
  }
  return box;
}

function bubbleLine(turn: Sent, bubble: TalkBubble, index: number): ThreadLine {
  const pace = turn.state === "stopped" || turn.state === "failed" ? {} : { pace: { key: `${turn.key}:${bubble.draft?.call ?? bubble.call ?? bubble.id ?? index}`, ready: !bubble.open || bubble.draft !== undefined || index < turn.bubbles.length - 1 } };
  return { key: turn.bubbles.length === 1 ? turn.key : `${turn.key}-${bubble.id ?? index}`, id: bubble.id ?? undefined, mine: false, text: bubble.text, at: turn.replyAt, state: shownState(bubble.open, turn.state), ...(bubble.ref ? { ref: bubble.ref } : {}), ...(bubble.draft ? { draft: bubble.draft } : {}), ...(bubble.steps?.length ? { steps: bubble.steps } : {}), ...(bubble.label ? { label: bubble.label } : {}), ...pace };
}
const mineKey = (turn: Sent) => `${turn.key}-mine`;
function sentLines(turn: Sent): ThreadLine[] {
  const shown = turn.attached ? shownOfSent(turn.attached) : [];
  const mine: ThreadLine = { key: mineKey(turn), id: turn.id ?? undefined, mine: true, text: turn.message, at: turn.at, state: turn.state === "sending" || turn.state === "unsent" || turn.state === "stopped" ? turn.state : "done", ...(shown.length ? { attached: shown } : {}) };
  if (turn.state === "sending") return [mine];
  const { shown: steps, idle } = turnSteps(turn.bubbles.map((b) => b.steps ?? []));
  return [mine, ...turn.bubbles.map((b, i) => seenLine(bubbleLine(turn, b, i), steps[i], idle))];
}

// The person's message to a goal (lina#793) is stored by its time, so it can fall between a chat message and that
// message's reply. It is no turn of the chat: it never ends a reply or stands for a chat message.
const toGoal = (line: ThreadLine) => line.toGoal === true;

function assistantRun(kept: readonly ThreadLine[], from: number, used: ReadonlySet<number>, opened: ReadonlySet<string>): number[] {
  const indexes: number[] = [];
  for (let i = from; i < kept.length; i += 1) {
    const line = kept[i];
    if (toGoal(line)) continue;
    if (line.mine || used.has(i)) break;
    if (!line.ref || (line.id !== undefined && opened.has(line.id))) indexes.push(i);
  }
  return indexes;
}

const openedIds = (turn: Sent) => new Set(turn.bubbles.flatMap((b) => (b.id ? [b.id] : [])));
function holdOf(kept: readonly ThreadLine[], read: number, turn: Sent, used: ReadonlySet<number>, live: boolean): readonly number[] | null {
  if (turn.id !== null && kept.some((l) => l.id !== undefined)) {
    const own = kept.findIndex((l, i) => l.id === turn.id && !used.has(i));
    // Until its send is answered this window has no reply to it, so the history's stays, unless it is a live turn's here.
    return own < 0 ? null : turn.state === "sending" && !live ? [own] : [own, ...assistantRun(kept, own + 1, used, openedIds(turn))];
  }
  if (turn.from === null || read < turn.from) return null;
  for (let own = kept.length - 1; own >= (turn.base ?? 0); own -= 1) {
    const line = kept[own], answer = kept[own + 1];
    if (!used.has(own) && line.mine && !toGoal(line) && line.text === turn.message && !(answer && !answer.mine && used.has(own + 1))) return [own, ...assistantRun(kept, own + 1, used, openedIds(turn))];
  }
  return null;
}

const unsure = (kept: readonly ThreadLine[], read: number, turn: Sent) => turn.base === null && turn.from !== null && read < turn.from && kept.some((l) => l.mine && !toGoal(l) && l.text === turn.message);
function placeOf(kept: readonly ThreadLine[], turn: Sent, held: readonly number[] | undefined): number | null {
  if (held) return turn.id !== null ? held[0] : null;
  if ((turn.state !== "failed" && turn.state !== "unsent" && !turn.routed) || turn.base === null) return null;
  const anchor = turn.after === null ? (turn.base === 0 ? 0 : null) : kept.findIndex((l) => l.id === turn.after) + 1 || null, prior = turn.prior === null ? -1 : kept.findIndex((l) => l.id === turn.prior);
  if (prior < 0) return anchor;
  let end = prior + 1;
  while (end < kept.length && (!kept[end].mine || toGoal(kept[end]))) end += 1;
  return Math.max(anchor ?? 0, end);
}

export function withTurns(kept: readonly ThreadLine[], read: number, turns: readonly Sent[], pacing: (turn: Sent) => boolean = () => false): { readonly lines: ThreadLine[]; readonly confirmed: Sent[] } {
  const used = new Set<number>(), left = new Set<number>(), confirmed: Sent[] = [], holds = new Map<Sent, readonly number[]>();
  const live = turns.some((t) => t.state === "streaming");
  for (let at = turns.length - 1; at >= 0; at -= 1) {
    const turn = turns[at], held = holdOf(kept, read, turn, used, live);
    if (!held) continue;
    for (const index of held) used.add(index);
    const assistants = held.slice(1).filter((i) => !kept[i].asked && kept[i].key !== RUNNING_KEY).length;
    for (const index of held) if (kept[index].key === RUNNING_KEY) left.add(index);
    const settled = turn.state !== "sending" && turn.state !== "streaming" && turn.state !== "queued" && turn.state !== "stopped";
    // A message nobody answered that the history holds did reach the core: the history's entry is the message, with the reply it has.
    if (turn.state === "unsent" || (settled && assistants >= turn.bubbles.length && (assistants > 0 || turn.replyTaken === true) && !pacing(turn))) confirmed.push(turn);
    else { for (const index of held) left.add(index); holds.set(turn, held); }
  }
  const ids = kept.some((l) => l.id !== undefined), drawn: { turn: Sent; at: number }[] = [];
  let floor = 0;
  for (const turn of turns) {
    if (confirmed.includes(turn)) continue;
    const held = holds.get(turn), own = (ids ? placeOf(kept, turn, held) : null) ?? kept.length, at = held ? own : Math.max(own, floor);
    drawn.push({ turn, at });
    floor = Math.max(floor, held ? held[held.length - 1] + 1 : at);
  }
  const sentAt = (index: number) => drawn.filter((e) => e.at === index).flatMap((e) => sentLines(e.turn));
  return { lines: [...kept.flatMap((line, index) => [...sentAt(index), ...(left.has(index) ? [] : [line])]), ...sentAt(kept.length)], confirmed };
}

const arrivalsOf = (lines: readonly ThreadLine[]): Arrival[] => lines.flatMap((l): Arrival[] => (l.pace ? [{ key: l.pace.key, ready: l.pace.ready, size: l.text.length }] : []));
function pacedLines(lines: readonly ThreadLine[], queue: readonly Arrival[], shown: ReadonlySet<string>, atOpen: ReadonlySet<string>): ThreadLine[] {
  let typing = false;
  const drawn = lines.flatMap((line): ThreadLine[] => {
    if (line.pace === undefined) return [line];
    if (shown.has(line.pace.key)) return [{ ...line, state: line.state === "streaming" ? "done" : line.state, ...(atOpen.has(line.pace.key) ? {} : { arrived: true }) }];
    if (typing) return [];
    typing = true;
    // Words wait for their turn to show; the steps before them are what the agent is doing now and show at once.
    return [{ key: line.key, mine: false, text: "", at: line.at, state: "streaming", ...(line.steps ? { steps: line.steps } : {}) }];
  });
  return typing || queue.every((a) => shown.has(a.key)) ? drawn : [...drawn, { key: "pace-typing", mine: false, text: "", at: lines.at(-1)?.at ?? null, state: "streaming" }];
}
function doingWord(turns: readonly Sent[]): string {
  const running = turns.flatMap((t) => t.tools ?? []).at(-1);
  return running === undefined ? W.replying : doingStep(running.step, running.tool);
}
function settle(box: Outbox, turn: Sent) { if (box.window) { turn.told = true; if (turn.state === "failed") box.window.failed(turn.error); } box.window?.redraw(); }
const closeBubbles = (bubbles: readonly TalkBubble[]) => bubbles.map((b) => (b.open ? { ...b, open: false } : b));
function stopTurn(target: Sent, state: Sent["state"]) { target.state = state; target.bubbles = closeBubbles(target.bubbles); }
function openReply(target: Sent, force = false) { if (target.bubbles.length === 0) target.bubbles = [OPEN_BUBBLE]; if (target.state !== "stopped" && (force || target.state !== "done")) target.state = "streaming"; }

function applyStreamEvent(
  source: Source, agent: string, box: Outbox, turn: Sent, message: string, event: AgentTalkEvent,
  state: { failed: boolean; cancelled: boolean; delivery: TalkDelivery | undefined },
): void {
  switch (event.event) {
    case "talk.started":
      turn.id = event.data.message_id ?? turn.id; state.delivery = deliveryOf(event);
      if (state.delivery === "duplicate" || state.delivery === "routed") {
        // Duplicate: the first attempt had arrived and nothing was posted again.
        // Routed: unified intake placed the message outside this chat session; no assistant bubble is expected here.
        turn.state = "done"; turn.bubbles = []; turn.replyTaken = true;
        if (state.delivery === "routed") turn.routed = true;
        box.window?.redraw(); box.window?.reread(); break;
      }
      if (state.delivery === "steered" && turn.id !== null && keepsWords(source, agent, box)) keepSteers(agent, [...keptSteers(agent), { id: turn.id, message, at: turn.at }]);
      if (state.delivery === "steered" || state.delivery === "queued") { turn.state = state.delivery === "steered" ? "done" : "queued"; turn.bubbles = []; } else openReply(turn);
      box.window?.redraw(); break;
    case "run.started":
      if (state.delivery === "queued" || state.delivery === "steered") openReply(turn, true);
      box.window?.redraw(); break;
    case "done":
      if (state.delivery === "steered" && turn.state !== "streaming" && !turn.bubbles.some((b) => b.text)) {
        const running = box.turns.find((other) => other !== turn && other.state === "streaming");
        if (running) replyFor.set(running, turn);
      }
      break;
    case "report.card": case "message.started": case "assistant.delta": case "assistant.completed": {
      keepDraftFrame(source, agent, box, event);
      const next = replyFor.get(turn), live = liveOwner.get(turn);
      if ((live || next) && event.event === "message.started") {
        if (!handedOff.has(turn)) { handedOff.add(turn); turn.bubbles = turn.bubbles.filter((b) => b.text !== ""); if (next) liveOwner.set(turn, next); }
        else if (next && live && next !== live) { if (live.state === "streaming") stopTurn(live, "done"); liveOwner.set(turn, next); }
      }
      const owner = live || next ? liveOwner.get(turn) : undefined, target = owner ?? turn;
      openReply(target, owner !== undefined);
      target.bubbles = applyAssistantFrame(target.bubbles, event); target.replyAt = Date.now() / 1000;
      if (event.event === "assistant.completed" && replySettled(target.bubbles)) {
        target.state = "done"; settle(box, target);
        keepLastLine(source, agent, plainLine(referencesAsSummaries(target.bubbles.at(-1)?.text ?? "")));
      } else box.window?.redraw();
      break;
    }
    case "tool.started": case "tool.completed": case "tool.failed": {
      const fed = liveOwner.get(turn) ?? turn;
      if (event.event === "tool.failed") { keepDraftFrame(source, agent, box, event); for (const each of new Set([turn, fed])) each.bubbles = applyAssistantFrame(each.bubbles, event); }
      if (event.event === "tool.started" && fed.state === "streaming") {
        const closed = fed.bubbles.map((b) => (b.text && b.id !== null ? { ...b, open: false } : b));
        fed.bubbles = closed.some((b) => b.open) ? closed : [...closed, OPEN_BUBBLE];
      }
      if ("step" in event.data) fed.bubbles = withStep(fed.bubbles, event);
      if ("step" in event.data && event.data.tool_name !== NOTE_TOOL) {
        const call = event.data.call_id, others = (turn.tools ?? []).filter((t) => t.call !== call);
        turn.tools = event.event === "tool.started" ? [...others, { call, step: event.data.step, tool: event.data.tool_name }] : others;
        tellRows();
      }
      box.window?.redraw(); break;
    }
    case "error": case "run.failed": case "run.cancelled":
      if (event.event === "run.cancelled") state.cancelled = true;
      else { state.failed = true; if (event.event === "error") turn.error = failedLine(event.data); }
      dropDrafts(agent, [turn, liveOwner.get(turn)]); break;
  }
}

function finalizeTurn(source: Source, agent: string, box: Outbox, turn: Sent, message: string, failed: boolean, cancelled: boolean) {
  turn.tools = [];
  const owner = liveOwner.get(turn);
  for (const fed of [turn, owner]) if (fed) fed.bubbles = fed.bubbles.filter((b) => !b.draft);
  if (turn.bubbles.length > 0 || handedOff.has(turn)) keepHistoryGoing(source, agent, NO_FLIGHT);
  if (cancelled) {
    stopTurn(turn, "stopped"); if (owner?.state === "streaming") stopTurn(owner, "done");
    turn.told = true; keepLastLine(source, agent, firstLine(message));
  } else if (handedOff.has(turn)) {
    turn.replyTaken = true; turn.bubbles = turn.bubbles.filter((b) => b.text !== "");
    if (turn.state === "streaming" || turn.state === "sending") turn.state = "done";
    if (owner && (failed || owner.state === "streaming")) {
      const done = !failed && bubblesDone(owner.bubbles);
      if (!done) owner.error = turn.error ?? owner.error;
      stopTurn(owner, done ? "done" : "failed"); settle(box, owner);
    }
  } else if (turn.state === "streaming" || turn.state === "sending") {
    if (!failed && bubblesDone(turn.bubbles)) turn.state = "done";
    else { turn.state = "failed"; keepLastLine(source, agent, firstLine(message)); }
    settle(box, turn);
  } else if (failed) box.window?.failed(turn.error);
  for (const fed of [turn, owner]) if (fed) fed.bubbles = closeBubbles(fed.bubbles);
  box.window?.redraw();
}

/** Posts a message and follows its stream. A request that gets no answer, or a stream that ends before any frame, leaves the message in the thread, not sent. */
async function deliver(store: Store, agent: string, box: Outbox, turn: Sent, request: TalkRequest): Promise<void> {
  const { source } = store, { question } = turn;
  const held = box.hasHeld ? box.heldLine : box.lastLine, message = turn.message;
  if (message) keepLastLine(source, agent, firstLine(message));
  const rowAt = box.revision;
  const post = (body: TalkRequest) => question ? source.talk(question, body) : source.agentTalk(agent, body);
  let result = await post(request);
  if (!result.ok && result.code === "id_in_use") {
    const id = newMessageId();
    turn.id = sentMessageId(agent, id);
    result = await post((turn.request = { ...request, id }));
  }
  if (!result.ok) {
    if (result.status === 0) { turn.state = "unsent"; box.window?.redraw(); box.window?.reread(); return; }
    box.turns.splice(box.turns.indexOf(turn), 1);
    if (box.revision === rowAt) keepLastLine(source, agent, held);
    if (question && result.code === "not_open") {
      // The question is closed, so its words wait for a new choice: in an empty field, or on their own line beside a newer draft.
      const { draft } = box;
      if (draft.text || hasAttached(draft.attached) || draft.prior || draft.replyTo || box.readingPictures || talkTarget(store, agent)) { turn.state = "unsent"; box.turns.push(turn); }
      else box.draft = { ...EMPTY_DRAFT, text: message, attached: turn.attached ?? NO_ATTACHED, needsTarget: true };
      box.window?.closed(question); box.window?.redraw(); box.window?.reread();
      store.ensure([["item", question]]);
      await store.invalidate([["items"], ["item", question]]);
      return;
    }
    const refusal = talkError(result), attached = turn.attached ?? NO_ATTACHED, quote = turn.quote ? { ...turn.quote, gone: result.code === "source_unavailable" } : null;
    const refused: Refusal = { question, replyTo: turn.replyTo, line: refusal, message, attached, quote, ...(turn.overPrior ? { overPrior: true } : {}) };
    if (box.window) box.window.refused(refused); else box.refusal = refused;
    box.window?.redraw(); return;
  }
  turn.from = box.started + 1;
  if (!box.turns.some((other) => other !== turn && (other.state === "streaming" || other.state === "queued"))) openReply(turn, true);
  tellRows();
  box.window?.reread();
  const state = { failed: false, cancelled: false, delivery: undefined as TalkDelivery | undefined };
  let heard = false;
  try {
    for await (const event of result.events) {
      heard = true;
      const before = turn.state;
      applyStreamEvent(source, agent, box, turn, message, event, state);
      if (before !== turn.state) tellRows();
    }
  }
  catch (reason) { state.failed = true; console.warn("agent talk stream ended early", reason); }
  if (!heard) { Object.assign(turn, { state: "unsent", bubbles: [], from: null }); box.window?.redraw(); box.window?.reread(); }
  else finalizeTurn(source, agent, box, turn, message, state.failed, state.cancelled);
  tellRows();
}

export function prepareTalkDraft(store: Store, agent: string, text: string) {
  const box = outbox(store.source, agent), priorTarget = talkTarget(store, agent);
  box.draft = box.draft === EMPTY_DRAFT && !priorTarget ? { ...EMPTY_DRAFT, text } : { ...EMPTY_DRAFT, text, prior: box.draft, priorTarget };
  if (priorTarget) setTalkTarget(store, agent, null);
  box.window?.redraw();
}

export interface KeptChat { readonly agent: string; readonly draft: Draft; readonly target: TalkTarget | null; readonly refusal: Refusal | null; readonly unsent: readonly Sent[]; readonly goalSends: readonly GoalSend[]; }
const openChats = (store: Store) => [...(outboxes.get(store.source) ?? [])];
const readingSource = (target: TalkTarget | null | undefined) => target?.source?.kind === "reading" && !target.source.read;
const draftReads = (draft: Draft): boolean => draft.prior !== null && (readingSource(draft.priorTarget) || draftReads(draft.prior));
export const chatsBusy = (store: Store) => openChats(store).some(([agent, box]) => box.readingPictures > 0 || readingSource(talkTarget(store, agent)) || draftReads(box.draft) ||
  box.turns.some((t) => t.state === "sending") || box.goalSends.some((s) => s.state === "sending"));
// A target set aside with its draft still holds the reading it began with, a promise no storage takes, beside its result.
const settledTarget = (target: TalkTarget): TalkTarget => target.source?.kind === "reading" ? { ...target, source: target.source.read } : target;
const settledDraft = (draft: Draft): Draft => draft.prior ? { ...draft, prior: settledDraft(draft.prior), priorTarget: draft.priorTarget && settledTarget(draft.priorTarget) } : draft;

/** Every chat's unsent draft and messages; whole only while `chatsBusy` is false. */
export function keptChats(store: Store): KeptChat[] {
  const kept = openChats(store).map(([agent, box]): KeptChat => {
    const target = talkTarget(store, agent);
    return {
      agent, draft: settledDraft(box.draft), target: target && settledTarget(target), refusal: box.refusal,
      unsent: box.turns.filter((t) => t.state === "unsent"), goalSends: box.goalSends.filter((s) => s.state === "unsent"),
    };
  });
  return kept.filter((chat) => chat.draft !== EMPTY_DRAFT || chat.target || chat.refusal || chat.unsent.length > 0 || chat.goalSends.length > 0);
}

export function restoreChats(store: Store, kept: readonly KeptChat[]): void {
  for (const { agent, draft, target, refusal, unsent, goalSends } of kept) {
    const box = outbox(store.source, agent);
    box.draft = draft; box.refusal = refusal;
    // An older build kept its unsent messages without the id the history gives them.
    box.turns.push(...unsent.map((turn) => ({ ...turn, id: turn.id ?? (turn.request?.id ? sentMessageId(agent, turn.request.id) : null), key: `t${++sentKeys}` })));
    box.goalSends.push(...goalSends);
    if (target) setTalkTarget(store, agent, target);
  }
}

/** What is unsent in this window belongs to the person who wrote it, not to the one who signs in next. */
export function clearChats(store: Store): void {
  for (const [agent] of openChats(store)) setTalkTarget(store, agent, null);
  outboxes.delete(store.source);
}

export function TalkHead({ agent }: { agent: string }) {
  const { model } = useApp(), side = useSideNav(), known = model.agents.some((each) => each.id === agent);
  const parts = <>{known ? <AgentMark id={agent} /> : null}<h1 class="one-line" data-testid="screen-title"><span data-testid={known ? "agent-talk-name" : undefined}>{known ? agentName(model, agent) : W.talk}</span></h1></>;
  if (!known || side.agent !== agent) return <div class="talk-head">{parts}</div>;
  return <button type="button" class="talk-head talk-head-open" aria-label={agentName(model, agent)} onClick={() => side.open(agent, { kind: "agent" }, "chat")} data-testid="talk-head-open">{parts}</button>;
}

export function TalkPanelButton({ agent }: { agent: string }) {
  const side = useSideNav();
  if (side.agent !== agent) return null;
  const open = side.stackOf(agent).length > 0;
  return <button type="button" class="tool panel-button" aria-label={W.panel} aria-pressed={open} onClick={() => (open ? side.close(agent) : side.open(agent, { kind: "agent" }, "chat"))} data-testid="talk-panel"><PanelIcon /></button>;
}

export interface GoalSend {
  readonly key: string; readonly goal: string; readonly message: string; readonly attached: Attached;
  request: TalkRequest & Required<Pick<TalkRequest, "expected_agent">>;
  replacedId?: true;
  state: "sending" | "sent" | "unsent"; readonly at: number; readonly overPrior?: true;
  /** The id of the last line of the history read when it was sent: it is drawn right after that line. */
  readonly after: string | null;
}

function goalLine(sent: GoalSend): ThreadLine {
  const shown = shownOfSent(sent.attached);
  return { key: sent.key, mine: true, text: sent.message, at: sent.at, state: sent.state === "sent" ? "done" : sent.state, ref: { kind: "item", id: sent.goal }, toGoal: true, ...(shown.length ? { attached: shown } : {}) };
}

/**
 * Draws each goal send the history does not hold yet where it was sent: after the history line it was sent after, and
 * after what this app sent before it, not after messages and replies that came later.
 */
export function withGoalSends(lines: readonly ThreadLine[], sends: readonly GoalSend[]): ThreadLine[] {
  const out = [...lines];
  for (const sent of sends) {
    let at = sent.after === null ? 0 : out.findIndex((line) => line.id === sent.after) + 1;
    if (at === 0 && sent.after !== null) at = out.length;
    for (let next = out.at(at); next && (next.id === undefined || next.state !== "kept") && next.at !== null && next.at <= sent.at; next = out.at(at)) at += 1;
    out.splice(at, 0, goalLine(sent));
  }
  return out;
}

function goalName(item: Item | undefined): string {
  return item ? (storedTitle(item.title) ?? item.title) : W.goal;
}

const quoteOf = (quote: { readonly goal: string | null; readonly toggle: (goal: string) => void }, id: string): CardQuote => ({ quoted: quote.goal === id, toggle: () => quote.toggle(id) });

/** Under the person's message to one goal: that goal, which opens it. Its reply is read there. */
function GoalDelivery({ outcome }: { outcome: NonNullable<ThreadLine["outcome"]> }) {
  const open = useOpen(), proof = outcome.proof_ref, state = outcome.delivery;
  if (state === "applied" && proof) return <button type="button" class="talk-to-goal one-line" data-testid="talk-delivery" onClick={() => open({ kind: "result", run: proof.run, path: proof.file })}>{W.goalDelivery.applied}{SEP}{proof.file}</button>;
  return state && <span class="sub" data-testid="talk-delivery">{W.goalDelivery[state]}</span>;
}

function GoalPointer({ id }: { id: string }) {
  const { store } = useApp(), open = useOpen(), item = store.listed().find((row) => row.id === id) ?? store.get("item", id);
  return <button type="button" class="talk-to-goal one-line" data-testid="talk-to-goal" onClick={() => open({ kind: "item", id })}>{goalName(item)}</button>;
}

function WaitingBar({ agent, lines }: { agent: string; lines: readonly ThreadLine[] }) {
  const { model } = useApp(), open = useOpen(), side = useSideNav(), [expanded, setExpanded] = useState(false);
  const rows = model.todoList.groups.flatMap((group) => group.rows.filter((row) => row.item.agent === agent));
  if (!rows.length) return null;
  return (
    <div class="talk-waiting" data-testid="talk-waiting">
      <button type="button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
        <strong>{W.waitingFor(rows.length)}</strong><span class="one-line">{rows[0].title}</span><TalkSvg d="m6 9 6 6 6-6" />
      </button>
      {expanded && rows.map(({ id, title }) => (
        <button key={id} type="button" onClick={() => {
          setExpanded(false);
          if (!lines.some((line) => line.ref?.kind === "item" && line.ref.id === id)) return open({ kind: "item", id });
          navigate(side.agent === agent ? { name: "talk", id: agent, card: id } : { name: "todos", panel: { kind: "chat", agent, card: id } }, { again: true, replace: true });
        }}><span class="one-line">{title}</span></button>
      ))}
    </div>
  );
}

export function goalStatus(store: Store, agent: string, goal: string) {
  const list = store.get("items");
  if (!list || store.status("items") !== "ok") return "unknown";
  return list.items.some(item => item.kind === "goal" && item.id === goal && item.agent === agent && itemOpen(displayGoal(store.listed(), item))) ? "open" : "gone";
}

/** Points the agent's next message at a goal, or back at the agent. A saved page is quoted only to the agent, so this drops it. */
export function pointAtGoal(store: Store, agent: string, goal: string | null): void {
  const box = outbox(store.source, agent);
  if (box.draft.quote || box.draft.replyTo || box.draft.needsTarget) box.draft = { ...box.draft, quote: null, replyTo: undefined, needsTarget: false };
  setTalkTarget(store, agent, goal ? { kind: "goal", id: goal } : null);
}

function GoalPicker({ agent, choose }: { agent: string; choose: (id: string) => void }) {
  const { model } = useApp(), [open, setOpen] = useState(false), root = useRef<HTMLDivElement>(null), opener = useRef<HTMLButtonElement>(null);
  const goals = currentGoals(model.agentGoals, agent);
  usePickerDismiss(open, () => setOpen(false), opener, root);
  if (!goals.length) return null;
  return (
    <div ref={root} class="talk-goals">
      <button ref={opener} type="button" class="talk-attach" aria-label={W.chooseGoal} title={W.chooseGoal} aria-expanded={open} data-testid="choose-goal" onClick={() => setOpen(!open)}><TargetIcon /></button>
      {open && <ul class="talk-mention" aria-label={W.chooseGoal} data-testid="goal-options">
        {goals.map(({ id, title }) => <li key={id}><button type="button" class="one-line" onClick={() => choose(id)}>{title}</button></li>)}
      </ul>}
    </div>
  );
}

function TargetLine({ agent, target, onClear }: { agent: string; target: TalkTarget; onClear: () => void }) {
  const { store } = useApp(), name = goalName(store.listed().find((row) => row.id === target.id) ?? store.get("item", target.id));
  return (
    <p class="talk-target" data-testid="talk-target">
      <span class="talk-target-label">{W.sendTo}</span>
      <span class="talk-target-name one-line">{name}</span>
      <GoalSourcePicker agent={agent} target={target} />
      <button type="button" class="talk-target-clear" aria-label={W.clearTalkTarget} onClick={onClear}><TalkSvg d="M6 6l12 12M18 6L6 18" /></button>
    </p>
  );
}

/** The message a reply answers: who wrote it, its words, and the way back to it in the thread. */
function ReplyLine({ agent, replyTo, onCancel }: { agent: string; replyTo: ReplyTo; onCancel: () => void }) {
  const { model } = useApp(), author = agentName(model, replyTo.agent ?? agent);
  const show = () => {
    const original = [...document.querySelectorAll<HTMLElement>(".agent-talk [data-message]")].find((each) => each.dataset.message === replyTo.id);
    if (!original) return;
    original.tabIndex = -1;
    original.focus({ preventScroll: true });
    original.scrollIntoView?.({ block: "center" });
  };
  return (
    <p class="talk-target" role="status" data-testid="talk-reply-to">
      <span class="talk-target-label">{W.talkReply}{author ? `${SEP}${author}` : null}</span>
      <button type="button" class="talk-target-name one-line" title={W.replyOriginal} aria-label={`${replyTo.text}${SEP}${W.replyOriginal}`} onClick={show}>{replyTo.text}</button>
      <button type="button" class="talk-target-clear" aria-label={W.cancelReply} onClick={onCancel}><TalkSvg d="M6 6l12 12M18 6L6 18" /></button>
    </p>
  );
}

// The core lists no more saved pages than this, so one missing from a full list may still be there (`TalkSources`).
const SOURCES_LISTED = 12;

export function hasMessage(history: AgentTalkHistory, agent: string, message: MessageTarget) {
  return history.agent === agent && history.session_id === message.session && history.messages.some((m) => m.id === message.id);
}

export function AgentTalk({ agent, card, message, suspended }: { agent: string; card?: string; message?: MessageTarget; suspended?: boolean }) {
  const jumpSlot = useRef<HTMLDivElement>(null);
  const [checked, setChecked] = useState<MessageTarget>();
  const { model, store, wide, now: clockNow } = useApp(), drew = useContext(SeenCtx);
  const [lines, setLines] = useState<readonly ThreadLine[] | null>(null), [flight, setFlight] = useState(NO_FLIGHT);
  const [historyError, setHistoryError] = useState(false), [loaded, setLoaded] = useState(false);
  const copy = useMemo(() => (message ? undefined : store.talkCopy(`agent:${agent}`)), [agent, store, message]);
  const copyLines = useMemo(() => (copy ? keptLines(copy.history, copy.skipped) : null), [copy]), showsCopy = lines === null && copyLines !== null;
  const [error, setError] = useState<string | null>(null), [, redraw] = useState(0);
  const box = outbox(store.source, agent), { text, attached, afterThis, quote: quoted, replyTo, prior, priorTarget } = box.draft;
  const edit = (change: (draft: Draft) => Draft) => { box.draft = change(box.draft); redraw((c) => c + 1); };
  const usedCard = useRef<string | undefined>(undefined), [closed, setClosed] = useState<string>();
  const outcome = closed ? store.item(closed) : undefined;
  useEffect(() => { usedCard.current = undefined; setClosed(undefined); }, [agent, card]);
  const setText = (text: string) => edit((draft) => {
    if (!text.trim()) return { ...draft, text, question: undefined };
    if (draft.text.trim() || draft.prior || draft.replyTo || target || !card || usedCard.current === card) return { ...draft, text };
    const item = store.listed().find((row) => row.id === card) ?? store.get("item", card);
    const question = item?.kind === "todo" && item.agent === agent && item.todo.clarification && !item.todo.approval && openTodos([item]).length ? card : undefined;
    return { ...draft, text, question };
  });
  const setAttached = (change: (was: Attached) => Attached) => edit((draft) => ({ ...draft, attached: change(draft.attached) }));
  // A message to one goal (lina#793): kept in the agent's outbox until the history holds it, so a send that did not
  // reach the core keeps its line and its resend when the chat is left and opened again. Its reply stays in the goal.
  const target = useTalkTarget(store, agent), goalBox = outbox(store.source, agent);
  const redrawGoals = () => { redraw((c) => c + 1); outbox(store.source, agent).window?.redraw(); };
  const destination = target && goalStatus(store, agent, target.id);
  const needsTarget = destination === "gone" || box.draft.needsTarget, hadTarget = useRef(false);
  // A draft left behind keeps its goal. Back in the chat nothing goes out until the goals were read again.
  const [checking, setChecking] = useState(() => target !== null);
  useEffect(() => {
    if (!checking) return;
    let live = true;
    void store.invalidate([["items"]]).finally(() => { if (live) setChecking(false); });
    return () => { live = false; };
  }, [store]);
  useLayoutEffect(() => () => {
    const left = talkTarget(store, agent);
    if (left && !left.source && !box.readingPictures && !box.draft.text && !hasAttached(box.draft.attached)) setTalkTarget(store, agent, null);
  }, [agent, store]);
  // A saved page may have been withdrawn while its question waited.
  useEffect(() => {
    const waiting = box.draft.quote;
    if (!waiting || waiting.gone) return;
    const abort = new AbortController(), { reference } = waiting.source;
    void store.source.talkSources(agent, abort.signal).then((result) => {
      if (abort.signal.aborted || result.kind !== "data" || result.data.length >= SOURCES_LISTED || result.data.some((each) => each.reference === reference)) return;
      edit((draft) => draft.prior && draft.quote?.source.reference === reference ? { ...draft, quote: { ...draft.quote, gone: true } } : draft);
    });
    return () => abort.abort();
  }, [agent, store]);
  useLayoutEffect(() => {
    if (destination !== "gone" || talkTarget(store, agent) !== target) return;
    edit(draft => ({ ...draft, needsTarget: true }));
    setTalkTarget(store, agent, null);
  }, [destination, target]);
  // The button pressed goes away with what it took back, so the focus goes to the words.
  const focusField = () => window.setTimeout(() => document.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea")?.focus());
  const quoteGoal = (goal: string) => {
    if (goalStatus(store, agent, goal) !== "open") return;
    pointAtGoal(store, agent, target?.id === goal ? null : goal);
    focusField();
  };
  useEffect(() => { if (loaded && !suspended) drew(agent); }, [loaded, agent, drew, suspended]);
  const pacing = useRef<{ agent: string; atOpen: ReadonlySet<string>; paced: Paced; queue: readonly Arrival[] } | null>(null), heldByPace = useRef(false);
  const talkChanges = store.talkWindowChanges(agent), readAt = useRef(talkChanges), readSeq = useRef(0), readApplied = useRef(0), opened = useRef(0);
  const name = agentName(model, agent) || "", posting = box.turns.some((t) => t.state === "sending"), owns = outboxOwns(box.turns);
  const live = box.turns.find((t) => t.state === "streaming");
  const streaming = !!live || (!owns && flight.streaming), queued = box.turns.some((t) => t.state === "queued") || (!owns && flight.queued);
  const opener = live && (box.turns.find((t) => liveOwner.get(t) === live) ?? live);
  const waiting = !posting && !streaming && !queued ? flight.waiting : undefined;
  const stopId = opener ? opener.id : waiting ?? (!owns ? flight.opening : undefined);
  // Only the agents' own list says that one is gone. The model waits for the other lists read with it, and a field taken
  // away meanwhile loses the focus and the words being typed.
  const listed = store.get("agents")?.agents, missing = listed !== undefined && !listed.some((each) => each.id === agent);
  const stillPacing = (turn: Sent) => sentLines(turn).some((l) => l.pace !== undefined && (l.text || l.ref) && !pacing.current?.paced.shown.has(l.pace.key));
  const showComplete = () => { if (pacing.current) pacing.current = { ...pacing.current, paced: flush(pacing.current.queue, pacing.current.paced, Date.now()) }; };

  const read = (first: boolean) => {
    const boxNow = outbox(store.source, agent), token = ++readSeq.current, number = ++boxNow.started, gen = opened.current;
    readAt.current = store.talkWindowChanges(agent);
    return store.readTalk(`agent:${agent}`).then((result) => {
      if (gen !== opened.current || token < readApplied.current) return;
      if (message && (result.kind !== "data" || !hasMessage(result.data, agent, message))) {
        readApplied.current = token;
        if (result.kind === "failed" && result.denied) {
          clearPreviews(store.source);
          store.credentialRefused();
        } else clearPreviews(store.source, agent);
        setChecked(message); setLines([]); setHistoryError(true); setLoaded(false);
        return;
      }
      if (result.kind !== "data") { if (first || (copy && readApplied.current === 0)) { const refused = result.kind !== "failed" || !result.offline; if (copy && refused) clearPreviews(store.source, agent); if (!copy || refused) setLines((shown) => shown ?? []); if (result.kind === "failed") setHistoryError(true); } return; }
      const kept = keptLines(result.data);
      if (boxNow.turns.some((t) => unsure(kept, number, t))) return;
      readApplied.current = token; setChecked(message); setHistoryError(false); setLoaded(true);
      const nextFlight = historyFlight(result.data), ids = new Set(kept.flatMap((l) => (l.id === undefined ? [] : [l.id])));
      const drop = (list: readonly Sent[]) => { for (const t of list) boxNow.turns.splice(boxNow.turns.indexOf(t), 1); };
      // A reset reply has no local stream. Its running opener now belongs to history.
      const resumed = boxNow.turns.find((t) => t.state === "failed" && (t.id === nextFlight.waiting || t.id === nextFlight.opening || kept.some((l) => l.id === t.id && l.state === "stopped")));
      if (resumed) {
        drop([resumed]);
        setError((line) => line === (resumed.error ?? W.talkFailed) ? null : line);
      }
      const dropped = nextFlight.streaming || nextFlight.queued ? [] : boxNow.turns.filter((t) => t.restored && t.id !== null && !ids.has(t.id));
      drop(dropped);
      keepSteers(agent, keptSteers(agent).filter((s) => !ids.has(s.id) && !dropped.some((t) => t.id === s.id)));
      const confirmed = withTurns(kept, number, boxNow.turns, stillPacing).confirmed;
      heldByPace.current = withTurns(kept, number, boxNow.turns).confirmed.length > confirmed.length;
      drop(confirmed);
      Object.assign(boxNow, { known: kept.length, last: kept.at(-1)?.id ?? null, applied: number });
      setFlight(nextFlight);
      keepHistoryGoing(store.source, agent, nextFlight);
      setLines(drawsOwnDraft(boxNow.turns) ? kept : withKeptDraft(kept, result.data, agent));
      if (!boxNow.turns.length) keepLastLine(store.source, agent, lastLineOf(result.data));
    });
  };

  useEffect(() => {
    const boxNow = outbox(store.source, agent);
    const open: TalkWindow = {
      closed: setClosed, redraw: () => redraw((c) => c + 1), failed: (line) => setError(line ?? W.talkFailed), reread: () => read(boxNow.applied === 0),
      refused: ({ question, replyTo, line, message, attached: kept, quote, overPrior, goal }) => {
        setError(quote?.gone && !boxNow.draft.quote ? null : line);
        const next = afterRefusal(boxNow.draft, message, kept, quote, !!overPrior, talkTarget(store, agent));
        // A saved page goes only to the agent, so a quote that comes back takes the place of a goal chosen meanwhile.
        if (next !== boxNow.draft) {
          edit(() => ({ ...next, question, replyTo }));
          if (goal || question || replyTo || next.quote || overPrior) setTalkTarget(store, agent, next.needsTarget ? null : goal ?? null);
        }
      },
    };
    // What the last visit read says nothing of now.
    boxNow.window = open; boxNow.historyGoing = null; tellRows(); opened.current += 1;
    if (boxNow.refusal) { open.refused(boxNow.refusal); boxNow.refusal = null; }
    if (boxNow.turns.some((t) => t.state === "failed" && !t.told)) {
      for (const t of boxNow.turns) if (t.state === "failed") t.told = true;
      open.failed(boxNow.turns.find((t) => t.state === "failed" && t.error)?.error);
    }
    read(true);
    return () => {
      if (boxNow.window === open) boxNow.window = null;
      if (!boxNow.window) releaseHeld(store.source, agent); else tellRows();
      opened.current += 1;
    };
  }, [agent, store, message]);
  useEffect(() => { if (readAt.current !== talkChanges) read(false); }, [agent, store, talkChanges]);
  const pageStreams = box.turns.some((t) => t.state === "streaming" || t.state === "sending");
  useEffect(() => {
    if (!flight.streaming || pageStreams) return;
    let live = true, timer = 0;
    const again = () => { if (live) void read(false).finally(() => { if (live) timer = window.setTimeout(again, RUNNING_READ_MS); }); };
    timer = window.setTimeout(again, RUNNING_READ_MS);
    return () => { live = false; window.clearTimeout(timer); };
  }, [agent, store, message, flight.streaming, pageStreams]);

  const canRetryGoal = async (sent: GoalSend) => {
    const { expected_agent: owner } = sent.request;
    if (sent.replacedId || goalStatus(store, owner, sent.goal) !== "open") return false;
    const goals = await store.source.freshGoals(owner);
    const goal = goals.find(item => item?.kind === "goal" && item.id === sent.goal && item.agent === owner);
    return goalStatus(store, owner, sent.goal) === "open" && !!goal && itemOpen(goal);
  };
  const deliverToGoal = async (sent: GoalSend) => {
    let result = await store.source.talk(sent.goal, sent.request);
    if (!result.ok && result.status === 409 && result.code === "id_in_use" && await canRetryGoal(sent)) {
      sent.replacedId = true;
      sent.request = { ...sent.request, id: newMessageId() };
      result = await store.source.talk(sent.goal, sent.request);
    }
    if (!result.ok) {
      // A gateway can lose the receipt after the core accepted this id.
      if (result.status === 0 || result.status >= 500) {
        sent.state = "unsent";
        redrawGoals();
        outbox(store.source, agent).window?.reread();
        return;
      }
      // Refused, nothing reached the goal: the words and their target come back to an empty field, never to the agent,
      // through the chat open now, or kept in the outbox for the next one when the chat was left meanwhile.
      // The outbox it was sent from: once another account signed in, the agent's current one is that account's.
      const outboxNow = goalBox, line = talkError(result);
      // Leave a newer draft alone. The original line still owns its picture, destination and retry.
      const { draft, readingPictures } = outboxNow;
      if (readingPictures || draft.quote || (!sent.overPrior && (draft.text || hasAttached(draft.attached) || talkTarget(store, agent)))) {
        sent.state = "unsent";
        outboxNow.window?.failed(line);
        redrawGoals(); return;
      }
      outboxNow.goalSends = outboxNow.goalSends.filter((each) => each !== sent);
      const goal: TalkTarget = { kind: "goal", id: sent.goal, ...(sent.request.goal_source ? { source: { kind: "failed" } } : {}) };
      const refused: Refusal = { line, message: sent.message, attached: sent.attached, quote: null, ...(sent.overPrior ? { overPrior: true } : {}), goal };
      if (outboxNow.window) outboxNow.window.refused(refused); else outboxNow.refusal = refused;
      redrawGoals(); return;
    }
    sent.state = "sent"; redrawGoals();
    try { for await (const _event of result.events) { /* The goal's session answers in the goal, not here. */ } }
    catch (reason) { console.warn("goal talk stream ended early", reason); }
    void read(false);
  };
  const restoreDraft = () => {
    edit(restore);
    if (target || priorTarget) setTalkTarget(store, agent, priorTarget ?? null);
  };
  const beginSend = () => {
    box.reading = undefined;
    showComplete(); setError(null); restoreDraft();
  };
  const sendToGoal = (to: TalkTarget) => {
    const message = text.trim(), sentAttached = attached;
    if (to.source && (to.source.kind !== "ready" || !message)) return;
    if ((!message && !hasAttached(sentAttached)) || goalBox.goalSends.some((each) => each.state === "sending")) return;
    beginSend();
    const id = newMessageId();
    const sent: GoalSend = { key: sentMessageId(agent, id), goal: to.id, message, attached: sentAttached, request: { expected_agent: agent, parts: partsOf(message, sentAttached), after_this: false, id, ...(to.source?.kind === "ready" ? { goal_source: to.source.selection } : {}) }, state: "sending", at: Date.now() / 1000, after: goalBox.last ?? copyLines?.at(-1)?.id ?? null, ...(prior ? { overPrior: true as const } : {}) };
    goalBox.goalSends = [...goalBox.goalSends, sent];
    redraw((c) => c + 1);
    return deliverToGoal(sent);
  };
  const send = () => {
    if (checking || box.draft.needsTarget || target !== talkTarget(store, agent) || (target && goalStatus(store, agent, target.id) !== "open")) return;
    if (target) return sendToGoal(target);
    const question = box.draft.question, message = text.trim(), sentAttached = attached, queue = afterThis, boxNow = outbox(store.source, agent);
    if ((quoted ? !message || quoted.gone : !message && !hasAttached(sentAttached)) || boxNow.turns.some((t) => t.state === "sending")) return;
    beginSend();
    const sentAt = Date.now() / 1000, id = newMessageId(), request: TalkRequest = { parts: partsOf(message, sentAttached), after_this: queue, id, ...(replyTo ? { reply_to: replyTo.id } : {}), ...(quoted ? { source_quote: quoted.source.reference } : {}) };
    setClosed(undefined);
    if (question) usedCard.current = question;
    const turn: Sent = { key: `t${++sentKeys}`, message, question, replyTo, ...(quoted ? { quote: quoted } : {}), ...(prior ? { overPrior: true as const } : {}), ...(hasAttached(sentAttached) ? { attached: sentAttached } : {}), request, bubbles: [], state: "sending", id: sentMessageId(agent, id), after: boxNow.last, prior: boxNow.turns.at(-1)?.id ?? null, base: boxNow.known, from: null, at: sentAt, replyAt: sentAt, told: false };
    boxNow.turns.push(turn); boxNow.window?.redraw();
    return deliver(store, agent, boxNow, turn, request);
  };
  const resend = (key: string) => {
    const toGoal = goalBox.goalSends.find((each) => each.key === key && each.state === "unsent");
    if (toGoal && goalStatus(store, agent, toGoal.goal) !== "open") return;
    if (toGoal) { toGoal.state = "sending"; setError(null); redraw((c) => c + 1); void deliverToGoal(toGoal); return; }
    const turn = box.turns.find((t) => t.state === "unsent" && mineKey(t) === key);
    if (!turn?.request || posting) return;
    showComplete(); setError(null); turn.state = "sending"; redraw((c) => c + 1);
    void deliver(store, agent, box, turn, turn.request);
  };
  const stop = () => { if (!stopId) return; showComplete(); redraw((c) => c + 1); void store.write((source) => source.stopAgentTalk(agent, stopId), { refresh: false }); };

  const reply = (replyTo: ReplyTo) => {
    edit(draft => ({ ...draft, replyTo, question: undefined }));
    document.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea")?.focus();
  };
  const quote: QuoteControl = {
    chosen: quoted, name, hasPrior: !!prior && (!!priorTarget || !!prior.text || !!prior.quote || hasAttached(prior.attached)),
    onChoose: (source) => { setError(null); edit((draft) => withQuote(draft, source)); },
    onRemove: () => { setError(null); edit((draft) => ({ ...draft, quote: null })); focusField(); },
    onCancel: () => { setError(null); restoreDraft(); focusField(); },
  };
  const ownDraft = drawsOwnDraft(box.turns), kept = (lines ?? copyLines ?? []).filter((l) => !(ownDraft && l.draft));
  const all = withTurns(kept, box.applied, box.turns, stillPacing).lines.filter((l) => l.asked || l.mine || l.text || l.state === "streaming" || l.ref || l.draft || l.steps?.length || l.pace?.ready === false);
  const now = Date.now(), queue = arrivalsOf(all);
  if (pacing.current?.agent !== agent) { const openedPace = flush(queue, { shown: new Set(), at: now }, now); pacing.current = { agent, atOpen: openedPace.shown, paced: openedPace, queue }; }
  const step = pace(queue, pacing.current.paced, now);
  pacing.current = { ...pacing.current, paced: step.paced, queue };
  // Only the id the send carries confirms it: two sends of the same words are two messages.
  goalBox.goalSends = goalBox.goalSends.filter((each) => !kept.some((line) => line.mine && line.ref?.kind === "item" && line.ref.id === each.goal && line.id === sentMessageId(agent, each.request.id ?? "")));
  const shown = withGoalSends(pacedLines(all, queue, step.paced.shown, pacing.current.atOpen), goalBox.goalSends), newest = shown.filter((l) => l.text && !l.asked).at(-1);
  const newestLine = newest ? (newest.mine ? firstLine(newest.text) : plainLine(referencesAsSummaries(newest.text))) : "";
  useLayoutEffect(() => { if (newestLine || loaded) keepLastLine(store.source, agent, newestLine, true); }, [agent, loaded, newestLine]);
  useEffect(() => { if (step.wake === null) return; const t = window.setTimeout(() => redraw((c) => c + 1), step.wake - Date.now()); return () => window.clearTimeout(t); }, [step.wake]);
  useEffect(() => { if (step.wake === null && heldByPace.current && !queue.some((a) => a.ready && !step.paced.shown.has(a.key))) { heldByPace.current = false; void read(false); } });

  if (suspended) return null;
  if (missing) return <section class="agent-talk" aria-label={W.talkMissing} data-testid="talk-missing"><p class="empty">{W.talkMissing}<br /><a class="text-button" href={href({ name: "talks" })} onClick={linkClick}>{W.talk}</a></p></section>;
  const loading = (lines === null && !shown.length) || (message && checked !== message);
  const failed = historyError && (message || !shown.length);
  const layout = !loading && !failed && shown.length ? threadLayout(shown, store, clockNow) : null;
  if (target) hadTarget.current = true;
  // Said to a screen reader when a goal is chosen, and when the field writes to the agent again.
  const addressed = needsTarget || replyTo ? "" : target ? `${W.sendTo}${SEP}${goalName(store.listed().find((row) => row.id === target.id) ?? store.get("item", target.id))}` : hadTarget.current ? W.talkFieldTo(name) : "";
  const composer = (
    <TalkField agent={agent} goal={destination === "open" ? target?.id : undefined} reading={box.readingPictures} placeholder={name ? W.talkFieldTo(name) : undefined}
      onReading={change => { box.readingPictures += change; box.window?.redraw(); }}
      className={wide ? "agent-talk-form" : "agent-talk-form glass"} text={text} onText={setText} onEnter={() => void send()} attached={attached} onAttached={setAttached} layer={layerOf(box.draft)} about={replyTo?.id ?? quoted?.source.reference} selection={box.draft.selection}
      onSelection={(selection, shown) => { if (shown && box.draft.text === shown) box.draft = { ...box.draft, selection }; }}
      onFiles={() => { const layer = layerOf(box.draft); return (change) => edit((draft) => attachAt(draft, layer, change)); }} onRefuse={setError} posting={posting || !!needsTarget || destination === "unknown" || checking} streaming={streaming} open={posting || streaming || queued || !!waiting} afterThis={afterThis} onAfterThis={() => edit((was) => ({ ...was, afterThis: !was.afterThis }))} quote={target || replyTo ? undefined : quote} onSend={() => void send()} onStop={stop} card={card} goalPicker={!target && !replyTo && !quoted && !prior && !box.draft.question ? <GoalPicker key={agent} agent={agent} choose={quoteGoal} /> : null}>
      {needsTarget ? <p class="talk-target">
        <span class="talk-target-label" role="status">{W.chooseDestination}</span>
        <button type="button" class="text-button" onClick={() => {
          setTalkTarget(store, agent, null);
          edit(draft => ({ ...draft, needsTarget: false }));
          focusField();
        }}>{W.chooseOrdinaryChat}</button>
      </p> : target ? <TargetLine agent={agent} target={target} onClear={() => { setTalkTarget(store, agent, null); focusField(); }} /> : replyTo ? <ReplyLine agent={agent} replyTo={replyTo} onCancel={() => { edit(draft => ({ ...draft, replyTo: undefined })); focusField(); }} /> : showsCopy ? null : <DoingLine agent={agent} turn={streaming ? doingWord(box.turns) : posting ? W.sendWhyBusy : null} />}
      {showsCopy ? <p class="doing-line" role="status" data-testid="talk-copy">{historyError ? W.talkCopyOnly : W.talkCopyFetching}</p> : null}
      {outcome?.kind === "todo" && outcome.todo.answer && <p class="sub" role="status">{outcome.title}{SEP}{answerLabel(outcome, outcome.todo.answer)}</p>}
      <ErrorLine line={error ?? (!owns && !streaming && !queued ? flight.failure : undefined)} />
      {wide ? null : <Glass radius={20} />}
    </TalkField>
  );
  return (
    <section class="agent-talk" aria-label={`${name} ${W.talk}`} data-testid="agent-talk">
      <WaitingBar key={agent} agent={agent} lines={shown} />
      <div class="agent-talk-turns">
        {loading ? <p class="empty" data-testid="talk-loading">{W.loading}</p>
          : failed ? <p class="empty" data-testid="no-turns">{W.historyFailed}</p>
          : layout ? <Thread lines={shown} historyPending={lines === null && !showsCopy} partial={showsCopy} layout={layout} jumpSlot={jumpSlot} agent={agent} mark={card} message={message} onResend={resend} onReply={target || needsTarget || quoted ? undefined : reply} quote={{ goal: target?.id ?? null, toggle: quoteGoal }} /> : null}
      </div>
      <TalkControls jumpSlot={jumpSlot}>{layout?.approval}{composer}</TalkControls>
      <span class="visually-hidden" role="status" data-testid="talk-destination">{addressed}</span>
    </section>
  );
}
