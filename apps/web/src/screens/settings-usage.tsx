import type { Routes } from "../../../client/src/api/client";
import { agentName, useApp } from "../ui/parts";
import { usageWords as U } from "../../../client/src/usage-words";
import { W } from "../../../client/src/words";
import { Group, SettingRow } from "./settings-parts";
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
  const { model, store } = useApp(), status = store.status("agentUsage");
  const usage = status === "ok" ? store.get("agentUsage") : undefined, other = usage?.noAgent;
  return (
    <Group title={U.title} testid="settings-usage">
      {usage ? <>
        <UsageRow testid="usage-total" name={U.total} sums={usage.total} />
        {usage.agents.map((row) => <UsageRow key={row.agent} testid="usage-agent" name={agentName(model, row.agent) || W.talkUnknownAgent} sums={row} />)}
        {other && periods.some((p) => other[p] || other.unmeasured[p] || other.failed[p]) &&
          <UsageRow testid="usage-unassigned" name={W.lensNoAgent} sums={other} />}
      </> : <SettingRow title={missing(status)} />}
    </Group>
  );
}

export function Connections() {
  const { store } = useApp(), status = store.status("connections");
  const connections = status === "ok" ? store.get("connections")?.connections : undefined;
  return (
    <Group label={U.connections} testid="settings-connections">
      {!connections ? <SettingRow title={missing(status)} /> : connections.length === 0 ? <SettingRow title={W.empty} />
        : connections.map(({ name, ok }) => <SettingRow key={name} title={name} value={ok ? W.connected : W.needsCheck} valueTone={ok ? undefined : "is-red"} testid="connection" />)}
    </Group>
  );
}
