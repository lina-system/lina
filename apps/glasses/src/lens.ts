import { CreateStartUpPageContainer, ListContainerProperty, ListItemContainerProperty, OsEventTypeList, RebuildPageContainer, TextContainerProperty, type EvenHubEvent, type StartUpPageCreateResult } from "@evenrealities/even_hub_sdk";
import { FINAL_TODOS, type AgentList, type AgentTalkHistory, type Items, type SettingsView } from "../../client/src/api/client";
import { backoffMs } from "../../client/src/data/live";
import type { ReadResult, Source } from "../../client/src/data/source";
import { firstChat } from "../../client/src/model";
import { optionAnswer } from "../../client/src/model/card";
import { PUSH_LINE, W } from "../../client/src/words";
import { conversationOf, cut, optionLabel, ROW_HEIGHT, rowsOf, windowText, type Conversation, type Question } from "./conversation";

export interface LensBridge {
  createStartUpPageContainer(container: CreateStartUpPageContainer): Promise<StartUpPageCreateResult>;
  rebuildPageContainer(container: RebuildPageContainer): Promise<boolean>;
  onEvenHubEvent(callback: (event: EvenHubEvent) => void): () => void;
}
export interface Page { readonly text: string; readonly options: readonly string[] | null; }
export interface View { readonly conversation: Conversation | null; readonly status: string | null; readonly end: number | null; readonly options: boolean; /** The option drawn on the list's first row; -1 until its question's options were first shown. */ readonly first?: number; }

const WIDTH = 576, HEIGHT = 288, TEXT_HEIGHT = 144, ROWS = Math.floor(HEIGHT / ROW_HEIGHT), QUESTION_ROWS = Math.floor(TEXT_HEIGHT / ROW_HEIGHT);

/** How long options that a press opened take no answer: that press may have been meant to read on, and so may the next one. */
const PAUSE_MS = 1000;

const turned = <T,>(list: readonly T[], first = 0): readonly T[] => [...list.slice(first), ...list.slice(0, first)];

export function pageOf(view: View, me: string): Page {
  const { conversation, status } = view;
  if (!conversation) return { text: status ?? W.loading, options: null };
  const { lines, question } = conversation;
  const above = [status, question?.waits && !view.options ? PUSH_LINE.ask : null].filter(Boolean).join("\n");
  const head = above ? `${above}\n\n` : "", room = (rows: number) => rows - (head ? rowsOf(head) - 1 : 0);
  if (question && view.options) return { text: head + cut(question.title, room(QUESTION_ROWS)), options: turned(question.labels, view.first).map(optionLabel) };
  if (!lines.length) return { text: status || W.empty, options: null };
  return { text: head + windowText(lines, Math.min(view.end ?? Infinity, lines.length - 1), room(ROWS), me), options: null };
}

export function containers(page: Page): Pick<CreateStartUpPageContainer, "containerTotalNum" | "textObject" | "listObject"> {
  const text = new TextContainerProperty({ xPosition: 0, yPosition: 0, width: WIDTH, height: page.options ? TEXT_HEIGHT : HEIGHT, containerID: 1, containerName: "talk", content: page.text, isEventCapture: page.options ? 0 : 1 });
  if (!page.options) return { containerTotalNum: 1, textObject: [text] };
  const list = new ListContainerProperty({ xPosition: 0, yPosition: TEXT_HEIGHT, width: WIDTH, height: HEIGHT - TEXT_HEIGHT, containerID: 2, containerName: "options", itemContainer: new ListItemContainerProperty({ itemCount: page.options.length, itemName: [...page.options], isItemSelectBorderEn: 1 }), isEventCapture: 1 });
  return { containerTotalNum: 2, textObject: [text], listObject: [list] };
}

/** The raw payload's field, which the host names `eventType` or `Event_Type`. */
export function field(raw: Record<string, unknown>, name: string): unknown {
  return Object.entries(raw).find(([key]) => key.replaceAll("_", "").toLowerCase() === name.toLowerCase())?.[1];
}

function touchOf(event: EvenHubEvent): { type: OsEventTypeList; index: number } | null {
  const hit = event.listEvent ?? event.textEvent ?? event.sysEvent;
  if (!hit) return null;
  const type = OsEventTypeList.fromJson(hit.eventType);
  // The SDK gives no type for a plain press and for a gesture it does not know: only the raw event tells them apart.
  if (type === undefined && field(event.jsonData ?? {}, "eventType") != null) return null;
  return { type: type ?? OsEventTypeList.CLICK_EVENT, index: event.listEvent?.currentSelectItemIndex ?? 0 };
}

