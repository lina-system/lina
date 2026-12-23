import { useContext } from "preact/hooks";
import { SETTINGS_HISTORY } from "../../../../client/src/api/client";
import { devicesOf, historyLine, rulesOf, serviceQuotas, settingsWarnings } from "../../../../client/src/model/settings";
import { clock } from "../../../../client/src/time";
import { usageWords as U } from "../../../../client/src/usage-words";
import { SEP, W } from "../../../../client/src/words";
import { AlertIcon } from "../../ui/icons";
import { Link } from "../../ui/parts";
import { PushCtx } from "../../ui/push-row";
import { Group, pageHref, SettingRow } from "../settings-parts";
import { INDEX, PAGE_ICON, PAGES, type Page } from "./pages";
import { ReadOnly, StaleNote } from "./parts";
import { useSettings } from "./state";

// The pages with controls of which a read-only device may use none. Notices are its own, and accounts and usage save nothing.
const OWNER_ONLY: ReadonlySet<Page> = new Set<Page>(["agents", "connections", "devices", "history", "advanced"]);
const WARNINGS_SHOWN = 3, NAMES_SHOWN = 3;
const some = (names: readonly string[]) => [names.slice(0, NAMES_SHOWN).join(", "), names.length > NAMES_SHOWN && W.more(names.length - NAMES_SHOWN)].filter(Boolean).join(" ") || W.empty;

function useSummary(): Partial<Record<Page, string>> {
  const { edits, settings, store, modelsView, models } = useSettings(), push = useContext(PushCtx);
  const total = store.get("agentUsage")?.total, agents = store.get("agents")?.agents, last = store.get("settingsHistory", SETTINGS_HISTORY.recent)?.revisions[0];
  const connections = store.status("connections") === "ok" ? store.get("connections")?.connections : undefined;
  const common: Partial<Record<Page, string>> = {
    alerts: push && push.state !== "loading" ? (push.state === "unknown" ? W.pushUnknown : `${W.pushRow} ${push.state === "on" ? W.switchOn : W.switchOff}`) : undefined,
    agents: agents && some(agents.map((a) => a.name)),
    accounts: modelsView && some(serviceQuotas(models).map(({ name }) => name)),
    usage: total && [`${U.today} ${total.today.toLocaleString("ko-KR")}`, `${U.month} ${total.month.toLocaleString("ko-KR")}`].join(SEP),
    connections: connections && some(connections.map((c) => c.name)),
  };
  if (!edits.view) return common;
  return {
    ...common,
    devices: some(devicesOf(settings, store.get("devices")).map((d) => d.name)),
    history: last && historyLine(last, settings).title,
    advanced: W.ruleCount(rulesOf(settings).length),
  };
}

export function SettingsIndex() {
  const { edits, settings, modelsView, staleAt, wide, locked } = useSettings(), summary = useSummary();
  const checks = edits.view && modelsView ? settingsWarnings(modelsView, settings).map(({ title, detail }) => [title, detail, staleAt === null ? undefined : W.asOf(clock(staleAt))].filter((part) => part !== undefined)) : [];
  const warnings = [...checks, ...(edits.view?.warnings ?? []).map((w) => [w.path ? `${w.path}: ${w.message}` : w.message])];
  return (
    <div class="list settings settings-index" data-testid="screen-settings" data-revision={edits.view?.revision.id}>
      <ReadOnly />
      <StaleNote />
      {warnings.length > 0 && (
        <div class={wide ? "settings-warnings settings-notice is-warning" : "settings-warnings"} data-testid="settings-warnings">
          {wide ? <AlertIcon /> : null}
          <ul>
            {warnings.slice(0, WARNINGS_SHOWN).map((parts) => <li key={parts.join(SEP)} class="settings-warning" data-testid="settings-warning">
              {parts.map((part, index) => <span key={index}>{index ? <><span class={wide ? "visually-hidden" : undefined}>{SEP}</span>{part}</> : part}</span>)}
            </li>)}
            {warnings.length > WARNINGS_SHOWN && <li class="settings-warning" data-testid="settings-warning-more">{W.more(warnings.length - WARNINGS_SHOWN)}</li>}
          </ul>
          {wide && checks.length > 0 && <Link href={pageHref("advanced")} class="settings-plain">{`${W.advanced} ${W.settings}`}</Link>}
        </div>
      )}
      <div class="settings-groups">
        {INDEX.map(({ title, pages }) => <Group key={title} title={title}>{pages.map((page) => {
          const Icon = PAGE_ICON[page];
          return <SettingRow key={page} to={pageHref(page)} lead={wide ? <span class="settings-lead"><Icon /></span> : undefined} title={PAGES[page]} sub={summary[page]} readOnly={Boolean(edits.view) && locked && OWNER_ONLY.has(page)} testid={`index-${page}`} />;
        })}</Group>)}
      </div>
    </div>
  );
}
