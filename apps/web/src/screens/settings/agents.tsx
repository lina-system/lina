import type { AgentCard } from "../../../../client/src/api/client";
import { workState } from "../../../../client/src/model/items";
import { effortWord, findModel, parseModel } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { SEP, STATE_WORD, W } from "../../../../client/src/words";
import { AgentMark } from "../../ui/parts";
import { AgentSettingsScreen } from "../agent-settings";
import { Group, pageHref, SettingRow } from "../settings-parts";
import { useSettings } from "./state";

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
          return <SettingRow key={agent.id} to={pageHref(`agent/${agent.id}`)} lead={<AgentMark id={agent.id} />} title={agent.name} sub={agent.reasoning_effort && S.effort(effortWord(agent.reasoning_effort))}
            pill={spent ? { text: W.usedUp, tone: "waiting" } : model.running.has(agent.id) ? { text: STATE_WORD.in_progress, tone: "active" } : undefined} />;
        })}</Group>
        <Doing agents={agents} />
    </>
  );
}

export const AgentPage = ({ id }: { id: string }) => <AgentSettingsScreen key={id} agent={id} page />;
