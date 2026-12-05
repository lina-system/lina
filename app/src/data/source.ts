import type { AgentTalkEvent, AgentTalkHistory, Answer, ApprovalDecision, ApprovalResolved, ChangeMessage, DeviceAsk, Item, Items, ItemTalkEvent, NewItem, NewTitle, Notice, NoticeUnread, PushKey, PushRemoveRequest, PushRemoveResult, PushSubscriptionRequest, PushSubscriptionResult, RouteName, Routes, SettingsPatch, SettingsWritten, TalkEvent, TalkRequest } from "../api/client";

export type ReadResult<T> =
  | { readonly kind: "data"; readonly data: T; readonly at: number }
  | { readonly kind: "unchanged"; readonly at: number }
  | { readonly kind: "missing"; readonly at: number }
  | { readonly kind: "failed"; readonly offline: boolean; readonly at: number; readonly denied?: boolean };

/** A write's answer: the core's result, or its status with the core's `error.message` as `detail` (status 0: no answer). */
/** A refusal's `detail` is the core's `error.message`, its `code` the `error.code`, when the body carries them. */
export type WriteResult<T> = { readonly ok: true; readonly data: T } | { readonly ok: false; readonly status: number; readonly detail: string | null; readonly code?: string | null };

/**
 * A talk turn's answer: its streamed events, or the status it was refused with, the `error.code` and `error.message`
 * of a JSON body (status 0: no answer). 429 and 503 can carry the gateway's own body, so `code` may be null. A turn that
 * fails after it started ends with an `error` event, whose `data.message` is the core's own text.
 */
export type TalkResult<E = TalkEvent> = { readonly ok: true; readonly events: AsyncIterable<E> } | { readonly ok: false; readonly status: number; readonly code: string | null; readonly message?: string | null };

/** A turn in the owner's own window on one agent (lina#482): refused as a to-do's turn is, with no item. */
export type AgentTalkResult = TalkResult<AgentTalkEvent>;

/**
 * What one change stream connection tells its opener. `closed` comes once, when the connection ends or never opens;
 * `refused` when the core turned it away at the upgrade (closed before it opened, or an auth close code), which is
 * what a credential the core no longer takes looks like.
 */
export interface ChangeHandlers {
  message(message: ChangeMessage): void;
  closed(refused: boolean): void;
}

/** One open change stream connection; `close` ends it without calling `closed`. */
export interface ChangeSocket {
  close(): void;
}

/** Where the screens' data comes from, and where the owner's writes go: the core over HTTP, or the synthetic scene. */
export interface Source {
  read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>>;
  /** Answers one wait on the person (`id` is the wait's id); the core answers the open items. */
  answer(id: string, body: Answer): Promise<WriteResult<Items>>;
  /** Opens again a to-do the person ended; the core refuses any other (409). */
  reopen(id: string): Promise<WriteResult<Item>>;
  /** Gives a goal a new title; the core trims it and refuses an empty one (400). */
  rename(id: string, body: NewTitle): Promise<WriteResult<Item>>;
  /** Marks one notice read; the core answers it, and a read one again unchanged. */
  markNoticeRead(id: string): Promise<WriteResult<Notice>>;
  /** Marks every unread notice written at or before `through`, and answers how many are still unread. */
  markNoticesRead(through: string): Promise<WriteResult<NoticeUnread>>;
  addItem(body: NewItem): Promise<WriteResult<Item>>;
  /** One turn with the agent that owns the item, in that agent's app conversation; `signal` stops reading the reply. */
  talk(id: string, body: TalkRequest, signal?: AbortSignal): Promise<TalkResult<ItemTalkEvent>>;
  /** The earlier turns of the item's conversation (a goal's own), oldest first. */
  itemTalkHistory(id: string): Promise<ReadResult<AgentTalkHistory>>;
  /** One turn in the owner's own app window on `agent` (not its messenger chat); `signal` stops reading the reply. */
  agentTalk(agent: string, body: TalkRequest, signal?: AbortSignal): Promise<AgentTalkResult>;
  /**
   * End the turn running in that window, and every turn waiting behind it. The core answers 204 either way, and does
   * not wait for the turn to end: the turn's own stream says so with `run.cancelled`.
   */
  stopAgentTalk(agent: string): Promise<WriteResult<null>>;
  /** The owner's answer to a live question. The waiting tool call takes it (`POST /clarify/{request_id}`). */
  answerClarify(requestId: string, answer: string): Promise<WriteResult<{ readonly request_id: string; readonly resolved: 1 }>>;
  /** The owner's decision on a pending approval (`POST /approvals/{request_id}`). */
  resolveApproval(requestId: string, body: ApprovalDecision): Promise<WriteResult<ApprovalResolved>>;
  /** The earlier turns of that window, oldest first. */
  agentTalkHistory(agent: string): Promise<ReadResult<AgentTalkHistory>>;
  /** One connection to the core's change stream (a one-use ticket first), resuming after `since` (null: from the tail). */
  changes(since: string | null, handlers: ChangeHandlers): ChangeSocket;
  /** Whether the core sends Web Push, and the public key to subscribe with. */
  pushKey(): Promise<ReadResult<PushKey>>;
  /** Adds or refreshes this device's push subscription in the core (one per endpoint). */
  savePushSubscription(body: PushSubscriptionRequest): Promise<WriteResult<PushSubscriptionResult>>;
  removePushSubscription(body: PushRemoveRequest): Promise<WriteResult<PushRemoveResult>>;
  /**
   * Changes the work settings with a JSON Merge Patch drawn over revision `revision`, If-Match the settings this source
   * read last: 412 when they changed since (or the read last is not `revision`: then nothing is sent), 422 with the
   * core's one-line `detail` when the result would not be valid.
   */
  patchSettings(patch: SettingsPatch, revision: string): Promise<WriteResult<SettingsWritten>>;
  /** Writes the revision before the newest as a new one, asked of revision `revision`, like patchSettings. */
  rollbackSettings(revision: string): Promise<WriteResult<SettingsWritten>>;
  /** Asks a work machine to sign in one of the tools the machine's runner reports. 202 means the ask is recorded; a later devices read says how it ended. */
  signInDevice(name: string, runner: string): Promise<WriteResult<DeviceAsk>>;
  /**
   * One of a report's own images, by its place (lina#263); a report draws no other image. The answer is an address the
   * page may draw until `release` is called, or the status it was refused with (0: no answer).
   */
  reportImage(id: string, position: number, signal?: AbortSignal): Promise<ReportImage>;
  /**
   * A picture the core serves behind the session token (the person, or an agent). Same answer as a report image:
   * an address the page may draw until `release`, never the core's own address in an img tag.
   */
  picture(path: string, signal?: AbortSignal): Promise<ReportImage>;
  /** One Desk file at the head of its repository (lina-app#79). */
  deskFile(repo: string, path: string): Promise<DeskFile>;
  /** One file a run uploaded, answered as a Desk file is. */
  runFile(run: string, name: string): Promise<DeskFile>;
}

/** A Desk file as the core answered it: its own bytes, a large file (the store's address when the core gives one), or the status it was refused with (0: no answer). */
export type DeskFile =
  | { readonly ok: true; readonly kind: "bytes"; readonly size: number; readonly blob: Blob }
  | { readonly ok: true; readonly kind: "large"; readonly size: number; readonly url: string | null }
  | { readonly ok: false; readonly status: number };

/** A report image loaded for drawing: an object or data address, released when nothing draws it any more. */
export type ReportImage = { readonly ok: true; readonly url: string; release(): void } | { readonly ok: false; readonly status: number };

export function nowSeconds(): number {
  return Date.now() / 1000;
}
