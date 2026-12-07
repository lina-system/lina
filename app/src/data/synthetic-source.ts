import { BOARD_BASE, NOTICE_PAGE, SETTINGS_HISTORY, type ApprovalDecision, type ApprovalResolved, type AgentTalkEvent, type AgentTalkHistory, type Answer, type ChangeEvent, type ChangeMessage, type DeskTree, type DeviceAsk, type Item, type Items, type NewItem, type NewTitle, type Notice, type NoticeUnread, type PushKey, type PushRemoveRequest, type PushRemoveResult, type PushSubscriptionRequest, type PushSubscriptionResult, type RouteName, type Routes, type Settings, type SettingsAuditLine, type SettingsModel, type SettingsPatch, type SettingsWritten, type TalkEvent, type TalkRequest, type TodoItem } from "../api/client";
import { editedReport, REPORT_IDS, reportImageData, reportMessages, reportOf, SLOW_IMAGE_MS, summaryOf, syntheticReports } from "../fixtures/reports";
import { CARD_IDS, generateScene, SYNTHETIC_OWNER, SYNTHETIC_SEED, type Scene, type SettingsVariant } from "../fixtures/synthetic";
import { compareNotices, olderThan } from "../model/notice";
import { mergePatch } from "../model/settings";
import { currentSettings, historyView, invalidDetail, modelsView, revisionOf, settingsView, validate, writeRevision } from "./synthetic-settings";
import { base64UrlBytes, type PushManagerLike, type PushSubscriptionLike } from "../push";
import { nowSeconds, type AgentTalkResult, type DeskFile, type ReportImage, type ChangeHandlers, type ChangeSocket, type ReadResult, type Source, type TalkResult, type WriteResult } from "./source";

/**
 * The rows an `items` read answers with: the open rows, for `final:<limit>` the newest `limit` closed ones, for
 * `conversation:<id>` every row of that conversation.
 */
function itemsBody(rows: readonly Item[], id?: string): Routes["items"] {
  const closed = (row: Item) => row.state === "done" || row.state === "dropped";
  if (id === undefined) return { items: rows.filter((row) => !closed(row)) };
  if (id.startsWith("conversation:")) return { items: rows.filter((row) => row.conversation_id === id.slice("conversation:".length)) };
  const limit = Number(id.split(":")[1]);
  return { items: rows.filter(closed).sort((a, b) => b.since - a.since).slice(0, limit) };
}

function bodyOf(scene: Scene, name: RouteName, id?: string): unknown {
  switch (name) {
    case "approvals":
      return { approvals: [], biometric: false };
    case "items":
      return itemsBody(scene.rows, id);
    case "item":
      return scene.rows.find((row) => row.id === id);
    case "agents":
      return scene.agents;
    case "settings":
      return settingsView(scene.settings, Math.floor(nowSeconds()));
    case "settingsHistory":
      return historyView(scene.settings, Number(id ?? SETTINGS_HISTORY.recent), Math.floor(nowSeconds()));
    case "settingsModels":
      return modelsView(scene.settings, Math.floor(nowSeconds()));
    case "devices":
      return scene.devices;
    case "report": {
      const [report, version] = (id ?? "").split("@");
      const found = scene.reports[report];
      return (found && reportOf(found, version ? Number(version) : undefined)) ?? undefined;
    }
    case "reports":
      return { reports: Object.values(scene.reports).filter((report) => report.summary.item_id === id).map(summaryOf) };
    case "desk":
      return DESK;
    case "notices":
      return noticePage(scene.notices, id);
  }
}

function noticePage(notices: readonly Notice[], id?: string): { notices: Notice[]; unread: number } | undefined {
  const ordered = [...notices].sort(compareNotices);
  const unread = ordered.filter((notice) => !notice.read).length;
  if (id === undefined) return { notices: ordered.slice(0, NOTICE_PAGE), unread };
  if (!id.startsWith("before:")) return undefined;
  const cursor = ordered.find((notice) => notice.id === id.slice("before:".length));
  if (!cursor) return undefined;
  return { notices: ordered.filter((notice) => olderThan(notice, cursor)).slice(0, NOTICE_PAGE), unread };
}

const PERSON = { kind: "person", name: "Owner" } as const;
const AGENT = { kind: "agent", name: "LINA" } as const;

/** A synthetic Desk file, as the tree read gives one. */
function file(path: string, size: number, changed_at: number, changed_by: { kind: "person" | "agent"; name: string }) {
  return { path, kind: "file" as const, size, changed_at, changed_by };
}

/** The synthetic Desk (lina-app#78): an area with a folder in a folder and a large file, a second area, and the inbox with goal G1's folder (lina-app#439). */
const DESK: DeskTree = {
  areas: [
    { area: "home", repos: [{ repo: "home", entries: [file("list.md", 412, 1_796_400_000, PERSON)] }] },
    {
      area: "studio",
      repos: [
        {
          repo: "studio",
          entries: [
            { path: "media", kind: "folder", changed_at: 1_796_300_000 },
            file("media/session.wav", 48_000_000, 1_796_300_000, PERSON),
            { path: "notes", kind: "folder", changed_at: 1_796_500_000 },
            { path: "notes/mix", kind: "folder", changed_at: 1_796_500_000 },
            file("notes/mix/take-1.txt", 1_204, 1_796_500_000, AGENT),
            file("notes/plan.md", 2_310, 1_796_200_000, PERSON),
            file("readme.md", 640, 1_796_100_000, PERSON),
          ],
        },
      ],
    },
  ],
  inbox: {
    repo: "inbox",
    entries: [
      {
        path: "G1",
        kind: "folder",
        changed_at: 1_796_450_000,
        goal: { id: "G1", title: "릴리스 노트 정리", started_at: 1_796_000_000, state: "open" },
      },
      file("G1/changes.md", 3_120, 1_796_450_000, AGENT),
      file("quote.pdf", 86_000, 1_796_350_000, PERSON),
    ],
  },
};

