import type { components as ApprovalApi, paths as ApprovalPaths } from "./approval.generated";
import type { components as Board, paths as BoardPaths } from "./board.generated";
import type { components as Desk, paths as DeskPaths } from "./desk.generated";
import type { components as Push } from "./push.generated";
import type { components as SettingsApi, paths as SettingsPaths } from "./settings.generated";
import type { components as Talk, paths as TalkPaths } from "./talk.generated";
import type { components as Work, paths as WorkPaths } from "./work.generated";

/** A tool call the core holds until the person decides (approval-client.yaml); `target` is the command or the path. */
export type Approval = ApprovalApi["schemas"]["Approval"];
export type ApprovalDecision = JsonBody<ApprovalPaths["/approvals/{request_id}"]["post"]>;
export type ApprovalResolved = Json<ApprovalPaths["/approvals/{request_id}"]["post"]>;

export type WorkState = Board["schemas"]["WorkState"];
export type BoardSnapshot = Board["schemas"]["BoardSnapshot"];
export type RunCard = Board["schemas"]["RunCard"];
export type SourceError = Board["schemas"]["SourceError"];
export type Person = Board["schemas"]["Person"];
export type ItemList = Board["schemas"]["ItemList"];
export type ItemSummary = Board["schemas"]["ItemSummary"];
export type ItemDetail = Board["schemas"]["ItemDetail"];
export type ItemComment = Board["schemas"]["ItemComment"];
export type ItemRun = Board["schemas"]["ItemRun"];
export type ActionResult = Board["schemas"]["ActionResult"];
/** The change stream (lina#150): what changed, by source and id, with no body; the screens refetch the snapshot. */
export type ChangeEvent = Board["schemas"]["ChangeEvent"];
export type ChangeBatch = Board["schemas"]["ChangeBatch"];
export type ChangeResync = Board["schemas"]["ChangeResync"];
export type ChangeMessage = Board["schemas"]["ChangeMessage"];

/** The core's own one-line refusal (4xx): `{detail}`. */
export type Refusal = Board["schemas"]["Refusal"];

type JsonBody<T> = T extends { requestBody?: { content: { "application/json": infer Body } } } ? Body : never;

/** The core's own error body (4xx, 5xx): `{error: {code, message}}`. */
export type ApiError = Work["schemas"]["Error"];

/** The work record's rows (work-client.yaml): a goal, a task or a wait on the person, told apart by `kind`. */
export type Item = Work["schemas"]["Item"];
export type Items = Work["schemas"]["Items"];
export type GoalItem = Work["schemas"]["GoalItem"];
export type TaskItem = Work["schemas"]["TaskItem"];
export type TodoItem = Work["schemas"]["TodoItem"];
export type Run = Work["schemas"]["Run"];
export type NewItem = Work["schemas"]["NewItem"];
/** One line an agent tells the person (lina#1655): the bell lists them. */
export type Notice = Work["schemas"]["Notice"];
export type NoticeUnread = Work["schemas"]["NoticeUnread"];
export const NOTICE_PAGE = 100;
export type NewTitle = Work["schemas"]["NewTitle"];
/** POST /work/items/{id}/answer: exactly one of an option, the person's words, or the rest as recommended. */
export type Answer = Work["schemas"]["Answer"];

/** Reports of the core (lina#263): the card line without the body, and one report with one version's body. */
export type CoreReportSummary = Work["schemas"]["CoreReportSummary"];
export type CoreReport = Work["schemas"]["CoreReport"];
export type CoreReportList = Work["schemas"]["CoreReportList"];

/** The agents the core serves. */
export type AgentCard = Board["schemas"]["AgentCard"];
export type AgentList = Board["schemas"]["AgentList"];

export type GoalList = Work["schemas"]["GoalList"];
export type WorkGoal = Work["schemas"]["WorkGoal"];
export type WorkCardList = Work["schemas"]["WorkCardList"];
export type WorkCardSummary = Work["schemas"]["WorkCardSummary"];
export type WorkCardDetail = Work["schemas"]["WorkCardDetail"];
export type WorkInbox = Work["schemas"]["Inbox"];
/** A report (lina#263): its card line without the body, and the report with one version's body and every version's line. */
export type ReportSummary = Work["schemas"]["ReportSummary"];
export type Report = Work["schemas"]["Report"];
export type ReportVersion = Work["schemas"]["ReportVersion"];

