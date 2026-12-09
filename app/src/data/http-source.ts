import { agentTalkPath, noticeReadPath, NOTICES_READ_PATH, agentTalkStopPath, answerPath, BOARD_BASE, reopenPath, titlePath, deskFilePath, runFilePath, EVENTS_PATH, EVENTS_TICKET_PATH, ITEMS_PATH, PUSH_KEY_PATH, PUSH_REMOVE_PATH, PUSH_SUBSCRIPTIONS_PATH, reportImagePath, routePath, SETTINGS_PATH, SETTINGS_ROLLBACK_PATH, talkPath, type AgentTalkEvent, type AgentTalkHistory, type Answer, type ChangeMessage, type DeviceAsk, type EventsTicket, type Item, type Items, type NewItem, type NewTitle, type Notice, type NoticeUnread, type PushKey, type PushRemoveRequest, type PushRemoveResult, type PushSubscriptionRequest, type PushSubscriptionResult, type RouteName, type Routes, type SettingsPatch, type SettingsWritten, type TalkRequest } from "../api/client";
import { nowSeconds, type DeskFile, type ReportImage, type AgentTalkResult, type ChangeHandlers, type ChangeSocket, type ReadResult, type Source, type TalkResult, type WriteResult } from "./source";
import { readSse } from "./sse";
import { pointerSize } from "../model/desk";
import { headerToken, readToken } from "./token";

export async function* talkEvents<E = AgentTalkEvent>(body: ReadableStream<Uint8Array>): AsyncGenerator<E> {
  for await (const frame of readSse(body)) {
    yield { event: frame.event, data: JSON.parse(frame.data) } as E;
  }
}

declare global {
  interface Window {

    __LINA_APP_LABEL__?: unknown;
  }
}

export interface AppLabel {
  readonly text: string;
  readonly kind: "real" | "test" | null;
}

const LABEL_MAX = 20;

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

  readonly token?: () => string | null;

  readonly webSocket?: new (url: string) => WebSocket;

  readonly location?: Pick<Location, "href">;
}

export function eventsUrl(href: string, ticket: string, since: string | null): string {
  const url = new URL(EVENTS_PATH, href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.hash = "";
  url.search = "";
  url.searchParams.set("ticket", ticket);
  if (since) url.searchParams.set("since", since);
  return url.toString();
}

const REFUSED_CODES: ReadonlySet<number> = new Set([1008, 4401, 4403]);

const NOT_THE_READ: WriteResult<never> = { ok: false, status: 412, detail: null };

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

  changes(since: string | null, handlers: ChangeHandlers): ChangeSocket {
    let ended = false;
    const end = (refused: boolean) => {
      if (ended) return;
      ended = true;
      handlers.closed(refused);
    };
    let socket: WebSocket | undefined;
    const connect = async () => {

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

      connected.onerror = () => connected.close();
      connected.onclose = (event: CloseEvent) => end(REFUSED_CODES.has(event.code));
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

  private withToken(headers: Record<string, string>): Record<string, string> | null {
    const token = this.token();
    if (!token) return headers;
    if (!headerToken(token)) return null;
    headers["X-Hermes-Session-Token"] = token;
    return headers;
  }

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

  talk(id: string, body: TalkRequest, signal?: AbortSignal): Promise<AgentTalkResult> {
    return this.turn<AgentTalkEvent>(talkPath(id), body, signal);
  }

  itemTalkHistory(id: string): Promise<ReadResult<AgentTalkHistory>> {
    const url = talkPath(id);
    this.etags.delete(url);
    return this.get<AgentTalkHistory>(url);
  }

  agentTalk(agent: string, body: TalkRequest, signal?: AbortSignal): Promise<AgentTalkResult> {
    return this.turn<AgentTalkEvent>(agentTalkPath(agent), body, signal);
  }

  async stopAgentTalk(agent: string): Promise<WriteResult<null>> {
    const res = await this.request(agentTalkStopPath(agent), { method: "POST", accept: "application/json", keepalive: true });
    if ("err" in res) return res.err;
    if (res.response.status === 204) return { ok: true, data: null };
    const { detail } = await readJsonError(res.response);
    return { ok: false, status: res.response.ok ? 0 : res.response.status, detail };
  }

  agentTalkHistory(agent: string): Promise<ReadResult<AgentTalkHistory>> {
    const url = agentTalkPath(agent);
    this.etags.delete(url);
    return this.get<AgentTalkHistory>(url);
  }

  private async turn<E>(path: string, body: TalkRequest, signal?: AbortSignal): Promise<TalkResult<E>> {
    const res = await this.request(path, { method: "POST", accept: "text/event-stream", body, signal });
    if ("err" in res) return { ok: false, status: res.err.status, code: null };
    if (res.response.ok && res.response.body) return { ok: true, events: talkEvents<E>(res.response.body) };
    const { code, detail } = await readJsonError(res.response);
    return { ok: false, status: res.response.ok ? 0 : res.response.status, code, message: detail };
  }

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

  private settingsTag(revision: string): string | undefined | null {
    const tag = this.etags.get(SETTINGS_PATH);
    const named = tag?.match(/^(?:W\/)?"(r\d+)-/)?.[1];
    return named === undefined || named === revision ? tag : null;
  }

  private async request(path: string, opt: { method: "POST" | "PATCH"; accept: string; body?: unknown; contentType?: string; ifMatch?: string; signal?: AbortSignal; keepalive?: boolean }): Promise<{ response: Response } | { err: Extract<WriteResult<never>, { ok: false }> }> {
    const base: Record<string, string> = { Accept: opt.accept };
    if (opt.body !== undefined) base["Content-Type"] = opt.contentType ?? "application/json";
    if (opt.ifMatch) base["If-Match"] = opt.ifMatch;
    const headers = this.withToken(base);
    if (!headers) return { err: { ok: false, status: 401, detail: null } };
    try {
      return { response: await this.fetchImpl(path, { method: opt.method, headers, body: opt.body === undefined ? undefined : JSON.stringify(opt.body), credentials: "same-origin", signal: opt.signal, keepalive: opt.keepalive }) };
    } catch {
      return { err: { ok: false, status: 0, detail: null } };
    }
  }

  private async post<T>(path: string, body: unknown, options: { method?: "POST" | "PATCH"; contentType?: string; ifMatch?: string } = {}): Promise<WriteResult<T>> {
    const res = await this.request(path, { method: options.method ?? "POST", accept: "application/json", body, contentType: options.contentType, ifMatch: options.ifMatch, keepalive: true });
    if ("err" in res) return res.err;
    const { json, code, detail } = await readJsonError(res.response);
    if (res.response.ok && json !== null) return { ok: true, data: json as T };
    return { ok: false, status: res.response.ok ? 0 : res.response.status, detail, code };
  }
}

async function readJsonError(response: Response): Promise<{ json: unknown; code: string | null; detail: string | null }> {
  let json: unknown = null;
  try {
    json = await response.json();
  } catch {
    json = null;
  }
  const error = typeof json === "object" && json !== null ? (json as { error?: { message?: unknown; code?: unknown } }).error : undefined;
  return { json, detail: typeof error?.message === "string" ? error.message : null, code: typeof error?.code === "string" ? error.code : null };
}