/** A one-page PDF with one line of ASCII text, its cross-reference offsets counted from the bytes before each object. */
function syntheticPdf(line: string): string {
  const stream = `BT /F1 20 Tf 72 760 Td (${line}) Tj ET`;
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
  ];
  let pdf = "%PDF-1.4\n";
  const offsets = objects.map((body, index) => {
    const at = pdf.length;
    pdf += `${index + 1} 0 obj\n${body}\nendobj\n`;
    return at;
  });
  const xref = pdf.length;
  const entries = offsets.map((at) => `${String(at).padStart(10, "0")} 00000 n \n`).join("");
  return `${pdf}xref\n0 ${objects.length + 1}\n0000000000 65535 f \n${entries}trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
}

/** The synthetic Desk's files, by repository and path; session.wav is a large file the core gives no address for. */
const DESK_TEXTS: Readonly<Record<string, readonly [type: string, text: string]>> = {
  "home/list.md": ["text/markdown", "- 우유\n- 전구\n"],
  "studio/notes/plan.md": ["text/markdown", "# 녹음 계획\n\n- 드럼 먼저\n- 보컬은 마지막\n\n| 곡 | 테이크 |\n| --- | ---: |\n| 첫 곡 | 3 |\n| 둘째 곡 | 5 |\n"],
  "studio/notes/mix/take-1.txt": ["text/plain", "take 1\nvocal -3 dB\ndrums +1 dB\n"],
  "studio/readme.md": ["text/markdown", "녹음 파일과 메모.\n"],
  "inbox/G1/changes.md": ["text/markdown", "# 변경 목록\n\n- 검색 속도 개선\n- 결제 오류 문구\n"],
  "inbox/quote.pdf": ["application/pdf", syntheticPdf("Studio quote: 2 days, mix included")],
};

/** `&reports=demo` (lina-app#50, #83, #114): the synthetic reports (src/fixtures/reports.ts), the long one on k-101; the first agent's window holds the lines that sent them. */
export function reportsScene(scene: Scene): Scene {
  return { ...scene, reports: syntheticReports(scene.now, scene.agents.agents.map((agent) => agent.id), { item: "k-101" }) };
}

/** The goal G1's own conversation, which its item talk reads back (lina-app#337). */
function goalMessages(at: number): AgentTalkHistory["messages"] {
  return [
    { id: "goal-G1-ask", role: "user", content: "이번 릴리스 노트는 어디까지 정리됐어요?", timestamp: at },
    { id: "goal-G1-reply", role: "assistant", content: "변경 목록은 모았고, 항목별 설명을 쓰고 있어요.", timestamp: at + 60 },
    { id: "goal-G1-more", role: "user", content: "깨지는 변경은 맨 위에 올려 주세요.", timestamp: at + 120 },
  ];
}

/** `&cards=demo` (lina-app#293): one report beside the card rows, so a report card can stand in the first agent's window. */
function cardsScene(scene: Scene): Scene {
  const reports = syntheticReports(scene.now, scene.agents.agents.map((agent) => agent.id), { item: "k-101" });
  return { ...scene, reports: { ...scene.reports, [REPORT_IDS.long]: reports[REPORT_IDS.long] } };
}

/** The first agent's window in `&cards=demo`: a card per item (CARD_IDS) and the report, between ordinary lines, the open questions newest. The last line is the person's words pointing at the first goal (lina-app#336). */
function cardMessages(agent: string, at: number): AgentTalkHistory["messages"] {
  const card = (id: string, timestamp: number) => ({ id: `card-${id}`, role: "assistant" as const, content: "", timestamp, ref: { kind: "item" as const, id } });
  const said = (id: string, role: "user" | "assistant", text: string, timestamp: number) => ({ id: `${id}-${agent}`, role, content: role === "user" ? `${APP_FIRST_LINE}\n${text}` : text, timestamp });
  return [
    said("cards-ask", "user", "이번 주에 할 일 정리해 줘요.", at),
    said("cards-reply", "assistant", "네, 하나씩 올려 둘게요.", at + 60),
    ...CARD_IDS.goals.map((id, index) => card(id, at + 120 + index * 10)),
    card(CARD_IDS.todo, at + 180),
    { id: `report-${REPORT_IDS.long}`, role: "assistant" as const, content: "읽어만 보시면 돼요.", timestamp: at + 240, ref: { kind: "report" as const, id: REPORT_IDS.long } },
    said("cards-more", "user", "사진첩은 어떻게 돼요?", at + 300),
    said("cards-more-reply", "assistant", "정할 게 몇 가지 있어요.", at + 360),
    card(CARD_IDS.ended, at + 400),
    card(CARD_IDS.answered, at + 410),
    ...CARD_IDS.questions.map((id, index) => card(id, at + 420 + index * 10)),
    { id: `point-goal-${agent}`, role: "user" as const, content: `${APP_FIRST_LINE}\n제목을 견적 양식으로 바꿔 주세요`, timestamp: at + 500, ref: { kind: "item" as const, id: CARD_IDS.goals[0] } },
  ];
}

/**
 * How the synthetic core takes settings writes (`&settings=`): this device may only read them, no revision was ever
 * written, or another device writes just before this page's first write, which the core then refuses as stale (412).
 */
export type SettingsScript = SettingsVariant | "stale" | "race";

/** Who the synthetic core says wrote from this page, and from the other device of `&settings=stale`. */
export const SETTINGS_WRITER = { principal: SYNTHETIC_OWNER.id, device: "나침반", other: "먹물" } as const;

/** A settings write drawn over another revision than the one read last: stale, and not sent, like HttpSource. */
const NOT_THE_READ: WriteResult<never> = { ok: false, status: 412, detail: null };

/** Milliseconds between two frames of the synthetic talk stream. */
export const TALK_FRAME_MS = 400;

/** The synthetic agent's reply to any message, in the pieces it streams. */
export const TALK_REPLY_DELTAS = ["네, 확인했어요. ", "입력 폼 간격부터 ", "맞추고 오늘 안에 ", "다시 알려 드릴게요."] as const;

/** How the synthetic gateway refuses a turn (`&talk=busy|down|none`): busy 429, down 503, no owning agent 409. */
export type TalkRefusal = "busy" | "down" | "none";

/** What the gateway answers: its status, and the `error.code` of a JSON body (none on 429, whose body is its own). */
const TALK_REFUSED: Record<TalkRefusal, { status: number; code: string | null }> = {
  busy: { status: 429, code: null },
  down: { status: 503, code: "gateway_unreachable" },
  none: { status: 409, code: "no_owning_agent" },
};

/**
 * Wait `ms`, or return early when `stop` aborts (the owner stopped the turn). `signal` aborting still rejects, so a
 * reader that went away does not look like a stop.
 */
function wait(ms: number, signal?: AbortSignal, stop?: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    if (stop?.aborted) return resolve();
    if (signal?.aborted) return reject(signal.reason);
    const timer = setTimeout(finish, ms);
    const onCaller = () => {
      clearTimeout(timer);
      stop?.removeEventListener("abort", onStop);
      reject(signal?.reason);
    };
    const onStop = () => finish();
    function finish() {
      clearTimeout(timer);
      signal?.removeEventListener("abort", onCaller);
      stop?.removeEventListener("abort", onStop);
      resolve();
    }
    signal?.addEventListener("abort", onCaller, { once: true });
    stop?.addEventListener("abort", onStop, { once: true });
  });
}

/** The one turn in flight for an agent's app conversation, shared by the window and a to-do's 대화. */
interface TalkLane {
  readonly controller: AbortController;
  readonly done: Promise<void>;
  settle: () => void;
  stopped: boolean;
  closed: boolean;
}

const talkLanes = new WeakMap<Scene, Map<string, TalkLane>>();

function talkLanesOf(scene: Scene): Map<string, TalkLane> {
  let lanes = talkLanes.get(scene);
  if (!lanes) talkLanes.set(scene, (lanes = new Map()));
  return lanes;
}

function openTalkLane(scene: Scene, agent: string): TalkLane {
  let settle!: () => void;
  const done = new Promise<void>((resolve) => {
    settle = resolve;
  });
  const lane: TalkLane = { controller: new AbortController(), done, settle, stopped: false, closed: false };
  talkLanesOf(scene).set(agent, lane);
  return lane;
}

function closeTalkLane(scene: Scene, agent: string, lane: TalkLane): void {
  if (lane.closed) return;
  lane.closed = true;
  const lanes = talkLanesOf(scene);
  if (lanes.get(agent) === lane) lanes.delete(agent);
  lane.settle();
}

/** `run.cancelled` then `done`. Item talk's event type has no `delivery`, so a steered or queued start is the same shape with the field added. */
function withDelivery(event: TalkEvent, delivery: "steered" | "queued"): TalkEvent {
  if (event.event !== "talk.started") return event;
  return { ...event, data: { ...event.data, delivery } } as unknown as TalkEvent;
}

function cancelledFrames<E extends { event: string; data: object }>(session: string, run: string, ts: number): E[] {
  return [
    { event: "run.cancelled", data: { session_id: session, run_id: run, seq: 1, ts, message_id: `stop-${run}` } },
    { event: "done", data: { session_id: session, run_id: run, seq: 2, ts } },
  ] as unknown as E[];
}

/** Play `frames` one `TALK_FRAME_MS` apart. A stop yields `run.cancelled` and `done` instead of the frames still left. */
async function* playTurn<E extends { event: string; data: object }>(scene: Scene, agent: string, frames: readonly E[], lane: TalkLane, signal: AbortSignal | undefined, onFrame?: (frame: E) => void): AsyncGenerator<E> {
  const seed = frames.find((frame) => frame.event === "run.started") ?? frames[0];
  const data = seed?.data as { session_id?: string; run_id?: string; ts?: number } | undefined;
  const session = data?.session_id ?? `app-${agent}`;
  const run = data?.run_id ?? `run-${agent}-stop`;
  const ts = typeof data?.ts === "number" ? data.ts : 0;
  const stopped = () => cancelledFrames<E>(session, run, ts);
  try {
    for (const frame of frames) {
      await wait(TALK_FRAME_MS, signal, lane.controller.signal);
      if (lane.stopped) {
        yield* stopped();
        return;
      }
      onFrame?.(frame);
      yield frame;
    }
  } catch (error) {
    if (lane.stopped) {
      yield* stopped();
      return;
    }
    throw error;
  } finally {
    closeTalkLane(scene, agent, lane);
  }
}

/** The frames the core relays for one turn, in its order: talk.started, the gateway's run, talk.carried after the reply, done. */
export function syntheticTalkFrames(item: { id: string; title: string }, agent: string, message: string, ts: number, suffix = ""): TalkEvent[] {
  const session = `app-${agent}`;
  const run = `run-${item.id}-${ts}${suffix}`;
  const messageId = `msg-${item.id}-${ts}${suffix}`;
  let seq = 0;
  const frame = () => ({ session_id: session, run_id: run, seq: (seq += 1), ts });
  return [
    { event: "talk.started", data: { item: { id: item.id, title: item.title }, agent, session_id: session, message_id: `user-${item.id}-${ts}${suffix}` } },
    { event: "run.started", data: { ...frame(), user_message: { role: "user", content: message } } },
    { event: "message.started", data: { ...frame(), message: { id: messageId, role: "assistant" } } },
    ...TALK_REPLY_DELTAS.map((delta): TalkEvent => ({ event: "assistant.delta", data: { ...frame(), message_id: messageId, delta } })),
    { event: "assistant.completed", data: { ...frame(), message_id: messageId, content: TALK_REPLY_DELTAS.join("") } },
    { event: "talk.carried", data: { agent, item: item.id } },
    { event: "run.completed", data: { ...frame(), message_id: messageId } },
    { event: "done", data: frame() },
  ];
}

/** The synthetic agent's reply in the owner's own window on it, in the pieces it streams. */
export const AGENT_REPLY_DELTAS = ["네, 보고 있어요. ", "지금 하는 일을 ", "정리해서 바로 ", "알려 드릴게요."] as const;

/** The first line the core puts on the owner's turns in that window (lina#482). */
export const APP_FIRST_LINE = "[LINA app]";

/** The frames of one turn in the owner's window on an agent: like a to-do's, with no item and nothing carried. */
export function syntheticAgentTalkFrames(agent: string, message: string, ts: number, suffix = ""): AgentTalkEvent[] {
  const session = `app-${agent}`;
  const run = `run-${agent}-${ts}${suffix}`;
  const messageId = `msg-${agent}-${ts}${suffix}`;
  let seq = 0;
  const frame = () => ({ session_id: session, run_id: run, seq: (seq += 1), ts });
  return [
    { event: "talk.started", data: { agent, session_id: session, message_id: `user-${agent}-${ts}${suffix}` } },
    { event: "run.started", data: { ...frame(), user_message: { role: "user", content: message } } },
    { event: "message.started", data: { ...frame(), message: { id: messageId, role: "assistant" } } },
    ...AGENT_REPLY_DELTAS.map((delta): AgentTalkEvent => ({ event: "assistant.delta", data: { ...frame(), message_id: messageId, delta } })),
    { event: "assistant.completed", data: { ...frame(), message_id: messageId, content: AGENT_REPLY_DELTAS.join("") } },
    { event: "run.completed", data: { ...frame(), message_id: messageId } },
    { event: "done", data: frame() },
  ];
}

/** Each scene's write count: a source answers "unchanged" while the scene has not changed since it served a route. */
const versions = new WeakMap<Scene, number>();

/** How often the synthetic stream sends what changed, like the core's batch interval. */
export const STREAM_TICK_MS = 300;
/** Events the synthetic stream keeps; a `since` older than that gets a resync, like the core's kept history. */
export const STREAM_HISTORY = 200;
/** `&live=drop`: the first connection drops this long after it opens, and another device writes meanwhile. */
export const STREAM_DROP_AFTER_MS = 3_000;
/** `&live=resync`: one resync this long after the first connection opens. */
export const STREAM_RESYNC_AFTER_MS = 2_000;

/** `&live=token`: the core restarts with a new session token this long after the first connection opens. */
export const STREAM_RESTART_AFTER_MS = 3_000;

/** `&live=talk`: another device sends the first agent a message this long after the first connection opens. */
export const STREAM_TALK_AFTER_MS = 3_000;

/** The item another device adds on `&live=drop`. */
export const OTHER_DEVICE_ITEM = "청구서 보내기";

/** The message another device sends on `&live=talk`. */
export const OTHER_DEVICE_MESSAGE = "배포 순서는 정해졌어요?";

/**
 * How the synthetic stream behaves (`&live=`): as the core, refusing every connection, dropping once, one resync,
 * a core restart that hands out a new session token while another device writes, or another device's talk turn.
 */
export type StreamScript = "ok" | "down" | "drop" | "resync" | "token" | "talk";

/** Each scene's change log, shared by every source on it like the core's stores: `total` events so far. */
interface ChangeLog {
  readonly epoch: number;
  total: number;
  readonly events: ChangeEvent[];
}
const logs = new WeakMap<Scene, ChangeLog>();
let epochs = 0;

function logOf(scene: Scene): ChangeLog {
  let log = logs.get(scene);
  if (!log) {
    log = { epoch: (epochs += 1), total: 0, events: [] };
    logs.set(scene, log);
  }
  return log;
}

function cursorOf(log: ChangeLog, at: number): string {
  return `s.${log.epoch}.${at}`;
}

/** The position a cursor names in this log, or null when it is not this log's or no longer kept. */
function positionOf(log: ChangeLog, cursor: string): number | null {
  const match = /^s\.(\d+)\.(\d+)$/.exec(cursor);
  if (!match || Number(match[1]) !== log.epoch) return null;
  const at = Number(match[2]);
  return at > log.total || at < log.total - log.events.length ? null : at;
}

/** Each agent's app conversation, as its gateway keeps it: one per scene, so every device on it reads the same. */
const agentTalksOf = new WeakMap<Scene, Map<string, AgentTalkHistory["messages"]>>();

function eventsAfter(log: ChangeLog, at: number): ChangeEvent[] {
  return log.events.slice(log.events.length - (log.total - at));
}

/** One connection of the synthetic stream, as verify.mjs reads it: what it resumed from and what it got first. */
export interface StreamConnection {
  readonly since: string | null;
  first: "tail" | "missed" | "resync" | "refused" | "denied";
  missed: number;
  open: boolean;
}

interface Connection {
  readonly handlers: ChangeHandlers;
  readonly record: StreamConnection;
  at: number;
  timer: ReturnType<typeof setInterval> | null;
  resync: boolean;
  closed: boolean;
}

/** The synthetic core's public VAPID key: a real P-256 point whose private half was never kept. */
export const SYNTHETIC_PUSH_KEY = "BPkTOtYKP-jDfBYNqtOrQaKFX_KfJI3EtwD82LPKIPadvD4wW3jXqRXfGTDYvnX9VdTs8mJIRKCvV_80hq2OkUc"; // gitleaks:allow (a public key)

/** The push service hosts the core takes an endpoint on (push-client.yaml savePushSubscription). */
const PUSH_HOSTS = [/(^|\.)push\.apple\.com$/, /^fcm\.googleapis\.com$/, /(^|\.)push\.services\.mozilla\.com$/, /(^|\.)notify\.windows\.com$/];

/** A subscription the synthetic push service handed out: an endpoint on a known host and keys of the right sizes. */
class SyntheticSubscription implements PushSubscriptionLike {
  constructor(
    readonly endpoint: string,
    private readonly dropped: (subscription: SyntheticSubscription) => void,
  ) {}

  toJSON(): PushSubscriptionJSON {
    // 65 bytes from 0x04 (an uncompressed P-256 point's length and prefix) and a 16-byte secret.
    return { endpoint: this.endpoint, expirationTime: null, keys: { p256dh: `B${"A".repeat(86)}`, auth: "A".repeat(22) } };
  }

  async unsubscribe(): Promise<boolean> {
    this.dropped(this);
    return true;
  }
}

/**
 * The browser's push service in a synthetic run, where headless Chromium has none: `subscribe` hands out a made-up
 * endpoint on the Google host, and `rotate` stands for the push service changing it.
 */
export class SyntheticPushManager implements PushManagerLike {
  private current: SyntheticSubscription | null = null;
  private next = 1;

  async getSubscription(): Promise<PushSubscriptionLike | null> {
    return this.current;
  }

  async subscribe(options: { userVisibleOnly: true; applicationServerKey: Uint8Array }): Promise<PushSubscriptionLike> {
    if (options.applicationServerKey.length !== 65) throw new DOMException("applicationServerKey is not a P-256 public key", "InvalidAccessError");
    this.current ??= this.make();
    return this.current;
  }

  rotate(): void {
    this.current = this.make();
  }

  private make(): SyntheticSubscription {
    return new SyntheticSubscription(`https://fcm.googleapis.com/fcm/send/synthetic-${this.next++}`, (subscription) => {
      if (this.current === subscription) this.current = null;
    });
  }
}

