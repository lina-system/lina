import { expect, test } from "bun:test";
import * as path from "node:path";
import { fetchOpenAICompatibleModels } from "@lina-agent-runtime/catalog/discovery/openai-compatible";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { type ModelManagerOptions, resolveProviderModels } from "@lina-agent-runtime/catalog/model-manager";
import { resolveModelCacheProviderId } from "@lina-agent-runtime/catalog/provider-models/cache-provider-id";
import { simpleCompatModelManagerOptions } from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import type { FetchImpl } from "@lina-agent-runtime/catalog/types";
import { withTempDir } from "./helpers/ucatalog1";

const baseUrl = "https://gateway.example/v1";
const flash = "deepseek-ai/DeepSeek-V4-Flash";
const apiKey = "ak_test";
const flashEfforts = [Effort.High, Effort.XHigh];

/** An authoritative roster with per-key prices behind the credential-scoped cache namespace. */
function host(data: object[], key: string) {
	const calls: [string, string | null][] = [];
	const fetch: FetchImpl = async (input, init) => {
		calls.push([String(input), new Headers(init?.headers).get("authorization")]);
		return Response.json({ data });
	};
	const options: ModelManagerOptions<"openai-responses"> = {
		providerId: "muse-code",
		cacheProviderId: resolveModelCacheProviderId("muse-code", { apiKey: key, baseUrl }),
		staticModels: [],
		dynamicModelsAuthoritative: true,
		fetchDynamicModels: () =>
			fetchOpenAICompatibleModels({
				api: "openai-responses",
				provider: "muse-code",
				baseUrl,
				apiKey: key,
				fetch,
				mapModel: ({ pricing, reasoning }, defaults) => ({
					...defaults,
					cost: { ...defaults.cost, ...(pricing as object | undefined) },
					...(reasoning !== undefined && {
						reasoning: true,
						thinking: { mode: "effort", efforts: flashEfforts },
					}),
				}),
			}),
	};
	return { calls, options };
}

test("disables discovery without a key and returns null on an unauthorized key", async () => {
	expect(simpleCompatModelManagerOptions("groq").fetchDynamicModels).toBeUndefined();
	const fetch: FetchImpl = async () => new Response(null, { status: 401 });
	expect(await simpleCompatModelManagerOptions("groq", { apiKey, fetch }).fetchDynamicModels?.()).toBeNull();
});

test("switching credentials refreshes both model access and prices within the cache TTL", async () => {
	await withTempDir(async dir => {
		const cacheDbPath = path.join(dir, "catalog.db");
		const shared = { id: flash, type: "text", reasoning: { can_disable: true, supported_efforts: flashEfforts } };
		const team = host(
			[
				{ ...shared, pricing: { input: 0 } },
				{ id: "restricted", type: "text" },
			],
			"team",
		);
		const personal = host([{ ...shared, pricing: { input: 2 } }], "personal");
		const first = await resolveProviderModels({ ...team.options, cacheDbPath }, "online");
		expect(first.models.find(model => model.id === flash)?.cost.input).toBe(0);
		expect(first.models.map(model => model.id)).toContain("restricted");
		const options = { ...personal.options, cacheDbPath };
		const second = await resolveProviderModels(options, "online-if-uncached");
		expect(personal.calls).toEqual([[`${baseUrl}/models`, "Bearer personal"]]);
		expect(second.models.map(model => [model.id, model.cost.input])).toEqual([[flash, 2]]);
		const cached = await resolveProviderModels(options, "offline");
		expect(cached.models[0]?.thinking?.efforts).toEqual(flashEfforts);
	});
});
