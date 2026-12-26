import { afterEach, beforeEach, describe, expect, it, setSystemTime, vi } from "bun:test";
import * as path from "node:path";
import * as factoryDroid from "../src/compat/factory-droid";
import {
	type FactoryDroidModelPolicy,
	type FactoryDroidRegistryModel,
	resolveFactoryDroidRotation,
} from "../src/compat/factory-droid";
import {
	buildFactoryDroidModel,
	type FactoryDroidModelDiscoveryOptions,
	fetchFactoryDroidModels,
} from "../src/discovery/factory-droid";
import { resolveProviderModels } from "../src/model-manager";
import { getBundledModel, getFactoryDroidCreditRate } from "../src/models";
import { resolveModelCacheProviderId } from "../src/provider-models/cache-provider-id";
import { factoryDroidModelManagerOptions } from "../src/provider-models/special";
import type { FetchImpl } from "../src/types";
import { fixtureModel, withTempDir } from "./helpers/ucatalog1";

const zeroCost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };

const EU = ["vertex_anthropic", "bedrock_anthropic", "openai", "bedrock_openai"];
const US = [
	"baseten",
	"anthropic",
	"vertex_anthropic",
	"bedrock_anthropic",
	"openai",
	"bedrock_openai",
	"google",
	"xai",
];

type Entry = Partial<Omit<FactoryDroidModelPolicy, "entitlement" | "regionUpstreams">> & {
	entitlement?: Partial<FactoryDroidModelPolicy["entitlement"]>;
	/** Eligible upstreams that differ from the region's default. */
	regions?: Partial<FactoryDroidModelPolicy["regionUpstreams"]>;
	rotation: readonly string[];
};

function entry(id: string, { entitlement, regions, ...policy }: Entry): FactoryDroidRegistryModel {
	const limits = policy.limits ?? { contextWindow: 200_000, maxTokens: 64_000 };
	return {
		spec: fixtureModel(id, "factory-droid-agent", "factory-droid", {
			baseUrl: "https://api.factory.ai",
			input: ["text", "image"],
			...limits,
		}),
		policy: {
			wire: "openai-completions",
			regionUpstreams: { global: policy.rotation, us: US, eu: EU, ...regions },
			euLimits: {},
			policyAliases: [],
			defaultReasoningOff: false,
			image: false,
			...policy,
			limits,
			entitlement: { requiresExplicitOptIn: false, ...entitlement },
		},
	};
}

const claude = { wire: "anthropic-messages", routingFamily: "anthropic" } as const;
const claudeRotation = ["anthropic", "vertex_anthropic", "bedrock_anthropic", "azure_anthropic"];
const gpt = { wire: "openai-responses", routingFamily: "openai" } as const;
const core = { routingFamily: "factory" };
const image = { ...gpt, rotation: ["openai"], image: true };

/**
 * A roster that reaches every gate and routing branch of `discovery/factory-droid.ts`. The shipped
 * roster is data in `rules/providers/factory-droid.kdl` and need not contain each kind of entry.
 */
