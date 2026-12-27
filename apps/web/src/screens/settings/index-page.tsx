import { useContext } from "preact/hooks";
import { SETTINGS_HISTORY } from "../../../../client/src/api/client";
import { devicesOf, historyLine, listedNodes, rulesOf } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { usageWords as U } from "../../../../client/src/usage-words";
import { LOCALE, SEP, W } from "../../../../client/src/words";
import { AlertIcon } from "../../ui/icons";
import { PushCtx } from "../../ui/push-row";
import { Group, SettingRow } from "../settings-parts";
import { languageName } from "./language";
import { INDEX, menuHref, menuTitle, PAGE_ICON, type MenuPage } from "./pages";
import { ReadOnly, StaleNote } from "./parts";
import { useQuotas, useSettings } from "./state";

// The pages with controls of which a read-only device may use none. Notices and the language are its own, and accounts and usage save nothing.
const OWNER_ONLY: ReadonlySet<MenuPage> = new Set<MenuPage>(["agents", "connections", "devices", "nodes", "history", "advanced"]);
const WARNINGS_SHOWN = 3, NAMES_SHOWN = 3;
const some = (names: readonly string[]) => [names.slice(0, NAMES_SHOWN).join(", "), names.length > NAMES_SHOWN && W.more(names.length - NAMES_SHOWN)].filter(Boolean).join(" ") || W.empty;

const tokens = (count: number) => `${count.toLocaleString(LOCALE)} ${S.unit.token(count)}`;

function useSummary(): Partial<Record<MenuPage, string>> {
  const { edits, settings, store } = useSettings(), { quotas, listRead } = useQuotas(), push = useContext(PushCtx);
  const total = store.get("agentUsage")?.total, agents = store.get("agents")?.agents, last = store.get("settingsHistory", SETTINGS_HISTORY.recent)?.revisions[0];
  const connections = store.status("connections") === "ok" ? store.get("connections")?.connections : undefined;
  const common: Partial<Record<MenuPage, string>> = {
    alerts: push && push.state !== "loading" ? (push.state === "unknown" ? W.pushUnknown : `${W.pushRow} ${push.state === "on" ? W.switchOn : W.switchOff}`) : undefined,
    agents: agents && some(agents.map((a) => a.name)),
    language: languageName,
    accounts: quotas.length || listRead === "ok" ? some(quotas.map(({ name }) => name)) : listRead === "pending" ? undefined : W.readFailed(),
    usage: total && [`${U.today} ${tokens(total.today)}`, `${U.month} ${tokens(total.month)}`].join(SEP),
    connections: connections && some(connections.map((c) => c.name)),
  };
  if (!edits.view) return common;
  const machines = store.get("devices"), nodes = machines && listedNodes(settings, machines), count = nodes && nodes.rows.length + nodes.waiting.length;
  return {
    ...common,
    // The person's own devices. The computers that do the work are nodes, with a row of their own.
    devices: some(devicesOf(settings, machines).filter((d) => d.role === "person").map((d) => d.name)),
    nodes: count === undefined ? undefined : count ? S.nodeCount(count) : W.empty,
    history: last && historyLine(last, settings).title,
    advanced: W.ruleCount(rulesOf(settings).length),
  };
}

export function SettingsIndex() {
  const { edits, wide, locked } = useSettings(), summary = useSummary();
  const warnings = (edits.view?.warnings ?? []).map((w) => (w.path ? `${w.path}: ${w.message}` : w.message));
  return (
    <div class="list settings settings-index" data-testid="screen-settings" data-revision={edits.view?.revision.id}>
      <ReadOnly />
      <StaleNote />
      {warnings.length > 0 && (
        <div class={wide ? "settings-warnings settings-notice is-warning" : "settings-warnings"} data-testid="settings-warnings">
          {wide ? <AlertIcon /> : null}
          <ul>
            {warnings.slice(0, WARNINGS_SHOWN).map((line) => <li key={line} class="settings-warning" data-testid="settings-warning">{line}</li>)}
            {warnings.length > WARNINGS_SHOWN && <li class="settings-warning" data-testid="settings-warning-more">{W.more(warnings.length - WARNINGS_SHOWN)}</li>}
          </ul>
        </div>
      )}
      <div class="settings-groups">
        {/* The menu beside a wide index already leads to the nodes. */}
        {INDEX.map(({ title, pages }) => <Group key={title} title={title}>{pages.filter((page) => !wide || page !== "nodes").map((page) => {
          const Icon = PAGE_ICON[page];
          return <SettingRow key={page} to={menuHref(page)} lead={wide ? <span class="settings-lead"><Icon /></span> : undefined} title={menuTitle(page)} sub={summary[page]} readOnly={Boolean(edits.view) && locked && OWNER_ONLY.has(page)} testid={`index-${page}`} />;
        })}</Group>)}
      </div>
    </div>
  );
}
