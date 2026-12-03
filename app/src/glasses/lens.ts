import { CreateStartUpPageContainer, ListContainerProperty, ListItemContainerProperty, OsEventTypeList, RebuildPageContainer, TextContainerProperty, type EvenHubEvent, type StartUpPageCreateResult } from "@evenrealities/even_hub_sdk";
import type { AgentList, AgentTalkHistory, Items, SettingsView } from "../api/client";
import { backoffMs } from "../data/live";
import type { ReadResult, Source } from "../data/source";
import { firstChat } from "../model";
import { W } from "../words";
import { conversationOf, cut, optionLabel, ROW_HEIGHT, rowsOf, windowText, type Conversation } from "./conversation";

/** The part of the maker's bridge the lens uses. */
export interface LensBridge {
  createStartUpPageContainer(container: CreateStartUpPageContainer): Promise<StartUpPageCreateResult>;
  rebuildPageContainer(container: RebuildPageContainer): Promise<boolean>;
  onEvenHubEvent(callback: (event: EvenHubEvent) => void): () => void;
}

/** What the lens draws: the text, and the question's options when they hold the touchpad. */
export interface Page {
  readonly text: string;
  readonly options: readonly string[] | null;
}

export interface View {
  readonly conversation: Conversation | null;
  /** The one line that says what blocked: alone with no conversation, above it otherwise. */
  readonly status: string | null;
  /** The index of the newest line shown; null follows the newest line. */
  readonly end: number | null;
  /** The open question's options hold the touchpad; else the conversation does. */
  readonly options: boolean;
}

/** The lens is 576 x 288. With the options under it, the text keeps the top half. */
const WIDTH = 576;
const HEIGHT = 288;
const TEXT_HEIGHT = 144;
const ROWS = Math.floor(HEIGHT / ROW_HEIGHT);
const QUESTION_ROWS = Math.floor(TEXT_HEIGHT / ROW_HEIGHT);

export function pageOf(view: View, me: string): Page {
  const { conversation, status } = view;
  if (!conversation) return { text: status ?? W.loading, options: null };
  const head = status ? `${status}\n\n` : "";
  const room = (rows: number) => rows - (head ? rowsOf(head) - 1 : 0);
  const { lines, question } = conversation;
  if (question && view.options) return { text: head + cut(question.title, room(QUESTION_ROWS)), options: question.options.map(optionLabel) };
  if (!lines.length) return { text: status ? status : W.empty, options: null };
  return { text: head + windowText(lines, Math.min(view.end ?? Infinity, lines.length - 1), room(ROWS), me), options: null };
}

function containers(page: Page): Pick<CreateStartUpPageContainer, "containerTotalNum" | "textObject" | "listObject"> {
  const text = new TextContainerProperty({
    xPosition: 0,
    yPosition: 0,
    width: WIDTH,
    height: page.options ? TEXT_HEIGHT : HEIGHT,
    containerID: 1,
    containerName: "talk",
    content: page.text,
    isEventCapture: page.options ? 0 : 1,
  });
  if (!page.options) return { containerTotalNum: 1, textObject: [text] };
  const list = new ListContainerProperty({
    xPosition: 0,
    yPosition: TEXT_HEIGHT,
    width: WIDTH,
    height: HEIGHT - TEXT_HEIGHT,
    containerID: 2,
    containerName: "options",
    itemContainer: new ListItemContainerProperty({ itemCount: page.options.length, itemName: [...page.options], isItemSelectBorderEn: 1 }),
    isEventCapture: 1,
  });
  return { containerTotalNum: 2, textObject: [text], listObject: [list] };
}

/** A touch on the glasses, from whichever event carried it. A click's type is 0, which the host may leave out. */
function touchOf(event: EvenHubEvent): { type: OsEventTypeList; index: number } | null {
  const hit = event.listEvent ?? event.textEvent ?? event.sysEvent;
  if (!hit) return null;
  const type = OsEventTypeList.fromJson(hit.eventType) ?? OsEventTypeList.CLICK_EVENT;
  return { type, index: event.listEvent?.currentSelectItemIndex ?? 0 };
}

interface Kept {
  agents: AgentList | null;
  items: Items | null;
  history: AgentTalkHistory | null;
  settings: SettingsView | null;
}

export interface LensHost {
  setTimeout(handler: () => void, ms: number): unknown;
  readonly random: () => number;
}

export class Lens {
  private view: View = { conversation: null, status: null, end: null, options: true };
  /** The last answer each read had, kept as it arrives: the source keeps its ETag, so the next read of it may be a 304. */
  private kept: Kept = { agents: null, items: null, history: null, settings: null };
  private me = W.me;
  /** The newest load: only it draws, so one that ends late never draws over a newer snapshot. */
  private loads = 0;
  /** An answer is on its way: presses on the options wait until it and its refresh are done. */
  private answering = false;
  private drawn: string | null = null;
  private drawing: Promise<unknown> = Promise.resolve();
  private started = false;
  private cursor: string | null = null;
  private attempt = 0;

  constructor(
    private readonly bridge: LensBridge,
    private readonly source: Source,
    private readonly host: LensHost = { setTimeout: (handler, ms) => setTimeout(handler, ms), random: Math.random },
  ) {}