const REGISTRY: readonly FactoryDroidRegistryModel[] = [
	entry("claude-opus-5-5", { ...claude, rotation: claudeRotation }),
	entry("claude-opus-5-5-fast", {
		...claude,
		rotation: ["anthropic"],
		entitlement: { baseVariant: "claude-opus-5-5" },
	}),
	entry("claude-sonnet-5-5", {
		...claude,
		rotation: claudeRotation,
		entitlement: { featureFlag: "claude_sonnet_5_5" },
	}),
	entry("claude-fable-5", {
		...claude,
		rotation: ["anthropic", "vertex_anthropic", "bedrock_anthropic"],
		regions: { eu: ["vertex_anthropic"] },
		entitlement: { requiresExplicitOptIn: true },
	}),
	entry("claude-opus-5", {
		...claude,
		rotation: claudeRotation,
		regions: { eu: ["vertex_anthropic", "bedrock_anthropic"] },
	}),
	entry("claude-sonnet-5", { ...claude, rotation: claudeRotation }),
	entry("claude-sonnet-4-5-20250929", {
		...claude,
		rotation: ["anthropic", "vertex_anthropic", "bedrock_anthropic"],
		regions: { us: ["vertex_anthropic", "bedrock_anthropic"] },
	}),
	entry("gpt-6-astra-ultrafast", {
		...gpt,
		rotation: ["openai"],
		entitlement: { featureFlag: "gpt_6_astra_ultrafast", requiresExplicitOptIn: true, baseVariant: "gpt-6-astra" },
	}),
	entry("gpt-6.1-sol", { ...gpt, rotation: ["openai", "bedrock_openai", "databricks"] }),
	entry("gpt-6.1-sol-ultrafast", {
		...gpt,
		rotation: ["openai"],
		entitlement: { requiresExplicitOptIn: true, baseVariant: "gpt-6.1-sol" },
	}),
	entry("gpt-5.6-sol", {
		...gpt,
		rotation: ["openai", "bedrock_openai", "azure_openai"],
		creditRates: {
			input: 2,
			output: 5,
			effectiveRates: [
				{ effectiveFrom: Date.parse("2026-08-22T00:00:00Z"), input: 1.6 },
				{ effectiveFrom: Date.parse("2026-11-22T00:00:00Z"), input: 2 },
			],
		},
	}),
	entry("gpt-5.6-sol-fast", {
		...gpt,
		rotation: ["openai", "azure_openai"],
		policyAliases: ["gpt-5.6-fast"],
		entitlement: { baseVariant: "gpt-5.6-sol" },
	}),
	entry("gpt-5.4", { ...gpt, rotation: ["openai", "bedrock_openai", "azure_openai"], regions: { eu: ["openai"] } }),
	entry("gemini-3.8-flash", { wire: "google-generate", rotation: ["google"], regions: { eu: ["google"] } }),
	entry("gemini-3.1-pro-preview", { wire: "google-generate", rotation: ["google"] }),
	entry("grok-4.5", { wire: "openai-responses", rotation: ["xai"] }),
	entry("glm-5.3", {
		...core,
		rotation: ["fireworks", "baseten", "mistral", "databricks"],
		regions: { global: ["fireworks", "baseten", "databricks"], eu: ["mistral"] },
	}),
	entry("glm-5.2", {
		...core,
		rotation: ["baseten", "mistral"],
		regions: { global: ["baseten"], eu: ["mistral"] },
		limits: { contextWindow: 908_928, maxTokens: 131_072 },
		euLimits: { contextWindow: 200_000, maxTokens: 65_536 },
	}),
	entry("kimi-k3", { ...core, rotation: ["fireworks", "baseten", "databricks"] }),
	entry("muse-spark-1.3", { ...core, wire: "openai-responses", rotation: ["google"] }),
	entry("nemotron-3.5-super", { ...core, rotation: ["baseten"], entitlement: { featureFlag: "nemotron_3_5_super" } }),
	entry("beam-1.0", { ...core, rotation: ["baseten"], entitlement: { featureFlag: "beam_1_0" } }),
	entry("deepseek-v4-flash-0731", {
		...core,
		rotation: ["fireworks", "baseten"],
		entitlement: { deprecationFlag: "deprecate_deepseek_v4_flash_0731" },
	}),
	entry("gpt-image-2.6-sunburst", image),
	entry("gpt-image-2.6-flare", image),
];
const factoryDroidRegistry = () => REGISTRY;

beforeEach(() => {
	vi.spyOn(factoryDroid, "factoryDroidRegistry").mockReturnValue(REGISTRY);
});
afterEach(() => vi.restoreAllMocks());

const ALL_FLAGS_ON = Object.fromEntries(
	factoryDroidRegistry().flatMap(({ policy }) =>
		policy.entitlement.featureFlag ? [[policy.entitlement.featureFlag, true]] : [],
	),
);

/** A model of the fixture registry. */
function registryModel(id: string): FactoryDroidRegistryModel {
	const found = factoryDroidRegistry().find(model => model.spec.id === id);
	if (!found) throw new Error(`no registry model ${id}`);
	return found;
}

