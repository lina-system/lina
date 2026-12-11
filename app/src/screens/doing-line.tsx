import { goalCounts } from "../model/card";
import { shownGoal } from "../model/items";
import { useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { W } from "../words";

// A goal's progress as the line shows it: its verified tasks out of its planned ones, once it has a plan. The goal's
// own sentence stays on its card (docs/design/chat.md, Composer).
const progress = (goal: Parameters<typeof goalCounts>[0]) => {
  const { tasks_verified: done, tasks_planned: planned } = goalCounts(goal);
  return planned ? `${done ?? 0}/${planned}` : null;
};

export function DoingLine({ agent, turn }: { agent: string; turn: string | null }) {
  const { model } = useApp();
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
          {progress(goal.item) ? <span class="doing-status">{progress(goal.item)}</span> : null}
          {goals.length > 1 ? <span class="doing-more">{W.more(goals.length - 1)}</span> : null}
        </>
      ) : null}
    </button>
  );
}
