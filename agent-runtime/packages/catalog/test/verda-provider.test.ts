import { afterEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { museCodeModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import type { FetchImpl } from "@lina-agent-runtime/catalog/types";

// Muse Code is an authoritative manager whose cache namespace is scoped to the credential.
const BASE_URL = "https://api.meta.ai/v1";

function rosterFetch(ids: string[], calls?: Array<{ url: string; authorization: string | null }>): FetchImpl {
	return (async (input: string | URL | Request, init?: RequestInit) => {
		calls?.push({ url: String(input), authorization: new Headers(init?.headers).get("authorization") });
		return new Response(
			JSON.stringify({
				object: "list",
				data: ids.map(id => ({ id, object: "model", created: 0, owned_by: "verda" })),
			}),
			{ status: 200, headers: { "Content-Type": "application/json" } },
		);
	}) as FetchImpl;
}

let tempDir: string | undefined;

afterEach(async () => {
	if (tempDir) await fs.rm(tempDir, { recursive: true, force: true });
	tempDir = undefined;
});

describe("Verda provider support", () => {
	test("a second project key never reads the first project's cached roster", async () => {
		tempDir = await fs.mkdtemp(path.join(os.tmpdir(), "omp-verda-"));
		const cacheDbPath = path.join(tempDir, "shared.db");
		const projectA = await resolveProviderModels(
			{ ...museCodeModelManagerOptions({ apiKey: "key-a", fetch: rosterFetch(["kimi-k3-1-pro"]) }), cacheDbPath },
			"online",
		);
		expect(projectA.models.map(model => model.id)).toEqual(["kimi-k3-1-pro"]);

		const calls: Array<{ url: string; authorization: string | null }> = [];
		const projectB = await resolveProviderModels(
			{
				...museCodeModelManagerOptions({ apiKey: "key-b", fetch: rosterFetch(["deepseek-4-1-flash-1017"], calls) }),
				cacheDbPath,
			},
			"online-if-uncached",
		);
		expect(calls).toEqual([{ url: `${BASE_URL}/models`, authorization: "Bearer key-b" }]);
		expect(projectB.models.map(model => model.id)).toEqual(["deepseek-4-1-flash-1017"]);
	});
});