/** Subject ids chosen by registry predicate, so bumps keep the branches covered. */
function firstModel(predicate: (gates: FactoryDroidModelPolicy["entitlement"]) => boolean): string {
	const found = factoryDroidRegistry().find(model => predicate(model.policy.entitlement));
	if (!found) throw new Error("no registry model matches the predicate");
	return found.spec.id;
}
const PLAIN = firstModel(m => !m.featureFlag && !m.requiresExplicitOptIn && !m.deprecationFlag && !m.baseVariant);
const FLAGGED = firstModel(m => !!m.featureFlag && !m.requiresExplicitOptIn && !m.deprecationFlag && !m.baseVariant);
const OPT_IN = firstModel(m => !!m.requiresExplicitOptIn && !m.featureFlag);
const DEPRECATED = firstModel(m => !!m.deprecationFlag);
const DEPRECATION_FLAG = registryModel(DEPRECATED).policy.entitlement.deprecationFlag!;

interface FactoryEndpoints {
	flags?: Record<string, boolean>;
	modelPolicy?: Record<string, unknown>;
	/** Other managed settings (image generation) beside the model policy. */
	settings?: Record<string, unknown>;
	/** Managed-settings HTTP status; the flags endpoint always succeeds. */
	settingsStatus?: number;
	/** Raw managed-settings body, replacing the JSON one. */
	settingsBody?: string;
	routing?: Record<string, unknown>;
	responseHeaders?: Record<string, string>;
	onRequest?: (url: string, init: RequestInit | undefined) => void;
}

/** Fake of Factory's two discovery endpoints: feature flags (+ live routing) and managed settings. */
function factoryEndpoints(endpoints: FactoryEndpoints = {}): FetchImpl {
	return async (url, init) => {
		endpoints.onRequest?.(String(url), init);
		const body = String(url).includes("feature-flags")
			? {
					flags: endpoints.flags ?? ALL_FLAGS_ON,
					...(endpoints.routing ? { configs: { provider_routing: endpoints.routing } } : {}),
				}
			: {
					settings: {
						...(endpoints.modelPolicy ? { modelPolicy: endpoints.modelPolicy } : {}),
						...endpoints.settings,
					},
				};
		const status = String(url).includes("managed-settings") ? (endpoints.settingsStatus ?? 200) : 200;
		if (String(url).includes("managed-settings") && endpoints.settingsBody !== undefined) {
			return new Response(endpoints.settingsBody, { status, headers: endpoints.responseHeaders });
		}
		return Response.json(body, { status, headers: endpoints.responseHeaders });
	};
}

function discover(endpoints: FactoryEndpoints = {}, scope: FactoryDroidModelDiscoveryOptions = {}) {
	return fetchFactoryDroidModels({ apiKey: "token", ...scope, fetch: factoryEndpoints(endpoints) });
}

async function discoverIds(endpoints: FactoryEndpoints): Promise<string[]> {
	return (await discover(endpoints))?.map(model => model.id) ?? [];
}

function factoryToken(org: string, user: string, exp: number, jti: string): string {
	const payload = Buffer.from(JSON.stringify({ external_org_id: org, sub: user, exp, jti })).toString("base64url");
	return `header.${payload}.signature`;
}

/** A registry-shaped model for builder branches, independent of the live roster. */
function syntheticModel(policy: Partial<FactoryDroidModelPolicy>): FactoryDroidRegistryModel {
	return {
		spec: fixtureModel("test-model", "factory-droid-agent", "factory-droid", {
			baseUrl: "https://api.factory.ai",
			input: ["text", "image"],
			contextWindow: 100_000,
			maxTokens: 10_000,
		}),
		policy: {
			wire: "openai-completions",
			rotation: ["baseten"],
			regionUpstreams: { global: ["baseten"], us: ["baseten"], eu: [] },
			limits: { contextWindow: 100_000, maxTokens: 10_000 },
			euLimits: {},
			routingFamily: "factory",
			policyAliases: [],
			entitlement: { requiresExplicitOptIn: false },
			defaultReasoningOff: false,
			image: false,
			...policy,
		},
	};
}