/** The synthetic core's push store, as verify.mjs reads it (`window.__linaPush`). */
export interface SyntheticPush {
  readonly enabled: boolean;
  readonly subscriptions: Map<string, PushSubscriptionRequest>;
  saves: number;
  removes: number;
}

function work(kind: string, id: string): Omit<ChangeEvent, "at"> {
  return { source: "work", kind, id };
}

function fail(status: number, detail: string, code?: string): WriteResult<never> {
  return { ok: false, status, detail, code };
}

function noonYesterdaySeconds(): number {
  const at = new Date(nowSeconds() * 1000);
  at.setDate(at.getDate() - 1);
  at.setHours(12, 0, 0, 0);
  return Math.floor(at.getTime() / 1000);
}

/**
 * Serves the synthetic scene like the core does: data on the first read of a route, then "unchanged" until a write
 * changes the scene. It keeps its own copy of the scene and applies the owner's writes to it the way the core applies
 * them to the record, so drives and captures go through the same screens and requests as on a live core.
 */
export class SyntheticSource implements Source {
  readonly scene: Scene;
  private readonly served = new Map<string, number>();
  private readonly talkRefusal: TalkRefusal | null;
  /** `&reports=demo`: the first agent's window holds the lines that sent the synthetic reports. */
  private readonly reportsDemo: boolean;
  /** `&todos=list`: each agent's window holds the card of each of its open goals and to-dos, as the core writes them (lina-app#295). */
  private readonly todoCards: boolean;
  /** `&cards=demo`: the card rows, their cards in the first agent's window, and a typed line answers its open question. */
  private readonly cardsDemo: boolean;
  /** `&chats=demo`: the first and the third agent have a last message (lina-app#514). */
  private readonly chatsDemo: boolean;
  /** The owner's window on each agent, as its gateway keeps it: the first agent has two earlier turns, the rest none. */
  get agentTalks(): Map<string, AgentTalkHistory["messages"]> {
    let talks = agentTalksOf.get(this.scene);
    if (!talks) agentTalksOf.set(this.scene, (talks = new Map()));
    return talks;
  }
  private readonly connections = new Set<Connection>();
  private readonly script: StreamScript;
  private streamDown: boolean;
  /** Every connection opened and every snapshot read, for verify.mjs and the tests. */
  readonly stream: StreamConnection[] = [];
  reads = 0;
  /** `&live=token`: the core no longer takes the token this page holds, so its reads answer 401 and its stream is refused. */
  private tokenRefused = false;
  /** `&push=off`: the core has no VAPID key. */
  readonly push: SyntheticPush;
  readonly pushManager = new SyntheticPushManager();
  /** The revision of the settings this page read last: what its If-Match names. */
  private settingsRead: string | null = null;
  /** Distinguishes two messages sent in the same second so their history ids do not collide. */
  private talkSerial = 0;
  /** `&settings=stale`: another device still has to write before this page's first write. */
  private staleNext: boolean;
  /** `&settings=race`: another device still has to write right after this page's first write lands. */
  private raceNext: boolean;
  /** Every settings write this page sent, refused ones too, for verify.mjs and the tests. */
  readonly settingsWrites: { kind: "patch" | "rollback"; ifMatch: string | null; status: number }[] = [];