interface Kept { agents: AgentList | null; items: Items | null; ended: Items | null; history: AgentTalkHistory | null; settings: SettingsView | null; }
/** The last answer pressed: `out` while its reply is awaited, `read` once the core was read after it, `unmet` when the connection it was to approve was refused. */
interface Sent { readonly id: string; readonly agent: string | null; status: string | null; out: boolean; read: boolean; unmet: boolean; }
export interface LensHost { setTimeout(handler: () => void, ms: number): unknown; readonly random: () => number; }

export class Lens {
  private view: View = { conversation: null, status: null, end: null, options: true };
  private kept: Kept = { agents: null, items: null, ended: null, history: null, settings: null };
  private me = W.me; private agent: string | null = null; private loads = 0;
  /** Whatever became of its reply, the answer may be recorded: nothing is written before the core is read again (lina#1683). */
  private sent: Sent | null = null;
  private drawn: string | null = null; private draws = 0;
  /** Whether the glasses confirmed the newest page. Until then the lens may show an older one, and a press on its list answers nothing (lina#82). */
  private shown = false;
  /** Whether a press opened the options and their pause is not over. */
  private pausing = false;
  private drawing: Promise<unknown> = Promise.resolve(); private started = false; private cursor: string | null = null; private attempt = 0;
  constructor(private readonly bridge: LensBridge, private readonly source: Source, private readonly host: LensHost = { setTimeout: (h, ms) => setTimeout(h, ms), random: Math.random }) {}
  start(): void { this.bridge.onEvenHubEvent((e) => this.touch(e)); this.draw(); void this.load(); this.connect(); }
  block(status: string): void { this.set({ conversation: null, status }); }
  private set(change: Partial<View>): void { this.view = { ...this.view, ...change }; this.draw(); }

  private draw(): void {
    const page = pageOf(this.view, this.me), key = JSON.stringify(page);
    if (key === this.drawn) return;
    this.drawn = key;
    this.shown = false;
    const run = ++this.draws;
    // The SDK rebuilds only a startup page the glasses accepted, so a refused one is created again.
    const send = async () => (this.started ? this.bridge.rebuildPageContainer(new RebuildPageContainer(containers(page))) : (this.started = (await this.bridge.createStartUpPageContainer(new CreateStartUpPageContainer(containers(page)))) === 0));
    this.drawing = this.drawing.then(send).catch(() => false).then((shown) => {
      if (run !== this.draws) return;
      this.shown = shown;
      if (!shown) this.drawn = null;
      else if (this.pausing) this.host.setTimeout(() => { if (run === this.draws) this.pausing = false; }, PAUSE_MS);
    });
  }

  private async load(): Promise<void> {
    const run = ++this.loads, newest = () => run === this.loads;
    const [agents, settings] = await Promise.all([this.read(this.source.read("agents"), "agents", newest), this.read(this.source.read("settings"), "settings", newest, "", true)]);
    if (!agents || !newest()) return;
    this.me = settings?.person_name || W.me;
    const id = firstChat({ agents: agents.agents }, settings?.lina_agent);
    if (!id) return this.set({ conversation: null, status: W.lensNoAgent });
    const [items, history] = await Promise.all([this.read(this.source.read("items"), "items", newest), this.read(this.source.agentTalkHistory(id), "history", newest, W.historyFailed)]);
    if (!items || !history || !newest()) return;
    // Read as a list, since a read by id counts as the person's view of the item and drops its notice, and after the
    // open items, so that a to-do that ends in between is in one of the two (lina#1683).
    const ended = await this.read(this.source.read("items", FINAL_TODOS), "ended", newest);
    if (!newest()) return;
    // Of a to-do in both lists the later read holds, and the last one given wins: one can end between the two reads, or open again after an ended list that was only kept.
    const conversation = conversationOf(history, ended ? [...items.items, ...ended.items] : [...(this.kept.ended?.items ?? []), ...items.items]), sent = this.sent;
    if (sent && !sent.out) sent.read = true;
    // What it says is about its own question: over another one, or another agent's words, it would be read as theirs.
    if (sent && sent.id !== conversation.question?.id && (!sent.unmet || conversation.question || sent.agent !== id)) sent.status = null;
    this.agent = id;
    const asked = conversation.question?.id !== this.view.conversation?.question?.id;
    // Without the ended to-dos the rest is still shown, under the reason the failed read left.
    this.set({ conversation, status: sent?.status ?? (ended ? null : this.view.status), ...(asked ? { first: this.view.options ? 0 : -1 } : {}) });
  }