  /** Draws, reads the conversation and opens the change stream. */
  start(): void {
    this.bridge.onEvenHubEvent((event) => this.touch(event));
    this.draw();
    void this.load();
    this.connect();
  }

  /** Shows only `status` (the phone keeps no token): nothing is read. */
  block(status: string): void {
    this.set({ conversation: null, status });
  }

  private set(change: Partial<View>): void {
    this.view = { ...this.view, ...change };
    this.draw();
  }

  /** The page goes to the glasses once it differs from the one drawn last, after the draw before it. */
  private draw(): void {
    const page = pageOf(this.view, this.me);
    const key = JSON.stringify(page);
    if (key === this.drawn) return;
    this.drawn = key;
    const first = !this.started;
    this.started = true;
    this.drawing = this.drawing.catch(() => undefined).then((): Promise<unknown> => (first ? this.bridge.createStartUpPageContainer(new CreateStartUpPageContainer(containers(page))) : this.bridge.rebuildPageContainer(new RebuildPageContainer(containers(page)))));
  }

  private async load(): Promise<void> {
    const run = ++this.loads;
    const newest = () => run === this.loads;
    const [agents, settings] = await Promise.all([this.read(this.source.read("agents"), "agents", newest), this.keptSettings(this.source.read("settings"))]);
    if (!agents || !newest()) return;
    this.me = settings?.person_name || W.me;
    const id = firstChat({ agents: agents.agents }, settings?.lina_agent);
    if (!id) {
      this.set({ conversation: null, status: W.lensNoAgent });
      return;
    }
    const [items, history] = await Promise.all([this.read(this.source.read("items"), "items", newest), this.read(this.source.agentTalkHistory(id), "history", newest, W.historyFailed)]);
    if (!items || !history || !newest()) return;
    const conversation = conversationOf(history, items.items);
    const asked = conversation.question?.id !== this.view.conversation?.question?.id;
    this.set({ conversation, status: null, ...(asked ? { options: true } : {}) });
  }

  /**
   * The data a read answered, kept, or the copy kept when it is unchanged. A failure says why on the lens, when this
   * load is still the newest, and answers null.
   */
  private async read<K extends keyof Kept>(pending: Promise<ReadResult<NonNullable<Kept[K]>>>, key: K, newest: () => boolean, failed: string = W.offline): Promise<Kept[K]> {
    const result = await pending;
    if (result.kind === "data") {
      this.kept[key] = result.data;
      return result.data;
    }
    if (result.kind === "unchanged" && this.kept[key]) return this.kept[key];
    if (newest()) this.set({ status: result.kind === "failed" && result.denied ? W.lensTokenRefused : failed });
    return null;
  }

  private async keptSettings(pending: Promise<ReadResult<SettingsView>>): Promise<SettingsView | null> {
    const result = await pending;
    if (result.kind === "data") this.kept.settings = result.data;
    return this.kept.settings;
  }

  private connect(): void {
    let first = true;
    this.source.changes(this.cursor, {
      message: (message) => {
        this.attempt = 0;
        // A connection that opens says the core answers again: what it missed, or a read that failed meanwhile, is read now.
        const fresh = first || "resync" in message;
        first = false;
        this.cursor = message.cursor;
        if (fresh || ("events" in message && message.events.some((event) => event.source === "talk" || event.source === "work"))) void this.load();
      },
      closed: (refused) => {
        if (refused) {
          this.set({ status: W.lensTokenRefused });
          return;
        }
        const wait = backoffMs(this.attempt, this.host.random);
        this.attempt += 1;
        this.host.setTimeout(() => this.connect(), wait);
      },
    });
  }

  private touch(event: EvenHubEvent): void {
    const touch = touchOf(event);
    const conversation = this.view.conversation;
    if (!touch || !conversation) return;
    const { question, lines } = conversation;
    const last = lines.length - 1;
    if (question && this.view.options) {
      if (touch.type === OsEventTypeList.CLICK_EVENT && event.listEvent && !this.answering) void this.answer(question.id, question.options[touch.index]);
      else if (touch.type === OsEventTypeList.DOUBLE_CLICK_EVENT) this.set({ options: false });
      return;
    }
    const end = Math.min(this.view.end ?? last, last);
    if (touch.type === OsEventTypeList.SCROLL_TOP_EVENT) this.set({ end: Math.max(0, end - 1) });
    else if (touch.type === OsEventTypeList.SCROLL_BOTTOM_EVENT) this.set({ end: end + 1 >= last ? null : end + 1 });
    else if (touch.type === OsEventTypeList.CLICK_EVENT && question) this.set({ options: true, end: null });
  }

  private async answer(id: string, option: string | undefined): Promise<void> {
    if (option === undefined) return;
    this.answering = true;
    try {
      const result = await this.source.answer(id, { option });
      // The question changed meanwhile (answered elsewhere, or a newer one drawn): its answer's result says nothing now.
      if (this.view.conversation?.question?.id !== id) return;
      if (!result.ok) {
        this.set({ status: result.detail ?? W.writeFailed });
        return;
      }
      this.set({ status: null });
      await this.load();
    } finally {
      this.answering = false;
    }
  }
}
