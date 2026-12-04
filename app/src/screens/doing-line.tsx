import { shownGoal } from "../model/items";
import { openDetail, useCards } from "../ui/card";
import { useApp } from "../ui/parts";
import { W } from "../words";

/**
 * What the agent is doing, one line above the chat's field (lina-app#467): the turn's step while one goes, else one of
 * the agent's open goals with how many more it keeps. With neither there is no line.
 */
export function DoingLine({ agent, turn }: { agent: string; turn: string | null }) {
  const { store } = useApp();
  const cardFor = useCards();
  if (turn) {
    return (
      <p class="doing-line" data-testid="doing-line">
        {turn}
      </p>
    );
  }
  const record = store.record();
  const goals = record?.agentGoals?.find((each) => each.agent.id === agent)?.goals ?? [];
  const goal = shownGoal(goals, record?.todos ?? []);
  if (!goal) return null;
  return (
    <button type="button" class="doing-line" data-testid="doing-line" onClick={() => openDetail(goal.id)}>
      <span class="doing-title">{goal.title}</span>
      <span class="doing-status">{cardFor(goal.item).status}</span>
      {goals.length > 1 ? <span class="doing-more">{W.more(goals.length - 1)}</span> : null}
    </button>
  );
}
