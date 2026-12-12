import type { components as Board, paths as BoardPaths } from "./board.generated";
import type { components as Desk, paths as DeskPaths } from "./desk.generated";
import type { components as Push } from "./push.generated";
import type { components as SettingsApi, paths as SettingsPaths } from "./settings.generated";
import type { components as Talk, paths as TalkPaths } from "./talk.generated";
import type { components as Work, paths as WorkPaths } from "./goals.generated";

export type WorkState = "planned" | "in_progress" | "waiting" | "done" | "stopped";
export type SourceError = Board["schemas"]["SourceError"];
export type ChangeEvent = Board["schemas"]["ChangeEvent"]; export type ChangeBatch = Board["schemas"]["ChangeBatch"];
export type ChangeResync = Board["schemas"]["ChangeResync"]; export type ChangeMessage = Board["schemas"]["ChangeMessage"];
type JsonBody<T> = T extends { requestBody?: { content: { "application/json": infer Body } } } ? Body : never;
type Json<T> = T extends { responses: { 200: { content: { "application/json": infer Body } } } } ? Body : never;
export type Item = Work["schemas"]["Item"]; export type Items = Work["schemas"]["Items"];
export type GoalItem = Work["schemas"]["GoalItem"]; export type TaskItem = Work["schemas"]["TaskItem"];
export type TodoItem = Work["schemas"]["TodoItem"]; export type Run = Work["schemas"]["Run"];
export type NewItem = Work["schemas"]["NewItem"]; export type Notice = Work["schemas"]["Notice"];
export type NoticeUnread = Work["schemas"]["NoticeUnread"]; export type NewTitle = Work["schemas"]["NewTitle"];
export type Answer = Work["schemas"]["Answer"]; export type CoreReportSummary = Work["schemas"]["CoreReportSummary"];
export type CoreReport = Work["schemas"]["CoreReport"]; export type CoreReportList = Work["schemas"]["CoreReportList"];
export type AgentCard = Board["schemas"]["AgentCard"]; export type AgentList = Board["schemas"]["AgentList"];
export type Settings = SettingsApi["schemas"]["Settings"]; export type SettingsView = SettingsApi["schemas"]["SettingsView"];
export type SettingsDevice = SettingsApi["schemas"]["Device"]; export type SettingsRunner = SettingsApi["schemas"]["Runner"];
export type SettingsRule = SettingsApi["schemas"]["Rule"]; export type SettingsRevision = SettingsApi["schemas"]["Revision"];
export type SettingsHistory = SettingsApi["schemas"]["HistoryView"]; export type SettingsAuditLine = SettingsApi["schemas"]["AuditLine"];
export type SettingsChange = SettingsApi["schemas"]["Change"]; export type SettingsModels = SettingsApi["schemas"]["ModelsView"];
export type SettingsModel = SettingsApi["schemas"]["Model"]; export type SettingsModelCheck = SettingsApi["schemas"]["ModelCheck"];
export type SettingsWritten = SettingsApi["schemas"]["WriteResult"]; export type SettingsChangeEvent = SettingsApi["schemas"]["SettingsChangeEvent"];
export type SettingsPatch = { readonly [key: string]: unknown };
export type DeskTree = Desk["schemas"]["DeskTree"]; export type DeskRepo = Desk["schemas"]["DeskRepo"];
export type NodesView = Board["schemas"]["NodesView"];
export type MachineTool = Board["schemas"]["RecordNode"]["tools"][number];
export type DeviceAsk = Board["schemas"]["DeviceAsk"];
export type RecordNode = Board["schemas"]["RecordNode"]; export type NodeInvite = Board["schemas"]["NodeInvite"];

export type Routes = {
  items: Json<WorkPaths["/goals/items"]["get"]>; item: Json<WorkPaths["/goals/items/{id}"]["get"]>;
  agents: Json<BoardPaths["/agents"]["get"]>; settings: Json<SettingsPaths["/settings"]["get"]>;
  settingsHistory: Json<SettingsPaths["/settings/history"]["get"]>; settingsModels: Json<SettingsPaths["/settings/models"]["get"]>;
  devices: Json<BoardPaths["/nodes"]["get"]>; status: Json<BoardPaths["/status/checks"]["get"]>;
  reports: Json<WorkPaths["/reports"]["get"]>; report: Json<WorkPaths["/reports/{id}"]["get"]>;
  desk: Json<DeskPaths["/desk/tree"]["get"]>; notices: Json<WorkPaths["/notices"]["get"]>;
};
export type RouteName = keyof Routes;

