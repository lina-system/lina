import type { CallDecision, ActivityLine, AgentCard, AgentChange, AgentSettings, NotebookDetail, NotebookEntries, AgentTalkEvent, AgentTalkHistory, Answer, Automation, AutomationAction, ChangeMessage, CodexDevicePrompt, CodexDeviceRequest, DeviceAsk, Item, Items, NewItem, NewTitle, NodeChange, NodeDetails, NodeInvite, NodeUpdate, Notice, NoticeUnread, OutgoingBadge, Paired, PairingRemoved, PairingStarted, PreviewAddress, PushKey, PushRemoveRequest, PushRemoveResult, PushSubscriptionRequest, PushSubscriptionResult, RouteName, Routes, SeenRequest, SeenResult, SettingsPatch, SettingsWritten, TalkReferences, TalkRequest, TalkSources, WorkSearch } from "../api/client";
import type { components } from "../api/goals.generated";
import type { Lookup } from "./desk-versions";
import type { readFeed, readTimeline, readScenarios, readScenario } from "../api/unbuilt";
import type { FeedReading, PersonalPost } from "../model/feed";

import type { AccessCan, AccessRead, AccessWrite } from "../views/access-model";
import type { DeskRef, ViewEdit, ViewEditResult, ViewList, ViewOpen } from "../views/view-model";

export type GoalSources = components["schemas"]["GoalSources"];
export type DeskSearch = components["schemas"]["DeskSearch"];

import type { TalkSearch } from "../api/client";

export type ReadResult<T> =
  | { readonly kind: "data"; readonly data: T; readonly at: number }
  | { readonly kind: "unchanged"; readonly at: number }
  | { readonly kind: "missing"; readonly at: number }
  | { readonly kind: "failed"; readonly offline: boolean; readonly at: number; readonly denied?: boolean; readonly retryable?: true; readonly gone?: true };

export type WriteResult<T> = { readonly ok: true; readonly data: T } | { readonly ok: false; readonly status: number; readonly detail: string | null; readonly code?: string | null };

/** What a new device checks, in order. A failed pairing names the first that did not hold. */
export const PAIR_CHECKS = ["address", "core", "code"] as const;
export type PairCheck = (typeof PAIR_CHECKS)[number];
export type PairResult = { readonly ok: true; readonly data: Paired } | { readonly ok: false; readonly check: PairCheck };

export type TalkResult<E = AgentTalkEvent> = { readonly ok: true; readonly events: AsyncIterable<E> } | { readonly ok: false; readonly status: number; readonly code: string | null; readonly message?: string | null };

export type AgentTalkResult = TalkResult<AgentTalkEvent>;

export interface ChangeHandlers {
  message(message: ChangeMessage): void;
  closed(refused: boolean): void;
}

export interface ChangeSocket {
  close(): void;
}