describe("Factory Droid model builder", () => {
	it("omits thinking for models without a reviewed effort ladder", () => {
		const model = buildFactoryDroidModel(syntheticModel({}));
		expect(model.thinking).toBeUndefined();
		expect(model.reasoning).toBe(false);
	});

	it("prices from the referenced catalog entry and carries the base credit rate", () => {
		const ref = { provider: "anthropic", modelId: "claude-opus-5" } as const;
		const referenced = buildFactoryDroidModel(
			syntheticModel({ listPriceFrom: ref, creditRates: { input: 1.6, output: 5 } }),
		);
		expect(referenced.cost).toEqual(getBundledModel(ref.provider, ref.modelId).cost);
		expect(referenced.factoryDroidCredits).toBe(1.6);

		// Factory-only SKUs have no list price; a zero credit rate survives.
		const unreferenced = buildFactoryDroidModel(syntheticModel({ creditRates: { input: 0 } }));
		expect(unreferenced.cost).toEqual(zeroCost);
		expect(unreferenced.factoryDroidCredits).toBe(0);
		expect(buildFactoryDroidModel(syntheticModel({})).factoryDroidCredits).toBeUndefined();
		// A reference to a provider without bundled rows keeps the zero cost.
		const unknown = buildFactoryDroidModel(syntheticModel({ listPriceFrom: { provider: "nope", modelId: "x" } }));
		expect(unknown.cost).toEqual(zeroCost);
	});

	describe("dated credit rates", () => {
		const startsAt = Date.parse("2026-08-22T00:00:00Z");
		const endsAt = Date.parse("2026-11-22T00:00:00Z");
		const model = buildFactoryDroidModel(
			syntheticModel({
				creditRates: {
					input: 2,
					output: 5,
					effectiveRates: [
						{ effectiveFrom: startsAt, input: 1.6 },
						{ effectiveFrom: endsAt, input: 2 },
					],
				},
			}),
		);

		it("keeps the base rate on the model and applies the card due at each time", () => {
			expect(model.factoryDroidCredits).toBe(2);
			expect(getFactoryDroidCreditRate(model, startsAt - 1)).toEqual({ rate: 2, next: { rate: 1.6, at: startsAt } });
			expect(getFactoryDroidCreditRate(model, startsAt)).toEqual({ rate: 1.6, next: { rate: 2, at: endsAt } });
			expect(getFactoryDroidCreditRate(model, endsAt)).toEqual({ rate: 2 });
		});

		it("drops a discount cached while it was due once the next card takes over", async () => {
			const entry = factoryDroidRegistry().find(model => model.policy.creditRates?.effectiveRates);
			const rates = entry?.policy.creditRates;
			const [discounted, restored] = rates?.effectiveRates ?? [];
			if (!entry || !rates || !discounted || !restored) throw new Error("no registry model with dated credit rates");
			const id = entry.spec.id;
			await withTempDir(async dir => {
				const cacheDbPath = path.join(dir, "models.db");
				const up = factoryEndpoints();
				const down: FetchImpl = async () => new Response("down", { status: 503 });
				const resolve = (fetch: FetchImpl, mode: "online" | "offline") =>
					resolveProviderModels(
						{ ...factoryDroidModelManagerOptions({ apiKey: "token", fetch }), cacheDbPath },
						mode,
					);
				try {
					setSystemTime(new Date(discounted.effectiveFrom));
					const inside = (await resolve(up, "online")).models.find(model => model.id === id);
					expect(inside && getFactoryDroidCreditRate(inside)?.rate).toBe(discounted.input);

					setSystemTime(new Date(restored.effectiveFrom));
					for (const [fetch, mode] of [
						[down, "offline"],
						[down, "online"],
					] as const) {
						const cached = (await resolve(fetch, mode)).models.find(model => model.id === id);
						expect(cached && getFactoryDroidCreditRate(cached)?.rate).toBe(restored.input ?? rates.input);
					}
				} finally {
					setSystemTime();
				}
			});
		});
	});
});

describe("Factory Droid offline seed", () => {
	it("hides feature-gated and consent-gated models until live flags load", () => {
		const ids = (factoryDroidModelManagerOptions().staticModels ?? []).map(model => model.id);
		for (const gated of factoryDroidRegistry().filter(
			({ policy }) => policy.entitlement.featureFlag || policy.entitlement.requiresExplicitOptIn,
		)) {
			expect(ids).not.toContain(gated.spec.id);
		}
		expect(ids).toContain(PLAIN);
	});

	it("keeps offline EU models on the EU host with EU rotations", () => {
		const models = factoryDroidModelManagerOptions({ region: "eu" }).staticModels ?? [];
		expect(models.some(model => model.id === "kimi-k3")).toBe(false);
		const opus = models.find(model => model.id === "claude-opus-5");
		expect(opus?.baseUrl).toBe("https://api.eu.factory.ai/api/llm/a");
		expect(opus?.factoryDroidApiProviders).toEqual(["vertex_anthropic", "bedrock_anthropic"]);
	});
});

