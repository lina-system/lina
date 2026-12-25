import { HttpSource } from "../../../client/src/data/http-source";
import { browserPushHost, type PushHost } from "../push";
import type { SettingsModel, SettingsPatch } from "../../../client/src/api/client";
import type { Source } from "../../../client/src/data/source";
import { SyntheticSource, type SettingsScript, type StreamScript, type TalkScript } from "./synthetic-source";

const TALK_SCRIPTS: readonly string[] = ["busy", "down", "none", "lost", "arrived"] satisfies TalkScript[];
const STREAM_SCRIPTS: readonly string[] = ["down", "drop", "resync", "token", "talk"] satisfies StreamScript[];
const SETTINGS_SCRIPTS: readonly string[] = ["readonly", "empty", "stale", "race", "models-down", "accounts", "refused"] satisfies SettingsScript[];

export function chooseSource(location: Pick<Location, "search"> = window.location, flag: string | undefined = import.meta.env.VITE_LINA_SOURCE): Source {
  const params = new URLSearchParams(location.search);
  const source = params.get("source") ?? flag;
  if (source === "synthetic") {
    const talk = params.get("talk");
    const live = params.get("live");
    const settings = params.get("settings");
    const synthetic = new SyntheticSource({
      manyTodos: params.get("todos") === "many",
      delegatedTodos: params.get("todos") === "delegated",
      preparedTodos: params.get("todos") === "prepared",
      newPosts: params.get("feed") === "new",
      manyFinished: params.get("finished") === "many",
      todoList: params.get("todos") === "list",
      talk: talk && TALK_SCRIPTS.includes(talk) ? (talk as TalkScript) : null,
      live: live && STREAM_SCRIPTS.includes(live) ? (live as StreamScript) : "ok",
      pushOff: params.get("push") === "off",
      settings: settings && SETTINGS_SCRIPTS.includes(settings) ? (settings as SettingsScript) : null,
      reports: params.get("reports") === "demo",
      cards: params.get("cards") === "demo",
      deskVersions: params.get("desk") === "versions",
      chats: params.get("chats") === "demo",
      usage: params.get("usage") === "demo",
      attached: params.get("attached") === "demo",
      layout: params.get("chat") === "layout" || params.get("chat") === "long",
      long: params.get("chat") === "long",
      device: params.get("device") === "other" ? "other" : "owner",
      twoApprovals: params.get("approvals") === "two",
      core: params.get("core") ?? undefined,
    });

    if (typeof window !== "undefined") {
      const look = params.get("look");
      if (look === "rail-b") document.documentElement.dataset.look = look;
      const expose = (name: string, desc: PropertyDescriptor) => Object.defineProperty(window, name, { configurable: true, ...desc });
      expose("__linaScene", { get: () => structuredClone(synthetic.scene) });
      expose("__linaPush", { get: () => ({ enabled: synthetic.push.enabled, subscriptions: [...synthetic.push.subscriptions.values()].map((b) => structuredClone(b)), saves: synthetic.push.saves, removes: synthetic.push.removes }) });
      expose("__linaSettingsWrites", { get: () => structuredClone(synthetic.settingsWrites) });
      expose("__linaSettingsElsewhere", { value: { write: (p: SettingsPatch) => synthetic.settingsPatchedElsewhere(p), model: (id: string, c: Partial<Pick<SettingsModel, "state" | "left" | "resetAt">>) => synthetic.modelChangedElsewhere(id, c) } });
      expose("__linaReportElsewhere", { value: { edit: (id: string) => synthetic.reportEditedElsewhere(id), images: (id: string) => synthetic.reportImagesChangedElsewhere(id) } });
      expose("__linaStream", { get: () => ({ connections: structuredClone(synthetic.stream), reads: synthetic.reads }) });
    }
    return synthetic;
  }
  return new HttpSource("web");
}

export function choosePushHost(source: Source): PushHost {
  return browserPushHost(window as never, source instanceof SyntheticSource ? source.pushManager : undefined);
}