  /** `scene` shares another source's copy, like a second device reading the same core. */
  constructor(options: { seed?: number; now?: number; manyTodos?: boolean; delegatedTodos?: boolean; manyFinished?: boolean; todoList?: boolean; scene?: Scene; talk?: TalkRefusal | null; live?: StreamScript; pushOff?: boolean; settings?: SettingsScript | null; reports?: boolean; cards?: boolean; chats?: boolean } = {}) {
    this.reportsDemo = options.reports ?? false;
    this.todoCards = options.todoList ?? false;
    this.cardsDemo = options.cards ?? false;
    this.chatsDemo = options.chats ?? false;
    this.staleNext = options.settings === "stale";
    this.raceNext = options.settings === "race";
    this.talkRefusal = options.talk ?? null;
    this.push = { enabled: !options.pushOff, subscriptions: new Map(), saves: 0, removes: 0 };
    this.script = options.live ?? "ok";
    this.streamDown = this.script === "down";
    const scene =
      options.scene ??
      generateScene(options.seed ?? SYNTHETIC_SEED, {
        now: Math.floor(options.now ?? nowSeconds()),
        manyTodos: options.manyTodos,
        delegatedTodos: options.delegatedTodos,
        manyFinished: options.manyFinished,
        todoList: options.todoList,
        cards: this.cardsDemo,
        chats: this.chatsDemo,
        settings: options.settings === "stale" || options.settings === "race" ? null : options.settings,
      });
    const reported = this.reportsDemo ? reportsScene(scene) : scene;
    this.scene = this.cardsDemo ? cardsScene(reported) : reported;
  }

  async reportImage(id: string, position: number): Promise<ReportImage> {
    const report = this.scene.reports[id];
    // The slow report's first image comes late, after the others (lina-app#274).
    if (report && id === REPORT_IDS.slow && position === 0) await new Promise((resolve) => setTimeout(resolve, SLOW_IMAGE_MS));
    const url = report ? reportImageData(position, report.imageRevision ?? 0) : null;
    return url ? { ok: true, url, release: () => {} } : { ok: false, status: 404 };
  }

  async deskFile(repo: string, path: string): Promise<DeskFile> {
    const key = `${repo}/${path}`;
    if (key === "studio/media/session.wav") return { ok: true, kind: "large", size: 734003200, url: null };
    const found = DESK_TEXTS[key];
    if (!found) return { ok: false, status: 404 };
    const blob = new Blob([found[1]], { type: found[0] });
    return { ok: true, kind: "bytes", size: blob.size, blob };
  }

  /** A run's uploaded file: a large file with no address, for any artifact a run of the scene names. */
  async runFile(run: string, name: string): Promise<DeskFile> {
    const known = this.scene.rows.some((item) => item.kind === "task" && item.task.runs.some((each) => each.run === run && each.artifacts.includes(name)));
    return known ? { ok: true, kind: "large", size: 245760, url: null } : { ok: false, status: 404 };
  }

  async picture(path: string): Promise<ReportImage> {
    const drawn = { ok: true as const, url: "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'/%3E", release: () => {} };
    if (path === `${BOARD_BASE}/person/avatar`) return this.scene.settings.personPicture ? drawn : { ok: false, status: 404 };
    const prefix = `${BOARD_BASE}/agents/`;
    const suffix = "/avatar";
    if (path.startsWith(prefix) && path.endsWith(suffix)) {
      const id = decodeURIComponent(path.slice(prefix.length, -suffix.length));
      const agent = this.scene.agents.agents.find((each) => each.id === id);
      if (agent && (agent as { avatar?: true }).avatar === true) return drawn;
    }
    return { ok: false, status: 404 };
  }