describe("Factory Droid discovery gates", () => {
	const allowAll = { allowAllFactoryModels: true };
	const restrict = { allowAllFactoryModels: false };
	const gates: [string, FactoryEndpoints, string[], string[]][] = [
		[
			"requires a feature flag even when allowlisted",
			{ flags: {}, modelPolicy: { ...restrict, allowedModelIds: [FLAGGED] } },
			[],
			[FLAGGED],
		],
		["hides denied models without an allowlist", { modelPolicy: restrict }, [], [PLAIN, FLAGGED]],
		[
			"keeps a populated allowlist restrictive",
			{ modelPolicy: { ...allowAll, allowedModelIds: [FLAGGED] } },
			[FLAGGED],
			[PLAIN],
		],
		["requires policy for opt-in models", {}, [PLAIN], [OPT_IN]],
		[
			"honors policy requiring consent",
			{ modelPolicy: { ...allowAll, requireExplicitOptInModelIds: [OPT_IN] } },
			[PLAIN],
			[OPT_IN],
		],
		["shows consented and not-yet-deprecated models", { modelPolicy: allowAll }, [OPT_IN, DEPRECATED], []],
		[
			"hides a deprecated model once flagged",
			{ flags: { ...ALL_FLAGS_ON, [DEPRECATION_FLAG]: true }, modelPolicy: allowAll },
			[PLAIN],
			[DEPRECATED],
		],
	];
	it.each(gates)("%s", async (_, endpoints, show, hide) => {
		const ids = await discoverIds(endpoints);
		for (const id of show) expect(ids).toContain(id);
		for (const id of hide) expect(ids).not.toContain(id);
	});

	it("withdraws fast tiers only when the org explicitly disallows them", async () => {
		const fastIds = factoryDroidRegistry()
			.filter(({ policy }) => policy.entitlement.baseVariant !== undefined)
			.map(({ spec }) => spec.id);
		expect(fastIds.length).toBeGreaterThan(0);
		// Allow-all is the CLI's default kind, and older servers omit the field entirely.
		const allowed = await discoverIds({ modelPolicy: { allowAllFactoryModels: true, isFastModelsAllowed: true } });
		const silent = await discoverIds({ modelPolicy: { allowAllFactoryModels: true } });
		for (const id of fastIds) {
			expect(allowed).toContain(id);
			expect(silent).toContain(id);
		}
		// Only an explicit false hides them, and it hides nothing else.
		const denied = await discoverIds({ modelPolicy: { allowAllFactoryModels: true, isFastModelsAllowed: false } });
		expect(denied).toEqual(allowed.filter(id => !fastIds.includes(id)));
	});

	describe("image generation models", () => {
		const imageIds = factoryDroidRegistry()
			.filter(({ policy }) => policy.image)
			.map(({ spec }) => spec.id);
		const [firstImage, ...otherImages] = imageIds;

		const imageCases: [string, FactoryEndpoints, string[]][] = [
			["populated allowlist", { settings: { imageGenerationAllowedModelIds: [firstImage] } }, [firstImage]],
			["empty allowlist", { settings: { imageGenerationAllowedModelIds: [] } }, []],
			["model policy block", { modelPolicy: { ...allowAll, blockedModelIds: [firstImage] } }, otherImages],
			["managed settings failure", { settingsStatus: 500 }, []],
			["malformed managed settings", { settingsBody: "{not json" }, []],
		];
		it.each(imageCases)("scopes image availability for %s without hiding chat", async (_, endpoints, expected) => {
			const ids = await discoverIds(endpoints);
			expect(ids.filter(id => imageIds.includes(id))).toEqual(expected);
			expect(ids).toContain(PLAIN);
		});

		it("hides images in the offline seed until managed settings have been read", () => {
			const offline = factoryDroidModelManagerOptions().staticModels ?? [];
			expect(offline.filter(model => imageIds.includes(model.id))).toEqual([]);
		});
	});

	it.each([
		{ label: "without a credential", apiKey: undefined },
		{ label: "when the flags fetch fails", apiKey: "token" },
	])("returns null $label so the offline snapshot stays", async ({ apiKey }) => {
		let calls = 0;
		const fetchImpl: FetchImpl = async () => {
			calls++;
			throw new Error("network down");
		};
		expect(await fetchFactoryDroidModels({ apiKey, fetch: fetchImpl })).toBeNull();
		// A missing credential never reaches the network.
		expect(calls > 0).toBe(apiKey !== undefined);
	});

	it("applies live provider_routing and leaves unmentioned models on registry routes", async () => {
		const models = await discover({
			routing: {
				version: 1,
				models: {
					"kimi-k3": ["baseten", "fireworks"],
					"gpt-6.1-sol": ["bedrock_openai", "databricks", "openai"],
				},
			},
		});
		for (const [id, upstreams, source] of [
			["kimi-k3", ["baseten", "fireworks"], "configured_order"],
			["gpt-6.1-sol", ["bedrock_openai", "databricks", "openai"], "configured_order"],
			["glm-5.2", ["baseten"], undefined],
		] as const) {
			const model = models?.find(model => model.id === id);
			expect(model?.factoryDroidApiProviders).toEqual([...upstreams]);
			expect(model?.factoryDroidRoutingSource).toBe(source);
		}
	});

	it("gates Ultra Fast on high-cost opt-in even when features are enabled", async () => {
		const ultraFast = ["gpt-6-astra-ultrafast", "gpt-6.1-sol-ultrafast"];
		const blocked = await discoverIds({ modelPolicy: { ...allowAll, requireExplicitOptInModelIds: ultraFast } });
		const consented = await discoverIds({ modelPolicy: allowAll });
		for (const id of ultraFast) expect(blocked).not.toContain(id);
		expect(consented).toEqual(expect.arrayContaining(ultraFast));
	});

	const fallbackCases: [string, string, FactoryEndpoints, FactoryDroidModelDiscoveryOptions, string][] = [
		[
			"unavailable default",
			"muse-spark-1.3",
			{ routing: { defaults: { factory: ["baseten"] }, models: { "beam-1.0": ["fireworks"] } } },
			{},
			"beam-1.0",
		],
		[
			"empty default",
			"kimi-k3",
			{ routing: { defaults: { factory: [] }, models: { "glm-5.3": [] } } },
			{},
			"glm-5.3",
		],
		[
			"wrong region",
			"claude-sonnet-5",
			{ routing: { defaults: { anthropic: ["anthropic"] } } },
			{ region: "eu" },
			"",
		],
	];
	it.each(fallbackCases)(
		"falls back to the registry on %s but honors a model-specific disable",
		async (_, id, endpoints, scope, hiddenId) => {
			const models = await discover({ modelPolicy: allowAll, ...endpoints }, scope);
			const model = models?.find(model => model.id === id);
			expect(model?.factoryDroidApiProviders).toEqual([
				...resolveFactoryDroidRotation(registryModel(id).policy, scope.region ?? "global"),
			]);
			expect(model?.factoryDroidRoutingSource).toBeUndefined();
			if (hiddenId) expect(models?.find(model => model.id === hiddenId)).toBeUndefined();
			if (id === "muse-spark-1.3")
				expect(models?.find(model => model.id === "nemotron-3.5-super")).toMatchObject({
					factoryDroidApiProviders: ["baseten"],
					factoryDroidRoutingSource: "configured_order",
				});
		},
	);

	it("keeps global overrides restrictive without removing the EU Mistral route", async () => {
		const endpoints = {
			flags: {},
			routing: { models: { "glm-5.3": ["mistral", "baseten"], "glm-5.2": ["mistral"] } },
			modelPolicy: { allowAllFactoryModels: true },
		};
		const global = await discover(endpoints);
		const eu = await discover(endpoints, { region: "eu" });
		expect(global?.find(model => model.id === "glm-5.3")?.factoryDroidApiProviders).toEqual(["baseten"]);
		expect(global?.find(model => model.id === "glm-5.2")).toBeUndefined();
		expect(eu?.find(model => model.id === "glm-5.3")?.factoryDroidApiProviders).toEqual(["mistral"]);
		expect(eu?.find(model => model.id === "glm-5.2")?.factoryDroidApiProviders).toEqual(["mistral"]);
		expect(
			factoryDroidModelManagerOptions().staticModels?.find(model => model.id === "glm-5.2")
				?.factoryDroidApiProviders,
		).toEqual(["baseten"]);
	});
});

