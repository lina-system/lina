import { type ResolvedThinkingLevel, ThinkingLevel } from "@lina-agent-runtime/agent-core/thinking";
import { Effort, THINKING_EFFORTS } from "@lina-agent-runtime/catalog/effort";
import { clampThinkingLevelForModel, getSupportedEfforts } from "@lina-agent-runtime/catalog/model-thinking";
import { routedModelsAreEqual } from "@lina-agent-runtime/catalog/models";
import type { Model } from "@lina-agent-runtime/catalog/types";
import type { ConfiguredThinkingLevel } from "../utils/render-utils";

export interface ThinkingLevelMetadata {
	value: ThinkingLevel;
	label: string;
	description: string;
}

const THINKING_LEVEL_METADATA: Record<ThinkingLevel, ThinkingLevelMetadata> = {
	[ThinkingLevel.Inherit]: { value: ThinkingLevel.Inherit, label: "inherit", description: "Inherit session default" },
	[ThinkingLevel.Off]: { value: ThinkingLevel.Off, label: "off", description: "No reasoning" },
	[ThinkingLevel.Minimal]: {
		value: ThinkingLevel.Minimal,
		label: "min",
		description: "Very brief reasoning (~1k tokens)",
	},
	[ThinkingLevel.Low]: { value: ThinkingLevel.Low, label: "low", description: "Light reasoning (~2k tokens)" },
	[ThinkingLevel.Medium]: {
		value: ThinkingLevel.Medium,
		label: "medium",
		description: "Moderate reasoning (~8k tokens)",
	},
	[ThinkingLevel.High]: { value: ThinkingLevel.High, label: "high", description: "Deep reasoning (~16k tokens)" },
	[ThinkingLevel.XHigh]: {
		value: ThinkingLevel.XHigh,
		label: "xhigh",
		description: "Extended reasoning (~32k tokens)",
	},
	[ThinkingLevel.Max]: {
		value: ThinkingLevel.Max,
		label: "max",
		description: "Maximum reasoning the model supports",
	},
};

const effortRank = (level: Effort | ThinkingLevel): number => THINKING_EFFORTS.indexOf(level as Effort);

function matchSelector<T extends string>(selectors: readonly T[], value: string | null | undefined): T | undefined {
	if (value == null) return undefined;
	if ((selectors as readonly string[]).includes(value)) return value as T;
	// Accept unambiguous abbreviations (`xhi`, `med`); 2-char minimum prevents single letters from guessing.
	if (value.length < 2) return undefined;
	const matches = selectors.filter(selector => selector.startsWith(value));
	return matches.length === 1 ? matches[0] : undefined;
}

const THINKING_LEVELS: readonly ThinkingLevel[] = Object.values(ThinkingLevel);

/** Parses a provider-facing effort value. Accepts unambiguous abbreviations. */
export const parseEffort = (value: string | null | undefined): Effort | undefined =>
	matchSelector(THINKING_EFFORTS, value);

/** Parses an agent-local thinking selector. Accepts unambiguous abbreviations. */
export const parseThinkingLevel = (value: string | null | undefined): ThinkingLevel | undefined =>
	matchSelector(THINKING_LEVELS, value);

/** Returns display metadata for a thinking selector. */
export const getThinkingLevelMetadata = (level: ThinkingLevel): ThinkingLevelMetadata => THINKING_LEVEL_METADATA[level];

/** Converts an agent-local selector into the effort sent to providers. */
export function toReasoningEffort(level: ThinkingLevel | undefined): Effort | undefined {
	return level === undefined || level === ThinkingLevel.Off || level === ThinkingLevel.Inherit ? undefined : level;
}

/** True when a selector explicitly requests provider-side reasoning disablement. */
export const shouldDisableReasoning = (level: ThinkingLevel | undefined): boolean => level === ThinkingLevel.Off;

/** Whether `model` takes effort per message, keeping the cached prefix intact on mid-conversation changes. */
export function takesPerMessageEffort(model: Model): boolean {
	const { compat } = model;
	if (compat === undefined) return false;
	if ("supportsPerMessageEffort" in compat && compat.supportsPerMessageEffort === true) return true;
	return (
		"supportsConfigurationUpdate" in compat &&
		compat.supportsConfigurationUpdate === true &&
		model.reasoningMode !== "pro"
	);
}

