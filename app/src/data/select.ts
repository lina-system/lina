import { HttpSource } from "./http-source";
import { browserPushHost, type PushHost } from "../push";
import type { SettingsModel, SettingsPatch } from "../api/client";
import type { Source } from "./source";
import { SyntheticSource, type SettingsScript, type StreamScript, type TalkRefusal } from "./synthetic-source";

const TALK_REFUSALS: readonly string[] = ["busy", "down", "none"] satisfies TalkRefusal[];
const STREAM_SCRIPTS: readonly string[] = ["down", "drop", "resync", "token", "talk"] satisfies StreamScript[];
const SETTINGS_SCRIPTS: readonly string[] = ["readonly", "empty", "stale", "race", "models-down", "many-warnings"] satisfies SettingsScript[];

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
      manyFinished: params.get("finished") === "many",
      todoList: params.get("todos") === "list",
      talk: talk && TALK_REFUSALS.includes(talk) ? (talk as TalkRefusal) : null,
      live: live && STREAM_SCRIPTS.includes(live) ? (live as StreamScript) : "ok",
      pushOff: params.get("push") === "off",
      settings: settings && SETTINGS_SCRIPTS.includes(settings) ? (settings as SettingsScript) : null,
      reports: params.get("reports") === "demo",
      cards: params.get("cards") === "demo",
      chats: params.get("chats") === "demo",
    });

    if (typeof window !== "undefined") {
      Object.defineProperty(window, "__linaScene", { configurable: true, get: () => structuredClone(synthetic.scene) });

      Object.defineProperty(window, "__linaPush", { configurable: true, get: () => ({ enabled: synthetic.push.enabled, subscriptions: [...synthetic.push.subscriptions.values()].map((body) => structuredClone(body)), saves: synthetic.push.saves, removes: synthetic.push.removes }) });

      Object.defineProperty(window, "__linaSettingsWrites", { configurable: true, get: () => structuredClone(synthetic.settingsWrites) });

      Object.defineProperty(window, "__linaSettingsElsewhere", {
        configurable: true,
        value: {
          write: (patch: SettingsPatch) => synthetic.settingsPatchedElsewhere(patch),
          model: (id: string, changes: Partial<Pick<SettingsModel, "state" | "left" | "resetAt">>) => synthetic.modelChangedElsewhere(id, changes),
        },
      });

      Object.defineProperty(window, "__linaReportElsewhere", { configurable: true, value: { edit: (id: string) => synthetic.reportEditedElsewhere(id), images: (id: string) => synthetic.reportImagesChangedElsewhere(id) } });
      Object.defineProperty(window, "__linaStream", { configurable: true, get: () => ({ connections: structuredClone(synthetic.stream), reads: synthetic.reads }) });
    }
    return synthetic;
  }
  return new HttpSource();
}

export function choosePushHost(source: Source): PushHost {
  return browserPushHost(window as never, source instanceof SyntheticSource ? source.pushManager : undefined);
}