describe("Factory Droid model cache scope", () => {
	it("keeps refreshed WorkOS tokens in one account cache without crossing org, user or residency", () => {
		const original = factoryToken("org-A", "user-A", 1_000, "first");
		const refreshed = factoryToken("org-A", "user-A", 2_000, "second");
		const account = resolveModelCacheProviderId("factory-droid", { apiKey: original, region: "global" });
		expect(resolveModelCacheProviderId("factory-droid", { apiKey: refreshed, region: "global" })).toBe(account);
		for (const config of [
			{ apiKey: factoryToken("org-B", "user-A", 1_000, "first") },
			{ apiKey: factoryToken("org-A", "user-B", 1_000, "first") },
			{ apiKey: refreshed, region: "eu" },
			{ apiKey: refreshed, inferenceRegion: "us" },
			{ apiKey: refreshed, orgId: "canonical-other" },
		] as const)
			expect(resolveModelCacheProviderId("factory-droid", config)).not.toBe(account);
		expect(account).not.toContain(original);
		expect(account).not.toContain("org-A");
		expect(factoryDroidModelManagerOptions({ apiKey: refreshed }).cacheProviderId).toBe(account);
		const opaque = resolveModelCacheProviderId("factory-droid", { apiKey: "secret-A" });
		expect(opaque).not.toBe(resolveModelCacheProviderId("factory-droid", { apiKey: "secret-B" }));
		expect(opaque).not.toContain("secret-A");
	});

	it("restores the account's authoritative roster after WorkOS refresh", async () => {
		await withTempDir(async dir => {
			const cacheDbPath = path.join(dir, "models.db");
			const original = factoryToken("org-A", "user-A", 1_000, "first");
			const refreshed = factoryToken("org-A", "user-A", 2_000, "second");
			await resolveProviderModels(
				{
					...factoryDroidModelManagerOptions({ apiKey: original }),
					cacheDbPath,
					fetchDynamicModels: async () => [buildFactoryDroidModel(registryModel("glm-5.3"))],
				},
				"online",
			);
			const restored = await resolveProviderModels(
				{ ...factoryDroidModelManagerOptions({ apiKey: refreshed }), cacheDbPath },
				"offline",
			);
			expect(restored.source).toBe("cache");
			expect(restored.models.map(model => model.id)).toEqual(["glm-5.3"]);
		});
	});
});