import type { components as Permissions } from "../api/permissions.generated";
export type OAuth = Permissions["schemas"];
export interface Source {
  initialFeedReading?(): FeedReading;
  readonly personalPosts?: PersonalPost[];
  readonly readFeed: typeof readFeed;
  readonly readTimeline: typeof readTimeline;
  readonly readScenarios: typeof readScenarios;
  readonly readScenario: typeof readScenario;
  oauthStatus(id: string, signal: AbortSignal): Promise<ReadResult<OAuth["OAuthStatus"]>>;
  startOAuth(input: OAuth["OAuthStart"]): Promise<WriteResult<OAuth["OAuthStarted"]>>;
  completeOAuth(id: string, query: string): Promise<WriteResult<OAuth["OAuthCompleted"]>>;
  cancelOAuth(id: string): Promise<WriteResult<OAuth["OAuthCancelled"]>>;
  revokeOAuth(id: string): Promise<WriteResult<OAuth["OAuthRevoked"]>>;
  read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>>;
  answer(id: string, body: Answer): Promise<WriteResult<Items>>;
  check(ids: readonly string[]): Promise<WriteResult<Items>>;
  reopen(id: string): Promise<WriteResult<Item>>;
  /** The person takes a code task's branch to their own Mac, or hands it back at the commit they pushed it at (lina#600). */
  takeOver(id: string): Promise<WriteResult<Item>>;
  handBack(id: string, head: string): Promise<WriteResult<Item>>;
  rename(id: string, body: NewTitle): Promise<WriteResult<Item>>;
  markNoticeRead(id: string): Promise<WriteResult<Notice>>;
  markNoticesRead(through: string): Promise<WriteResult<NoticeUnread>>;
  openPreview(run: string): Promise<WriteResult<PreviewAddress>>;
  addItem(body: NewItem): Promise<WriteResult<Item>>;
  changeAutomation(agent: string, id: string, action: AutomationAction): Promise<WriteResult<Automation>>;
  freshGoals(agent: string): Promise<Items["items"]>;
  talk(id: string, body: TalkRequest, signal?: AbortSignal): Promise<AgentTalkResult>;
  searchTalk(query: string, signal?: AbortSignal): Promise<ReadResult<TalkSearch>>;
  itemTalkHistory(id: string): Promise<ReadResult<AgentTalkHistory>>;
  agentTalk(agent: string, body: TalkRequest, signal?: AbortSignal): Promise<AgentTalkResult>;
  stopAgentTalk(agent: string, message?: string): Promise<WriteResult<null>>;
  agentTalkHistory(agent: string): Promise<ReadResult<AgentTalkHistory>>;
  talkImage(agent: string, message: string, position: number, signal?: AbortSignal, version?: number): Promise<ReportImage>;
  talkReferences(agent: string, q: string, signal?: AbortSignal): Promise<ReadResult<TalkReferences>>;
  /** The largest file, in bytes, that a message carries in itself; `null` when it could not be read. */
  talkFileLimit: () => Promise<number | null>;
  talkSources(agent: string, signal?: AbortSignal): Promise<ReadResult<TalkSources>>;
  changes(since: string | null, handlers: ChangeHandlers): ChangeSocket;
  pushKey(): Promise<ReadResult<PushKey>>;
  savePushSubscription(body: PushSubscriptionRequest): Promise<WriteResult<PushSubscriptionResult>>;
  removePushSubscription(body: PushRemoveRequest): Promise<WriteResult<PushRemoveResult>>;
  /** The number of open `now` items, each until it is answered, for the installed app's icon (lina#177). */
  outgoingBadge(): Promise<ReadResult<OutgoingBadge>>;
  /** The person opened an item: the core drops its unsent notifications and withdraws its sent ones (lina#177). */
  markOutgoingSeen(body: SeenRequest): Promise<WriteResult<SeenResult>>;
  notebook(agent: string): Promise<ReadResult<NotebookEntries>>;
  notebookEntry(agent: string, id: string): Promise<ReadResult<NotebookDetail>>;
  agentSettings(agent: string): Promise<ReadResult<AgentSettings>>;
  patchAgent(agent: string, patch: AgentChange): Promise<WriteResult<AgentCard>>;
  patchSettings(patch: SettingsPatch, revision: string): Promise<WriteResult<SettingsWritten>>;
  rollbackSettings(revision: string): Promise<WriteResult<SettingsWritten>>;
  startCodexDevice(name: string): Promise<WriteResult<CodexDeviceRequest>>;
  codexPrompt(name: string, ask: string, signal: AbortSignal): Promise<ReadResult<CodexDevicePrompt>>;
  signInDevice(name: string, tool: string): Promise<WriteResult<DeviceAsk>>;
  cancelDeviceSignIn(name: string, ask: string): Promise<WriteResult<null>>;
  inviteNode(name: string): Promise<WriteResult<NodeInvite>>;
  updateNode(name: string, change: NodeUpdate): Promise<WriteResult<NodeDetails>>;
  removeNode(name: string, renew: boolean): Promise<WriteResult<NodeChange>>;
  startPairing(name: string): Promise<WriteResult<PairingStarted>>;
  removePairing(id: string): Promise<WriteResult<PairingRemoved>>;
  pair(code: string): Promise<PairResult>;
  reportImage(id: string, position: number, shownVersion: number, signal?: AbortSignal): Promise<ReportImage>;
  picture(path: string, signal?: AbortSignal): Promise<ReportImage>;
  readonly deskVersions?: import("./desk-versions").VersionSource;
  goalSources(goal: string, instruction?: string, signal?: AbortSignal): Promise<ReadResult<GoalSources>>;
  callDecision(id: number): Promise<ReadResult<CallDecision>>;
  deskLookup(repo: string, path: string, signal?: AbortSignal): Promise<ReadResult<Lookup>>;
  deskSearch(q: string, signal?: AbortSignal): Promise<ReadResult<DeskSearch>>;
  /** The file as it is now, or as `commit` saved it. */
  deskFile(repo: string, path: string, commit?: string): Promise<DeskFile>;
  views(): Promise<ViewList>;
  openView(id: string): Promise<ViewOpen>;
  editView(edit: ViewEdit): Promise<ViewEditResult>;
  deskAccess(file: DeskRef): Promise<AccessRead>;
  allowAccess(file: DeskRef, shown: string, agent: string, can: AccessCan): Promise<AccessWrite>;
  revokeAccess(file: DeskRef, agent: string): Promise<AccessWrite>;
  runActivity(run: string, after: number, signal: AbortSignal): Promise<ReadResult<ActivityLine[]>>;
  cancelRun(run: string): Promise<WriteResult<null>>;
  runFile(run: string, name: string): Promise<DeskFile>;
  searchWork(query: string, signal?: AbortSignal): Promise<WriteResult<WorkSearch>>;
}

export type DeskFile =
  | { readonly ok: true; readonly etag?: string; readonly kind: "bytes"; readonly size: number; readonly blob: Blob }
  | { readonly ok: true; readonly etag?: string; readonly kind: "large"; readonly size: number; readonly url: string | null }
  | { readonly ok: false; readonly status: number };
export type ReportImage = { readonly ok: true; readonly url: string; release(): void } | { readonly ok: false; readonly status: number };
export const nowSeconds = () => Date.now() / 1000;
