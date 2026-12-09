import type { ComponentChildren } from "preact";
import { useContext, useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { AgentTalkEvent, AgentTalkHistory, Item, ToolStep } from "../api/client";
import type { Source, TalkResult } from "../data/source";
import { KoreanInput } from "../korean-input";
import { Markdown, plainLine } from "../markdown";
import { storedTitle } from "../model";
import { type Arrival, flush, type Paced, pace } from "../model/pace";
import { approvalLabel } from "../model/todos";
import { messageParts, referencesAsSummaries } from "../report/reference";
import { DraftReportCard, ReportCard, reportLinkClick } from "../report/viewer";
import { href, linkClick } from "../router";
import { clock, clockAt } from "../time";
import { ItemCard } from "../ui/card";
import { PanelIcon } from "../ui/icons";
import { AgentMark, agentName, ErrorLine, SeenCtx, useApp } from "../ui/parts";
import { SEP, STATE_WORD, STEP_WORD, W } from "../words";
import { DoingLine } from "./doing-line";
import { useOpen, useSideNav } from "../ui/side-nav";

export interface TalkBubble {
  readonly id: string | null;
  readonly text: string;
  readonly open: boolean;

  readonly ref?: MessageRef;

  readonly draft?: DraftReport;

  readonly call?: string;
}

export interface DraftReport {
  readonly call: string;
  readonly title: string;
  readonly line: string;
}

const OPEN_BUBBLE: TalkBubble = { id: null, text: "", open: true };

interface Asked {
  readonly approval: boolean;
  readonly question: string;

  readonly content: string;
  readonly state: "open" | "answered" | "unanswered";

  readonly answer: string | null;
}

function answerWord(asked: Asked): string | null {
  if (asked.approval && asked.answer === "approve") return W.approvalApprove;
  if (asked.approval && asked.answer === "reject") return W.approvalReject;
  return asked.answer;
}

function foldMark(asked: Asked): "done" | "declined" | "question" {
  if (asked.approval && asked.answer === "reject") return "declined";
  return asked.state === "answered" ? "done" : "question";
}

function AskedCard({ asked }: { asked: Asked }) {
  const answer = answerWord(asked);
  return (
    <div class="item-card is-folded" data-testid="talk-answered" role="group" aria-label={answer ? `${asked.question}${SEP}${answer}` : asked.question}>
      <div class="item-card-row">
        <span class={`item-card-mark is-${foldMark(asked)}`} aria-hidden="true" />
        <span class="item-card-text">
          <span class="item-card-title">{asked.question}</span>
          {answer ? <span class="item-card-answer">{SEP}{answer}</span> : null}
        </span>
      </div>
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

function openedAfter(bubbles: readonly TalkBubble[], next: TalkBubble): readonly TalkBubble[] {
  const last = bubbles.at(-1);
  if (last && last.id === null && last.text === "" && !last.draft) return [...bubbles.slice(0, -1), next];
  return [...bubbles, next];
}

export function applyAssistantFrame(bubbles: readonly TalkBubble[], event: AgentTalkEvent): readonly TalkBubble[] {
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

function replySettled(bubbles: readonly TalkBubble[]): boolean {
  return bubblesDone(bubbles) && bubbles.some((bubble) => !bubble.ref && !bubble.draft);
}

function shownState(open: boolean, turnState: "sending" | "streaming" | "queued" | "done" | "failed" | "stopped"): ThreadLine["state"] {
  if (turnState === "stopped") return "stopped";
  if (open && turnState === "streaming") return "streaming";
  return turnState === "failed" ? "failed" : "done";
}

type TalkDelivery = "steered" | "queued";

function deliveryOf(event: AgentTalkEvent): TalkDelivery | undefined {
  if (event.event !== "talk.started" || !("delivery" in event.data)) return undefined;
  const delivery = event.data.delivery;
  return delivery === "steered" || delivery === "queued" ? delivery : undefined;
}

export function failedLine(frame: { readonly cause: string; readonly resets_at?: number }): string {
  if (frame.cause === "limit" && frame.resets_at !== undefined) return W.talkLimitUntil(clockAt(frame.resets_at, Date.now() / 1000));
  return W.talkFailedCause[frame.cause] ?? W.talkFailed;
}

export function talkError(result: Extract<TalkResult, { ok: false }>): string {

  if (result.message) return result.message;
  if (result.code === "unknown_agent") return W.talkUnknownAgent;
  if (result.code === "no_owning_agent") return W.talkNoAgent;
  switch (result.status) {
    case 429: case 409: return W.talkBusy;
    case 503: return W.talkDown;
    case 413: return W.talkTooLong;
    case 404: return W.notFound;
    case 0: return W.offline;
    default: return W.saveFailed;
  }
}

export interface ThreadLine {
  readonly key: string;
  readonly mine: boolean;
  readonly text: string;
  readonly at: number | null;
  readonly state: "kept" | "sending" | "streaming" | "done" | "failed" | "stopped";

  readonly agent?: string;

  readonly id?: string;

  readonly ref?: MessageRef;

  readonly draft?: DraftReport;

  readonly asked?: Asked;

  readonly pace?: { readonly key: string; readonly ready: boolean };

  readonly arrived?: boolean;
}

type MessageRef = NonNullable<AgentTalkHistory["messages"][number]["ref"]>;

export type ThreadPart =
  | { readonly kind: "day"; readonly key: string; readonly label: string }
  | { readonly kind: "group"; readonly key: string; readonly mine: boolean; readonly agent: string | undefined; readonly lines: readonly ThreadLine[]; readonly at: number | null }
  | { readonly kind: "card"; readonly key: string; readonly line: ThreadLine & { readonly ref: MessageRef } }
  | { readonly kind: "asked"; readonly key: string; readonly line: ThreadLine; readonly asked: Asked }
  | { readonly kind: "draft"; readonly key: string; readonly line: ThreadLine; readonly draft: DraftReport };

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

function drawnAsCard(line: ThreadLine): line is ThreadLine & { readonly ref: MessageRef } {
  return line.ref !== undefined && !(line.mine && line.text.trim());
}

export function lapsedInPlace(lines: readonly ThreadLine[], itemOf: (id: string) => Item | undefined): readonly ThreadLine[] {
  const taken = new Map<number, string>(), closed = new Set<number>(), moved = new Set<number>();
  lines.forEach((line, index) => {
    if (!drawnAsCard(line) || line.ref.kind !== "item") return;
    const item = itemOf(line.ref.id);
    if (item && item.kind !== "todo") return;
    const itemTitle = item ? storedTitle(item.title) : null;
    const open = lines.flatMap((each, at) => {
      if (at >= index || taken.has(at) || closed.has(at) || !each.asked) return [];
      return itemTitle ? (storedTitle(each.asked.content) === itemTitle ? [at] : []) : (each.asked.state === "answered" && line.mine ? [at] : []);
    });
    const asked = open.find((at) => lines[at].asked?.state !== "answered") ?? (!item || !item.on_person ? open[0] : undefined) ?? -1;
    if (asked < 0) return;
    if (lines[asked].asked?.state === "answered") closed.add(asked);
    else taken.set(asked, line.ref.id);
    moved.add(index);
  });
  return lines.flatMap((line, index): ThreadLine[] => {
    if (moved.has(index)) return [];
    const id = taken.get(index);
    return id === undefined ? [line] : [{ key: line.key, mine: false, text: "", at: line.at, state: "kept", ...(line.agent ? { agent: line.agent } : {}), ref: { kind: "item", id } }];
  });
}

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

    if (line.mine && !line.text) {
      group = null;
      continue;
    }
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

const END_PX = 48;

function scrollerOf(element: Element): HTMLElement {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    const overflow = getComputedStyle(parent).overflowY;
    if (overflow === "auto" || overflow === "scroll") return parent;
  }
  return (document.scrollingElement as HTMLElement | null) ?? document.documentElement;
}

const TalkSvg = ({ d, rect }: { d?: string; rect?: boolean }) => (
  <svg viewBox="0 0 24 24" aria-hidden="true">
    {rect ? <rect x="7" y="7" width="10" height="10" rx="1" fill="currentColor" /> : <path d={d} fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" />}
  </svg>
);

function SendButton({ disabled, onSend }: { disabled: boolean; onSend: () => void }) {
  return <button type="button" class="talk-send" aria-label={W.send} disabled={disabled} onClick={onSend}><TalkSvg d="M12 19V5M5 12l7-7 7 7" /></button>;
}

function coarsePointer(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches;
}

function focusFree(field: Element): boolean {
  const held = document.activeElement;
  if (!held || held === document.body) return true;
  if (held.closest("input, textarea, select, [contenteditable], [role=dialog], dialog")) return false;
  const pane = held.closest(".card-pane, .detail-pane");
  return !pane || pane.contains(field);
}

function TalkField({ className, text, onText, onEnter, posting, streaming, open, afterThis, onAfterThis, onSend, onStop, children }: { className?: string; text: string; onText: (value: string) => void; onEnter: () => void; posting: boolean; streaming: boolean; open: boolean; afterThis: boolean; onAfterThis: () => void; onSend: () => void; onStop: () => void; children?: ComponentChildren }) {
  const canSteer = streaming && !posting && text.trim().length > 0;
  const form = useRef<HTMLDivElement>(null);
  const focusField = () => form.current?.querySelector("textarea")?.focus();
  useEffect(() => {
    if (form.current && !coarsePointer() && focusFree(form.current)) focusField();
  }, []);
  return (
    <div ref={form} class={className ? `comment-form talk-form ${className}` : "comment-form talk-form"}>
      <KoreanInput label={W.talkField} value={text} onValue={onText} onEnter={onEnter} inline multiline />
      {canSteer ? <button type="button" class="talk-after" aria-pressed={afterThis} data-testid="after-this" onClick={onAfterThis}>{W.afterThis}</button> : null}
      {open ? <button type="button" class="talk-stop" aria-label={W.talkStop} data-testid="talk-stop" onClick={onStop}><TalkSvg rect /></button> : null}
      <SendButton disabled={posting || !text.trim()} onSend={() => { onSend(); focusField(); }} />
      {children}
    </div>
  );
}

function AgentLine({ text, streaming }: { text: string; streaming: boolean }) {
  const open = useOpen();
  const parts = messageParts(text);
  const typing = streaming ? <span class="talk-typing" role="img" aria-label={W.replying} data-testid="talk-live"><span /><span /><span /></span> : null;
  const last = parts.at(-1);
  return (
    <>
      {parts.map((part, index) =>
        part.kind === "report" ? <ReportCard key={index} id={part.reference.id} reference={part.reference} /> : (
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

function Thread({ lines, agent, after, mark, inPage = false }: { lines: readonly ThreadLine[]; agent: string | null; after?: { readonly key: string; readonly line: ComponentChildren }; mark?: string; inPage?: boolean }) {
  const { model, now, store } = useApp();
  const list = useRef<HTMLOListElement>(null);
  const atEnd = useRef(true);

  const lastTop = useRef(0);
  const seen = useRef<{ lines: readonly ThreadLine[]; lastMine: string | null }>({ lines: [], lastMine: null });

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

      if (!end && !up) return;
      atEnd.current = end;
      setAway(!end);
      if (end) setUnseen(0);
    };
    document.addEventListener("scroll", scrolled, true);
    return () => document.removeEventListener("scroll", scrolled, true);
  }, []);

  useEffect(() => {
    const scroller = list.current && scrollerOf(list.current);
    if (!scroller || typeof ResizeObserver !== "function") return;
    const observer = new ResizeObserver(() => {
      if (atEnd.current) {
        scroller.scrollTop = scroller.scrollHeight;
        lastTop.current = scroller.scrollTop;
      } else if (topMessage.current?.element.isConnected) {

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

  let lastMine: string | null = null;
  for (const line of lines) if (line.mine && line.state !== "kept") lastMine = line.key;
  useLayoutEffect(() => {
    const before = seen.current;
    seen.current = { lines, lastMine };
    if (!lines.length) return;
    if (inPage && before.lines.length === 0 && lastMine === null) atEnd.current = false;
    else if (atEnd.current || before.lines.length === 0 || (lastMine !== null && lastMine !== before.lastMine)) toEnd();
    else {
      const arrived = arrivedAfter(before.lines, lines);
      if (arrived) setUnseen((count) => count + arrived);
    }
    // A card that takes the typing bubble's place keeps its key and has no words: its ref is what changed (lina-app#474).
  }, [lines.length, last?.key, last?.text, last?.ref?.id, last?.draft, lastMine]);

  useLayoutEffect(() => {
    if (!atEnd.current) noteTop();
  }, [lines.length, last?.key, last?.text, last?.ref?.id]);

  const marked = useRef<string | null>(null);
  useLayoutEffect(() => {

    if (!mark) marked.current = null;
    if (!mark || marked.current === mark) return;
    const card = [...(list.current?.querySelectorAll<HTMLElement>("[data-item]") ?? [])].find((each) => each.dataset.item === mark);
    if (!card) return;
    marked.current = mark;
    card.scrollIntoView?.({ block: "center" });

    const scroller = list.current && scrollerOf(list.current);
    if (scroller) {
      atEnd.current = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= END_PX;
      setAway(!atEnd.current);
    }
    card.classList.remove("is-marked");
    void card.offsetWidth;
    card.classList.add("is-marked");
  }, [mark, lines.length]);

  return (
    <>
      <ol class="talk" aria-label={W.talk} ref={list}>
        {threadOf(lapsedInPlace(lines, itemOf), now).map((part) => {
          if (part.kind === "day") return <li key={part.key} class="talk-day" data-testid="talk-day"><span>{part.label}</span></li>;
          if (part.kind === "card") return <li key={part.key} class={`talk-card${part.line.arrived ? " is-arrived" : ""}`}>{part.line.ref.kind === "item" ? <ItemCard id={part.line.ref.id} /> : <ReportCard id={part.line.ref.id} action={part.line.text} />}</li>;
          if (part.kind === "draft") return <li key={part.key} class={`talk-card${part.line.arrived ? " is-arrived" : ""}`}><DraftReportCard title={part.draft.title} line={part.draft.line} agent={part.line.agent ?? agent ?? undefined} /></li>;
          if (part.kind === "asked") return <li key={part.key} class="talk-card"><AskedCard asked={part.asked} /></li>;
          return (
            <li key={part.key} class={`talk-group ${part.mine ? "is-mine" : "is-agent"}`} data-testid="talk-group">
              {!part.mine && <AgentMark id={part.agent ?? agent} />}
              <div class="talk-lines">
                {!part.mine && <span class="talk-name" data-testid="talk-name">{part.agent ? agentName(model, part.agent) : name}</span>}
                {part.lines.map((line) =>
                  line.mine ? (
                    <div key={line.key} class="talk-turn is-mine" data-testid="talk-mine" data-state={line.state === "sending" || line.state === "stopped" ? line.state : undefined}>
                      <div class="talk-bubble">{line.text}</div>
                      {line.state === "stopped" && <span class="sub" data-testid="talk-stopped-turn">{STATE_WORD.stopped}</span>}
                    </div>
                  ) : (
                    <div key={line.key} class={`talk-turn is-agent${line.arrived ? " is-arrived" : ""}`} data-testid="talk-reply" aria-busy={line.state === "streaming" ? "true" : undefined}>
                      <AgentLine text={line.text} streaming={line.state === "streaming"} />
                    </div>
                  ),
                )}
                {part.at !== null && <time class="talk-time" data-testid="talk-time" dateTime={new Date(part.at * 1000).toISOString()}>{clock(part.at)}</time>}
                {after && part.lines.some((line) => line.key === after.key) ? after.line : null}
              </div>
            </li>
          );
        })}
      </ol>
      {away ? (
        <div class="talk-jump-bar">
          <button type="button" class="talk-jump" data-testid="talk-jump" aria-label={W.toLatest(unseen)} onClick={toEnd}>
            <TalkSvg d="M12 5v14M5 12l7 7 7-7" />
            {unseen ? <span class="talk-jump-count">{unseen}</span> : null}
          </button>
        </div>
      ) : null}
    </>
  );
}

function arrivedAfter(before: readonly ThreadLine[], lines: readonly ThreadLine[]): number {
  const same: ((line: ThreadLine, old: ThreadLine) => boolean)[] = [(line, old) => line.key === old.key, (line, old) => old.id !== undefined && line.id === old.id, (line, old) => line.mine === old.mine && line.text === old.text];
  for (let back = before.length - 1; back >= 0; back -= 1) {
    for (const match of same) {
      for (let at = lines.length - 1; at >= 0; at -= 1) if (match(lines[at], before[back])) return lines.length - 1 - at;
    }
  }
  return 0;
}

export function ownText(content: string): string {
  return content.replace(/^\[LINA app\][^\n]*\n*/, "");
}

function firstLine(text: string): string {
  return text.split("\n").map((line) => line.trim()).find(Boolean) ?? "";
}

const lastLineWatchers = new Set<() => void>();

function tellRows() {
  for (const watcher of lastLineWatchers) watcher();
}

function keepHistoryGoing(source: Source, agent: string, going: boolean) {
  const box = outbox(source, agent);
  if (box.historyGoing === going) return;
  box.historyGoing = going;
  tellRows();
}

function keepLastLine(source: Source, agent: string, line: string | undefined, fromWindow = false) {
  const box = outbox(source, agent);
  if (!fromWindow) {
    box.revision += 1;
    if (box.window) {
      box.heldLine = line;
      box.hasHeld = true;
      return;
    }
    box.hasHeld = false;
  }
  box.lastLine = line;
  tellRows();
}

function releaseHeld(source: Source, agent: string) {
  const box = outbox(source, agent);
  if (!box.hasHeld) return tellRows();
  box.hasHeld = false;
  box.lastLine = box.heldLine;
  tellRows();
}

function lastLineOf(history: AgentTalkHistory, brokenOff: readonly string[] = []): string {

  for (let at = history.messages.length - 1; at >= 0; at -= 1) {
    const message = history.messages[at];
    if (message.ref && !message.content.trim()) continue;

    if (approvalRow(message)) continue;
    if (message.role !== "user") return plainLine(referencesAsSummaries(message.content));
    if (brokenOff.includes(ownText(message.content))) return firstLine(ownText(message.content));
  }
  return "";
}

const PREVIEW_READS = 2;

const previewQueues = new WeakMap<Source, { reading: number; waiting: (() => void)[] }>();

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

export function TalkNameLine({ name, nameClass, waiting, running = false }: { name: string; nameClass: string; waiting: boolean; running?: boolean }) {
  return (
    <span class="talk-name-line" data-testid="talk-name-line">
      <span class={`${nameClass} one-line`}>{name}</span>
      {running ? <span class="talk-running" data-testid="talk-running" role="img" aria-label={STATE_WORD.in_progress} /> : null}
      {waiting ? <span class="talk-wait" data-testid="talk-wait" aria-hidden="true" /> : null}
    </span>
  );
}

export function TalkPreview({ agent, unseen = false }: { agent: string; unseen?: boolean }) {
  const { store } = useApp();
  const [, redraw] = useState(0);

  const changes = store.talkChanges(agent);
  useEffect(() => {
    let live = true;
    const watch = () => redraw((count) => count + 1);
    lastLineWatchers.add(watch);
    const drop = queuePreviewRead(store.source, () => {
      const revision = outbox(store.source, agent).revision;
      return store.source.agentTalkHistory(agent).then((result) => {
        if (!live || result.kind !== "data" || outbox(store.source, agent).revision !== revision) return;
        const brokenOff = outbox(store.source, agent).turns.filter((turn) => turn.state === "failed").map((turn) => turn.message);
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
  const box = outbox(store.source, agent);
  const line = box.lastLine;
  const pageTurns = box.turns;
  const going = !box.window && (pageTurns.some((turn) => turn.state === "sending" || turn.state === "streaming" || turn.state === "queued") || (!outboxOwns(pageTurns) && box.historyGoing));
  const text = going ? doingWord(pageTurns) : line;
  if (!text && !unseen) return null;
  return (
    <span class="talk-preview-line">
      {text && <span class="sub one-line talk-preview" data-testid="talk-preview">{text}</span>}
      {unseen && <span class="talk-unseen" data-testid="talk-unseen" aria-hidden="true" />}
    </span>
  );
}

export function useTurnWord(agent: string): string | null {
  const { store } = useApp();
  const [, redraw] = useState(0);
  useEffect(() => {
    const watch = () => redraw((count) => count + 1);
    lastLineWatchers.add(watch);
    return () => void lastLineWatchers.delete(watch);
  }, []);
  const box = outbox(store.source, agent);
  const turns = box.turns;
  const going = turns.some((turn) => turn.state === "sending" || turn.state === "streaming" || turn.state === "queued") || (!outboxOwns(turns) && box.historyGoing);
  return going ? doingWord(turns) : null;
}

function approvalRow(message: { readonly role: string }): boolean {
  return message.role === "approval";
}

interface HistoryFlight {
  readonly streaming: boolean;
  readonly queued: boolean;
}

const NO_FLIGHT: HistoryFlight = { streaming: false, queued: false };

function outboxOwns(turns: readonly { state: string; bubbles: readonly unknown[] }[]): boolean {
  return turns.some((turn) => turn.state !== "done" || turn.bubbles.length > 0);
}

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

function approvalWords(entry: { readonly code?: string; readonly target?: string }): string {
  return approvalLabel(entry) ?? (entry.target || W.approvalAsked);
}

export function keptLines(history: AgentTalkHistory): ThreadLine[] {
  const lines = history.messages.map((message, index): ThreadLine => {
    if (message.answers) return { key: `h${index}`, mine: true, text: "", at: message.timestamp, state: "kept", ...(typeof message.id === "string" ? { id: message.id } : {}), ref: { kind: "item", id: message.answers } };
    const { question } = message;
    const words = message.role === "approval" ? approvalWords(message) : message.content;
    const asked: Asked | null = question && (message.role === "clarify" || message.role === "approval") ? { approval: message.role === "approval", question: words, content: message.content, state: question.state, answer: question.answer } : null;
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

const RUNNING_KEY = "r-running";

function withRunningReply(lines: ThreadLine[], history: AgentTalkHistory): ThreadLine[] {
  const seen = new Set(lines.flatMap((line) => (line.id === undefined ? [] : [line.id])));
  const reply = history.reply ?? [];
  const pending = reply.filter((item) => item.content !== "" && !seen.has(item.id));

  const waiting = !pending.length && historyFlight(history).streaming;
  if (!pending.length && !waiting) return lines;
  const extra = pending.length
    ? pending.map((item): ThreadLine => ({ key: `r-${item.id}`, mine: false, text: item.content, at: null, state: "streaming", id: item.id }))
    : [{ key: RUNNING_KEY, mine: false, text: "", at: null, state: "streaming" } satisfies ThreadLine];
  const at = runningEnd(lines, history);
  return [...lines.slice(0, at), ...extra, ...lines.slice(at)];
}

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

function drawsOwnDraft(turns: readonly Sent[]): boolean {
  return turns.some((turn) => turn.state === "streaming" || turn.bubbles.some((bubble) => bubble.draft));
}

function runningEnd(lines: readonly ThreadLine[], history: AgentTalkHistory): number {
  for (let index = history.messages.length - 1; index >= 0; index -= 1) {
    const message = history.messages[index];
    if (message.role === "user" && message.state === "running") {

      let at = index + 1;
      while (at < lines.length && !lines[at].mine) at += 1;
      return at;
    }
  }
  return lines.length;
}

const RUNNING_READ_MS = 300;

export interface Sent {
  readonly key: string;
  readonly message: string;

  error?: string;

  bubbles: readonly TalkBubble[];

  state: "sending" | "streaming" | "queued" | "done" | "failed" | "stopped";

  id: string | null;

  readonly after: string | null;

  readonly prior: string | null;

  readonly base: number | null;

  from: number | null;

  readonly at: number;
  replyAt: number;

  told: boolean;

  replyTaken?: boolean;

  tools?: readonly { readonly call: string; readonly step: string }[];

  restored?: boolean;
}

interface TalkWindow {
  redraw(): void;

  failed(line?: string): void;

  reread(): void;

  refused(error: string, message: string): void;
}

interface Outbox {
  readonly turns: Sent[];
  window: TalkWindow | null;
  known: number | null;
  last: string | null;
  started: number;
  applied: number;
  refusal: { readonly line: string; readonly message: string } | null;
  lastLine?: string;
  heldLine?: string;
  hasHeld: boolean;
  historyGoing: boolean;
  revision: number;
}

const outboxes = new WeakMap<Source, Map<string, Outbox>>();

const replyFor = new WeakMap<Sent, Sent>();
const liveOwner = new WeakMap<Sent, Sent>();

const handedOff = new WeakSet<Sent>();
let sentKeys = 0;

interface KeptSteer {
  readonly id: string;
  readonly message: string;
  readonly at: number;
}

function readSessionJson<T>(key: string, fallback: T): T {
  try {
    const raw = sessionStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch {
    return fallback;
  }
}

function writeSessionJson(key: string, value: unknown): void {
  try {
    if (value) sessionStorage.setItem(key, JSON.stringify(value));
    else sessionStorage.removeItem(key);
  } catch {
    // Session storage may be unavailable in private browsing.
  }
}

const steersKey = (agent: string) => `lina-app:steers:${agent}`;
const keptSteers = (agent: string): KeptSteer[] => readSessionJson<KeptSteer[]>(steersKey(agent), []);
const keepSteers = (agent: string, steers: readonly KeptSteer[]) => writeSessionJson(steersKey(agent), steers.length ? steers : null);

type KeptDraft = DraftReport & { readonly at: number };
const draftKey = (agent: string) => `lina-app:report-draft:${agent}`;
const keptDraft = (agent: string): KeptDraft | null => readSessionJson<KeptDraft | null>(draftKey(agent), null);
const keepDraft = (agent: string, draft: KeptDraft | null) => writeSessionJson(draftKey(agent), draft);

function keepDraftFrame(agent: string, event: AgentTalkEvent) {
  const kept = keptDraft(agent);
  if (event.event === "report.card") {
    const { call_id: call, title, line, ts } = event.data;
    keepDraft(agent, { call, title, line, at: kept?.call === call ? kept.at : ts });
  } else if (kept && (event.event === "message.started" || event.event === "tool.failed") && "call_id" in event.data && event.data.call_id === kept.call) keepDraft(agent, null);
}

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
    const turns = keptSteers(agent).map((steer): Sent => ({ key: `t${++sentKeys}`, message: steer.message, bubbles: [], state: "done", id: steer.id, after: null, prior: null, base: null, from: null, at: steer.at, replyAt: steer.at, told: true, restored: true }));
    agents.set(agent, (box = { turns, window: null, known: null, last: null, started: 0, applied: 0, refusal: null, hasHeld: false, historyGoing: false, revision: 0 }));
  }
  return box;
}

function bubbleLine(turn: Sent, bubble: TalkBubble, index: number): ThreadLine {
  const pace = turn.state === "stopped" || turn.state === "failed" ? {} : { pace: { key: `${turn.key}:${bubble.draft?.call ?? bubble.call ?? bubble.id ?? index}`, ready: !bubble.open || bubble.draft !== undefined || index < turn.bubbles.length - 1 } };
  return { key: turn.bubbles.length === 1 ? turn.key : `${turn.key}-${bubble.id ?? index}`, mine: false, text: bubble.text, at: turn.replyAt, state: shownState(bubble.open, turn.state), ...(bubble.ref ? { ref: bubble.ref } : {}), ...(bubble.draft ? { draft: bubble.draft } : {}), ...pace };
}

function sentLines(turn: Sent): ThreadLine[] {
  const mine: ThreadLine = { key: `${turn.key}-mine`, mine: true, text: turn.message, at: turn.at, state: turn.state === "sending" ? "sending" : turn.state === "stopped" ? "stopped" : "done" };
  if (turn.state === "sending") return [mine];
  return [mine, ...turn.bubbles.map((bubble, index) => bubbleLine(turn, bubble, index))];
}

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

function unsure(kept: readonly ThreadLine[], read: number, turn: Sent): boolean {
  if (turn.base !== null || turn.from === null || read >= turn.from) return false;
  return kept.some((line) => line.mine && line.text === turn.message);
}

function placeOf(kept: readonly ThreadLine[], turn: Sent, held: readonly number[] | undefined): number | null {
  if (held) return turn.id !== null ? held[0] : null;
  if (turn.state !== "failed" || turn.base === null) return null;
  const anchor = turn.after === null ? (turn.base === 0 ? 0 : null) : kept.findIndex((line) => line.id === turn.after) + 1 || null;

  const prior = turn.prior === null ? -1 : kept.findIndex((line) => line.id === turn.prior);
  if (prior < 0) return anchor;
  let end = prior + 1;
  while (end < kept.length && !kept[end].mine) end += 1;
  return Math.max(anchor ?? 0, end);
}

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

    const assistants = held.slice(1).filter((index) => !kept[index].asked && kept[index].key !== RUNNING_KEY).length;
    for (const index of held) if (kept[index].key === RUNNING_KEY) left.add(index);
    const settled = turn.state !== "sending" && turn.state !== "streaming" && turn.state !== "queued" && turn.state !== "stopped";

    const covered = assistants >= turn.bubbles.length && (assistants > 0 || turn.replyTaken === true);

    if (settled && covered && !pacing(turn)) confirmed.push(turn);
    else {
      for (const index of held) left.add(index);
      holds.set(turn, held);
    }
  }
  const ids = kept.some((line) => line.id !== undefined);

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

function arrivalsOf(lines: readonly ThreadLine[]): Arrival[] {
  return lines.flatMap((line): Arrival[] => (line.pace ? [{ key: line.pace.key, ready: line.pace.ready, size: line.text.length }] : []));
}

function pacedLines(lines: readonly ThreadLine[], queue: readonly Arrival[], shown: ReadonlySet<string>, atOpen: ReadonlySet<string>): ThreadLine[] {
  let typing = false;
  const drawn = lines.flatMap((line): ThreadLine[] => {
    if (line.pace === undefined) return [line];

    if (shown.has(line.pace.key)) return [{ ...line, state: line.state === "streaming" ? "done" : line.state, ...(atOpen.has(line.pace.key) ? {} : { arrived: true }) }];
    if (typing) return [];
    typing = true;
    return [{ key: line.key, mine: false, text: "", at: line.at, state: "streaming" }];
  });
  if (typing || queue.every((arrival) => shown.has(arrival.key))) return drawn;
  return [...drawn, { key: "pace-typing", mine: false, text: "", at: lines.at(-1)?.at ?? null, state: "streaming" }];
}

function doingWord(turns: readonly Sent[]): string {
  const running = turns.flatMap((turn) => turn.tools ?? []).at(-1)?.step;
  return running === undefined ? W.replying : Object.hasOwn(STEP_WORD, running) ? STEP_WORD[running as ToolStep] : STEP_WORD.other;
}

function settle(box: Outbox, turn: Sent) {
  if (box.window) {
    turn.told = true;
    if (turn.state === "failed") box.window.failed(turn.error);
  }
  box.window?.redraw();
}

export function TalkHead({ agent }: { agent: string }) {
  const { model } = useApp();
  const side = useSideNav();
  const known = model.agents.some((each) => each.id === agent);
  const parts = (
    <>
      {known ? <AgentMark id={agent} /> : null}
      <h1 class="one-line" data-testid="screen-title"><span data-testid={known ? "agent-talk-name" : undefined}>{known ? agentName(model, agent) : W.talk}</span></h1>
    </>
  );
  if (!known || side.agent !== agent) return <div class="talk-head">{parts}</div>;
  return <button type="button" class="talk-head talk-head-open" aria-label={agentName(model, agent)} onClick={() => side.open(agent, { kind: "agent" }, "chat")} data-testid="talk-head-open">{parts}</button>;
}

export function TalkPanelButton({ agent }: { agent: string }) {
  const side = useSideNav();
  if (side.agent !== agent) return null;
  const open = side.stackOf(agent).length > 0;
  return <button type="button" class="tool panel-button" aria-label={W.panel} aria-pressed={open} onClick={() => (open ? side.close(agent) : side.open(agent, { kind: "agent" }, "chat"))} data-testid="talk-panel"><PanelIcon /></button>;
}

export function AgentTalk({ agent, card }: { agent: string; card?: string }) {
  const { model, store } = useApp();

  const [lines, setLines] = useState<readonly ThreadLine[] | null>(null);
  const [flight, setFlight] = useState(NO_FLIGHT);
  const [historyError, setHistoryError] = useState(false);

  const [loaded, setLoaded] = useState(false);
  const drew = useContext(SeenCtx);
  useEffect(() => {
    if (loaded) drew(agent);
  }, [loaded, agent, drew]);
  const [text, setText] = useState("");
  const [afterThis, setAfterThis] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [, redraw] = useState(0);

  const pacing = useRef<{ agent: string; atOpen: ReadonlySet<string>; paced: Paced; queue: readonly Arrival[] } | null>(null);

  const heldByPace = useRef(false);

  const talkChanges = store.talkWindowChanges(agent);
  const readAt = useRef(talkChanges);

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

  const missing = store.status("items") === "ok" && !model.agents.some((each) => each.id === agent);

  const stillPacing = (turn: Sent) => sentLines(turn).some((line) => line.pace !== undefined && (line.text || line.ref) && !pacing.current?.paced.shown.has(line.pace.key));

  const showComplete = () => {
    const current = pacing.current;
    if (current) pacing.current = { ...current, paced: flush(current.queue, current.paced, Date.now()) };
  };

  const read = (first: boolean) => {
    const box = outbox(store.source, agent);
    const token = ++readSeq.current;
    const number = ++box.started;
    const gen = opened.current;
    readAt.current = store.talkWindowChanges(agent);
    return store.source.agentTalkHistory(agent).then((result) => {
      if (gen !== opened.current || token < readApplied.current) return;
      if (result.kind !== "data") {

        if (first) {
          setLines((shown) => shown ?? []);
          if (result.kind === "failed") setHistoryError(true);
        }
        return;
      }
      const kept = keptLines(result.data);

      if (box.turns.some((turn) => unsure(kept, number, turn))) return;
      readApplied.current = token;
      setHistoryError(false);
      setLoaded(true);
      const flight = historyFlight(result.data);
      const ids = new Set(kept.flatMap((line) => (line.id === undefined ? [] : [line.id])));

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

    if (box.turns.some((turn) => turn.state === "failed" && !turn.told)) {
      const broken = box.turns.filter((turn) => turn.state === "failed");
      for (const turn of broken) turn.told = true;
      open.failed(broken.find((turn) => turn.error)?.error);
    }
    read(true);

    return () => {
      if (box.window === open) box.window = null;
      if (!box.window) releaseHeld(store.source, agent);
      else tellRows();
      opened.current += 1;
    };
  }, [agent, store]);

  useEffect(() => {
    if (readAt.current !== talkChanges) read(false);
  }, [agent, store, talkChanges]);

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

  const send = async () => {
    const message = text.trim();
    const queue = afterThis;
    const boxNow = outbox(store.source, agent);
    if (!message || boxNow.turns.some((turn) => turn.state === "sending")) return;
    showComplete();
    setError(null);
    setText("");
    setAfterThis(false);

    const box = boxNow;
    const sentAt = Date.now() / 1000;
    const turn: Sent = { key: `t${++sentKeys}`, message, bubbles: [], state: "sending", id: null, after: box.last, prior: box.turns.at(-1)?.id ?? null, base: box.known, from: null, at: sentAt, replyAt: sentAt, told: false };
    box.turns.push(turn);
    box.window?.redraw();
    const held = box.hasHeld ? box.heldLine : box.lastLine;
    keepLastLine(store.source, agent, firstLine(message));
    const rowAt = box.revision;
    const result = await store.source.agentTalk(agent, { message, after_this: queue, images: [] });
    if (!result.ok) {
      box.turns.splice(box.turns.indexOf(turn), 1);
      if (box.revision === rowAt) keepLastLine(store.source, agent, held);
      const refusal = talkError(result);
      if (box.window) box.window.refused(refusal, message);
      else box.refusal = { line: refusal, message };
      box.window?.redraw();
      return;
    }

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
  const stopTurn = (target: Sent, state: "done" | "failed") => {
    target.state = state;
    target.bubbles = target.bubbles.map((bubble) => ({ ...bubble, open: false }));
  };
  try {
    for await (const event of result.events) {
      switch (event.event) {
        case "talk.started":
          turn.id = event.data.message_id ?? turn.id;
          delivery = deliveryOf(event);
          if (delivery === "steered" && turn.id !== null) keepSteers(agent, [...keptSteers(agent), { id: turn.id, message, at: turn.at }]);
          if (delivery === "steered" || delivery === "queued") {
            turn.state = delivery === "steered" ? "done" : "queued";
            turn.bubbles = [];
          } else openReply();
          box.window?.redraw();
          break;
        case "run.started":
          if (delivery === "queued" || delivery === "steered") {
            if (turn.bubbles.length === 0) turn.bubbles = [OPEN_BUBBLE];
            turn.state = "streaming";
          }
          box.window?.redraw();
          break;
        case "done":
          if (delivery === "steered" && turn.state !== "streaming" && !turn.bubbles.some((bubble) => bubble.text)) {
            const running = box.turns.find((other) => other !== turn && other.state === "streaming");
            if (running) replyFor.set(running, turn);
          }
          break;
        case "report.card": case "message.started": case "assistant.delta": case "assistant.completed": {
          keepDraftFrame(agent, event);
          const next = replyFor.get(turn), live = liveOwner.get(turn);
          let owner: Sent | undefined;
          if ((live || next) && (event.event === "message.started" || handedOff.has(turn))) {
            if (event.event === "message.started") {
              if (!handedOff.has(turn)) {
                handedOff.add(turn);
                turn.bubbles = turn.bubbles.filter((bubble) => bubble.text !== "");
                if (next) liveOwner.set(turn, next);
              } else if (next && live && next !== live) {
                if (live.state === "streaming") stopTurn(live, "done");
                liveOwner.set(turn, next);
              }
            }
            owner = liveOwner.get(turn);
          }
          const target = owner ?? turn;
          if (target.bubbles.length === 0) target.bubbles = [OPEN_BUBBLE];
          if (target.state !== "stopped" && (owner !== undefined || target.state !== "done")) target.state = "streaming";
          target.bubbles = applyAssistantFrame(target.bubbles, event);
          target.replyAt = Date.now() / 1000;
          if (event.event === "assistant.completed" && replySettled(target.bubbles)) {
            target.state = "done";
            settle(box, target);
            keepLastLine(store.source, agent, plainLine(referencesAsSummaries(target.bubbles.at(-1)?.text ?? "")));
          } else box.window?.redraw();
          break;
        }
        case "tool.started": case "tool.completed": case "tool.failed": {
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
          if ("step" in event.data) {
            const call = event.data.call_id, others = (turn.tools ?? []).filter((tool) => tool.call !== call);
            turn.tools = event.event === "tool.started" ? [...others, { call, step: event.data.step }] : others;
            box.window?.redraw();
            tellRows();
          }
          break;
        }
        case "error": failed = true; turn.error = failedLine(event.data); dropDrafts(agent, [turn, liveOwner.get(turn)]); break;
        case "run.failed": failed = true; dropDrafts(agent, [turn, liveOwner.get(turn)]); break;
        case "run.cancelled": cancelled = true; dropDrafts(agent, [turn, liveOwner.get(turn)]); break;
      }
    }
  } catch (reason) {
    failed = true;
    console.warn("agent talk stream ended early", reason);
  }
    turn.tools = [];

    for (const fed of [turn, liveOwner.get(turn)]) if (fed) fed.bubbles = withoutDrafts(fed.bubbles);

    if (turn.bubbles.length > 0 || handedOff.has(turn)) keepHistoryGoing(store.source, agent, false);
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

        keepLastLine(store.source, agent, firstLine(message));
      }
      settle(box, turn);
    } else if (failed) box.window?.failed(turn.error);

    for (const fed of [turn, liveOwner.get(turn)]) if (fed) fed.bubbles = fed.bubbles.map((bubble) => (bubble.open ? { ...bubble, open: false } : bubble));
    box.window?.redraw();
  };

  const stop = () => {
    showComplete();
    redraw((count) => count + 1);
    void store.source.stopAgentTalk(agent);
  };

  const ownDraft = drawsOwnDraft(box.turns);
  const kept = (lines ?? []).filter((line) => !(ownDraft && line.draft));

  const all = withTurns(kept, box.applied, box.turns, stillPacing).lines.filter((line) => line.asked || line.mine || line.text || line.state === "streaming" || line.ref || line.draft || line.pace?.ready === false);
  const now = Date.now();
  const queue = arrivalsOf(all);
  if (pacing.current?.agent !== agent) {
    const opened = flush(queue, { shown: new Set(), at: now }, now);
    pacing.current = { agent, atOpen: opened.shown, paced: opened, queue };
  }
  const step = pace(queue, pacing.current.paced, now);
  pacing.current = { ...pacing.current, paced: step.paced, queue };
  const shown = pacedLines(all, queue, step.paced.shown, pacing.current.atOpen);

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
  if (missing) {
    return (
      <section class="agent-talk" aria-label={W.talkMissing} data-testid="talk-missing">
        <p class="empty">{W.talkMissing}<br /><a class="text-button" href={href({ name: "talks" })} onClick={linkClick}>{W.talk}</a></p>
      </section>
    );
  }
  return (
    <section class="agent-talk" aria-label={`${name} ${W.talk}`} data-testid="agent-talk">
      <div class="agent-talk-turns">
        {lines === null && <p class="empty" data-testid="talk-loading">{W.loading}</p>}
        {shown.length ? <Thread lines={shown} agent={agent} mark={card} /> : historyError ? <p class="empty" data-testid="no-turns">{W.historyFailed}</p> : null}
      </div>
      <TalkField className="agent-talk-form" text={text} onText={setText} onEnter={() => void send()} posting={posting} streaming={streaming} open={posting || streaming || queued} afterThis={afterThis} onAfterThis={() => setAfterThis((on) => !on)} onSend={() => void send()} onStop={stop}>
        {/* Keep inside field bar: sticky phone bar covers siblings below it (lina-app#158). */}
        <DoingLine agent={agent} turn={streaming ? doing : posting ? W.sendWhyBusy : null} />
        <ErrorLine line={error ?? undefined} />
      </TalkField>
    </section>
  );
}
