import { goalCounts } from "../../../client/src/model/card";
import { shownGoal } from "../../../client/src/model/items";
import { useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { W } from "../../../client/src/words";

// A goal's progress as the line shows it: its verified tasks out of its planned ones, once it has a plan, as a small
// ring in the agent's colour and as a count. The goal's own sentence stays on its card (docs/design/chat.md, Composer).
const progress = (goal: Parameters<typeof goalCounts>[0]) => {
  const { tasks_verified: done, tasks_planned: planned } = goalCounts(goal);
  return planned ? { part: Math.min(1, (done ?? 0) / planned), count: `${done ?? 0}/${planned}` } : null;
};

export function DoingLine({ agent, turn }: { agent: string; turn: string | null }) {
  const { model } = useApp();
  const open = useOpen();
  const inChat = useSideNav().agent !== null;
  const goals = model.agentGoals.find((each) => each.agent.id === agent)?.goals ?? [];
  const goal = shownGoal(goals, model.todos.rows), planned = goal ? progress(goal.item) : null;
  const keeper = model.agents.find((each) => each.id === agent);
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
          {planned ? (
            <svg class="doing-ring" viewBox="0 0 20 20" aria-hidden="true" style={keeper ? { "--dot": keeper.color ?? `var(--agent-${keeper.index % 6})` } : undefined}>
              <circle cx="10" cy="10" r="8" />
              {planned.part ? <circle cx="10" cy="10" r="8" pathLength={1} stroke-dasharray={`${planned.part} 1`} transform="rotate(-90 10 10)" /> : null}
            </svg>
          ) : null}
          <span class="doing-title">{goal.title}</span>
          {planned ? <span class="doing-status">{planned.count}</span> : null}
          {goals.length > 1 ? <span class="doing-more">{W.more(goals.length - 1)}</span> : null}
        </>
      ) : null}
    </button>
  );
}