export const BOARD_BASE = "/api/lina", NOTICE_PAGE = 100, FINAL_LIMIT = 50, ITEMS_PATH = `${BOARD_BASE}/goals/items`;
export const SETTINGS_PATH = `${BOARD_BASE}/settings`, SETTINGS_ROLLBACK_PATH = `${SETTINGS_PATH}/rollback`;
export const SETTINGS_HISTORY = { recent: "5", all: "500" } as const;
export const EVENTS_PATH = `${BOARD_BASE}/events`, EVENTS_TICKET_PATH = `${BOARD_BASE}/events/ticket`;
export const NOTICES_READ_PATH = `${BOARD_BASE}/notices/read`;
export const PUSH_KEY_PATH = `${BOARD_BASE}/push/key`, PUSH_SUBSCRIPTIONS_PATH = `${BOARD_BASE}/push/subscriptions`, PUSH_REMOVE_PATH = `${PUSH_SUBSCRIPTIONS_PATH}/remove`;
const itemAction = (id: string, action: string) => `${ITEMS_PATH}/${encodeURIComponent(id)}/${action}`;
export const finalItems = (limit: number = FINAL_LIMIT) => `final:${limit}`, conversationItems = (id: string) => `conversation:${id}`;
export const noticeReadPath = (id: string) => `${BOARD_BASE}/notices/${encodeURIComponent(id)}/read`, noticesBefore = (id: string) => `before:${id}`;
export const answerPath = (id: string) => itemAction(id, "answer"), reopenPath = (id: string) => itemAction(id, "reopen"), titlePath = (id: string) => itemAction(id, "title");
export type EventsTicket = { ticket: string; expires_in: number };
export type TalkRequest = JsonBody<TalkPaths["/goals/items/{item_id}/talk"]["post"]>;
export type ClientName = Talk["parameters"]["Client"];
export const CLIENT_HEADER = "X-Lina-Client";
/** The id the history gives a message sent with a client-made id (docs/api/talk-client.yaml, SentMessageId). */
export const sentMessageId = (agent: string, id: string): string => `agent:${agent}:${id.replaceAll("-", "").toLowerCase()}`;
/** A version 4 UUID for a message. `crypto.randomUUID` exists only in a secure context, and the app is also opened over plain http on a private network, where `getRandomValues` still works. */
export function newMessageId(): string {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
export const talkText = (body: TalkRequest): string => body.parts.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n\n");
export type AgentTalkEvent = Talk["schemas"]["AgentTalkEvent"]; export type ToolStep = Talk["schemas"]["ToolStep"]; export type UsedTool = Talk["schemas"]["UsedTool"];
export type AgentTalkHistory = Talk["schemas"]["AgentTalkHistory"]; export type TalkPart = Talk["schemas"]["TalkPart"];
export type MessagePart = Talk["schemas"]["MessagePart"]; export type TalkReferences = Talk["schemas"]["TalkReferences"]; export type PushKey = Push["schemas"]["PushKey"];
export type PushSubscriptionRequest = Push["schemas"]["SubscriptionRequest"]; export type PushSubscriptionResult = Push["schemas"]["SubscriptionResult"];
export type PushRemoveRequest = Push["schemas"]["RemoveRequest"]; export type PushRemoveResult = Push["schemas"]["RemoveResult"];
export type PushMessage = Push["schemas"]["PushMessage"]; export type PushShowMessage = Push["schemas"]["ShowMessage"];
export const talkPath = (itemId: string) => `${BOARD_BASE}/goals/items/${encodeURIComponent(itemId)}/talk`;
export const agentTalkPath = (agent: string) => `${BOARD_BASE}/agents/${encodeURIComponent(agent)}/talk`;
export const talkImagePath = (agent: string, message: string, position: number) => `${agentTalkPath(agent)}/messages/${encodeURIComponent(message)}/images/${position}`;
export const talkReferencesPath = (agent: string, q: string) => `${agentTalkPath(agent)}/references?q=${encodeURIComponent(q)}`;
export const agentTalkStopPath = (agent: string) => `${agentTalkPath(agent)}/stop`;
export const reportKey = (id: string, version?: number) => (version === undefined ? id : `${id}@${version}`);
export const reportImagePath = (id: string, position: number) => `/reports/${encodeURIComponent(id)}/images/${position}`;

export function routePath(name: RouteName, id?: string): string {
  const enc = id === undefined ? "" : encodeURIComponent(id);
  if (name === "items") {
    if (id === undefined) return ITEMS_PATH;
    const [filter, value] = id.split(":");
    return filter === "conversation" ? `${ITEMS_PATH}?conversation=${encodeURIComponent(value)}`
      : filter === "final" ? `${ITEMS_PATH}?final=true&limit=${encodeURIComponent(value ?? String(FINAL_LIMIT))}` : ITEMS_PATH;
  }
  if (name === "report") {
    const [report, version] = (id ?? "").split("@");
    return `${BOARD_BASE}/reports/${encodeURIComponent(report)}${version ? `?version=${encodeURIComponent(version)}` : ""}`;
  }
  if (name === "notices") return id?.startsWith("before:") ? `${BOARD_BASE}/notices?before=${encodeURIComponent(id.slice("before:".length))}` : `${BOARD_BASE}/notices`;
  return {
    item: `${ITEMS_PATH}/${enc}`, agents: `${BOARD_BASE}/agents`, settings: SETTINGS_PATH,
    settingsHistory: `${SETTINGS_PATH}/history?limit=${encodeURIComponent(id ?? SETTINGS_HISTORY.recent)}`,
    settingsModels: `${SETTINGS_PATH}/models`, devices: `${BOARD_BASE}/nodes`, status: `${BOARD_BASE}/status/checks`,
    reports: `${BOARD_BASE}/reports?item=${enc}`, desk: `${BOARD_BASE}/desk/tree`,
  }[name];
}

export const deskFilePath = (repo: string, path: string) => `${BOARD_BASE}/desk/file?${new URLSearchParams({ repo, path })}`;
export const runFilePath = (run: string, name: string) => `${BOARD_BASE}/runs/${encodeURIComponent(run)}/artifacts/${name.split("/").map(encodeURIComponent).join("/")}`;