/** The work settings (settings-client.yaml, lina#256): the keys, their revisions, rollback and OCX's models. */
export type Settings = SettingsApi["schemas"]["Settings"];
export type SettingsView = SettingsApi["schemas"]["SettingsView"];
export type SettingsDevice = SettingsApi["schemas"]["Device"];
export type SettingsRunner = SettingsApi["schemas"]["Runner"];
export type SettingsRule = SettingsApi["schemas"]["Rule"];
export type SettingsRevision = SettingsApi["schemas"]["Revision"];
export type SettingsHistory = SettingsApi["schemas"]["HistoryView"];
export type SettingsAuditLine = SettingsApi["schemas"]["AuditLine"];
export type SettingsChange = SettingsApi["schemas"]["Change"];
export type SettingsModels = SettingsApi["schemas"]["ModelsView"];
export type SettingsModel = SettingsApi["schemas"]["Model"];
export type SettingsModelCheck = SettingsApi["schemas"]["ModelCheck"];
export type SettingsWritten = SettingsApi["schemas"]["WriteResult"];
export type SettingsInvalid = SettingsApi["schemas"]["ValidationError"];
export type SettingsChangeEvent = SettingsApi["schemas"]["SettingsChangeEvent"];
/** A JSON Merge Patch (RFC 7396) of the settings: null removes a key, an array replaces the one there. */
export type SettingsPatch = { readonly [key: string]: unknown };

type Json<T> = T extends { responses: { 200: { content: { "application/json": infer Body } } } } ? Body : never;

export type Routes = {
  /**
   * The work record's rows. The route's id selects the filter: no id is every open row, `final` (or `final:<limit>`, see
   * finalItems) the done and dropped rows, newest first, `conversation:<id>` every row of one conversation (see
   * conversationItems).
   */
  items: Json<WorkPaths["/work/items"]["get"]>;
  /** The approvals pending now, in the order they were asked. */
  approvals: Json<ApprovalPaths["/approvals"]["get"]>;
  item: Json<WorkPaths["/work/items/{id}"]["get"]>;
  agents: Json<BoardPaths["/agents"]["get"]>;
  settings: Json<SettingsPaths["/work/settings"]["get"]>;
  /** The audit lines, newest first: the route's id is the `limit` (see routePath). */
  settingsHistory: Json<SettingsPaths["/work/settings/history"]["get"]>;
  settingsModels: Json<SettingsPaths["/work/settings/models"]["get"]>;
  devices: Json<BoardPaths["/devices"]["get"]>;
  /** The reports of one item: the route's id is the item's id. */
  reports: Json<WorkPaths["/reports"]["get"]>;
  /** One report: the route's id is the report's id, or `<id>@<version>` for an earlier version (see reportKey). */
  report: Json<WorkPaths["/reports/{id}"]["get"]>;
  /** Every folder and file of the inbox and of each area's repositories, at their heads. */
  desk: Json<DeskPaths["/desk/tree"]["get"]>;
  /** Up to 100 notices, newest first, and how many of all are unread. An id `before:<id>` is the page older than that notice. */
  notices: Json<WorkPaths["/notices"]["get"]>;
};

export type DeskTree = Desk["schemas"]["DeskTree"];
export type DeskRepo = Desk["schemas"]["DeskRepo"];

export type RouteName = keyof Routes;

/** The core's address on the origin the app is served from. */
/** What the core serves for `/devices`: the machines 설정 lists (lina-app#408). */
export type MachinesView = Board["schemas"]["MachinesView"];
/** One coding tool a work machine reports: passing, or failing with why and since when (lina-app#397). */
export type MachineRunner = Board["schemas"]["RecordMachine"]["runners"][number];
/** The core's answer to a sign-in it recorded; the machine's own runner carries it out. */
export type DeviceAsk = Board["schemas"]["DeviceAsk"];
export const BOARD_BASE = "/api/lina";

