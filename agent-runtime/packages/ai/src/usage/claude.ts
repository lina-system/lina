/**
 * Claude usage-based credential ranking strategy.
 *
 * The upstream Claude OAuth usage fetcher was removed (LINA has no provider
 * login); only the ranking strategy imported by `coding-agent` remains.
 */
import { classifyModel } from "@lina-agent-runtime/catalog/compat/taxonomy";
import {
	type CredentialRankingContext,
	type CredentialRankingStrategy,
	resolveUsedFraction,
	type UsageLimit,
	type UsageReport,
} from "../usage";
import { WEEK_MS } from "./shared";

const CLAUDE_SHARED_GATES = {
	"5h": { field: "five_hour", kind: "session" },
	"7d": { field: "seven_day", kind: "weekly_all" },
} as const;
const CLAUDE_SHARED_GATE_WINDOW_IDS = Object.keys(CLAUDE_SHARED_GATES) as (keyof typeof CLAUDE_SHARED_GATES)[];
const INACTIVE_SHARED_GATES_KEY = "inactiveSharedGates";
const FAST_MODE_KEY = "fastMode";
const EXTRA_USAGE_LIMIT_ID = "anthropic:extra";
const SPEND_ONLY_KEY = "spendOnly";
const SCOPED_WEEKLY_TIER_KINDS = ["fable", "mythos"] as const;

/**
 * Whether a report accounts for every shared gate: each one either reported a
 * window or was declared inactive by the live payload. Healing and reset
 * clearing judge account-wide blocks only from such complete reports.
 */
export function claudeReportCoversSharedGates(report: UsageReport): boolean {
	const inactive = report.metadata?.[INACTIVE_SHARED_GATES_KEY];
	return CLAUDE_SHARED_GATE_WINDOW_IDS.every(
		windowId =>
			report.limits.some(
				limit =>
					limit.scope.shared === true && (limit.scope.windowId === windowId || limit.window?.id === windowId),
			) ||
			(Array.isArray(inactive) && inactive.includes(windowId)),
	);
}

type ClaudeModelKind = "opus" | "sonnet" | "fable" | "mythos";

/**
 * Whether the account behind a report may use fast mode: Claude's own
 * availability answer, withdrawn while the usage-credit cap is spent because
 * fast mode never draws on the plan's included usage.
 */
function claudeFastModeGate(report: UsageReport | null): boolean | undefined {
	const enabled = report?.metadata?.[FAST_MODE_KEY];
	if (typeof enabled !== "boolean") return undefined;
	return enabled && !report?.limits.some(limit => limit.id === EXTRA_USAGE_LIMIT_ID && limit.status === "exhausted");
}

function getClaudeModelKind(context: CredentialRankingContext | undefined): ClaudeModelKind | undefined {
	const modelId = context?.modelId;
	if (!modelId) return undefined;
	const family = classifyModel("anthropic", modelId).family;
	return family === "opus" || family === "sonnet" || family === "fable" || family === "mythos" ? family : undefined;
}

function isScopedWeeklyKind(kind: string | undefined): kind is (typeof SCOPED_WEEKLY_TIER_KINDS)[number] {
	return kind !== undefined && (SCOPED_WEEKLY_TIER_KINDS as readonly string[]).includes(kind);
}

/** Whether a row is the shared model-scoped weekly counter metering Fable and Mythos. */
function isScopedWeeklyRow(limit: UsageLimit): boolean {
	if (limit.scope.shared === true || !isScopedWeeklyKind(limit.scope.tier)) return false;
	const windowId = limit.scope.windowId ?? limit.window?.id;
	return windowId === undefined || windowId === "7d";
}

function scopedWeeklyGates(report: UsageReport, kind: ClaudeModelKind | undefined): UsageLimit[] {
	const scoped = report.limits.filter(isScopedWeeklyRow);
	if (scoped.length === 0 || !isScopedWeeklyKind(kind)) return [];
	const labelled = scoped.filter(limit => limit.scope.tier === kind);
	return labelled.length > 0 ? labelled : scoped;
}

function scopeClaudeLimitsForModel(
	report: UsageReport,
	context: CredentialRankingContext | undefined,
	trustGate?: (limit: UsageLimit) => boolean,
): UsageLimit[] {
	const kind = getClaudeModelKind(context);
	let gates: Set<UsageLimit> | undefined;
	if (isScopedWeeklyKind(kind)) {
		const gateRows = scopedWeeklyGates(report, kind);
		gates = new Set(trustGate ? gateRows.filter(trustGate) : gateRows);
	}
	const spendIsQuota =
		report.metadata?.[SPEND_ONLY_KEY] === true && !report.limits.some(limit => limit.scope.shared === true);
	return report.limits.filter(
		limit =>
			limit.scope.shared === true ||
			(gates ? gates.has(limit) : kind !== undefined && limit.scope.tier === kind) ||
			(spendIsQuota && limit.id === EXTRA_USAGE_LIMIT_ID),
	);
}

/**
 * Trust Fable/Mythos scoped weekly rows for hard-blocking only at confirmed
 * exhaustion with a live reset timestamp; below the cap they remain pressure
 * and reserve-health signals.
 */