  /**
   * The report's image files change and nothing else (verify.mjs, `window.__linaReportElsewhere`): the core's `reports`
   * event as a Desk sync sends it, with the same version, time and body.
   */
  reportImagesChangedElsewhere(id: string): boolean {
    const report = this.scene.reports[id];
    if (!report) return false;
    report.imageRevision = (report.imageRevision ?? 0) + 1;
    this.changed({ source: "reports", kind: "updated", id });
    return true;
  }

  /** The report's agent edits it (verify.mjs, `window.__linaReportElsewhere`): a new version and the core's `reports` event. */
  reportEditedElsewhere(id: string): boolean {
    const report = this.scene.reports[id];
    if (!report) return false;
    editedReport(report, Math.floor(nowSeconds()));
    this.changed({ source: "reports", kind: "updated", id });
    return true;
  }

  async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
    const at = nowSeconds();
    this.reads += 1;
    if (this.tokenRefused) return { kind: "failed", offline: false, at, denied: true };
    const body = bodyOf(this.scene, name, id);
    if (body === undefined) return { kind: "missing", at };
    const key = `${name}:${id ?? ""}`;
    const version = versions.get(this.scene) ?? 0;
    if (name === "settings") this.settingsRead = revisionOf(this.scene.settings).id;
    if (this.served.get(key) === version) return { kind: "unchanged", at };
    this.served.set(key, version);
    return { kind: "data", data: structuredClone(body) as Routes[N], at };
  }

  /**
   * One answer to a wait on the person, as the core takes it: an option the wait offers, the person's words, or the rest as
   * recommended (this wait and every other open question of its goal that recommends something). The core answers the open rows.
   */
  async answer(id: string, body: Answer): Promise<WriteResult<Items>> {
    const row = this.scene.rows.find((each) => each.id === id);
    if (!row || row.kind !== "todo") return fail(404, `no wait ${id}`);
    if (!row.on_person) return fail(409, `${id} is not waiting on the person`);
    if (["option", "text", "rest"].filter((key) => key in body).length !== 1) return fail(400, "answer takes exactly one of option, text and rest");
    const at = Math.floor(nowSeconds());
    const closing: [TodoItem, string][] = [];
    if ("option" in body) {
      if (!row.todo.options.includes(body.option)) return fail(400, `${body.option} is not one of the options`);
      closing.push([row, body.option]);
    } else if ("text" in body) {
      const text = body.text.trim();
      // A to-do the person ticks is answered with no words; a wait that offers options needs them.
      if (!text && row.todo.options.length) return fail(400, "text must not be empty");
      closing.push([row, text]);
    } else {
      const open = this.scene.rows.filter((each): each is TodoItem => each.kind === "todo" && each.on_person && each.goal_id !== null && each.goal_id === row.goal_id && !!each.todo.recommend);
      if (!open.includes(row)) return fail(400, `${id} recommends nothing`);
      closing.push(...open.map((each): [TodoItem, string] => [each, each.todo.recommend ?? ""]));
    }
    for (const [wait, answer] of closing) {
      wait.state = "done";
      wait.on_person = false;
      wait.since = at;
      wait.todo.answer = answer;
      wait.todo.answered_by = "person";
    }
    this.changed(...closing.map(([wait]) => work("answered", wait.id)));
    return { ok: true, data: structuredClone(itemsBody(this.scene.rows)) };
  }

  async addItem(body: NewItem): Promise<WriteResult<Item>> {
    const text = body.text.trim();
    if (!text) return fail(400, "text is required");
    if (text.length > 2000) return fail(400, "text must be 1-2000 characters after trimming");
    if (body.due != null && !/^\d{4}-\d{2}-\d{2}$/.test(body.due)) return fail(400, `due must be YYYY-MM-DD, not ${body.due}`);
    const named = body.agent;
    const listed = (id: string) => this.scene.agents.agents.some((agent) => agent.id === id);
    let keeper: string;
    if (named === undefined) {
      const lina = this.scene.settings.linaAgent;
      if (!lina || !listed(lina)) return fail(400, "no_agent");
      keeper = lina;
    } else if (!listed(named)) return fail(404, `no agent ${named}`);
    else keeper = named;
    const numbers = this.scene.rows.flatMap((row) => (/^T\d+$/.test(row.id) ? [Number(row.id.slice(1))] : []));
    const id = `T${Math.max(0, ...numbers) + 1}`;
    const row: TodoItem = {
      id,
      kind: "todo",
      title: text,
      state: "waiting",
      detail: [],
      since: Math.floor(nowSeconds()),
      line: "",
      agent: keeper,
      doer: null,
      on_person: true,
      goal_id: null,
      task_id: null,
      conversation_id: null,
      due: body.due ?? null,
      todo: { options: [], reason: "", material: "", answer: null, note: null, answered_by: null, answer_source: null, opened_by: "person", judgement: false, endable: true },
    };
    this.scene.rows.push(row);
    this.changed(work("created", id));
    return { ok: true, data: structuredClone(row) };
  }

  /**
   * One talk turn like the core's: the same refusals, then the frames one TALK_FRAME_MS apart on timers, so fake
   * timers step through it. The exchange lives in the agent's conversation, not in the work record: the scene does
   * not change. A message sent while that conversation already has a turn steers it, or waits behind it when
   * `after_this` is set.
   */
  async talk(id: string, body: TalkRequest, signal?: AbortSignal): Promise<TalkResult> {
    const row = this.scene.rows.find((each) => each.id === id);
    if (!row) return { ok: false, status: 404, code: "unknown_item", message: `no item ${id}` };
    const message = body.message.trim();
    if (!message) return { ok: false, status: 400, code: "empty_message", message: "message must not be empty" };
    if (message.length > 4000) return { ok: false, status: 413, code: "message_too_long", message: "message is longer than 4000 characters" };
    if (this.talkRefusal) return { ok: false, ...TALK_REFUSED[this.talkRefusal] };
    const agent = row.doer ?? row.agent;
    const ahead = talkLanesOf(this.scene).get(agent);
    if (ahead) return { ok: true, events: this.followTalk(row, agent, message, ahead, body.after_this, signal) };
    const lane = openTalkLane(this.scene, agent);
    const frames = syntheticTalkFrames(row, agent, message, nowSeconds());
    return { ok: true, events: this.ownTurn(agent, frames, lane, signal) };
  }

  /** G1 has earlier turns; every other item, and one the scene does not know, has none. */
  async itemTalkHistory(id: string): Promise<ReadResult<AgentTalkHistory>> {
    const row = this.scene.rows.find((each) => each.id === id);
    const messages = row?.id === "G1" ? goalMessages(row.since) : [];
    return { kind: "data", data: { agent: row?.agent ?? "", session_id: messages.length ? `goal-${id}` : null, messages }, at: nowSeconds() };
  }

  /** A turn in the owner's window on an agent: the same refusals as the core, then the frames on timers. */
  async agentTalk(agent: string, body: TalkRequest, signal?: AbortSignal): Promise<AgentTalkResult> {
    if (!this.scene.agents.agents.some((each) => each.id === agent)) return { ok: false, status: 404, code: "unknown_agent", message: `no agent ${agent}` };
    const message = body.message.trim();
    if (!message) return { ok: false, status: 400, code: "empty_message", message: "message must not be empty" };
    if (message.length > 4000) return { ok: false, status: 413, code: "message_too_long", message: "message is longer than 4000 characters" };
    if (this.talkRefusal === "busy" || this.talkRefusal === "down") return { ok: false, ...TALK_REFUSED[this.talkRefusal] };
    const question = this.cardsDemo && !body.images?.length ? this.openQuestion(agent) : null;
    if (question) return { ok: true, events: await this.answeredInTalk(agent, question, message) };
    const ahead = talkLanesOf(this.scene).get(agent);
    if (ahead) return { ok: true, events: this.followAgent(agent, message, ahead, body.after_this, signal) };
    const at = nowSeconds();
    const lane = openTalkLane(this.scene, agent);
    const frames = syntheticAgentTalkFrames(agent, message, at);
    const userId = `user-${agent}-${at}`;
    return { ok: true, events: this.ownTurn(agent, frames, lane, signal, (frame) => this.keepReply(agent, userId, message, at, frame)) };
  }

  /** The newest open question whose card stands in the agent's window, or null. */
  private openQuestion(agent: string): TodoItem | null {
    const carded = new Set(this.agentHistory(agent).flatMap((message) => (message.ref?.kind === "item" ? [message.ref.id] : [])));
    const open = this.scene.rows.filter((row): row is TodoItem => row.kind === "todo" && row.state === "waiting" && row.todo.options.length > 0 && carded.has(row.id));
    return open.sort((a, b) => b.since - a.since)[0] ?? null;
  }

  /**
   * A message sent while a question is open in the window is its free-text answer (talk-client.yaml, delivery
   * answered): the question is answered with a work event, and the frames are `talk.started` then `done`.
   */
  private async answeredInTalk(agent: string, question: TodoItem, message: string): Promise<AsyncGenerator<AgentTalkEvent>> {
    await this.answer(question.id, { text: message });
    const at = nowSeconds();
    const session = `app-${agent}`;
    return (async function* () {
      yield { event: "talk.started", data: { agent, session_id: session, delivery: "answered" } };
      yield { event: "done", data: { session_id: session, run_id: `answer-${question.id}-${at}`, seq: 1, ts: at } };
    })();
  }

  async reopen(id: string): Promise<WriteResult<Item>> {
    const row = this.scene.rows.find((each) => each.id === id);
    if (!row || row.kind !== "todo") return fail(404, "no to-do has this id");
    if (row.state !== "done" || row.todo.answered_by !== "person") return fail(409, "the to-do is open, or an answer or the core ended it");
    row.state = "waiting";
    row.on_person = true;
    row.since = Math.floor(nowSeconds());
    row.todo.answer = null;
    row.todo.answered_by = null;
    this.changed(work("todo", row.id));
    return { ok: true, data: structuredClone(row) };
  }

  async rename(id: string, body: NewTitle): Promise<WriteResult<Item>> {
    const row = this.scene.rows.find((each) => each.id === id);
    if (!row || row.kind !== "goal") return fail(404, "no goal has this id", "unknown_item");
    const title = body.title.trim();
    if (!title) return fail(400, "the title is empty", "empty_title");
    if (title !== row.title) {
      row.title = title;
      this.changed(work("goal", row.id));
    }
    return { ok: true, data: structuredClone(row) };
  }

  async markNoticeRead(id: string): Promise<WriteResult<Notice>> {
    const notice = this.scene.notices.find((each) => each.id === id);
    if (!notice) return fail(404, "unknown_notice");
    if (!notice.read) {
      notice.read = true;
      this.changed(work("notice", id));
    }
    return { ok: true, data: structuredClone(notice) };
  }

  async markNoticesRead(through: string): Promise<WriteResult<NoticeUnread>> {
    const cursor = this.scene.notices.find((each) => each.id === through);
    if (!cursor) return fail(404, "unknown_notice");
    let marked = false;
    for (const notice of this.scene.notices) {
      if (!notice.read && notice.at <= cursor.at) {
        notice.read = true;
        marked = true;
      }
    }
    if (marked) this.changed(work("notice", through));
    return { ok: true, data: { unread: this.scene.notices.filter((notice) => !notice.read).length } };
  }

  /** The sentence a core event's notice was waiting for (lina#1655). */
  noticeSentence(id: string, sentence: string): void {
    const notice = this.scene.notices.find((each) => each.id === id);
    if (!notice || notice.sentence === sentence) return;
    notice.sentence = sentence;
    this.changed(work("notice", id));
  }

  /** An agent tells the person one line (lina#1655): a new unread notice, newest first. */
  noticeArrives(notice: Omit<Notice, "read">): void {
    this.scene.notices.unshift({ ...notice, read: false });
    this.changed(work("notice", notice.id));
  }

  answerClarify(requestId: string, answer: string): Promise<WriteResult<{ readonly request_id: string; readonly resolved: 1 }>> {
    void answer;
    return Promise.resolve({ ok: true, data: { request_id: requestId, resolved: 1 } });
  }

  /** The scene holds no pending approval. */
  resolveApproval(requestId: string, body: ApprovalDecision): Promise<WriteResult<ApprovalResolved>> {
    void body;
    return Promise.resolve(fail(404, `no approval ${requestId}`));
  }

  /** 204 either way. The live turn's stream ends with `run.cancelled`. */
  stopAgentTalk(agent: string): Promise<WriteResult<null>> {
    const lane = talkLanesOf(this.scene).get(agent);
    if (lane) {
      lane.stopped = true;
      lane.controller.abort();
    }
    return Promise.resolve({ ok: true, data: null });
  }

  private keepReply(agent: string, userId: string, message: string, at: number, frame: TalkEvent | AgentTalkEvent): void {
    if (frame.event !== "assistant.completed") return;
    this.agentHistory(agent).push({ id: userId, role: "user", content: `${APP_FIRST_LINE}\n${message}`, timestamp: at }, { id: frame.data.message_id, role: "assistant", content: frame.data.content, timestamp: nowSeconds() });
  }

  private ownTurn<E extends TalkEvent | AgentTalkEvent>(agent: string, frames: readonly E[], lane: TalkLane, signal: AbortSignal | undefined, onFrame?: (frame: E) => void): AsyncGenerator<E> {
    const scene = this.scene;
    const over = () => this.talked(agent);
    return (async function* () {
      try {
        yield* playTurn(scene, agent, frames, lane, signal, onFrame);
      } finally {
        over();
      }
    })();
  }

  /** A message sent while `ahead` runs. Steered: the running turn takes it. Queued: it waits, then runs as its own turn. */
  private followAgent(agent: string, message: string, ahead: TalkLane, afterThis: boolean, signal?: AbortSignal): AsyncGenerator<AgentTalkEvent> {
    const at = nowSeconds();
    const suffix = `-${(this.talkSerial += 1)}`;
    const frames = syntheticAgentTalkFrames(agent, message, at, suffix);
    const started = frames[0];
    const userId = started.event === "talk.started" ? started.data.message_id ?? `user-${agent}-${at}${suffix}` : `user-${agent}-${at}${suffix}`;
    if (!afterThis) {
      const session = `app-${agent}`;
      return (async function* () {
        if (started.event === "talk.started") yield { ...started, data: { ...started.data, message_id: userId, delivery: "steered" } };
        yield { event: "done", data: { session_id: session, run_id: `steer-${userId}`, seq: 1, ts: at } };
      })();
    }
    const queued = started.event === "talk.started" ? { ...started, data: { ...started.data, message_id: userId, delivery: "queued" as const } } : started;
    return this.queueAfter(agent, ahead, queued, frames.slice(1), signal, (frame) => this.keepReply(agent, userId, message, at, frame));
  }

  private followTalk(row: { id: string; title: string }, agent: string, message: string, ahead: TalkLane, afterThis: boolean, signal?: AbortSignal): AsyncGenerator<TalkEvent> {
    const at = nowSeconds();
    const suffix = `-${(this.talkSerial += 1)}`;
    const frames = syntheticTalkFrames(row, agent, message, at, suffix);
    const started = frames[0];
    if (!afterThis) {
      const session = `app-${agent}`;
      const userId = started.event === "talk.started" ? started.data.message_id : `user-${row.id}-${at}${suffix}`;
      return (async function* () {
        yield withDelivery(started, "steered");
        yield { event: "done", data: { session_id: session, run_id: `steer-${userId}`, seq: 1, ts: at } };
      })();
    }
    const queued = withDelivery(started, "queued");
    return this.queueAfter(agent, ahead, queued, frames.slice(1), signal);
  }

  private queueAfter<E extends TalkEvent | AgentTalkEvent>(agent: string, ahead: TalkLane, started: E, rest: readonly E[], signal: AbortSignal | undefined, onFrame?: (frame: E) => void): AsyncGenerator<E> {
    const scene = this.scene;
    const over = () => this.talked(agent);
    return (async function* () {
      yield started;
      await ahead.done;
      if (signal?.aborted) return;
      if (ahead.stopped) {
        const session = "session_id" in started.data && typeof started.data.session_id === "string" ? started.data.session_id : `app-${agent}`;
        yield* cancelledFrames<E>(session, `run-${agent}-stop`, 0);
        return;
      }
      const lane = openTalkLane(scene, agent);
      try {
        yield* playTurn(scene, agent, rest, lane, signal, onFrame);
      } finally {
        over();
      }
    })();
  }

  /**
   * A talk turn's stream is over, as the core's `_relay` ends it (lina#742): one `talk` event naming the agent, which
   * reads it back from the agent's conversation. The agent's `last_message_at` moves with it (lina#1732).
   */
  protected talked(agent: string): void {
    const card = this.scene.agents.agents.find((each) => each.id === agent);
    if (card) card.last_message_at = nowSeconds();
    this.changed({ source: "talk", kind: "message", id: agent });
  }

  /** `&live=talk`: another device sends the first agent a message, and its reply is kept by the time the event goes out. */
  private anotherDeviceTalks(): void {
    const agent = this.scene.agents.agents[0]?.id;
    if (!agent) return;
    const at = nowSeconds();
    this.agentHistory(agent).push({ id: `user-${agent}-${at}`, role: "user", content: `${APP_FIRST_LINE}\n${OTHER_DEVICE_MESSAGE}`, timestamp: at }, { id: `msg-${agent}-${at}`, role: "assistant", content: AGENT_REPLY_DELTAS.join(""), timestamp: at });
    this.talked(agent);
  }

  async agentTalkHistory(agent: string): Promise<ReadResult<AgentTalkHistory>> {
    const at = nowSeconds();
    if (!this.scene.agents.agents.some((each) => each.id === agent)) return { kind: "missing", at };
    const messages = this.agentHistory(agent);
    return { kind: "data", data: { agent, session_id: messages.length ? `app-${agent}` : null, messages: structuredClone(messages) }, at };
  }

  private agentHistory(agent: string): AgentTalkHistory["messages"] {
    let kept = this.agentTalks.get(agent);
    if (!kept) {
      const noonYesterday = noonYesterdaySeconds();
      const [first, , third] = this.scene.agents.agents;
      if (agent === first?.id) {
        kept = [
          { id: `seed-${agent}-user`, role: "user", content: `${APP_FIRST_LINE}\n어디까지 왔어요?`, timestamp: noonYesterday },
          { id: `seed-${agent}-assistant`, role: "assistant", content: "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", timestamp: noonYesterday + 60 },
          ...(this.reportsDemo ? reportMessages(noonYesterday + 120) : []),
          ...(this.cardsDemo ? cardMessages(agent, noonYesterday + 180) : []),
        ];
      } else if (this.chatsDemo && agent === third?.id) {
        // Older than the first agent's exchange, so the chat list has two agents with messages to order.
        kept = [
          { id: `seed-${agent}-user`, role: "user", content: `${APP_FIRST_LINE}\n분기 숫자는 언제 나와요?`, timestamp: noonYesterday - 86_400 },
          { id: `seed-${agent}-assistant`, role: "assistant", content: "금요일까지 정리해서 올릴게요.", timestamp: noonYesterday - 86_400 + 60 },
        ];
      } else kept = [];
      // A card is a message the core writes with an item `ref` and no words, when the item is made.
      if (this.todoCards) {
        const cards = this.scene.rows
          .filter((row) => row.agent === agent && row.state !== "done" && row.state !== "dropped" && (row.kind === "goal" || (row.kind === "todo" && row.on_person)))
          .map((row) => ({ id: `card-${row.id}`, role: "assistant" as const, content: "", ref: { kind: "item" as const, id: row.id }, timestamp: row.since }));
        kept = [...cards, ...kept].sort((a, b) => (a.timestamp ?? 0) - (b.timestamp ?? 0));
      }
      this.agentTalks.set(agent, kept);
    }
    return kept;
  }

  /**
   * The core's change stream over this scene's log: the first message after a microtask (the tail, what a kept
   * `since` missed, or one resync), then what changed every STREAM_TICK_MS on a timer, so fake timers step it. The
   * tick also lets the synthetic agent reply, as the core's agents write on their own.
   */
  changes(since: string | null, handlers: ChangeHandlers): ChangeSocket {
    const record: StreamConnection = { since, first: "refused", missed: 0, open: false };
    this.stream.push(record);
    const connection: Connection = { handlers, record, at: 0, timer: null, resync: false, closed: false };
    const opening = this.stream.length === 1;
    queueMicrotask(() => {
      if (connection.closed) return;
      if (this.streamDown) {
        connection.closed = true;
        handlers.closed(false);
        return;
      }
      if (this.tokenRefused) {
        connection.closed = true;
        record.first = "denied";
        handlers.closed(true);
        return;
      }
      const log = logOf(this.scene);
      const at = since === null ? log.total : positionOf(log, since);
      let message: ChangeMessage;
      if (at === null) {
        record.first = "resync";
        message = { cursor: cursorOf(log, log.total), resync: true };
      } else {
        const missed = eventsAfter(log, at);
        record.first = since === null ? "tail" : "missed";
        record.missed = missed.length;
        message = { cursor: cursorOf(log, log.total), events: missed };
      }
      record.open = true;
      connection.at = log.total;
      this.connections.add(connection);
      connection.timer = setInterval(() => this.tick(connection), STREAM_TICK_MS);
      handlers.message(message);
      if (opening && this.script === "drop") setTimeout(() => this.dropWhileAnotherDeviceWrites(), STREAM_DROP_AFTER_MS);
      if (opening && this.script === "resync") setTimeout(() => this.resyncStreams(), STREAM_RESYNC_AFTER_MS);
      if (opening && this.script === "token") setTimeout(() => this.restartCore(), STREAM_RESTART_AFTER_MS);
      if (opening && this.script === "talk") setTimeout(() => this.anotherDeviceTalks(), STREAM_TALK_AFTER_MS);
    });
    return { close: () => this.end(connection, false) };
  }

  /** Every open connection drops, as on sleep or a network change. */
  dropStreams(): void {
    for (const connection of [...this.connections]) this.end(connection, true);
  }

  /** The next tick of every open connection is one resync, as when a store that was down reads again. */
  resyncStreams(): void {
    for (const connection of this.connections) connection.resync = true;
  }

  /**
   * The core stops taking the token this page holds (the owner changed it): every connection drops, and the page's reads
   * answer 401 and its connections are refused at the upgrade, until the owner enters the token again.
   */
  restartCore(): void {
    this.dropStreams();
    this.tokenRefused = true;
  }

  async pushKey(): Promise<ReadResult<PushKey>> {
    const enabled = this.push.enabled;
    return { kind: "data", data: { version: 1, enabled, publicKey: enabled ? SYNTHETIC_PUSH_KEY : null }, at: nowSeconds() };
  }

  /** The core's checks: push set up, an https endpoint on a known push host, a 65-byte key and a 16-byte secret. */
  async savePushSubscription(body: PushSubscriptionRequest): Promise<WriteResult<PushSubscriptionResult>> {
    if (!this.push.enabled) return fail(503, "push is not set up");
    let host = "";
    try {
      const url = new URL(body.endpoint);
      host = url.protocol === "https:" ? url.hostname : "";
    } catch {
      host = "";
    }
    if (!PUSH_HOSTS.some((rule) => rule.test(host))) return fail(400, "endpoint is not a known push service");
    if (base64UrlBytes(body.keys.p256dh).length !== 65 || base64UrlBytes(body.keys.auth).length !== 16) return fail(400, "keys are not a P-256 key and a 16-byte secret");
    const created = !this.push.subscriptions.has(body.endpoint);
    this.push.subscriptions.set(body.endpoint, structuredClone(body));
    this.push.saves += 1;
    const id = [...this.push.subscriptions.keys()].indexOf(body.endpoint) + 1;
    return { ok: true, data: { ok: true, id: id.toString(16).padStart(32, "0"), created } };
  }

  async removePushSubscription(body: PushRemoveRequest): Promise<WriteResult<PushRemoveResult>> {
    this.push.removes += 1;
    return { ok: true, data: { ok: true, removed: this.push.subscriptions.delete(body.endpoint) } };
  }

  /** Records the ask and answers started, as the core does; the runner stays signing in, since no machine ends it here. */
  async signInDevice(name: string, runner: string): Promise<WriteResult<DeviceAsk>> {
    const machine = this.scene.devices.machines.find((each) => each.name === name);
    if (!machine) return fail(404, "no work machine has this name");
    const found = machine.runners.find((each) => each.name === runner);
    if (!found) return fail(404, "the machine reports no runner of this name");
    found.signingIn = true;
    this.changed(work("machine", name));
    return { ok: true, data: { ok: true, device: name, action: "sign-in", state: "started" } };
  }

  /** A JSON Merge Patch over the settings, refused like the core: read-only device, stale If-Match, invalid result. */
  async patchSettings(patch: SettingsPatch, revision: string): Promise<WriteResult<SettingsWritten>> {
    if (this.settingsRead !== null && this.settingsRead !== revision) return NOT_THE_READ;
    return this.writeSettings("patch", () => mergePatch(currentSettings(this.scene.settings), patch), { kind: "app", principal: SETTINGS_WRITER.principal, device: SETTINGS_WRITER.device });
  }

  /** The revision before the newest, written again as a new revision; a second rollback undoes the first. */
  async rollbackSettings(revision: string): Promise<WriteResult<SettingsWritten>> {
    if (this.settingsRead !== null && this.settingsRead !== revision) return NOT_THE_READ;
    const { revisions } = this.scene.settings;
    if (revisions.length < 2) return this.settingsRefused("rollback", null, fail(422, "there is no revision to roll back to"));
    return this.writeSettings("rollback", () => revisions[revisions.length - 2], { kind: "rollback", principal: SETTINGS_WRITER.principal, device: SETTINGS_WRITER.device }, revisionOf(this.scene.settings).id);
  }

  /**
   * Another device writes the settings: `devices.workers.<device>.cap` one more, as the owner on SETTINGS_WRITER.other.
   * Every page that read them before now writes against a stale revision.
   */
  settingsWrittenElsewhere(device = "솔방울"): void {
    const cap = currentSettings(this.scene.settings).devices?.workers?.[device]?.cap ?? 1;
    this.settingsPatchedElsewhere({ devices: { workers: { [device]: { cap: cap + 1 } } } });
  }

  /**
   * Another device writes a merge patch over the settings, as the owner on SETTINGS_WRITER.other, checked like a write
   * from this page: the new revision, or the core's one-line reason when it refuses.
   */
  settingsPatchedElsewhere(patch: SettingsPatch): { ok: true; rev: string } | { ok: false; detail: string } {
    const settings = mergePatch(currentSettings(this.scene.settings), patch);
    const errors = validate(settings);
    if (errors.length) return { ok: false, detail: invalidDetail(errors) };
    const line = writeRevision(this.scene.settings, settings, { kind: "app", principal: SETTINGS_WRITER.principal, device: SETTINGS_WRITER.other }, Math.floor(nowSeconds()));
    if (line) this.changed({ source: "settings", kind: "revised", id: line.rev });
    return { ok: true, rev: revisionOf(this.scene.settings).id };
  }

  /**
   * OCX's state of one model changes (quota used up, back, turned off), and the core says so with a settings event,
   * as it does when another device's write changes what the models view warns about.
   */
  modelChangedElsewhere(id: string, changes: Partial<Pick<SettingsModel, "state" | "left" | "resetAt">>): void {
    const model = this.scene.settings.models.find((each) => each.id === id);
    if (!model) return;
    Object.assign(model, changes);
    this.changed({ source: "settings", kind: "revised", id: revisionOf(this.scene.settings).id });
  }

  private writeSettings(kind: "patch" | "rollback", next: () => Settings, by: SettingsAuditLine["by"], rollbackOf?: string): WriteResult<SettingsWritten> {
    const ifMatch = this.settingsRead;
    if (!this.scene.settings.writable) return this.settingsRefused(kind, ifMatch, fail(403, "only the owner on an owner device writes the settings"));
    if (this.staleNext) {
      this.staleNext = false;
      this.settingsWrittenElsewhere();
    }
    const now = revisionOf(this.scene.settings).id;
    if (ifMatch === null) return this.settingsRefused(kind, ifMatch, fail(428, "If-Match is required: read the settings first"));
    if (ifMatch !== now) return this.settingsRefused(kind, ifMatch, fail(412, `the settings changed since you read them (now ${now}): read again`));
    const settings = next();
    const errors = validate(settings);
    if (errors.length) return this.settingsRefused(kind, ifMatch, fail(422, invalidDetail(errors)));
    const line = writeRevision(this.scene.settings, settings, by, Math.floor(nowSeconds()), rollbackOf);
    this.settingsWrites.push({ kind, ifMatch, status: 200 });
    if (line) this.changed({ source: "settings", kind: rollbackOf ? "rolled_back" : "revised", id: line.rev });
    const written: WriteResult<SettingsWritten> = { ok: true, data: { ok: true, changes: line?.changes ?? [], revision: revisionOf(this.scene.settings) } };
    if (this.raceNext) {
      this.raceNext = false;
      this.settingsWrittenElsewhere();
    }
    return written;
  }

  private settingsRefused(kind: "patch" | "rollback", ifMatch: string | null, result: WriteResult<never>): WriteResult<never> {
    this.settingsWrites.push({ kind, ifMatch, status: result.ok ? 200 : result.status });
    return result;
  }

  /** While down, every new connection closes before its first message. */
  setStreamDown(down: boolean): void {
    this.streamDown = down;
  }

  /** `&live=drop`: the stream drops, then another device adds an item before the reconnect, which the replay brings. */
  private dropWhileAnotherDeviceWrites(): void {
    this.dropStreams();
    void this.addItem({ agent: this.scene.agents.agents[0].id, text: OTHER_DEVICE_ITEM, due: null });
  }

  private end(connection: Connection, notify: boolean): void {
    if (connection.timer !== null) clearInterval(connection.timer);
    connection.timer = null;
    connection.closed = true;
    connection.record.open = false;
    const wasOpen = this.connections.delete(connection);
    if (notify && wasOpen) connection.handlers.closed(false);
  }

  private tick(connection: Connection): void {
    const log = logOf(this.scene);
    if (connection.resync) {
      connection.resync = false;
      connection.at = log.total;
      connection.handlers.message({ cursor: cursorOf(log, log.total), resync: true });
      return;
    }
    if (connection.at === log.total) return;
    const events = eventsAfter(log, connection.at);
    connection.at = log.total;
    connection.handlers.message({ cursor: cursorOf(log, log.total), events });
  }

  /**
   * The scene changed: every route answers with data again on its next read, from every source sharing it, and the
   * change goes into the scene's log for every stream on it.
   */
  protected changed(...events: Omit<ChangeEvent, "at">[]): void {
    versions.set(this.scene, (versions.get(this.scene) ?? 0) + 1);
    this.logged(...events);
  }

  /** The change goes into the scene's log for every stream on it; the routes keep answering unchanged. */
  private logged(...events: Omit<ChangeEvent, "at">[]): void {
    const log = logOf(this.scene);
    const at = Math.floor(nowSeconds());
    log.events.push(...events.map((event) => ({ ...event, at })));
    log.total += events.length;
    if (log.events.length > STREAM_HISTORY) log.events.splice(0, log.events.length - STREAM_HISTORY);
  }
}