/** How many final rows the `final` route asks for when its id names no limit. */
export const FINAL_LIMIT = 50;

/** The `items` route id for the final rows, `limit` at most. */
export function finalItems(limit: number = FINAL_LIMIT): string {
  return `final:${limit}`;
}

/** The `items` route id for every row of one conversation, in any state: an item's own goal, tasks and to-dos. */
export function conversationItems(id: string): string {
  return `conversation:${id}`;
}

/** The items' own address: GET lists them, POST adds one (NewItem, answers 201 Item). */
export const ITEMS_PATH = `${BOARD_BASE}/work/items`;

/** POST marks one notice read (answers the Notice). */
export function noticeReadPath(id: string): string {
  return `${BOARD_BASE}/notices/${encodeURIComponent(id)}/read`;
}

/** POST marks every unread notice written at or before one of them (answers `{unread}`). */
export const NOTICES_READ_PATH = `${BOARD_BASE}/notices/read`;

/** The `notices` route id for the page older than this notice. */
export function noticesBefore(id: string): string {
  return `before:${id}`;
}

/** POST one answer to a wait (Answer, answers Items). */
export function answerPath(id: string): string {
  return `${ITEMS_PATH}/${encodeURIComponent(id)}/answer`;
}

/** POST to open again a to-do the person ended (answers the Item). */
export function reopenPath(id: string): string {
  return `${ITEMS_PATH}/${encodeURIComponent(id)}/reopen`;
}

/** POST a goal's new title (NewTitle, answers the Item). */
export function titlePath(id: string): string {
  return `${ITEMS_PATH}/${encodeURIComponent(id)}/title`;
}

/** The settings' own address: GET reads them with their ETag, PATCH changes them with it as If-Match. */
export const SETTINGS_PATH = `${BOARD_BASE}/work/settings`;
export const SETTINGS_ROLLBACK_PATH = `${BOARD_BASE}/work/settings/rollback`;

/** The history the settings screen reads: the last few on the screen, every kept line on its own page. */
export const SETTINGS_HISTORY = { recent: "5", all: "500" } as const;

/** The change stream's WebSocket: `?ticket=<one-use ticket>&since=<cursor>`; a `?token=` is refused. */
export const EVENTS_PATH = `${BOARD_BASE}/events`;

/** POST (token in X-Hermes-Session-Token) for the stream's ticket. The contract yaml does not declare it yet. */
export const EVENTS_TICKET_PATH = `${BOARD_BASE}/events/ticket`;
/** The ticket's answer: it works once and for `expires_in` seconds (30). */
export type EventsTicket = { ticket: string; expires_in: number };

/** One turn with the agent that owns a goal or to-do (talk-client.yaml); the reply streams as server-sent events. */
export type TalkRequest = JsonBody<TalkPaths["/work/items/{item_id}/talk"]["post"]>;
export type TalkEvent = Talk["schemas"]["TalkEvent"];
export type TalkError = Talk["schemas"]["Error"];
/** The owner's own window on one agent (lina#482): its turns stream like a to-do's, with no item and nothing carried. */
export type AgentTalkEvent = Talk["schemas"]["AgentTalkEvent"];
/** What a running tool is, from a closed set on the core's tool frame (lina#1731). */
export type ToolStep = Talk["schemas"]["ToolStep"];
/** A frame of a turn on an item: the relay streams TalkEvent, the core AgentTalkEvent. */
export type ItemTalkEvent = TalkEvent | AgentTalkEvent;
/** The earlier turns of that window, oldest first; `session_id` is null before the first turn. */
export type AgentTalkHistory = Talk["schemas"]["AgentTalkHistory"];

/** Web Push to the owner's devices (push-client.yaml, lina#244). */
export type PushKey = Push["schemas"]["PushKey"];
export type PushSubscriptionRequest = Push["schemas"]["SubscriptionRequest"];
export type PushSubscriptionResult = Push["schemas"]["SubscriptionResult"];
export type PushRemoveRequest = Push["schemas"]["RemoveRequest"];
export type PushRemoveResult = Push["schemas"]["RemoveResult"];
/** What the service worker receives: show a notification for an item, or close the one with that tag. */
export type PushMessage = Push["schemas"]["PushMessage"];
export type PushShowMessage = Push["schemas"]["ShowMessage"];

