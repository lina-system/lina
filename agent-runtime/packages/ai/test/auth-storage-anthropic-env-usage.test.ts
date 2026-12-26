import { describe, expect, it } from "bun:test";
import { AuthStorage } from "@lina-agent-runtime/ai/auth-storage";
import type { UsageProvider, UsageReport } from "@lina-agent-runtime/ai/usage";
import { withEnv } from "./helpers";

/** Asks for the 5-hour window with the bearer AuthStorage resolved; LINA ships no usage provider for Anthropic. */
const anthropicUsage: UsageProvider = {
	id: "anthropic",
	async fetchUsage({ credential }, ctx) {
		const response = await ctx.fetch("https://api.anthropic.com/api/oauth/usage", {
			headers: { Authorization: `Bearer ${credential.accessToken ?? credential.apiKey}` },
		});
		const payload = (await response.json()) as { five_hour: { utilization: number; resets_at: string } };
		return {
			provider: "anthropic",
			fetchedAt: Date.now(),
			limits: [
				{
					id: "anthropic:5h",
					label: "Claude 5 Hour",
					scope: { provider: "anthropic", windowId: "5h", shared: true },
					window: { id: "5h", label: "5 Hour", resetsAt: Date.parse(payload.five_hour.resets_at) },
					amount: { usedFraction: payload.five_hour.utilization / 100, unit: "percent" },
				},
			],
		};
	},
};

async function probeEnvUsage(apiKey: string) {
	const result: { authorizations: (string | null)[]; reports: UsageReport[] | null } = {
		authorizations: [],
		reports: null,
	};
	await withEnv({ ANTHROPIC_API_KEY: apiKey, ANTHROPIC_OAUTH_TOKEN: undefined }, async () => {
		const storage = await AuthStorage.create(":memory:", {
			usageFetch: Object.assign(
				async (_input: string | URL | Request, init?: RequestInit) => {
					result.authorizations.push(new Headers(init?.headers).get("authorization"));
					return Response.json({
						five_hour: { utilization: 38, resets_at: new Date(Date.now() + 3_600_000).toISOString() },
					});
				},
				{ preconnect: fetch.preconnect },
			),
		});
		storage.usage.setProvider("anthropic", anthropicUsage);
		try {
			result.reports = await storage.usage.reports();
		} finally {
			storage.close();
		}
	});
	return result;
}

describe("Anthropic environment usage", () => {
	it("reports Claude subscription quota for an OAuth bearer in ANTHROPIC_API_KEY", async () => {
		const { authorizations, reports } = await probeEnvUsage("sk-ant-oat-test");
		expect(authorizations).toContain("Bearer sk-ant-oat-test");
		expect(authorizations.every(value => value === "Bearer sk-ant-oat-test")).toBe(true);
		expect(
			reports?.find(report => report.provider === "anthropic")?.limits.find(limit => limit.id === "anthropic:5h")
				?.amount.usedFraction,
		).toBe(0.38);
	});
});
