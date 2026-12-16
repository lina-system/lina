import type { Routes } from "../api/client";
import { agentName, useApp } from "../ui/parts";
import { usageWords as U } from "../usage-words";
import { W } from "../words";
import "./settings-usage.css";

type Sums = Routes["agentUsage"]["total"];
const periods = ["today", "week", "month"] as const;

function UsageRow({ name, sums, testid }: { name: string; sums: Sums; testid: string }) {
  return (
    <li class="row" data-testid={testid}>
      <div class="row-body"><div class="lines">
        <span class="title">{name}</span>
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

const Message = ({ text }: { text: string }) => <li class="row"><span class="row-body sub">{text}</span></li>;

export function SettingsUsage() {
  const { model, store } = useApp();
  const usage = store.status("agentUsage") === "ok" ? store.get("agentUsage") : undefined;
  const connections = store.status("connections") === "ok" ? store.get("connections")?.connections : undefined;
  const missing = (route: "agentUsage" | "connections") => store.status(route) === "pending" ? W.loading : W.readFailed();
  const other = usage?.noAgent;
  return (
    <>
      <section class="settings-group settings-usage" data-testid="settings-usage">
        <h2 class="section-head settings-head">{U.title}</h2>
        <ul class="rows" aria-label={U.title}>
          {usage ? <>
            <UsageRow testid="usage-total" name={U.total} sums={usage.total} />
            {usage.agents.map((row) => <UsageRow key={row.agent} testid="usage-agent" name={agentName(model, row.agent) || W.talkUnknownAgent} sums={row} />)}
            {other && periods.some((p) => other[p] || other.unmeasured[p] || other.failed[p]) &&
              <UsageRow testid="usage-unassigned" name={W.lensNoAgent} sums={other} />}
          </> : <Message text={missing("agentUsage")} />}
        </ul>
      </section>
      <section class="settings-group settings-usage" data-testid="settings-connections">
        <h2 class="section-head settings-head">{U.connections}</h2>
        <ul class="rows" aria-label={U.connections}>
          {!connections ? <Message text={missing("connections")} /> :
            connections.length === 0 ? <Message text={W.empty} /> : connections.map(({ name, ok }) => (
              <li class="row" key={name} data-testid="connection">
                <span class="row-body">
                  <span class="lines title">{name}</span>
                  <span class={ok ? "settings-value" : "settings-value is-red"}>{ok ? W.connected : W.needsCheck}</span>
                </span>
              </li>
            ))}
        </ul>
      </section>
    </>
  );
}
