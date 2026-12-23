import type { Routes } from "../../../client/src/api/client";
import { agentName, useApp } from "../ui/parts";
import { usageWords as U } from "../../../client/src/usage-words";
import { W } from "../../../client/src/words";
import { SETTINGS_WORD as S } from "../../../client/src/settings-words";
import { Group, SettingRow } from "./settings-parts";
import { EmptyCard, Stats } from "./settings/parts";
import { ChartIcon, PlugIcon } from "../ui/icons";
import "./settings-usage.css";

type Sums = Routes["agentUsage"]["total"];
const periods = ["today", "week", "month"] as const;

function UsageRow({ name, sums, testid }: { name: string; sums: Sums; testid: string }) {
  return (
    <li class="row settings-row" data-testid={testid}>
      <div class="row-body"><div class="lines">
        <span class="title wrap-line">{name}</span>
        <div class="usage-periods">
          {periods.map((period) => {
            const calls = U.calls(sums.unmeasured[period], sums.failed[period]);
            return (
              <span key={period} class="usage-period">
                <span class="sub">{U[period]}</span> {sums[period].toLocaleString("ko-KR")}
                {calls && <span class="sub usage-calls">{calls}</span>}
              </span>
            );
          })}
        </div>
      </div></div>
    </li>
  );
}

const missing = (status: string) => status === "pending" ? W.loading : W.readFailed();

export function SettingsUsage() {
  const { model, store, wide } = useApp(), status = store.status("agentUsage");
  const usage = status === "ok" ? store.get("agentUsage") : undefined, other = usage?.noAgent;
  if (!usage) return <Group title={U.title} testid="settings-usage"><SettingRow title={missing(status)} /></Group>;
  const rows = [
    ...usage.agents.map((row) => <UsageRow key={row.agent} testid="usage-agent" name={agentName(model, row.agent) || W.talkUnknownAgent} sums={row} />),
    ...(other && periods.some((p) => other[p] || other.unmeasured[p] || other.failed[p]) ? [<UsageRow key="" testid="usage-unassigned" name={W.lensNoAgent} sums={other} />] : []),
  ];
  if (!wide) return <Group title={U.title} testid="settings-usage"><UsageRow testid="usage-total" name={U.total} sums={usage.total} />{rows}</Group>;
  return (
    <div data-testid="settings-usage">
      <Stats testid="usage-total" rows={periods.map((period) => ({ name: U[period], value: usage.total[period], unit: S.unit.token, note: U.calls(usage.total.unmeasured[period], usage.total.failed[period]) || undefined }))} />
      {periods.every((period) => !usage.total[period] && !usage.total.unmeasured[period] && !usage.total.failed[period]) && <section class="settings-group settings-card"><EmptyCard icon={<ChartIcon />} title={S.noTokens} testid="usage-empty" /></section>}
      {rows.length > 0 && <Group title={W.agents}>{rows}</Group>}
    </div>
  );
}

export function Connections() {
  const { store, wide } = useApp(), status = store.status("connections");
  const connections = status === "ok" ? store.get("connections")?.connections : undefined;
  if (wide && connections?.length === 0) return <section class="settings-group" data-testid="settings-connections"><h2 class="settings-head"><span>{S.services}</span></h2><div class="settings-card"><EmptyCard icon={<PlugIcon />} title={S.noServices} /></div></section>;
  return (
    <Group title={wide ? S.services : undefined} label={U.connections} testid="settings-connections">
      {!connections ? <SettingRow title={missing(status)} /> : connections.length === 0 ? <SettingRow title={W.empty} />
        : connections.map(({ name, ok }) => <SettingRow key={name} title={name} value={ok ? W.connected : W.needsCheck} valueTone={ok ? undefined : "is-red"} testid="connection" />)}
    </Group>
  );
}

/** Whether LINA reaches the models at all. Which ones it uses is fixed on the service side and named nowhere here. */
export function Gateway() {
  const { store } = useApp(), status = store.status("settingsModels"), connected = status === "ok" && store.get("settingsModels")?.errors.length === 0;
  return (
    <Group label={S.gateway} testid="settings-gateway">
      <SettingRow title={S.gateway} value={connected ? W.connected : status === "pending" ? W.connecting : W.readFailed()} valueTone={connected || status === "pending" ? undefined : "is-red"} testid="model-gateway" />
    </Group>
  );
}