describe("Factory Droid EU region", () => {
	it.each(["eu", "global"] as const)("uses %s discovery hosts, rotations and limits", async region => {
		const urls: string[] = [];
		const endpoints = { modelPolicy: { allowAllFactoryModels: true }, onRequest: (url: string) => urls.push(url) };
		const models = await discover(endpoints, region === "eu" ? { region } : {});
		const host = region === "eu" ? "https://api.eu.factory.ai" : "https://api.factory.ai";
		const model = (id: string) => models?.find(model => model.id === id);
		expect(urls).toEqual([`${host}/api/feature-flags`, `${host}/api/organization/managed-settings`]);
		expect(model("claude-opus-5")).toMatchObject({
			baseUrl: `${host}/api/llm/a`,
			factoryDroidApiProviders: [...resolveFactoryDroidRotation(registryModel("claude-opus-5").policy, region)],
		});
		const glm = registryModel("glm-5.2").policy;
		expect(model("glm-5.2")).toMatchObject(region === "eu" ? glm.euLimits : glm.limits);
		if (region === "eu") {
			for (const id of ["kimi-k3", "gemini-3.1-pro-preview", "grok-4.5"]) expect(model(id)).toBeUndefined();
			expect(model("claude-fable-5")?.factoryDroidApiProviders).toEqual(["vertex_anthropic"]);
			expect(model("gemini-3.8-flash")?.factoryDroidApiProviders).toEqual(["google"]);
			expect(model("gpt-5.4")).toMatchObject({
				baseUrl: `${host}/api/llm/o/v1`,
				factoryDroidApiProviders: ["openai"],
			});
			expect(model("glm-5.2")?.factoryDroidApiProviders).toEqual(["mistral"]);
			expect(model("glm-5.2")?.contextWindow).toBeLessThan(glm.limits.contextWindow!);
		} else {
			expect(model("kimi-k3")?.factoryDroidApiProviders).toContain("fireworks");
		}
	});

	it("intersects live provider_routing with the EU rotation instead of resurrecting global upstreams", async () => {
		const models = await discover(
			{
				routing: {
					version: 1,
					models: {
						// No eligible upstream survives: hide rather than widen the live restriction.
						"claude-opus-5": ["anthropic"],
						// Mixed entry narrows to the EU-serving subset.
						"claude-sonnet-4-5-20250929": ["anthropic", "bedrock_anthropic"],
					},
				},
			},
			{ region: "eu" },
		);
		expect(models!.find(model => model.id === "claude-opus-5")).toBeUndefined();
		expect(models!.find(model => model.id === "claude-sonnet-4-5-20250929")?.factoryDroidApiProviders).toEqual([
			"bedrock_anthropic",
		]);
	});
});