/** Resolves a selector against the current model while preserving explicit "off". */
export function resolveThinkingLevelForModel(
	model: Model | undefined,
	level: ThinkingLevel | undefined,
): ResolvedThinkingLevel | undefined {
	if (level === undefined || level === ThinkingLevel.Inherit) return undefined;
	if (level === ThinkingLevel.Off) return ThinkingLevel.Off;
	return clampThinkingLevelForModel(model, level);
}

/** Level applied to `model` when the user has not picked one for it. */
export function automaticThinkingLevel<T>(_model: Model | undefined, fallback: T): T {
	return fallback;
}

/** Coding-agent sentinel for per-turn automatic thinking selection; never sent directly to providers. */
export const AUTO_THINKING = "auto" as const;

export const concreteThinkingLevel = (level: ConfiguredThinkingLevel | undefined): ThinkingLevel | undefined =>
	level === AUTO_THINKING ? undefined : level;

export function newSessionThinkingLevel(
	model: Model | undefined,
	roleLevel: ConfiguredThinkingLevel | undefined,
	configuredDefault: ConfiguredThinkingLevel | undefined,
): ConfiguredThinkingLevel | undefined {
	if (roleLevel !== undefined) return roleLevel;
	if (configuredDefault !== AUTO_THINKING && model?.thinking?.defaultLevel !== undefined) {
		return model.thinking.defaultLevel;
	}
	return automaticThinkingLevel(model, configuredDefault);
}

export function resolveConfiguredThinkingLevel(
	model: Model | undefined,
	selector: ConfiguredThinkingLevel | undefined,
): ResolvedThinkingLevel | undefined {
	return selector === AUTO_THINKING
		? resolveProvisionalAutoLevel(model)
		: resolveThinkingLevelForModel(model, selector);
}

/**
 * True when switching to `target`/`targetLevel` changes nothing observable:
 * same routed model, same auto-vs-fixed mode, and same model-clamped effort.
 */
export function prewalkWouldBeNoop(
	current: Model | undefined,
	currentLevel: ConfiguredThinkingLevel | undefined,
	target: Model,
	targetLevel: ConfiguredThinkingLevel | undefined,
): boolean {
	if (!routedModelsAreEqual(current, target)) return false;
	if (targetLevel === undefined) return true;
	if ((targetLevel === AUTO_THINKING) !== (currentLevel === AUTO_THINKING)) return false;
	return (
		resolveThinkingLevelForModel(target, concreteThinkingLevel(targetLevel)) ===
		resolveThinkingLevelForModel(target, concreteThinkingLevel(currentLevel))
	);
}

export interface ConfiguredThinkingLevelMetadata {
	value: ConfiguredThinkingLevel;
	label: string;
	description: string;
}

const AUTO_THINKING_METADATA: ConfiguredThinkingLevelMetadata = {
	value: AUTO_THINKING,
	label: "auto",
	description: "Auto-detect per prompt",
};

/** Parses a configured thinking selector, accepting `auto` alongside concrete levels. */
export const parseConfiguredThinkingLevel = (value: string | null | undefined): ConfiguredThinkingLevel | undefined =>
	value === AUTO_THINKING ? AUTO_THINKING : parseThinkingLevel(value);

/** Returns display metadata for a configured selector, including `auto`. */
export const getConfiguredThinkingLevelMetadata = (level: ConfiguredThinkingLevel): ConfiguredThinkingLevelMetadata =>
	level === AUTO_THINKING ? AUTO_THINKING_METADATA : getThinkingLevelMetadata(level);

/** Parses `--thinking`, rejecting `inherit` so CLI flags cannot silently suppress fallback resolution. */
export function parseCliThinkingLevel(value: string | null | undefined): ConfiguredThinkingLevel | undefined {
	const level = parseConfiguredThinkingLevel(value);
	return level === ThinkingLevel.Inherit ? undefined : level;
}

/**
 * Resolves an auto-classified effort within the model's supported pool at or
 * above Low (unless the model maxes out below Low), capped by `ceiling` after
 * the floor applies so sparse ladders such as `["max"]` never snap upward.
 */