function isConfirmedExhaustedTierRow(limit: UsageLimit, nowMs: number): boolean {
	const resetsAt = limit.window?.resetsAt;
	if (typeof resetsAt !== "number" || !Number.isFinite(resetsAt) || resetsAt <= nowMs) return false;
	if (limit.status === "exhausted") return true;
	const fraction = resolveUsedFraction(limit);
	return typeof fraction === "number" && fraction >= 1;
}

function scopeClaudeLimitsForModelHardBlock(
	report: UsageReport,
	context: CredentialRankingContext | undefined,
): UsageLimit[] {
	const nowMs = Date.now();
	return scopeClaudeLimitsForModel(report, context, limit => isConfirmedExhaustedTierRow(limit, nowMs));
}

function rankingUsedFraction(limit: UsageLimit): number {
	const fraction = resolveUsedFraction(limit);
	if (typeof fraction !== "number" || !Number.isFinite(fraction)) return 0.5;
	return Math.min(Math.max(fraction, 0), 1);
}

function rankingDrainRate(limit: UsageLimit, nowMs: number): number {
	const usedFraction = rankingUsedFraction(limit);
	const durationMs = limit.window?.durationMs ?? WEEK_MS;
	if (!Number.isFinite(durationMs) || durationMs <= 0) return usedFraction;
	const resetAt = limit.window?.resetsAt;
	if (typeof resetAt !== "number" || !Number.isFinite(resetAt)) return usedFraction;
	const clampedRemainingWindowMs = Math.min(Math.max(resetAt - nowMs, 0), durationMs);
	const elapsedMs = durationMs - clampedRemainingWindowMs;
	if (elapsedMs <= 0) return usedFraction;
	const elapsedHours = elapsedMs / (60 * 60 * 1000);
	return Number.isFinite(elapsedHours) && elapsedHours > 0 ? usedFraction / elapsedHours : usedFraction;
}

function morePressuredLimit(
	left: UsageLimit | undefined,
	right: UsageLimit | undefined,
	nowMs: number,
): UsageLimit | undefined {
	if (!left) return right;
	if (!right) return left;
	const leftDrainRate = rankingDrainRate(left, nowMs);
	const rightDrainRate = rankingDrainRate(right, nowMs);
	if (rightDrainRate !== leftDrainRate) return rightDrainRate > leftDrainRate ? right : left;
	return rankingUsedFraction(right) > rankingUsedFraction(left) ? right : left;
}

function findClaudeSecondaryLimit(
	report: UsageReport,
	context: CredentialRankingContext | undefined,
): UsageLimit | undefined {
	const nowMs = Date.now();
	return scopeClaudeLimitsForModel(report, context)
		.filter(limit => limit.scope.windowId === "7d" || limit.window?.id === "7d")
		.reduce<UsageLimit | undefined>((selected, limit) => morePressuredLimit(selected, limit, nowMs), undefined);
}

export const claudeRankingStrategy: CredentialRankingStrategy = {
	healsGlobalBlocks: true,
	// Anthropic caps OAuth prompt-cache retention at ~1h, after which re-ranking won't drop a warm cache.
	stickyWarmMs: 60 * 60_000,
	tierGate(context) {
		return context.serviceTier === "priority" ? claudeFastModeGate : undefined;
	},
	findWindowLimits(report, context) {
		const primary = report.limits.find(limit => limit.id === "anthropic:5h");
		const secondary = findClaudeSecondaryLimit(report, context);
		return { primary, secondary };
	},
	scopeLimits: scopeClaudeLimitsForModelHardBlock,
	scopeLimitsForReserve: scopeClaudeLimitsForModel,
	blockScope(context) {
		const kind = getClaudeModelKind(context);
		return isScopedWeeklyKind(kind) ? `tier:${kind}` : undefined;
	},
	healableBlockScopes(report) {
		const sharedLimits = report.limits.filter(limit => limit.scope.shared === true);
		const globalScope = {
			blockScope: "",
			limits: report.limits.filter(limit => limit.scope.shared === true || limit.scope.tier !== undefined),
			healthy: report.metadata?.source === "ratelimit-headers" ? false : undefined,
		};
		const scopedWeeklyLimits = report.limits.filter(isScopedWeeklyRow);
		const tierScopes: { blockScope: string; limits: UsageLimit[] }[] = [];
		for (const tier of SCOPED_WEEKLY_TIER_KINDS) {
			const labelled = scopedWeeklyLimits.filter(limit => limit.scope.tier === tier);
			const gates = labelled.length > 0 ? labelled : scopedWeeklyLimits;
			if (gates.length === 0) continue;
			tierScopes.push({ blockScope: `tier:${tier}`, limits: [...sharedLimits, ...gates] });
		}
		if (!claudeReportCoversSharedGates(report)) {
			if (sharedLimits.length !== 1) return [];
			return [globalScope, ...tierScopes].map(scope => ({
				...scope,
				healthy: globalScope.healthy,
				resetMatchRequired: true,
			}));
		}
		return [globalScope, ...tierScopes];
	},
	windowDefaults: { primaryMs: 5 * 60 * 60 * 1000, secondaryMs: 7 * 24 * 60 * 60 * 1000 },
};
