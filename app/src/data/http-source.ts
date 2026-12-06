import { agentTalkPath, noticeReadPath, NOTICES_READ_PATH, agentTalkStopPath, answerPath, BOARD_BASE, reopenPath, titlePath, deskFilePath, runFilePath, approvalPath, clarifyPath, EVENTS_PATH, EVENTS_TICKET_PATH, ITEMS_PATH, PUSH_KEY_PATH, PUSH_REMOVE_PATH, PUSH_SUBSCRIPTIONS_PATH, reportImagePath, routePath, SETTINGS_PATH, SETTINGS_ROLLBACK_PATH, talkPath, type ApprovalDecision, type ApprovalResolved, type AgentTalkEvent, type AgentTalkHistory, type Answer, type ChangeMessage, type DeviceAsk, type EventsTicket, type Item, type Items, type ItemTalkEvent, type NewItem, type NewTitle, type Notice, type NoticeUnread, type PushKey, type PushRemoveRequest, type PushRemoveResult, type PushSubscriptionRequest, type PushSubscriptionResult, type RouteName, type Routes, type SettingsPatch, type SettingsWritten, type TalkEvent, type TalkRequest } from "../api/client";
import { nowSeconds, type DeskFile, type ReportImage, type AgentTalkResult, type ChangeHandlers, type ChangeSocket, type ReadResult, type Source, type TalkResult, type WriteResult } from "./source";
import { readSse } from "./sse";
import { pointerSize } from "../model/desk";
import { headerToken, readToken } from "./token";

/** Each frame's JSON `data` with its `event` name; a frame whose data is not JSON ends the turn as failed. */
export async function* talkEvents<E = TalkEvent>(body: ReadableStream<Uint8Array>): AsyncGenerator<E> {
  for await (const frame of readSse(body)) {
    yield { event: frame.event, data: JSON.parse(frame.data) } as E;
  }
}

declare global {
  interface Window {
    /** Which install the app is open on, written by its operator; the core sets it on /app/ when configured (lina#730). */
    __LINA_APP_LABEL__?: unknown;
  }
}

/** The install's label in the head: the operator's words, and whether it is a test copy or the real one. */
export interface AppLabel {
  readonly text: string;
  readonly kind: "real" | "test" | null;
}

const LABEL_MAX = 20;

/** The page's `__LINA_APP_LABEL__` when it has the agreed shape (text 1..20 characters after trim), else none. */
export function bootstrapLabel(host: Partial<Window> = window): AppLabel | null {
  const value = host.__LINA_APP_LABEL__;
  if (typeof value !== "object" || value === null) return null;
  const { text, kind } = value as { text?: unknown; kind?: unknown };
  if (typeof text !== "string") return null;
  const trimmed = text.trim();
  const length = [...trimmed].length;
  if (length < 1 || length > LABEL_MAX) return null;
  return { text: trimmed, kind: kind === "real" || kind === "test" ? kind : null };
}

export interface HttpOptions {
  readonly fetch?: typeof fetch;
  /** The token sent as X-Hermes-Session-Token, asked on every request; the one kept on this device by default (src/data/token.ts, read only). */
  readonly token?: () => string | null;
  /** The change stream's socket; the browser's WebSocket by default. */
  readonly webSocket?: new (url: string) => WebSocket;
  /** The page's address, for the socket's origin. */
  readonly location?: Pick<Location, "href">;
}

