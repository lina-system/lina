import { readFeed, readTimeline } from "../api/unbuilt";
import { scenarioDetail, scenarioSummary } from "../api/scenarios";
import {
  agentPath, notebookPath, type NotebookDetail, type NotebookEntries, agentTalkPath, agentTalkStopPath, answerPath, BOARD_BASE, CLIENT_HEADER, accessPath, ACCESS_ALLOW_PATH, ACCESS_REVOKE_PATH, deskFilePath, VIEW_EDIT_PATH, viewPath, VIEWS_PATH, EVENTS_PATH, EVENTS_TICKET_PATH, ITEMS_CHECK_PATH, ITEMS_PATH,
  noticeReadPath, NOTICES_READ_PATH, PAIR_PATH, PAIRINGS_PATH, OUTGOING_BADGE_PATH, OUTGOING_SEEN_PATH, PUSH_KEY_PATH, PUSH_REMOVE_PATH, PUSH_SUBSCRIPTIONS_PATH, previewPath, reopenPath, runActivityPath, runCancelPath, takeOverPath, handBackPath, reportImagePath,
  routePath, runFilePath, SETTINGS_PATH, SETTINGS_ROLLBACK_PATH, talkImagePath, talkPath, talkReferencesPath, talkSourcesPath, titlePath,
  type CallDecision, type ActivityLine, type AgentCard, type AgentChange, type AgentSettings, type AgentTalkEvent, type AgentTalkHistory, type Answer, type ChangeMessage, type ClientName, type CodexDevicePrompt, type CodexDeviceRequest, type DeviceAsk, type EventsTicket, type Item,
  type Items, type NewItem, type NewTitle, type NodeChange, type NodeDetails, type NodeInvite, type NodeUpdate, type Notice, type NoticeUnread, type OutgoingBadge, type Paired, type PairingRemoved, type PairingStarted, type PreviewAddress, type PushKey, type PushRemoveRequest, type WorkSearch, type PushRemoveResult, type PushSubscriptionRequest, type PushSubscriptionResult, type RouteName, type Routes, type SeenRequest, type SeenResult, type SettingsPatch, type SettingsWritten, type TalkReferences, type TalkRequest, type TalkSources,
} from "../api/client";
import { SCENARIOS_PATH, scenarioPath, type ScenarioCatalog, type ScenarioDetail } from "../api/client";
import { automationPath, type Automation, type AutomationAction } from "../api/client";
import { LARGE_FILES_PATH, type LargeFileThreshold } from "../api/client";
import { activityBatch } from "../activity/lines";
import { pointerSize } from "../model/desk";
import type { DeskViewConflictBody, DeskViewSavedBody, TalkSearch } from "../api/client";
import type { AccessCan, AccessRead, AccessRefusal, AccessWrite, Allowed } from "../views/access-model";
import type { DeskRef, ViewEdit, ViewEditResult, ViewList, ViewOpen, ViewRead, ViewRecord, ViewSummary } from "../views/view-model";
import { nowSeconds, type ChangeHandlers, type ChangeSocket, type DeskFile, type DeskSearch, type GoalSources, type PairResult, type ReadResult, type ReportImage, type Source, type TalkResult, type WriteResult, type OAuth } from "./source";
import { OLDER_CORE_FILE_LIMIT, versionSource, type Lookup } from "./desk-versions";
import { readSse } from "./sse";
import { headerToken, readToken } from "./token";

