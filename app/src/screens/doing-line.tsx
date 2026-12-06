import { shownGoal } from "../model/items";
import { useCards } from "../ui/card";
import { useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { W } from "../words";

/**
 * What the agent is doing, one line above the chat's field (lina-app#467): the turn's step while one goes, else one of
 * the agent's open goals with how many more it keeps. With neither there is no line. In a chat it is always a button
 * that opens the agent's activity in its sidebar (lina-app#514). The to-do list's panel has no sidebar: there the line
 * opens the goal, and a turn's step is plain text.
 */
export function DoingLine({ agent, turn }: { agent: string; turn: string | null }) {
  const { store } = useApp();
  const cardFor = useCards();
  const open = useOpen();
  const inChat = useSideNav().agent !== null;
  const record = store.record();
  const goals = record?.agentGoals?.find((each) => each.agent.id === agent)?.goals ?? [];
  const goal = shownGoal(goals, record?.todos ?? []);
  if (turn && !inChat) {
    return (
      <p class="doing-line" data-testid="doing-line">
        {turn}
      </p>
    );
  }
  if (!turn && !goal) return null;
  return (
    <button type="button" class="doing-line" data-testid="doing-line" onClick={() => open(inChat ? { kind: "activity" } : { kind: "item", id: goal!.id })}>
      {turn ? (
        turn
      ) : goal ? (
        <>
          <span class="doing-title">{goal.title}</span>
          <span class="doing-status">{cardFor(goal.item).status}</span>
          {goals.length > 1 ? <span class="doing-more">{W.more(goals.length - 1)}</span> : null}
        </>
      ) : null}
    </button>
  );
}