export const PUSH_KEY_PATH = `${BOARD_BASE}/push/key`;
export const PUSH_SUBSCRIPTIONS_PATH = `${BOARD_BASE}/push/subscriptions`;
export const PUSH_REMOVE_PATH = `${BOARD_BASE}/push/subscriptions/remove`;

/** The talk on one item: POST runs a turn, GET reads the earlier turns of its conversation (the core only). */
export function talkPath(itemId: string): string {
  return `${BOARD_BASE}/work/items/${encodeURIComponent(itemId)}/talk`;
}

/** The owner's window on one agent: POST runs a turn, GET reads the earlier turns. */
export function agentTalkPath(agent: string): string {
  return `${BOARD_BASE}/agents/${encodeURIComponent(agent)}/talk`;
}

/** Stop the running turn in that window, and every turn waiting behind it. The core answers 204 with no body. */
export function agentTalkStopPath(agent: string): string {
  return `${agentTalkPath(agent)}/stop`;
}

/** POST the owner's answer to a live question (`clarify.request` on the talk stream). */
export function clarifyPath(requestId: string): string {
  return `${BOARD_BASE}/clarify/${encodeURIComponent(requestId)}`;
}

/** POST the owner's decision on one pending approval. */
export function approvalPath(requestId: string): string {
  return `${BOARD_BASE}/approvals/${encodeURIComponent(requestId)}`;
}

/** The report route's id for one report, or for one earlier version of it. */
export function reportKey(id: string, version?: number): string {
  return version === undefined ? id : `${id}@${version}`;
}

/**
 * The address of one of a report's own images (lina#263's image route): the only images a report draws. The route
 * serves the images a Desk report was registered with, by their place in it.
 */
export function reportImagePath(id: string, position: number): string {
  return `/reports/${encodeURIComponent(id)}/images/${position}`;
}

export function routePath(name: RouteName, id?: string): string {
  const enc = id === undefined ? "" : encodeURIComponent(id);
  switch (name) {
    case "items": {
      if (id === undefined) return ITEMS_PATH;
      const [filter, value] = id.split(":");
      if (filter === "conversation") return `${ITEMS_PATH}?conversation=${encodeURIComponent(value)}`;
      return filter === "final" ? `${ITEMS_PATH}?final=true&limit=${encodeURIComponent(value ?? String(FINAL_LIMIT))}` : ITEMS_PATH;
    }
    case "item":
      return `${ITEMS_PATH}/${enc}`;
    case "approvals":
      return `${BOARD_BASE}/approvals`;
    case "agents":
      return `${BOARD_BASE}/agents`;
    case "settings":
      return SETTINGS_PATH;
    case "settingsHistory":
      return `${SETTINGS_PATH}/history?limit=${encodeURIComponent(id ?? SETTINGS_HISTORY.recent)}`;
    case "settingsModels":
      return `${SETTINGS_PATH}/models`;
    case "devices":
      return `${BOARD_BASE}/devices`;
    case "reports":
      return `${BOARD_BASE}/reports?item=${enc}`;
    case "report": {
      const [report, version] = (id ?? "").split("@");
      return `${BOARD_BASE}/reports/${encodeURIComponent(report)}${version ? `?version=${encodeURIComponent(version)}` : ""}`;
    }
    case "desk":
      return `${BOARD_BASE}/desk/tree`;
    case "notices":
      return id?.startsWith("before:") ? `${BOARD_BASE}/notices?before=${encodeURIComponent(id.slice("before:".length))}` : `${BOARD_BASE}/notices`;
  }
}

/** One Desk file's bytes at the head of its repository. */
export function deskFilePath(repo: string, path: string): string {
  return `${BOARD_BASE}/desk/file?${new URLSearchParams({ repo, path })}`;
}

/** One file a run uploaded, by the name it was uploaded under, which may hold `/`. */
export function runFilePath(run: string, name: string): string {
  return `${BOARD_BASE}/runs/${encodeURIComponent(run)}/artifacts/${name.split("/").map(encodeURIComponent).join("/")}`;
}
