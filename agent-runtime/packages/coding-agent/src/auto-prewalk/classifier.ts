/**
 * Per-task prewalk-suitability classifier for `prewalk.auto`.
 */
import type { AgentMessage } from "@lina-agent-runtime/agent-core";
import type { NativeJudgmentDeps } from "../auto-parallel/planner";

export type PrewalkRoute = "prewalk" | "primary" | "direct";

/** `P(prewalk)` a task needs before auto-prewalk arms: a wrong hand-off costs more than a missed one. */
export const AUTO_PREWALK_MIN_PROBABILITY = 0.7;

/** A judgment slower than this gives way to the unmodified turn; an optimization never makes the user wait longer. */
export const AUTO_PREWALK_TIMEOUT_MS = 4000;

/** The turn to classify. */
export interface AutoPrewalkInput {
	/** The expanded prompt the agent is about to act on. */
	request: string;
	/** Transcript before `request`; only its latest request/reply pair reaches the judge, to resolve follow-ups. */
	history: readonly AgentMessage[];
}

export interface AutoPrewalkDecision {
	/** The judge's winning route. */
	route: PrewalkRoute;
	/** Every route's probability; sums to 1. */
	probabilities: Record<PrewalkRoute, number>;
	/** Concentration of the distribution, 0–1. */
	confidence: number;
	/** Whether to arm prewalk: `prewalk` won with `P(prewalk) >= `{@link AUTO_PREWALK_MIN_PROBABILITY}. */
	arm: boolean;
}

/** Classify where `input.request`'s reasoning belongs (currently disabled). */
export async function classifyAutoPrewalk(
	_input: AutoPrewalkInput,
	_deps: NativeJudgmentDeps,
	_timeoutMs = AUTO_PREWALK_TIMEOUT_MS,
): Promise<AutoPrewalkDecision | undefined> {
	return undefined;
}