export async function* talkEvents<E = AgentTalkEvent>(body: ReadableStream<Uint8Array>): AsyncGenerator<E> {
  for await (const frame of readSse(body)) yield { event: frame.event, data: JSON.parse(frame.data) } as E;
}
declare global { interface Window { __LINA_APP_LABEL__?: unknown; } }
export interface AppLabel { readonly text: string; readonly kind: "real" | "test" | null; }
const LABEL_MAX = 20;
export function bootstrapLabel(host: Partial<Window> = window): AppLabel | null {
  const value = host.__LINA_APP_LABEL__;
  if (typeof value !== "object" || value === null) return null;
  const { text, kind } = value as { text?: unknown; kind?: unknown };
  if (typeof text !== "string") return null;
  const trimmed = text.trim(), length = [...trimmed].length;
  return length < 1 || length > LABEL_MAX ? null : { text: trimmed, kind: kind === "real" || kind === "test" ? kind : null };
}
export interface HttpOptions { readonly fetch?: typeof fetch; readonly token?: () => string | null; readonly webSocket?: new (url: string) => WebSocket; readonly location?: Pick<Location, "href">; }
export function eventsUrl(href: string, ticket: string, since: string | null): string {
  const url = new URL(EVENTS_PATH, href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:"; url.hash = ""; url.search = "";
  url.searchParams.set("ticket", ticket);
  if (since) url.searchParams.set("since", since);
  return url.toString();
}
const REFUSED_CODES: ReadonlySet<number> = new Set([1008, 4401, 4403]), NOT_THE_READ: WriteResult<never> = { ok: false, status: 412, detail: null };

// After a reload the browser would answer an unchanged list from its cache, with the time of the old reading.
const NODES_PATH = routePath("devices");
// The store reads one list at a time, so a request that a dead network never answers would hold back every later one.
const READ_LIMIT_MS = 30_000;

export class HttpSource implements Source {
  readonly readFeed = readFeed;
  readonly readTimeline = readTimeline;
  readonly deskVersions;
  private readonly etags = new Map<string, string>();
  private readonly fetchImpl: typeof fetch;
  private readonly token: () => string | null;
  private signedIn: string | null = null;
  private readonly webSocket: (url: string) => WebSocket;
  private readonly href: () => string;

  /** `client` is the one name this build sends as `X-Lina-Client` on the requests the core asks it for. */
  constructor(private readonly client: ClientName, options: HttpOptions = {}) {
    this.fetchImpl = options.fetch ?? ((input, init) => fetch(input, init));
    this.token = options.token ?? (() => readToken());
    this.deskVersions = versionSource((url) => this.get(url, undefined, false), (url, body, opt) => this.post(url, body, opt), this.fetchImpl, (headers) => this.withToken(headers));
    const Socket = options.webSocket;
    this.webSocket = Socket ? (url) => new Socket(url) : (url) => new WebSocket(url);
    this.href = () => (options.location ?? window.location).href;
  }

  changes(since: string | null, handlers: ChangeHandlers): ChangeSocket {
    let ended = false, socket: WebSocket | undefined;
    const asking = new AbortController();
    const end = (refused: boolean) => { if (!ended) { ended = true; handlers.closed(refused); } };
    void (async () => {
      const result = await this.post<EventsTicket>(EVENTS_TICKET_PATH, undefined, { signal: asking.signal });
      if (ended) return;
      if (!result.ok) return end(result.status === 401 || result.status === 403);
      const ticket = result.data.ticket;
      if (typeof ticket !== "string" || !ticket) return end(false);
      let connected: WebSocket;
      try { connected = this.webSocket(eventsUrl(this.href(), ticket, since)); } catch { queueMicrotask(() => end(false)); return; }
      socket = connected;
      connected.onmessage = (event: MessageEvent) => { if (!ended) try { handlers.message(JSON.parse(String(event.data)) as ChangeMessage); } catch { connected.close(); end(false); } };
      connected.onerror = () => connected.close();
      connected.onclose = (event: CloseEvent) => end(REFUSED_CODES.has(event.code));
    })();
    return { close: () => { ended = true; asking.abort(); socket?.close(); } };
  }

  // The store can discard a late status or report answer. Its tag could then yield a 304 for a body the store never kept.
  read = <N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> => this.get(routePath(name, id), AbortSignal.timeout(READ_LIMIT_MS), name !== "status" && name !== "report");
  /**
   * Binds this source to the first token it is given: a request goes out only while the stored token is that one, so work
   * one person started never goes on as another (lina#832). False for any other token, which needs a source of its own.
   */
  signInAs(token: string): boolean { this.signedIn ??= token; return this.signedIn === token; }
  /** Whether the token stored now is one this source may use. */
  get current(): boolean { const token = this.token(); return !!token && (this.signedIn === null || token === this.signedIn); }
  /** Whether the stored token is another sign-in's: what the device keeps is no longer this one's, and a refusal here says nothing about it. */
  get replaced(): boolean { return this.token() !== null && !this.current; }
  private withToken(headers: Record<string, string>): Record<string, string> | null {
    const token = this.token();
    if (this.signedIn !== null && token !== this.signedIn) return null;
    if (!token) return headers;
    if (!headerToken(token)) return null;
    headers["X-Lina-Token"] = token;
    return headers;
  }
  private async loadImage(path: string, signal?: AbortSignal): Promise<ReportImage> {
    const headers = this.withToken({ Accept: "image/*" });
    if (!headers) return { ok: false, status: 401 };
    let response: Response;
    try { response = await this.fetchImpl(path, { headers, credentials: "same-origin", signal }); } catch { return { ok: false, status: 0 }; }
    if (!response.ok || !(response.headers.get("Content-Type") ?? "").startsWith("image/")) return { ok: false, status: response.ok ? 401 : response.status };
    try { const url = URL.createObjectURL(await response.blob()); return { ok: true, url, release: () => URL.revokeObjectURL(url) }; } catch { return { ok: false, status: 0 }; }
  }

  reportImage = (id: string, position: number, shownVersion: number, signal?: AbortSignal) => this.loadImage(reportImagePath(id, position, shownVersion), signal);
  talkImage = (agent: string, message: string, position: number, signal?: AbortSignal, version?: number) => this.loadImage(talkImagePath(agent, message, position, version), signal);
  picture = (path: string, signal?: AbortSignal) => this.loadImage(path, signal);
  goalSources = (goal: string, instruction?: string, signal?: AbortSignal) => this.get<GoalSources>(`${ITEMS_PATH}/${encodeURIComponent(goal)}/sources${instruction ? `?${new URLSearchParams({ instruction })}` : ""}`, signal, false);
  callDecision = (id: number) => this.get<CallDecision>(`${BOARD_BASE}/decisions/${id}`, undefined, false);
  deskLookup = (repo: string, path: string, signal?: AbortSignal) => this.get<Lookup>(`${BOARD_BASE}/desk/lookup?${new URLSearchParams({ repo, path })}`, signal, false);
  deskSearch = (q: string, signal?: AbortSignal) => this.get<DeskSearch>(`${BOARD_BASE}/desk/search?${new URLSearchParams({ q })}`, signal, false);
  deskFile = (repo: string, path: string, commit?: string) => this.file(deskFilePath(repo, path, commit));
  runFile = (run: string, name: string) => this.file(runFilePath(run, name));
  searchWork = (query: string, signal?: AbortSignal) => this.post<WorkSearch>(`${BOARD_BASE}/goals/search`, { query }, { signal });

  readScenarios: Source["readScenarios"] = async () => {
    const r = await this.get<ScenarioCatalog>(SCENARIOS_PATH, undefined, false);
    return r.kind === "data" ? { kind: "data", data: r.data.scenarios.map(scenarioSummary) } : { kind: "failed" };
  };
  readScenario: Source["readScenario"] = async (id) => {
    const r = await this.get<ScenarioDetail>(scenarioPath(id), undefined, false);
    if (r.kind === "data") return { kind: "data", data: scenarioDetail(r.data.scenario) };
    return { kind: r.kind === "missing" ? "missing" : r.kind === "failed" && r.gone ? "retired" : "failed" };
  };

  // Views (#26 contract v0.1): opened by an id that survives moves; every write is one edit over the version shown.
  async views(): Promise<ViewList> {
    const r = await this.get<{ views: readonly ViewSummary[] }>(VIEWS_PATH, undefined, false);
    return r.kind === "data" ? { ok: true, views: r.data.views } : { ok: false, status: r.kind === "failed" && r.denied ? 403 : r.kind === "missing" ? 404 : 0 };
  }
  async openView(id: string): Promise<ViewOpen> {
    const res = await this.request(viewPath(id), { method: "GET", accept: "application/json" });
    const status = "err" in res ? res.err.status : res.response.status;
    if (!("err" in res) && res.response.ok) {
      try { return { ok: true, view: (await res.response.json()) as ViewRead }; } catch { return { ok: false, code: "failed" }; }
    }
    // The core refuses a definition or records it cannot read with 400 or 422. Anything else is a read to try again.
    return { ok: false, code: status === 404 && "response" in res && (await readJsonError(res.response)).code === "unknown_view" ? "unknown_view" : status === 401 ? "token_refused" : status === 403 ? "not_allowed" : status === 400 || status === 422 ? "unreadable" : "failed" };
  }
  async editView(edit: ViewEdit): Promise<ViewEditResult> {
    const res = await this.request(VIEW_EDIT_PATH, { method: "POST", accept: "application/json", body: edit });
    if (("err" in res ? res.err : res.response).status === 401) return { ok: false, code: "token_refused" };
    if ("err" in res) return { ok: false, code: "failed" };
    let json: unknown = null;
    try { json = await res.response.json(); } catch { json = null; }
    const body = (json ?? {}) as Partial<DeskViewSavedBody> & Partial<Omit<DeskViewConflictBody, "error">> & { error?: { code?: string } };
    if (res.response.ok && typeof body.version === "string") return { ok: true, version: body.version, record: (body.record ?? null) as ViewRecord | null };
    const code = body.error?.code === "not_owner_device" ? "not_allowed" : body.error?.code;
    const known = code === "conflict" || code === "source_missing" || code === "not_allowed" || code === "unsupported" || code === "invalid_edit" || code === "unknown_view";
    return { ok: false, code: known ? code : "failed", ...(body.source ? { source: body.source } : {}), ...(body.current ? { current: body.current as { version: string; records: ViewRecord[] } } : {}) };
  }

  // Access to one Desk file (#26, contracts/openapi/permissions.yaml): read with the session, written from an owner device alone.
  async deskAccess(file: DeskRef): Promise<AccessRead> {
    const r = await this.get<{ file: string; agents: readonly Allowed[] }>(accessPath(file.repo, file.path), undefined, false);
    return r.kind === "data" ? { ok: true, file: r.data.file, agents: r.data.agents } : { ok: false, code: r.kind === "missing" ? "unknown_file" : "failed" };
  }
  allowAccess = (file: DeskRef, shown: string, agent: string, can: AccessCan) => this.accessWrite(ACCESS_ALLOW_PATH, { repo: file.repo, path: file.path, file: shown, agent, can });
  revokeAccess = (file: DeskRef, agent: string) => this.accessWrite(ACCESS_REVOKE_PATH, { repo: file.repo, path: file.path, agent });
  private async accessWrite(path: string, body: unknown): Promise<AccessWrite> {
    const r = await this.post<unknown>(path, body);
    if (r.ok) return { ok: true };
    const known: readonly AccessRefusal[] = ["not_owner_device", "unknown_repo", "unknown_file", "unknown_agent", "invalid_access", "file_replaced"];
    return { ok: false, code: known.find((c) => c === r.code) ?? "failed" };
  }

  private async file(address: string): Promise<DeskFile> {
    const headers = this.withToken({});
    if (!headers) return { ok: false, status: 401 };
    try {
      const response = await this.fetchImpl(address, { headers, credentials: "same-origin" });
      if (!response.ok) return { ok: false, status: response.status };
      const etag = response.headers.get("ETag") ?? undefined;
      if ((response.headers.get("Content-Type") ?? "").startsWith("application/vnd.lina.large-file+json")) {
        const { size, url, expires_at } = (await response.json()) ?? {};
        const served = Date.parse(response.headers.get("Date") ?? "");
        if (typeof expires_at === "number" && expires_at * 1000 <= served) return { ok: false, status: 410 };
        if (typeof size !== "number") return { ok: false, status: response.status };
        return { ok: true, kind: "large", size, etag, url: typeof url === "string" && url.trim() ? url : null };
      }
      const blob = await response.blob(), size = pointerSize(new Uint8Array(await blob.slice(0, 129).arrayBuffer()));
      return size === null ? { ok: true, kind: "bytes", size: blob.size, blob, etag } : { ok: true, kind: "large", size, url: null, etag };
    } catch (error) { return { ok: false, status: error instanceof SyntaxError ? 200 : 0 }; }
  }

  // Untagged: nothing keeps the last answer, so a 304 would leave the caller without a key.
  pushKey = () => this.get<PushKey>(PUSH_KEY_PATH, undefined, false);
  savePushSubscription = (body: PushSubscriptionRequest) => this.post<PushSubscriptionResult>(PUSH_SUBSCRIPTIONS_PATH, body);
  removePushSubscription = (body: PushRemoveRequest) => this.post<PushRemoveResult>(PUSH_REMOVE_PATH, body);
  outgoingBadge = () => this.get<OutgoingBadge>(OUTGOING_BADGE_PATH, undefined, false);
  markOutgoingSeen = (body: SeenRequest) => this.post<SeenResult>(OUTGOING_SEEN_PATH, body);

  private async get<T>(url: string, signal?: AbortSignal, tagged = true, retryStatuses?: readonly number[]): Promise<ReadResult<T>> {
    const headers = this.withToken({ Accept: "application/json" });
    if (!headers) return { kind: "failed", offline: false, at: nowSeconds(), denied: true };
    const etag = tagged ? this.etags.get(url) : undefined;
    if (etag) headers["If-None-Match"] = etag;
    let response: Response;
    try { response = await this.fetchImpl(url, { headers, credentials: "same-origin", signal, cache: url === NODES_PATH ? "no-store" : "default" }); } catch { return { kind: "failed", offline: true, at: nowSeconds() }; }
    const at = nowSeconds();
    if (response.status === 304) return { kind: "unchanged", at };
    if (response.status === 404 || response.status === 405) return { kind: "missing", at };
    if (response.status === 410) return { kind: "failed", offline: false, at, gone: true };
    if (response.status === 401 || response.status === 403) return { kind: "failed", offline: false, at, denied: true };
    if (retryStatuses?.includes(response.status)) return { kind: "failed", offline: false, at, retryable: true };
    if (!response.ok) return { kind: "failed", offline: false, at };
    try { const data = (await response.json()) as T, tag = response.headers.get("ETag"); if (tag && tagged) this.etags.set(url, tag); return { kind: "data", data, at }; }
    catch { return { kind: "failed", offline: signal?.aborted ?? false, at }; }
  }

  addItem = (body: NewItem) => this.post<Item>(ITEMS_PATH, body, { client: true });
  answer = (id: string, body: Answer) => this.post<Items>(answerPath(id), body, { client: true });
  check = (ids: readonly string[]) => this.post<Items>(ITEMS_CHECK_PATH, { items: ids });
  reopen = (id: string) => this.post<Item>(reopenPath(id), {});
  takeOver = (id: string) => this.post<Item>(takeOverPath(id), {});
  handBack = (id: string, head: string) => this.post<Item>(handBackPath(id), { head });
  changeAutomation = (agent: string, id: string, action: AutomationAction) => this.post<Automation>(automationPath(agent, id, action), undefined);
  rename = (id: string, body: NewTitle) => this.post<Item>(titlePath(id), body, { client: true });
  markNoticeRead = (id: string) => this.post<Notice>(noticeReadPath(id), undefined);
  markNoticesRead = (through: string) => this.post<NoticeUnread>(NOTICES_READ_PATH, { through });
  openPreview = (run: string) => this.post<PreviewAddress>(previewPath(run), {});
  async freshGoals(agent: string): Promise<Items["items"]> {
    const headers = this.withToken({ Accept: "application/json" });
    if (!headers) return [];
    try {
      const url = `${ITEMS_PATH}?${new URLSearchParams({ kind: "goal", agent })}`;
      const response = await this.fetchImpl(url, { headers, credentials: "same-origin", cache: "no-store" });
      if (response.status !== 200) return [];
      const list: Items = await response.json();
      return Array.isArray(list?.items) ? list.items : [];
    } catch { return []; }
  }

  talk = (id: string, body: TalkRequest, signal?: AbortSignal) => this.turn<AgentTalkEvent>(talkPath(id), body, signal);
  agentTalk = (agent: string, body: TalkRequest, signal?: AbortSignal) => this.turn<AgentTalkEvent>(agentTalkPath(agent), body, signal);
  async searchTalk(query: string, signal?: AbortSignal): Promise<ReadResult<TalkSearch>> {
    const result = await this.request(`${BOARD_BASE}/talk/search`, { method: "POST", accept: "application/json", body: { query }, signal });
    const at = nowSeconds();
    if ("err" in result) return { kind: "failed", at, offline: result.err.status === 0, denied: result.err.status === 401 };
    const { response } = result;
    if (!response.ok) return { kind: "failed", at, offline: false, denied: response.status === 401 || response.status === 403 };
    try { return { kind: "data", at, data: await response.json() }; }
    catch { return { kind: "failed", at, offline: false }; }
  }
  itemTalkHistory = (id: string) => this.freshGet<AgentTalkHistory>(talkPath(id));
  agentTalkHistory = (agent: string) => this.freshGet<AgentTalkHistory>(agentTalkPath(agent));
  // Each @ query is its own address and is never cached: a 304 would carry no list.
  talkReferences = (agent: string, q: string, signal?: AbortSignal) => this.get<TalkReferences>(talkReferencesPath(agent, q), signal, false);
  // Read for each choice, since a restarted core can have another one. Only a core without the route takes the
  // default: after a failed read the limit is unknown.
  talkFileLimit = async () => {
    const read = await this.get<LargeFileThreshold>(LARGE_FILES_PATH, undefined, false);
    return read.kind === "data" ? read.data.pointer_threshold : read.kind === "missing" ? OLDER_CORE_FILE_LIMIT : null;
  };
  talkSources = (agent: string, signal?: AbortSignal) => this.freshGet<TalkSources>(talkSourcesPath(agent), signal);
  oauthStatus = (id: string, signal: AbortSignal) => this.get<OAuth["OAuthStatus"]>(BOARD_BASE + "/oauth/flows/" + encodeURIComponent(id), signal, false);
  startOAuth = (input: OAuth["OAuthStart"]) => this.post<OAuth["OAuthStarted"]>(BOARD_BASE + "/oauth/flows", input);
  completeOAuth = (id: string, query: string) => this.post<OAuth["OAuthCompleted"]>(BOARD_BASE + "/oauth/flows/" + encodeURIComponent(id) + "/complete", { query });
  cancelOAuth = (id: string) => this.post<OAuth["OAuthCancelled"]>(BOARD_BASE + "/oauth/flows/" + encodeURIComponent(id) + "/cancel", {});
  revokeOAuth = (id: string) => this.post<OAuth["OAuthRevoked"]>(BOARD_BASE + "/oauth/grants/" + encodeURIComponent(id) + "/revoke", {});
  startCodexDevice = (name: string) => this.post<CodexDeviceRequest>(`${BOARD_BASE}/nodes/${encodeURIComponent(name)}/codex-device-sign-in`, {});
  codexPrompt = (name: string, ask: string, signal: AbortSignal) => this.get<CodexDevicePrompt>(`${BOARD_BASE}/nodes/${encodeURIComponent(name)}/sign-in/${encodeURIComponent(ask)}/prompt`, signal, false, [500, 503]);
  signInDevice = (name: string, tool: string) => this.post<DeviceAsk>(`${BOARD_BASE}/nodes/${encodeURIComponent(name)}/sign-in`, { tool });
  cancelDeviceSignIn = (name: string, ask: string) => this.postEmpty(`${BOARD_BASE}/nodes/${encodeURIComponent(name)}/sign-in/${encodeURIComponent(ask)}/cancel`);
  inviteNode = (name: string) => this.post<NodeInvite>(`${BOARD_BASE}/nodes/invites`, { name });
  updateNode = (name: string, change: NodeUpdate) => this.post<NodeDetails>(`${BOARD_BASE}/nodes/${encodeURIComponent(name)}`, change, { method: "PATCH" });
  removeNode = (name: string, renew: boolean) => this.post<NodeChange>(`${BOARD_BASE}/nodes/${encodeURIComponent(name)}/remove`, renew ? { renew } : {});
  startPairing = (name: string) => this.post<PairingStarted>(PAIRINGS_PATH, { name });
  removePairing = (id: string) => this.post<PairingRemoved>(`${PAIRINGS_PATH}/${encodeURIComponent(id)}/remove`, {});
  /** Goes out without the token kept here: the code is the only credential, and that token may be another device's or refused. */
  async pair(code: string): Promise<PairResult> {
    let response: Response;
    try { response = await this.fetchImpl(PAIR_PATH, { method: "POST", headers: { Accept: "application/json", "Content-Type": "application/json" }, body: JSON.stringify({ code }), credentials: "same-origin" }); } catch { return { ok: false, check: "address" }; }
    const { json, code: refusal } = await readJsonError(response);
    if (response.ok && typeof (json as Partial<Paired> | null)?.token === "string") return { ok: true, data: json as Paired };
    return { ok: false, check: refusal === "bad_code" || refusal === "invalid_code" ? "code" : "core" };
  }
  private freshGet<T>(url: string, signal?: AbortSignal): Promise<ReadResult<T>> { this.etags.delete(url); return this.get<T>(url, signal); }

  async runActivity(run: string, after: number, signal: AbortSignal): Promise<ReadResult<ActivityLine[]>> {
    const result = await this.get<unknown>(runActivityPath(run, after), signal, false);
    if (result.kind !== "data") return result;
    return activityBatch(result.data, after) ? { ...result, data: result.data } : { kind: "failed", at: result.at, offline: false };
  }

  cancelRun = (run: string) => this.postEmpty(runCancelPath(run));
  stopAgentTalk = (agent: string, message?: string) => this.postEmpty(agentTalkStopPath(agent, message));

  private async postEmpty(path: string): Promise<WriteResult<null>> {
    const res = await this.request(path, { method: "POST", accept: "application/json", keepalive: true });
    if ("err" in res) return res.err;
    if (res.response.status === 204) return { ok: true, data: null };
    return { ok: false, status: res.response.ok ? 0 : res.response.status, detail: (await readJsonError(res.response)).detail };
  }
  private async turn<E>(path: string, body: TalkRequest, signal?: AbortSignal): Promise<TalkResult<E>> {
    const res = await this.request(path, { method: "POST", accept: "text/event-stream", body, signal, client: true });
    if ("err" in res) return { ok: false, status: res.err.status, code: null };
    if (res.response.ok && res.response.body) return { ok: true, events: talkEvents<E>(res.response.body) };
    const { code, detail } = await readJsonError(res.response);
    return { ok: false, status: res.response.ok ? 0 : res.response.status, code, message: detail };
  }
  notebook = (agent: string) => this.get<NotebookEntries>(notebookPath(agent), undefined, false);
  notebookEntry = (agent: string, id: string) => this.get<NotebookDetail>(`${notebookPath(agent)}/${encodeURIComponent(id)}`, undefined, false);
  agentSettings = (agent: string) => this.get<AgentSettings>(agentPath(agent), undefined, false);
  patchAgent = (agent: string, patch: AgentChange) => this.post<AgentCard>(agentPath(agent), patch, { method: "PATCH" });
  patchSettings(patch: SettingsPatch, revision: string): Promise<WriteResult<SettingsWritten>> {
    return this.withSettingsTag(revision, (ifMatch) => this.post(SETTINGS_PATH, patch, { method: "PATCH", contentType: "application/merge-patch+json", ifMatch }));
  }
  rollbackSettings(revision: string): Promise<WriteResult<SettingsWritten>> {
    return this.withSettingsTag(revision, (ifMatch) => this.post(SETTINGS_ROLLBACK_PATH, undefined, { ifMatch }));
  }
  private withSettingsTag(revision: string, send: (ifMatch: string | undefined) => Promise<WriteResult<SettingsWritten>>): Promise<WriteResult<SettingsWritten>> {
    const tag = this.etags.get(SETTINGS_PATH), named = tag?.match(/^(?:W\/)?"(r\d+)-/)?.[1];
    return named === undefined || named === revision ? send(tag) : Promise.resolve(NOT_THE_READ);
  }
  private async request(path: string, opt: { method: "GET" | "POST" | "PATCH" | "PUT"; accept: string; body?: unknown; contentType?: string; ifMatch?: string; signal?: AbortSignal; keepalive?: boolean; client?: boolean }): Promise<{ response: Response } | { err: Extract<WriteResult<never>, { ok: false }> }> {
    const base: Record<string, string> = { Accept: opt.accept };
    if (opt.body !== undefined) base["Content-Type"] = opt.contentType ?? "application/json";
    if (opt.ifMatch) base["If-Match"] = opt.ifMatch;
    if (opt.client) base[CLIENT_HEADER] = this.client;
    const headers = this.withToken(base);
    if (!headers) return { err: { ok: false, status: 401, detail: null } };
    try { return { response: await this.fetchImpl(path, { method: opt.method, headers, body: opt.body === undefined ? undefined : JSON.stringify(opt.body), credentials: "same-origin", signal: opt.signal, keepalive: opt.keepalive }) }; }
    catch { return { err: { ok: false, status: 0, detail: null } }; }
  }
  private async post<T>(path: string, body: unknown, options: { method?: "POST" | "PATCH" | "PUT"; contentType?: string; ifMatch?: string; client?: boolean; signal?: AbortSignal } = {}): Promise<WriteResult<T>> {
    const res = await this.request(path, { method: options.method ?? "POST", accept: "application/json", body, contentType: options.contentType, ifMatch: options.ifMatch, keepalive: !options.signal, signal: options.signal, client: options.client });
    if ("err" in res) return res.err;
    const { json, code, detail } = await readJsonError(res.response);
    return res.response.ok && json !== null ? { ok: true, data: json as T } : { ok: false, status: res.response.ok ? 0 : res.response.status, detail, code };
  }
}

export async function readJsonError(response: Response): Promise<{ json: unknown; code: string | null; detail: string | null }> {
  let json: unknown = null;
  try { json = await response.json(); } catch { json = null; }
  const error = typeof json === "object" && json !== null ? (json as { error?: { message?: unknown; code?: unknown } }).error : undefined;
  return { json, detail: typeof error?.message === "string" ? error.message : null, code: typeof error?.code === "string" ? error.code : null };
}