/** The change stream's address on the page's own origin, with its one-use ticket and `since`. */
export function eventsUrl(href: string, ticket: string, since: string | null): string {
  const url = new URL(EVENTS_PATH, href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.hash = "";
  url.search = "";
  url.searchParams.set("ticket", ticket);
  if (since) url.searchParams.set("since", since);
  return url.toString();
}

/** Close codes the dashboard's sockets use to turn a credential away (policy violation, the auth gate's 4401 and 4403). */
const REFUSED_CODES: ReadonlySet<number> = new Set([1008, 4401, 4403]);

/** A settings write drawn over another revision than the one read last: stale, and not sent. */
const NOT_THE_READ: WriteResult<never> = { ok: false, status: 412, detail: null };

/** Reads the core's client API on the page's own origin, with the session token and ETags. */
export class HttpSource implements Source {
  private readonly etags = new Map<string, string>();
  private readonly fetchImpl: typeof fetch;
  private readonly token: () => string | null;
  private readonly webSocket: (url: string) => WebSocket;
  private readonly href: () => string;

  constructor(options: HttpOptions = {}) {
    this.fetchImpl = options.fetch ?? ((input, init) => fetch(input, init));
    this.token = options.token ?? (() => readToken());
    const Socket = options.webSocket;
    this.webSocket = Socket ? (url) => new Socket(url) : (url) => new WebSocket(url);
    this.href = () => (options.location ?? window.location).href;
  }

  /**
   * One WebSocket to `/api/lina/events`, after the ticket it asks for. A message that is not JSON, an error or a close ends it: `closed` comes
   * once, and the caller decides when to connect again.
   */
  changes(since: string | null, handlers: ChangeHandlers): ChangeSocket {
    let ended = false;
    let opened = false;
    const end = (refused: boolean) => {
      if (ended) return;
      ended = true;
      handlers.closed(refused);
    };
    let socket: WebSocket | undefined;
    const connect = async () => {
      // The core takes no token on the socket: a one-use ticket, asked for with the token.
      const result = await this.post<EventsTicket>(EVENTS_TICKET_PATH, undefined);
      if (ended) return;
      if (!result.ok) {
        end(result.status === 401 || result.status === 403);
        return;
      }
      const ticket = result.data.ticket;
      if (typeof ticket !== "string" || !ticket) {
        end(false);
        return;
      }
      let connected: WebSocket;
      try {
        connected = this.webSocket(eventsUrl(this.href(), ticket, since));
      } catch {
        queueMicrotask(() => end(false));
        return;
      }
      socket = connected;
      connected.onopen = () => {
        opened = true;
      };
      connected.onmessage = (event: MessageEvent) => {
        if (ended) return;
        let message: ChangeMessage;
        try {
          message = JSON.parse(String(event.data)) as ChangeMessage;
        } catch {
          connected.close();
          end(false);
          return;
        }
        handlers.message(message);
      };
      // An error is always followed by a close, which carries the code; a refused upgrade never opened.
      connected.onerror = () => connected.close();
      connected.onclose = (event: CloseEvent) => end(!opened || REFUSED_CODES.has(event.code));
    };
    void connect();
    return {
      close: () => {
        ended = true;
        socket?.close();
      },
    };
  }

  read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
    return this.get(routePath(name, id));
  }

  /**
   * The session token on `headers`, or null when it cannot be a header value. Fetch throws before such a request
   * is sent, and that throw is a refused token, not an unreachable core (lina-app#316).
   */
  private withToken(headers: Record<string, string>): Record<string, string> | null {
    const token = this.token();
    if (!token) return headers;
    if (!headerToken(token)) return null;
    headers["X-Hermes-Session-Token"] = token;
    return headers;
  }

  /**
   * Bytes of an image the core serves behind the session token. An `<img>` pointed at the route could not send that
   * header: the bytes come here and are drawn from an object address, never with the token in an address.
   */
  private async loadImage(path: string, signal?: AbortSignal): Promise<ReportImage> {
    const headers = this.withToken({ Accept: "image/*" });
    if (!headers) return { ok: false, status: 401 };
    let response: Response;
    try {
      response = await this.fetchImpl(path, { headers, credentials: "same-origin", signal });
    } catch {
      return { ok: false, status: 0 };
    }
    if (!response.ok || !(response.headers.get("Content-Type") ?? "").startsWith("image/")) return { ok: false, status: response.ok ? 401 : response.status };
    let blob: Blob;
    try {
      blob = await response.blob();
    } catch {
      return { ok: false, status: 0 };
    }
    const url = URL.createObjectURL(blob);
    return { ok: true, url, release: () => URL.revokeObjectURL(url) };
  }

  reportImage(id: string, position: number, signal?: AbortSignal): Promise<ReportImage> {
    return this.loadImage(reportImagePath(id, position), signal);
  }

  picture(path: string, signal?: AbortSignal): Promise<ReportImage> {
    return this.loadImage(path, signal);
  }

  deskFile(repo: string, path: string): Promise<DeskFile> {
    return this.file(deskFilePath(repo, path));
  }

  runFile(run: string, name: string): Promise<DeskFile> {
    return this.file(runFilePath(run, name));
  }

  private async file(address: string): Promise<DeskFile> {
    const headers = this.withToken({});
    if (!headers) return { ok: false, status: 401 };
    try {
      const response = await this.fetchImpl(address, { headers, credentials: "same-origin" });
      if (!response.ok) return { ok: false, status: response.status };
      if ((response.headers.get("Content-Type") ?? "").startsWith("application/vnd.lina.large-file+json")) {
        const { size, url } = (await response.json()) as { size: number; url: string };
        return { ok: true, kind: "large", size, url };
      }
      const blob = await response.blob();
      // A pointer is far under 129 bytes, so a longer file's first 129 never read as one.
      const size = pointerSize(new Uint8Array(await blob.slice(0, 129).arrayBuffer()));
      return size === null ? { ok: true, kind: "bytes", size: blob.size, blob } : { ok: true, kind: "large", size, url: null };
    } catch {
      return { ok: false, status: 0 };
    }
  }

  pushKey(): Promise<ReadResult<PushKey>> {
    return this.get(PUSH_KEY_PATH);
  }

  savePushSubscription(body: PushSubscriptionRequest): Promise<WriteResult<PushSubscriptionResult>> {
    return this.post(PUSH_SUBSCRIPTIONS_PATH, body);
  }

  removePushSubscription(body: PushRemoveRequest): Promise<WriteResult<PushRemoveResult>> {
    return this.post(PUSH_REMOVE_PATH, body);
  }

  /** One GET with the session token and the ETag the last answer for this address carried. */
  private async get<T>(url: string): Promise<ReadResult<T>> {
    const headers = this.withToken({ Accept: "application/json" });
    if (!headers) return { kind: "failed", offline: false, at: nowSeconds(), denied: true };
    const etag = this.etags.get(url);
    if (etag) headers["If-None-Match"] = etag;
    let response: Response;
    try {
      response = await this.fetchImpl(url, { headers, credentials: "same-origin" });
    } catch {
      return { kind: "failed", offline: true, at: nowSeconds() };
    }
    const at = nowSeconds();
    if (response.status === 304) return { kind: "unchanged", at };
    // 405: this server serves no such read (the relay has no item history, only the core does): nothing there, not a failure.
    if (response.status === 404 || response.status === 405) return { kind: "missing", at };
    if (response.status === 401 || response.status === 403) return { kind: "failed", offline: false, at, denied: true };
    if (!response.ok) return { kind: "failed", offline: false, at };
    try {
      const data = (await response.json()) as T;
      const tag = response.headers.get("ETag");
      if (tag) this.etags.set(url, tag);
      return { kind: "data", data, at };
    } catch {
      return { kind: "failed", offline: false, at };
    }
  }

  addItem(body: NewItem): Promise<WriteResult<Item>> {
    return this.post(ITEMS_PATH, body);
  }

  answer(id: string, body: Answer): Promise<WriteResult<Items>> {
    return this.post(answerPath(id), body);
  }

  reopen(id: string): Promise<WriteResult<Item>> {
    return this.post(reopenPath(id), {});
  }

  rename(id: string, body: NewTitle): Promise<WriteResult<Item>> {
    return this.post(titlePath(id), body);
  }

  markNoticeRead(id: string): Promise<WriteResult<Notice>> {
    return this.post(noticeReadPath(id), undefined);
  }

  markNoticesRead(through: string): Promise<WriteResult<NoticeUnread>> {
    return this.post(NOTICES_READ_PATH, { through });
  }

  /** POST, not EventSource: the reply is read off the fetch body as it streams. */
  talk(id: string, body: TalkRequest, signal?: AbortSignal): Promise<TalkResult<ItemTalkEvent>> {
    return this.turn<ItemTalkEvent>(talkPath(id), body, signal);
  }

  /** A full read, as agentTalkHistory's is. */
  itemTalkHistory(id: string): Promise<ReadResult<AgentTalkHistory>> {
    const url = talkPath(id);
    this.etags.delete(url);
    return this.get<AgentTalkHistory>(url);
  }

  agentTalk(agent: string, body: TalkRequest, signal?: AbortSignal): Promise<AgentTalkResult> {
    return this.turn<AgentTalkEvent>(agentTalkPath(agent), body, signal);
  }

  answerClarify(requestId: string, answer: string): Promise<WriteResult<{ readonly request_id: string; readonly resolved: 1 }>> {
    return this.post(clarifyPath(requestId), { answer });
  }

  resolveApproval(requestId: string, body: ApprovalDecision): Promise<WriteResult<ApprovalResolved>> {
    return this.post(approvalPath(requestId), body);
  }

  /**
   * POST with no body. 204 is success and has nothing to parse. `post` treats an empty success as a failure, so this
   * does not use it.
   */
  async stopAgentTalk(agent: string): Promise<WriteResult<null>> {
    const headers = this.withToken({ Accept: "application/json" });
    if (!headers) return { ok: false, status: 401, detail: null };
    let response: Response;
    try {
      response = await this.fetchImpl(agentTalkStopPath(agent), { method: "POST", headers, credentials: "same-origin", keepalive: true });
    } catch {
      return { ok: false, status: 0, detail: null };
    }
    if (response.status === 204) return { ok: true, data: null };
    let json: unknown = null;
    try {
      json = await response.json();
    } catch {
      json = null;
    }
    const message = typeof json === "object" && json !== null ? (json as { error?: { message?: unknown } }).error?.message : undefined;
    return { ok: false, status: response.ok ? 0 : response.status, detail: typeof message === "string" ? message : null };
  }

  /** Always a full read: a window that opens again has nothing to compare a 304 with. */
  agentTalkHistory(agent: string): Promise<ReadResult<AgentTalkHistory>> {
    const url = agentTalkPath(agent);
    this.etags.delete(url);
    return this.get<AgentTalkHistory>(url);
  }

  private async turn<E>(path: string, body: TalkRequest, signal?: AbortSignal): Promise<TalkResult<E>> {
    const headers = this.withToken({ Accept: "text/event-stream", "Content-Type": "application/json" });
    if (!headers) return { ok: false, status: 401, code: null };
    let response: Response;
    try {
      response = await this.fetchImpl(path, { method: "POST", headers, body: JSON.stringify(body), credentials: "same-origin", signal });
    } catch {
      return { ok: false, status: 0, code: null };
    }
    if (response.ok && response.body) return { ok: true, events: talkEvents<E>(response.body) };
    let json: unknown = null;
    try {
      json = await response.json();
    } catch {
      json = null;
    }
    const error = typeof json === "object" && json !== null ? (json as { error?: { code?: unknown; message?: unknown } }).error : undefined;
    return { ok: false, status: response.ok ? 0 : response.status, code: typeof error?.code === "string" ? error.code : null, message: typeof error?.message === "string" ? error.message : null };
  }

  /**
   * The ETag of the settings this page read last goes back as If-Match. It stays the read's own: after a write the
   * next read must answer with the new settings, not 304 against the write's tag.
   */
  patchSettings(patch: SettingsPatch, revision: string): Promise<WriteResult<SettingsWritten>> {
    const ifMatch = this.settingsTag(revision);
    if (ifMatch === null) return Promise.resolve(NOT_THE_READ);
    return this.post(SETTINGS_PATH, patch, { method: "PATCH", contentType: "application/merge-patch+json", ifMatch });
  }

  rollbackSettings(revision: string): Promise<WriteResult<SettingsWritten>> {
    const ifMatch = this.settingsTag(revision);
    if (ifMatch === null) return Promise.resolve(NOT_THE_READ);
    return this.post(SETTINGS_ROLLBACK_PATH, undefined, { ifMatch });
  }

  signInDevice(name: string, runner: string): Promise<WriteResult<DeviceAsk>> {
    return this.post(`${BOARD_BASE}/devices/${encodeURIComponent(name)}/sign-in`, { runner });
  }

  /**
   * The read's ETag when it is revision `revision`'s (`"r<n>-<hash>"`), null when it names another one: a read that
   * landed since the change was drawn must not carry it. A tag of another form goes as it is, for the core to judge.
   */
  private settingsTag(revision: string): string | undefined | null {
    const tag = this.etags.get(SETTINGS_PATH);
    const named = tag?.match(/^(?:W\/)?"(r\d+)-/)?.[1];
    return named === undefined || named === revision ? tag : null;
  }

  /** One write: JSON body, the session token like the reads, and `keepalive` so a write sent as the page goes still lands. */
  private async post<T>(path: string, body: unknown, options: { method?: "POST" | "PATCH"; contentType?: string; ifMatch?: string } = {}): Promise<WriteResult<T>> {
    const headers = this.withToken({ Accept: "application/json" });
    if (!headers) return { ok: false, status: 401, detail: null };
    if (body !== undefined) headers["Content-Type"] = options.contentType ?? "application/json";
    if (options.ifMatch) headers["If-Match"] = options.ifMatch;
    let response: Response;
    try {
      response = await this.fetchImpl(path, { method: options.method ?? "POST", headers, body: body === undefined ? undefined : JSON.stringify(body), credentials: "same-origin", keepalive: true });
    } catch {
      return { ok: false, status: 0, detail: null };
    }
    let json: unknown = null;
    try {
      json = await response.json();
    } catch {
      json = null;
    }
    if (response.ok && json !== null) return { ok: true, data: json as T };
    const error = typeof json === "object" && json !== null ? (json as { error?: { message?: unknown; code?: unknown } }).error : undefined;
    const detail = typeof error?.message === "string" ? error.message : null;
    const code = typeof error?.code === "string" ? error.code : null;
    return { ok: false, status: response.ok ? 0 : response.status, detail, code };
  }
}
