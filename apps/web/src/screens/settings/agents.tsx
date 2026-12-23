import { useEffect } from "preact/hooks";
import type { AgentCard } from "../../../../client/src/api/client";
import { workState } from "../../../../client/src/model/items";
import { appliedModels, effortWord, findModel, modelLabel, parseModel } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { SEP, STATE_WORD, W } from "../../../../client/src/words";
import { AgentMark } from "../../ui/parts";
import { AgentSettingsScreen } from "../agent-settings";
import { Group, pageHref, SettingRow } from "../settings-parts";
import { useSettings } from "./state";

export function AppliedModels({ agents }: { agents: readonly AgentCard[] }) {
  const { settings, models, store } = useSettings(), uses = store.get("modelUses")?.uses, status = store.status("modelUses");
  useEffect(() => { store.ensure([["modelUses"]]); }, [store]);
  if (!uses) return <Group title={S.applied} testid="applied-models"><SettingRow title={status === "pending" ? W.loading : W.readFailed()} /></Group>;
  return (
    <section class="settings-group" data-testid="applied-models">
      <h2 class="settings-head"><span>{S.applied}</span></h2>
      <div class="settings-applied group-card">
        <table>
          <thead><tr><th scope="col">{W.agents}</th><th scope="col">{S.value}</th><th scope="col">{S.source}</th><th scope="col">{S.reach}</th></tr></thead>
          <tbody>{agents.flatMap((agent) => appliedModels(agent, uses, settings, models).map(({ use, value, source }) => (
            <tr key={`${agent.id}/${use}`} data-testid={`applied-${agent.id}-${use}`}>
              <th scope="row">{agent.name}<span class="sub">{S.use[use]}</span></th>
              <td>{value}</td>
              <td>{source && S.sourceWord[source]}</td>
              <td>{source && (source === "uses" ? S.scope.agents : S.only(agent.name))}</td>
            </tr>
          )))}</tbody>
        </table>
      </div>
    </section>
  );
}

function Doing({ agents }: { agents: readonly AgentCard[] }) {
  const { model } = useSettings();
  const rows = agents.flatMap((agent) => {
    const goals = model.agentGoals.find((each) => each.agent.id === agent.id)?.goals ?? [];
    const goal = goals.find(({ item }) => item.state === "running") ?? goals[0];
    return goal ? [{ agent, goal }] : [];
  });
  if (!rows.length) return null;
  const running = rows.filter(({ goal }) => goal.item.state === "running").length;
  return <Group titled title={S.doing} aside={S.doingCount(rows.length, running)} testid="settings-doing">{rows.map(({ agent, goal }) => (
    <SettingRow key={agent.id} lead={<AgentMark id={agent.id} />} title={[agent.name, agent.specialty].filter(Boolean).join(SEP)} sub={goal.title} pill={{ text: STATE_WORD[workState(goal.item.state)], tone: goal.item.state === "running" ? "active" : "waiting" }} />
  ))}</Group>;
}

export function AgentsPage() {
  const { settings, models, model, store } = useSettings(), agents = store.get("agents")?.agents ?? [];
  if (!agents.length) return <p class="empty">{store.status("agents") === "pending" ? W.loading : store.status("agents") === "ok" ? W.empty : W.readFailed()}</p>;
  return (
    <>
        <Group label={W.agents} testid="settings-agents">{agents.map((agent) => {
          const spent = findModel(parseModel(agent.model, settings), models)?.state === "out_of_quota";
          const sub = agent.model ? [modelLabel(agent.model, settings, models), agent.reasoning_effort && S.effort(effortWord(agent.reasoning_effort))].filter(Boolean).join(SEP) : undefined;
          return <SettingRow key={agent.id} to={pageHref(`agent/${agent.id}`)} lead={<AgentMark id={agent.id} />} title={agent.name} sub={sub}
            pill={!agent.model ? { text: S.noModel, tone: "neutral" } : spent ? { text: W.usedUp, tone: "waiting" } : model.running.has(agent.id) ? { text: STATE_WORD.in_progress, tone: "active" } : undefined} />;
        })}</Group>
        <Doing agents={agents} />
        <AppliedModels agents={agents} />
    </>
  );
}

export function AgentPage({ id }: { id: string }) {
  const card = useSettings().store.get("agents")?.agents.find((agent) => agent.id === id);
  return <><AgentSettingsScreen key={id} agent={id} page />{card ? <AppliedModels agents={[card]} /> : null}</>;
}