describe("Factory Droid organization inference policy", () => {
	const allowAll = { allowAllFactoryModels: true };

	it("keeps global hosts for US inference and does not infer policy from an EU network edge", async () => {
		const endpoints: FactoryEndpoints = {
			modelPolicy: allowAll,
			responseHeaders: { "x-vercel-id": "cdg1::iad1::request" },
			onRequest: (url, init) => {
				expect(new URL(url).host).toBe("api.factory.ai");
				expect(new Headers(init?.headers).get("x-factory-org-id")).toBe("selected-org");
			},
		};
		const models = await discover(endpoints, { region: "global", inferenceRegion: "us", orgId: "selected-org" });
		const sonnet = models?.find(model => model.id === "claude-sonnet-4-5-20250929");
		expect(sonnet?.baseUrl).toBe("https://api.factory.ai/api/llm/a");
		expect(sonnet?.factoryDroidApiProviders).toContain("vertex_anthropic");
		expect(sonnet?.factoryDroidApiProviders).not.toContain("anthropic");
		expect(sonnet?.factoryDroidApiProviders).not.toContain("azure_anthropic");
		const global = await discover(endpoints, { orgId: "selected-org" });
		expect(global?.find(model => model.id === "kimi-k3")).toBeDefined();
	});

	it("normalizes policy aliases for blocks and allowlists without inheriting baseVariant policy", async () => {
		const blocked = await discover({ modelPolicy: { blockedModelIds: ["gpt-5.6-fast"] } });
		expect(blocked?.find(model => model.id === "gpt-5.6-sol-fast")).toBeUndefined();
		const allowed = await discover({ modelPolicy: { allowedModelIds: ["gpt-5.6-fast"] } });
		expect(allowed?.map(model => model.id)).toEqual(["gpt-5.6-sol-fast"]);
		const baseBlocked = await discover({ modelPolicy: { blockedModelIds: ["gpt-5.6-sol"] } });
		expect(baseBlocked?.find(model => model.id === "gpt-5.6-sol-fast")).toBeDefined();
	});

	it("intersects family defaults and model blocks with registry providers, including no-provider results", async () => {
		const models = await discover({
			modelPolicy: allowAll,
			routing: {
				defaults: { anthropic: ["unknown", "bedrock_anthropic", "anthropic"] },
				models: { "gpt-5.4": ["openai"], "kimi-k3": [] },
				blockedProviders: { "gpt-5.4": ["openai"], "claude-sonnet-4-5-20250929": ["anthropic"] },
			},
		});
		expect(models?.find(model => model.id === "gpt-5.4")).toBeUndefined();
		expect(models?.find(model => model.id === "kimi-k3")).toBeUndefined();
		expect(models?.find(model => model.id === "claude-sonnet-4-5-20250929")?.factoryDroidApiProviders).toEqual([
			"bedrock_anthropic",
		]);
	});
});
