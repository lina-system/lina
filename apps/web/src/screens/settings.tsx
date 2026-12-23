import { W } from "../../../client/src/words";
import { href } from "../router";
import { BackIcon, BellIcon, GearIcon } from "../ui/icons";
import { Link, useApp } from "../ui/parts";
import { PushRow } from "../ui/push-row";
import { OAuthForm } from "./oauth";
import { Connections, SettingsUsage } from "./settings-usage";
import { AdvancedPage, VersionGroup } from "./settings/advanced";
import { AgentPage, AgentsPage } from "./settings/agents";
import { SettingsConflict } from "./settings/conflict";
import { DevicePage, DevicesPage, ThisDeviceGroup } from "./settings/devices";
import { HistoryPage } from "./settings/history";
import { SettingsIndex } from "./settings/index-page";
import { LanguagePage } from "./settings/language";
import { DefaultRunnerPage, FallbackPage, ModelsPage } from "./settings/models";
import { PAGES, pageParts, settingAncestors, settingTitle } from "./settings/pages";
import { Columns, ReadOnly, StaleNote } from "./settings/parts";
import { RunnerPage } from "./settings/runner";
import { SettingsShell } from "./settings/shell";
import { useSettings } from "./settings/state";
import { pageHref } from "./settings-parts";

export { settingParent, settingTitle } from "./settings/pages";

export const SettingsScreen = () => <SettingsShell page=""><SettingsIndex /></SettingsShell>;

function showsModels(page: string): boolean {
  const [kind, , field] = page.split("/");
  return kind === "fallback" || kind === "models" || (kind === "runner" && (field === "model" || field === "fallback"));
}

function Pending() {
  const { store } = useApp(), status = store.status("settings");
  return <p class="empty">{store.denied ? W.agentDenied : status === "pending" ? W.loading : W.readFailed()}</p>;
}

function ConnectionsPage() {
  const { store, wide, locked } = useSettings();
  const login = <section class={wide ? "settings-group settings-card" : "settings-group"}><h2 class={wide ? undefined : "settings-head"}>{W.mcpLogin}</h2><OAuthForm source={store.source} agents={store.get("agents")?.agents ?? []} locked={locked} /></section>;
  return wide ? <Columns main={login} aside={<Connections />} /> : <><Connections />{login}</>;
}

function AlertsPage() {
  const { wide } = useApp();
  return <section class="settings-group">{wide ? <h2 class="settings-head"><span>{PAGES.alerts}</span></h2> : null}<PushRow lead={wide ? <span class="settings-lead"><BellIcon /></span> : undefined} /></section>;
}

function SettingPageBody({ page }: { page: string }) {
  const [kind, name, field] = pageParts(page);
  switch (kind) {
    case "alerts": return <AlertsPage />;
    case "agents": return <AgentsPage />;
    case "agent": return name ? <AgentPage id={name} /> : null;
    case "language": return <LanguagePage />;
    case "models": return <ModelsPage />;
    case "default-runner": return <DefaultRunnerPage />;
    case "fallback": return <FallbackPage />;
    case "usage": return <SettingsUsage />;
    case "connections": return <ConnectionsPage />;
    case "devices": return <DevicesPage />;
    case "device": return name ? <DevicePage name={name} /> : null;
    case "history": return <HistoryPage />;
    case "advanced": return <AdvancedPage />;
    case "runner": return name ? <RunnerPage name={name} field={field} /> : null;
    default: return <p class="empty">{W.notFound}</p>;
  }
}

function Crumbs({ page }: { page: string }) {
  const { settings, model } = useSettings(), above = settingAncestors(page);
  if (!above.length) return null;
  return (
    <nav class="settings-crumbs" aria-label={W.settings}>
      <GearIcon />
      <Link href={href({ name: "settings" })} class="crumb">{W.settings}</Link>
      {above.map((each, index) => <Link key={each} href={pageHref(each)} class={index === above.length - 1 ? "crumb settings-crumb" : "crumb"}><BackIcon />{settingTitle(each, settings, model.names)}</Link>)}
      <span aria-current="page"><BackIcon />{settingTitle(page, settings, model.names)}</span>
    </nav>
  );
}

export function SettingPage({ page }: { page: string }) {
  const { edits, store, selected, wide } = useSettings(), [kind] = pageParts(page);
  const device = kind === "device";
  return (
    <SettingsShell page={page}><article class={`detail settings settings-page${device ? " node-page" : ""}`} data-testid={device ? "device-page" : "setting-page"} data-page={page} data-revision={edits.view?.revision.id}>
      {wide && !device && <Crumbs page={page} />}
      <ReadOnly />
      <SettingsConflict />
      {showsModels(page) && <StaleNote />}
      {edits.view || kind === "language" ? <SettingPageBody key={selected} page={page} /> : <><Pending />{kind === "devices" && store.status("settings") !== "pending" ? <ThisDeviceGroup /> : null}{kind === "advanced" ? <VersionGroup /> : null}</>}
    </article></SettingsShell>
  );
}