  private async read<K extends keyof Kept>(pending: Promise<ReadResult<NonNullable<Kept[K]>>>, key: K, newest: () => boolean, failed: string = W.offline, keepOld = false): Promise<Kept[K]> {
    // "Unchanged" speaks of what was kept when the read was sent: an older read can end in between and keep its own (lina#1683).
    const held = this.kept[key], result = await pending;
    if (result.kind === "data") return (this.kept[key] = result.data);
    if (result.kind === "unchanged" && held) return held;
    if (keepOld) return this.kept[key];
    if (newest()) this.set({ status: result.kind === "failed" && result.denied ? W.lensTokenRefused : failed });
    return null;
  }

  private connect(): void {
    let first = true;
    this.source.changes(this.cursor, {
      message: (m) => {
        this.attempt = 0; const fresh = first || "resync" in m; first = false; this.cursor = m.cursor;
        if (fresh || ("events" in m && m.events.some((e) => e.source === "talk" || e.source === "goals"))) void this.load();
      },
      closed: (refused) => { if (refused) return this.set({ status: W.lensTokenRefused }); this.host.setTimeout(() => this.connect(), backoffMs(this.attempt++, this.host.random)); },
    });
  }

  private touch(event: EvenHubEvent): void {
    // Sends a refused page again; any other is on the lens or on its way.
    this.draw();
    const touch = touchOf(event), conversation = this.view.conversation;
    if (!touch || !conversation) return;
    const { question, lines } = conversation, last = lines.length - 1;
    if (touch.type === OsEventTypeList.CLICK_EVENT && event.listEvent) {
      if (question && this.view.options && this.shown && !this.pausing) void this.answer(question, turned(question.options, this.view.first)[touch.index]);
      return;
    }
    if (question && this.view.options) {
      if (touch.type === OsEventTypeList.DOUBLE_CLICK_EVENT) this.set({ options: false });
      return;
    }
    if (this.sent?.unmet && this.sent.status) this.set({ status: (this.sent.status = null) });
    const end = Math.min(this.view.end ?? last, last);
    // Whoever moves through the conversation stays in it when a question arrives: a press meant to read on must not answer it (lina#82).
    const read = (to: number | null) => this.set({ options: false, end: to });
    if (touch.type === OsEventTypeList.SCROLL_TOP_EVENT) read(Math.max(0, end - 1));
    // The maker's documents disagree on whether text reports a swipe, so a double press and a press reach all a swipe does (lina#82).
    else if (touch.type === OsEventTypeList.DOUBLE_CLICK_EVENT) read(end > 0 ? end - 1 : null);
    // The list's highlight moves by swipe alone and cannot be set: each return puts the next option on the first row.
    else if (touch.type === OsEventTypeList.CLICK_EVENT && question && end === last) {
      this.pausing = true;
      this.set({ options: true, end: null, first: ((this.view.first ?? 0) + 1) % question.options.length });
    } else if (touch.type === OsEventTypeList.SCROLL_BOTTOM_EVENT || touch.type === OsEventTypeList.CLICK_EVENT) read(end + 1 >= last ? null : end + 1);
  }

  private async answer({ id, item }: Question, option: string | undefined): Promise<void> {
    if (option === undefined) return;
    if (this.sent && !this.sent.read) {
      // A reply may never come: the press stops waiting for it and reads what became of the answer.
      this.sent.out = false;
      return this.load();
    }
    const sent: Sent = (this.sent = { id, agent: this.agent, status: null, out: true, read: false, unmet: false });
    const result = await this.source.answer(id, optionAnswer(item, option));
    sent.out = false;
    sent.status = result.ok ? null : (result.detail ?? W.writeFailed);
    // The core can refuse a connection after it recorded the approval, so this is still news when its question is gone.
    sent.unmet = !result.ok && (result.code?.startsWith("connection_") ?? false);
    const refused = !result.ok && result.status !== 0 && result.status !== 409 && result.status < 500;
    // A reply can come after a press gave it up and the core was read: what it says is newer than that read.
    sent.read = refused;
    if ((result.ok || refused) && this.sent === sent && this.view.conversation?.question?.id === id) this.set({ status: sent.status });
    if (!refused) await this.load();
  }
}
