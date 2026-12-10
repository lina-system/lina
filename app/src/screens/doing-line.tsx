import { shownGoal } from "../model/items";
import { useCards } from "../ui/card";
import { useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { W } from "../words";

export function DoingLine({ agent, turn }: { agent: string; turn: string | null }) {
  const { model } = useApp();
  const cardFor = useCards();
  const open = useOpen();
  const inChat = useSideNav().agent !== null;
  const goals = model.agentGoals.find((each) => each.agent.id === agent)?.goals ?? [];
  const goal = shownGoal(goals, model.todos.rows);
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
