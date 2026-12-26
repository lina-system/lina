import { describe, expect, test } from "bun:test";
import { AuthStorage, SqliteAuthCredentialStore } from "@lina-agent-runtime/ai/auth-storage";
import type { UsageLimit, UsageReport } from "@lina-agent-runtime/ai/usage";

const quotaWindow = (bucket: string, windowId: string, scope: Partial<UsageLimit["scope"]>): UsageLimit => ({
	id: `${bucket}:${windowId}`,
	label: `${bucket} ${windowId}`,
	scope: { provider: "minimax-code", windowId, ...scope },
	window: { id: windowId, label: windowId },
	amount: { usedFraction: 0.1, unit: "percent" },
	status: "ok",
});

/** A Token Plan report: the general bucket meters every chat model, the video bucket its own model. */
const report: UsageReport = {
	provider: "minimax-code",
	fetchedAt: Date.now(),
	limits: [
		quotaWindow("general", "4h", { shared: true }),
		quotaWindow("general", "7d", { shared: true }),
		quotaWindow("video", "24h", { modelId: "video" }),
		quotaWindow("video", "7d", { modelId: "video" }),
	],
};

async function withStorage(fn: (storage: AuthStorage) => void): Promise<void> {
	const store = await SqliteAuthCredentialStore.open(":memory:");
	const storage = new AuthStorage(store);
	await storage.credentials.reload();
	try {
		fn(storage);
	} finally {
		storage.close();
	}
}

describe("MiniMax Token Plan usage", () => {
	test("maps each quota bucket to its rolling and weekly windows", async () => {
		// Without a MiniMax ranking strategy AuthStorage matches `shared` or an exact catalog id,
		// so a bucket-name scope would report no models at all.
		await withStorage(storage => {
			expect(storage.usage.reportingModelIds("minimax-code", ["MiniMax-M3", "MiniMax-M2"], [report])).toEqual([
				"MiniMax-M3",
				"MiniMax-M2",
			]);
		});
	});
});
