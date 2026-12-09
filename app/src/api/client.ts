import type { components as Board, paths as BoardPaths } from "./board.generated";
import type { components as Desk, paths as DeskPaths } from "./desk.generated";
import type { components as Push } from "./push.generated";
import type { components as SettingsApi, paths as SettingsPaths } from "./settings.generated";
import type { components as Talk, paths as TalkPaths } from "./talk.generated";
import type { components as Work, paths as WorkPaths } from "./work.generated";

export type WorkState = "planned" | "in_progress" | "waiting" | "done" | "stopped";
export type SourceError = Board["schemas"]["SourceError"];

export type ChangeEvent = Board["schemas"]["ChangeEvent"];
export type ChangeBatch = Board["schemas"]["ChangeBatch"];
export type ChangeResync = Board["schemas"]["ChangeResync"];
export type ChangeMessage = Board["schemas"]["ChangeMessage"];

type JsonBody<T> = T extends { requestBody?: { content: { "application/json": infer Body } } } ? Body : never;

export type Item = Work["schemas"]["Item"];
export type Items = Work["schemas"]["Items"];
export type GoalItem = Work["schemas"]["GoalItem"];
export type TaskItem = Work["schemas"]["TaskItem"];
export type TodoItem = Work["schemas"]["TodoItem"];
export type Run = Work["schemas"]["Run"];
export type NewItem = Work["schemas"]["NewItem"];

export type Notice = Work["schemas"]["Notice"];
export type NoticeUnread = Work["schemas"]["NoticeUnread"];
export const NOTICE_PAGE = 100;
export type NewTitle = Work["schemas"]["NewTitle"];

export type Answer = Work["schemas"]["Answer"];

export type CoreReportSummary = Work["schemas"]["CoreReportSummary"];
export type CoreReport = Work["schemas"]["CoreReport"];
export type CoreReportList = Work["schemas"]["CoreReportList"];

export type AgentCard = Board["schemas"]["AgentCard"];
export type AgentList = Board["schemas"]["AgentList"];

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
export type SettingsChangeEvent = SettingsApi["schemas"]["SettingsChangeEvent"];

export type SettingsPatch = { readonly [key: string]: unknown };

type Json<T> = T extends { responses: { 200: { content: { "application/json": infer Body } } } } ? Body : never;

export type Routes = {

  items: Json<WorkPaths["/work/items"]["get"]>;
  item: Json<WorkPaths["/work/items/{id}"]["get"]>;
  agents: Json<BoardPaths["/agents"]["get"]>;
  settings: Json<SettingsPaths["/work/settings"]["get"]>;

  settingsHistory: Json<SettingsPaths["/work/settings/history"]["get"]>;
  settingsModels: Json<SettingsPaths["/work/settings/models"]["get"]>;
  devices: Json<BoardPaths["/devices"]["get"]>;

  status: Json<BoardPaths["/status/checks"]["get"]>;

  reports: Json<WorkPaths["/reports"]["get"]>;

  report: Json<WorkPaths["/reports/{id}"]["get"]>;

  desk: Json<DeskPaths["/desk/tree"]["get"]>;

  notices: Json<WorkPaths["/notices"]["get"]>;
};

export type DeskTree = Desk["schemas"]["DeskTree"];
export type DeskRepo = Desk["schemas"]["DeskRepo"];

export type RouteName = keyof Routes;

export type MachinesView = Board["schemas"]["MachinesView"];

export type MachineRunner = Board["schemas"]["RecordMachine"]["runners"][number];

export type DeviceAsk = Board["schemas"]["DeviceAsk"];
export const BOARD_BASE = "/api/lina";

export const FINAL_LIMIT = 50;

export function finalItems(limit: number = FINAL_LIMIT): string {
  return `final:${limit}`;
}

export function conversationItems(id: string): string {
  return `conversation:${id}`;
}

export const ITEMS_PATH = `${BOARD_BASE}/work/items`;

export function noticeReadPath(id: string): string {
  return `${BOARD_BASE}/notices/${encodeURIComponent(id)}/read`;
}

export const NOTICES_READ_PATH = `${BOARD_BASE}/notices/read`;

export function noticesBefore(id: string): string {
  return `before:${id}`;
}

export function answerPath(id: string): string {
  return `${ITEMS_PATH}/${encodeURIComponent(id)}/answer`;
}

export function reopenPath(id: string): string {
  return `${ITEMS_PATH}/${encodeURIComponent(id)}/reopen`;
}

export function titlePath(id: string): string {
  return `${ITEMS_PATH}/${encodeURIComponent(id)}/title`;
}

export const SETTINGS_PATH = `${BOARD_BASE}/work/settings`;
export const SETTINGS_ROLLBACK_PATH = `${BOARD_BASE}/work/settings/rollback`;

export const SETTINGS_HISTORY = { recent: "5", all: "500" } as const;

export const EVENTS_PATH = `${BOARD_BASE}/events`;

export const EVENTS_TICKET_PATH = `${BOARD_BASE}/events/ticket`;

export type EventsTicket = { ticket: string; expires_in: number };

export type TalkRequest = JsonBody<TalkPaths["/work/items/{item_id}/talk"]["post"]>;

export type AgentTalkEvent = Talk["schemas"]["AgentTalkEvent"];

export type ToolStep = Talk["schemas"]["ToolStep"];

export type AgentTalkHistory = Talk["schemas"]["AgentTalkHistory"];

export type PushKey = Push["schemas"]["PushKey"];
export type PushSubscriptionRequest = Push["schemas"]["SubscriptionRequest"];
export type PushSubscriptionResult = Push["schemas"]["SubscriptionResult"];
export type PushRemoveRequest = Push["schemas"]["RemoveRequest"];
export type PushRemoveResult = Push["schemas"]["RemoveResult"];

export type PushMessage = Push["schemas"]["PushMessage"];
export type PushShowMessage = Push["schemas"]["ShowMessage"];

export const PUSH_KEY_PATH = `${BOARD_BASE}/push/key`;
export const PUSH_SUBSCRIPTIONS_PATH = `${BOARD_BASE}/push/subscriptions`;
export const PUSH_REMOVE_PATH = `${BOARD_BASE}/push/subscriptions/remove`;

export function talkPath(itemId: string): string {
  return `${BOARD_BASE}/work/items/${encodeURIComponent(itemId)}/talk`;
}

export function agentTalkPath(agent: string): string {
  return `${BOARD_BASE}/agents/${encodeURIComponent(agent)}/talk`;
}

export function agentTalkStopPath(agent: string): string {
  return `${agentTalkPath(agent)}/stop`;
}

export function reportKey(id: string, version?: number): string {
  return version === undefined ? id : `${id}@${version}`;
}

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
    case "status":
      return `${BOARD_BASE}/status/checks`;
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

export function deskFilePath(repo: string, path: string): string {
  return `${BOARD_BASE}/desk/file?${new URLSearchParams({ repo, path })}`;
}

export function runFilePath(run: string, name: string): string {
  return `${BOARD_BASE}/runs/${encodeURIComponent(run)}/artifacts/${name.split("/").map(encodeURIComponent).join("/")}`;
}
