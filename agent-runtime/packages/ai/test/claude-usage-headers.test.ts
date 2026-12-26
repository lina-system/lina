import { describe, expect, it } from "bun:test";
import type { UsageLimit, UsageReport } from "@lina-agent-runtime/ai/usage";
import { claudeRankingStrategy } from "@lina-agent-runtime/ai/usage/claude";

const HOUR = 3_600_000;

describe("claude ranking strategy", () => {
	function usageLimit(
		windowId: "5h" | "7d",
		usedFraction: number,
		extra: { tier?: "fable"; durationMs?: number; resetsAt?: number } = {},
	): UsageLimit {
		const { tier, ...windowExtra } = extra;
		const used = usedFraction * 100;
		return {
			id: tier ? `anthropic:${windowId}:${tier}` : `anthropic:${windowId}`,
			label: tier ? "Claude 7 Day (Fable)" : `Claude ${windowId === "5h" ? "5 Hour" : "7 Day"}`,
			scope: { provider: "anthropic", windowId, ...(tier ? { tier } : { shared: true }) },
			window: { id: windowId, label: windowId === "5h" ? "5 Hour" : "7 Day", ...windowExtra },
			amount: {
				used,
				limit: 100,
				remaining: 100 - used,
				usedFraction,
				remainingFraction: 1 - usedFraction,
				unit: "percent",
			},
			status: "ok",
		};
	}

	function report(sharedWeeklyUsed: number, fableWeeklyUsed: number): UsageReport {
		return {
			provider: "anthropic",
			fetchedAt: Date.now(),
			limits: [
				usageLimit("5h", 0.2),
				usageLimit("7d", sharedWeeklyUsed),
				usageLimit("7d", fableWeeklyUsed, { tier: "fable" }),
				{
					id: "anthropic:extra",
					label: "Claude Extra Usage",
					scope: { provider: "anthropic", windowId: "extra" },
					amount: { used: 100, unit: "usd", limit: 100, remaining: 0, usedFraction: 1, remainingFraction: 0 },
					status: "exhausted",
				},
			],
		};
	}

	it("gates on shared umbrella limits only, keeping capped extra usage display-only", () => {
		const capped = report(0.18, 0.64);
		const scopeLimits = claudeRankingStrategy.scopeLimits;
		if (!scopeLimits) throw new Error("expected claude scopeLimits");
		const windows = claudeRankingStrategy.findWindowLimits(capped, { modelId: "claude-opus-4-8" });

		expect([windows.primary?.id, windows.secondary?.id]).toEqual(["anthropic:5h", "anthropic:7d"]);
		for (const modelId of [undefined, "claude-opus-4-8", "claude-fable-5"]) {
			expect(scopeLimits(capped, modelId ? { modelId } : undefined).map(limit => limit.id)).toEqual([
				"anthropic:5h",
				"anthropic:7d",
			]);
		}
		expect(claudeRankingStrategy.blockScope?.({ modelId: "claude-fable-5" })).toBe("tier:fable");
		expect(claudeRankingStrategy.blockScope?.({ modelId: "claude-mythos-5" })).toBe("tier:mythos");
		expect(claudeRankingStrategy.blockScope?.({ modelId: "claude-opus-4-8" })).toBeUndefined();
		expect(claudeRankingStrategy.blockScope?.({})).toBeUndefined();
	});

	it.each([
		["the more used Fable cap for Fable", 0.18, 0.64, "claude-fable-5", "anthropic:7d:fable"],
		["the more used shared cap for Fable", 0.74, 0.31, "claude-fable-5", "anthropic:7d"],
		["the shared cap for Opus", 0.18, 0.64, "claude-opus-4-8", "anthropic:7d"],
		["the shared cap without a model", 0.18, 0.64, undefined, "anthropic:7d"],
	])("picks %s as secondary", (_name, shared, fable, modelId, expected) => {
		const windows = claudeRankingStrategy.findWindowLimits(report(shared, fable), modelId ? { modelId } : undefined);
		expect(windows.secondary?.id).toBe(expected);
	});

	it("ranks the Fable weekly secondary by drain pressure instead of raw used fraction", () => {
		const now = Date.now();
		const durationMs = 7 * 24 * HOUR;
		const drained: UsageReport = {
			provider: "anthropic",
			fetchedAt: now,
			limits: [
				usageLimit("5h", 0.2),
				usageLimit("7d", 0.4, { durationMs, resetsAt: now + 160 * HOUR }),
				usageLimit("7d", 0.9, { tier: "fable", durationMs, resetsAt: now + HOUR }),
			],
		};

		expect(claudeRankingStrategy.findWindowLimits(drained, { modelId: "claude-fable-5" }).secondary?.id).toBe(
			"anthropic:7d",
		);
	});
});
