/**
 * Per-prompt difficulty classifier for the `auto` thinking level.
 *
 * Short-circuits when zero or one supported effort tier exists under the active
 * ceiling; otherwise throws so callers fall back to their provisional level.
 */
import type { AgentTelemetryConfig } from "@lina-agent-runtime/agent-core";
import { Effort, type Model } from "@lina-agent-runtime/ai";
import { getSupportedEfforts } from "@lina-agent-runtime/catalog/model-thinking";
import type { ModelRegistry } from "../config/model-registry";
import type { Settings } from "../config/settings";
import { cfgProvidersAutoThinkingMaxEffort } from "../session/settings";
import { clampAutoThinkingEffort } from "../thinking/levels";

export type JudgmentUsage = unknown;

const CLASSIFIER_EFFORTS: readonly Effort[] = [Effort.Low, Effort.Medium, Effort.High, Effort.XHigh, Effort.Max];

/** The turn to classify. */
export interface DifficultyInput {
	/** The prompt text the agent is about to act on. */
	request: string;
	/** Delegator's description of how open-ended the subtask is (task `solutionSpace` field). */
	solutionSpace?: string;
}

export interface ClassifyDifficultyDeps {
	settings: Settings;
	registry: ModelRegistry;
	model: Model;
	sessionId?: string;
	signal?: AbortSignal;
	metadataResolver?: (provider: string) => Record<string, unknown> | undefined;
	onUsage?: (usage: JudgmentUsage) => void;
	telemetry?: AgentTelemetryConfig;
}

/**
 * Highest effort this turn's classification may resolve to. The default keeps
 * `auto` one tier below the top, so only an explicit `ultrathink` reaches Max.
 */
function autoEffortCeiling(deps: ClassifyDifficultyDeps): Effort {
	if (cfgProvidersAutoThinkingMaxEffort.get(deps.settings) !== Effort.Max) return Effort.XHigh;
	return getSupportedEfforts(deps.model).includes(Effort.Max) ? Effort.Max : Effort.XHigh;
}

/**
 * Classify `input` and return a concrete effort clamped to `deps.model`,
 * or `undefined` when the model has no controllable effort surface or no
 * supported effort under the active ceiling.
 */
export async function classifyDifficulty(
	_input: DifficultyInput,
	deps: ClassifyDifficultyDeps,
): Promise<Effort | undefined> {
	const supported = getSupportedEfforts(deps.model);
	const allowed = autoEffortCeiling(deps) === Effort.Max ? CLASSIFIER_EFFORTS : CLASSIFIER_EFFORTS.slice(0, -1);
	const candidates = allowed.filter(effort => supported.includes(effort));
	if (candidates.length === 1 && candidates[0] !== Effort.Max) return candidates[0];
	if (candidates.length === 0) return clampAutoThinkingEffort(deps.model, Effort.Low, Effort.XHigh);
	throw new Error("auto-thinking: no judge configured");
}