export function clampAutoThinkingEffort(
	model: Model | undefined,
	effort: Effort,
	ceiling: Effort = Effort.Max,
): Effort | undefined {
	const supported = model ? getSupportedEfforts(model) : THINKING_EFFORTS;
	if (supported.length === 0) return undefined;
	const lowIndex = effortRank(Effort.Low);
	const ceilingIndex = effortRank(ceiling);
	const atOrAboveLow = supported.filter(level => effortRank(level) >= lowIndex);
	const pool = (atOrAboveLow.length > 0 ? atOrAboveLow : supported).filter(level => effortRank(level) <= ceilingIndex);
	if (pool.length === 0) return undefined;
	const requestedIndex = effortRank(effort);
	let chosen = pool[0];
	for (const candidate of pool) {
		if (effortRank(candidate) > requestedIndex) break;
		chosen = candidate;
	}
	return chosen;
}

export const TASK_EFFORTS = ["lo", "med", "hi"] as const;
export type TaskEffort = (typeof TASK_EFFORTS)[number];

/** Maps `lo`/`med`/`hi` onto the model's supported range, capped by `maxEffort`. */
export function resolveTaskEffortLevel(
	model: Model | undefined,
	effort: TaskEffort,
	maxEffort?: Effort,
): Effort | undefined {
	const supported = model ? getSupportedEfforts(model) : THINKING_EFFORTS;
	if (supported.length === 0) return undefined;
	const resolved =
		effort === "lo"
			? supported[0]
			: effort === "hi"
				? supported[supported.length - 1]
				: supported[(supported.length - 1) >> 1];
	if (maxEffort === undefined) return resolved;
	if (model) assertModelSupportsEffortCeiling(model, maxEffort);
	const maxIndex = effortRank(maxEffort);
	const ceiling = supported.findLast(candidate => effortRank(candidate) <= maxIndex) ?? maxEffort;
	return effortRank(resolved) > effortRank(ceiling) ? ceiling : resolved;
}

export type ThinkingLevelCeiling = Effort | ((model: Model | undefined) => Effort | undefined);

export const effortCeilingFor = (
	ceiling: ThinkingLevelCeiling | undefined,
	model: Model | undefined,
): Effort | undefined => (typeof ceiling === "function" ? ceiling(model) : ceiling);

export function clampThinkingLevelToCeiling(
	model: Model | undefined,
	level: Effort | undefined,
	ceiling: Effort | undefined,
): Effort | undefined;
export function clampThinkingLevelToCeiling(
	model: Model | undefined,
	level: ThinkingLevel | undefined,
	ceiling: Effort | undefined,
): ThinkingLevel | undefined;
export function clampThinkingLevelToCeiling(
	model: Model | undefined,
	level: ThinkingLevel | undefined,
	ceiling: Effort | undefined,
): ThinkingLevel | undefined {
	if (ceiling === undefined || level === undefined || level === ThinkingLevel.Off || level === ThinkingLevel.Inherit) {
		return level;
	}
	const maxIndex = effortRank(ceiling);
	if (effortRank(level) <= maxIndex) return level;
	const supported = model ? getSupportedEfforts(model) : THINKING_EFFORTS;
	return supported.findLast(candidate => effortRank(candidate) <= maxIndex) ?? level;
}

export function modelSupportsEffortCeiling(model: Model, ceiling: Effort): boolean {
	const supported = getSupportedEfforts(model);
	return supported.length === 0 || supported.some(candidate => effortRank(candidate) <= effortRank(ceiling));
}

export function assertModelSupportsEffortCeiling(
	model: Model,
	maxEffort: Effort,
	setting: "task.maxEffort" | "task.maxEffortByModel" = "task.maxEffort",
): void {
	if (modelSupportsEffortCeiling(model, maxEffort)) return;
	throw new RangeError(
		`${model.provider}/${model.id} has no supported thinking effort at or below ${setting}=${maxEffort}`,
	);
}

export function assertModelFitsTaskEffortCeiling(model: Model, ceiling: ThinkingLevelCeiling | undefined): void {
	const maxEffort = effortCeilingFor(ceiling, model);
	if (!maxEffort) return;
	const setting = maxEffort === effortCeilingFor(ceiling, undefined) ? "task.maxEffort" : "task.maxEffortByModel";
	assertModelSupportsEffortCeiling(model, maxEffort, setting);
}

/** Provisional level while `auto` awaits classification; capped at XHigh so Max is never billed unclassified. */
export function resolveProvisionalAutoLevel(model: Model | undefined): Effort | undefined {
	if (!model?.reasoning) return undefined;
	const preferred = model.thinking?.defaultLevel ?? Effort.High;
	return clampAutoThinkingEffort(model, preferred === Effort.Max ? Effort.XHigh : preferred, Effort.XHigh);
}
