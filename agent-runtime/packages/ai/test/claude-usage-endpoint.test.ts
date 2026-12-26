import { describe, expect, it } from "bun:test";
import type { UsageLimit, UsageReport } from "@lina-agent-runtime/ai/usage";
import { claudeRankingStrategy } from "@lina-agent-runtime/ai/usage/claude";

const extraUsage = (used: number, limit: number): UsageLimit => ({
	id: "anthropic:extra",
	label: "Claude Extra Usage",
	scope: { provider: "anthropic", windowId: "extra" },
	amount: {
		used,
		limit,
		remaining: Math.max(limit - used, 0),
		usedFraction: used / limit,
		remainingFraction: Math.max(1 - used / limit, 0),
		unit: "usd",
	},
	status: used >= limit ? "exhausted" : "ok",
});

const claudeReport = (metadata: Record<string, unknown>, limits: UsageLimit[] = []): UsageReport => ({
	provider: "anthropic",
	fetchedAt: Date.now(),
	limits,
	metadata,
});

describe("claudeUsageProvider fast mode availability", () => {
	const offersFastMode = claudeRankingStrategy.tierGate?.({ serviceTier: "priority" });

	it("reads the account's entitlement from Claude's own availability check", () => {
		const enabled = claudeReport({ fastMode: true });
		const disabled = claudeReport({ fastMode: false });
		expect(offersFastMode?.(enabled)).toBe(true);
		expect(offersFastMode?.(disabled)).toBe(false);
	});

	it("keeps the previous answer when the check fails, and has none without one", () => {
		// A failed check leaves the last answer in the report's metadata, or no answer at all.
		const carried = claudeReport({ fastMode: false });
		expect(offersFastMode?.(carried)).toBe(false);
		expect(offersFastMode?.(claudeReport({}))).toBeUndefined();
	});

	it("withdraws fast mode while the usage-credit cap is spent", () => {
		expect(offersFastMode?.(claudeReport({ fastMode: true }, [extraUsage(50, 50)]))).toBe(false);
	});

	it("leaves requests for other tiers unsteered", () => {
		expect(claudeRankingStrategy.tierGate?.({ serviceTier: "flex" })).toBeUndefined();
	});
});

describe("claudeUsageProvider subscription plan", () => {
	// Both reports declare the 5h/7d windows inactive; only the `spendOnly` mark
	// tells a usage-billed seat from a dormant subscription.
	it.each([
		["a zero-tier seat", true, true],
		["a dormant Max subscription", false, false],
		["a failed probe without a previous report", undefined, false],
	])("gates on Extra Usage for %s", (_name, spendOnly, gates) => {
		const report = claudeReport(
			{ inactiveSharedGates: ["5h", "7d"], ...(spendOnly === undefined ? {} : { spendOnly }) },
			[extraUsage(150.09, 150)],
		);
		const ids = (limits: { id: string }[] | undefined) => limits?.map(limit => limit.id) ?? [];
		const expected = gates ? ["anthropic:extra"] : [];
		expect(ids(claudeRankingStrategy.scopeLimitsForReserve?.(report, {}))).toEqual(expected);
		expect(ids(claudeRankingStrategy.scopeLimits?.(report, {}))).toEqual(expected);
	});
});
