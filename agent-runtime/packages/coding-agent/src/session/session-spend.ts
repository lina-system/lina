import type { AiuTotals } from "./aiu-billing";
import type { SessionSpend } from "./session-entries";

/** Spend of a session's subagent tree. */
export interface SubagentTreeSpend {
	cost: number;
	aiu?: AiuTotals;
}

/**
 * A session's spend split as the status line bills it. Completed `task` results carry their children's spend
 * inside `cost`, and the subagent tree's roll-up counts the same children, so the subagents take the larger.
 */
export function sessionSpend(cost: number, taskResultCost: number, treeCost: number, aiu?: AiuTotals): SessionSpend {
	return {
		own: Math.max(0, cost - taskResultCost),
		subagents: Math.max(treeCost, taskResultCost),
		...(aiu ? { aiu } : {}),
	};
}
