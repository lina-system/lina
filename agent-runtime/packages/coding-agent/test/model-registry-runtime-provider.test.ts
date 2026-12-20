import { afterEach, beforeEach, describe, expect, setSystemTime, test, vi } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import {
	type Api,
	type AssistantMessageEventStream,
	clearCustomApis,
	Effort,
	type FetchImpl,
	getCustomApi,
	type Model,
} from "@lina-agent-runtime/ai";
import { getOAuthProviders, unregisterOAuthProviders } from "@lina-agent-runtime/ai/oauth";
import {
	ModelRegistry,
	type ModelRegistryMirrorBatch,
	type ProviderConfigInput,
} from "@lina-agent-runtime/coding-agent/config/model-registry";
import { resolveCliModel } from "@lina-agent-runtime/coding-agent/config/model-resolver";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { AuthStorage } from "@lina-agent-runtime/coding-agent/session/auth-storage";
import { cfgExtendedContext } from "@lina-agent-runtime/coding-agent/session/context-settings";
import { logger, removeSyncWithRetries, Snowflake } from "@lina-agent-runtime/utils";

type ModelSpec = NonNullable<ProviderConfigInput["models"]>[number];
type ModifyModels = NonNullable<NonNullable<ProviderConfigInput["oauth"]>["modifyModels"]>;

describe("ModelRegistry runtime provider registration", () => {
	let tempDir: string;
	let modelsJsonPath: string;
	let authStorage: AuthStorage;
	let registry: ModelRegistry;
	let fetchRequests: string[];

	// Reject every request so refresh("online") drives the full online discovery path with instant,
	// swallowed failures, leaving the bundled catalog plus runtime overlays.
	const offlineFetch: FetchImpl = input => {
		fetchRequests.push(String(input));
		return Promise.reject(new Error("network disabled in model-registry runtime test"));
	};

	beforeEach(async () => {
		fetchRequests = [];
		tempDir = path.join(os.tmpdir(), `pi-test-model-registry-runtime-${Snowflake.next()}`);
		fs.mkdirSync(tempDir, { recursive: true });
		modelsJsonPath = path.join(tempDir, "models.json");
		authStorage = await AuthStorage.create(":memory:");
		registry = new ModelRegistry(authStorage, modelsJsonPath, { fetch: offlineFetch });
	});

	afterEach(() => {
		vi.useRealTimers();
		vi.restoreAllMocks();
		clearCustomApis();
		for (const sourceId of ["ext://atomic", "ext://runtime", "ext://oauth"]) unregisterOAuthProviders(sourceId);
		authStorage.close();
		if (tempDir && fs.existsSync(tempDir)) removeSyncWithRetries(tempDir);
	});

	const baseModel: ModelSpec = {
		id: "runtime-model",
		name: "Runtime Model",
		reasoning: false,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 128000,
		maxTokens: 8192,
	};
	const runtimeUrl = "https://runtime.example.com/v1";
	const streamSimple: NonNullable<ProviderConfigInput["streamSimple"]> = () =>
		({}) as unknown as AssistantMessageEventStream;

	const spec = (id: string, extra: Partial<ModelSpec> = {}): ModelSpec => ({ ...baseModel, id, ...extra });
	const runtime = (config: ProviderConfigInput = {}): ProviderConfigInput => ({
		baseUrl: runtimeUrl,
		apiKey: "RUNTIME_KEY",
		api: "openai-completions",
		...config,
	});
	const register = (provider: string, config: ProviderConfigInput, source = "ext://runtime", target = registry) =>
		target.registerProvider(provider, config, source);
	const freshCreds = () => ({ access: "access-token", refresh: "refresh-token", expires: Date.now() + 60_000 });
	const login = (provider: string) => authStorage.credentials.set(provider, { type: "oauth", ...freshCreds() });
	const oauthConfig = (
		provider: string,
		modifyModels?: ModifyModels,
		extra: ProviderConfigInput = {},
	): ProviderConfigInput => ({
		api: `custom-${provider}-api`,
		baseUrl: "https://example.invalid/",
		streamSimple,
		models: [baseModel],
		oauth: {
			name: `${provider} OAuth`,
			login: async () => freshCreds(),
			refreshToken: async credentials => credentials,
			getApiKey: credentials => credentials.access,
			modifyModels,
		},
		...extra,
	});
	/** Log in, then register an OAuth provider whose catalog hook is `modifyModels`. */
	async function project(provider: string, modifyModels: ModifyModels, extra?: ProviderConfigInput): Promise<void> {
		await login(provider);
		register(provider, oauthConfig(provider, modifyModels, extra), "ext://oauth");
	}
	const withConfig = (providers: Record<string, unknown>, fetch = offlineFetch) => {
		fs.writeFileSync(modelsJsonPath, JSON.stringify({ providers }));
		return new ModelRegistry(authStorage, modelsJsonPath, { fetch });
	};
	const getProviderModels = (target: ModelRegistry, provider: string) =>
		target.getAll().filter(model => model.provider === provider);
	const ids = (provider: string) => getProviderModels(registry, provider).map(model => model.id);
	const firstAnthropic = () => {
		const model = registry.getAll().find(candidate => candidate.provider === "anthropic");
		if (!model) throw new Error("Expected bundled anthropic model");
		return model;
	};

	async function expectHeader(provider: string, header: string, value: string | undefined, target = registry) {
		for (const model of getProviderModels(target, provider)) {
			expect((await target.resolveModelHeaders(model))?.[header]).toBe(value);
		}
	}

	/** Runs `check` before and after a full offline refresh and a provider-scoped offline refresh. */
	async function acrossRefresh(provider: string, check: () => unknown, target = registry): Promise<void> {
		await check();
		await target.refresh("offline");
		await check();
		await target.refreshProvider(provider, "offline");
		await check();
	}

	const expectTransport = (provider: string, id: string, baseUrl: string, header: string, value?: string) =>
		acrossRefresh(provider, async () => {
			const model = registry.find(provider, id);
			expect(model?.baseUrl).toBe(baseUrl);
			expect(model && (await registry.resolveModelHeaders(model))?.[header]).toBe(value);
		});

	async function drainMicrotasksUntil(predicate: () => boolean, errorMessage: string): Promise<void> {
		for (let i = 0; i < 1000; i++) {
			if (predicate()) return;
			await Promise.resolve();
		}
		throw new Error(errorMessage);
	}

	test("does not discover ClinePass without credentials", async () => {
		vi.spyOn(authStorage.keys, "peek").mockResolvedValue(undefined);
		await registry.refresh("online");
		expect(fetchRequests).not.toContain("https://api.cline.bot/api/v1/ai/cline/recommended-models");
		expect(registry.find("cline-pass", "kimi-k3")).toBeDefined();
	});

	test("validates provider config before mutating custom API state", () => {
		const anthropicCount = getProviderModels(registry, "anthropic").length;
		const invalid: ProviderConfigInput = {
			api: "custom-atomic-api",
			apiKey: "RUNTIME_KEY",
			streamSimple,
			models: [spec("broken")],
		};
		expect(() => register("atomic-provider", invalid, "ext://atomic")).toThrow(
			'Provider atomic-provider: "baseUrl" is required when defining custom models.',
		);
		expect(getCustomApi("custom-atomic-api")).toBeUndefined();
		expect(getProviderModels(registry, "anthropic")).toHaveLength(anthropicCount);
	});

	test("runtime models, their fields, API keys and custom APIs survive offline and online refresh", async () => {
		process.env.TEST_RUNTIME_KEY = "test-value";
		const gatewayUrl = "https://gateway.example.com/v1";
		const shape = { variant: "11on16-bw", frameSize: 1932 };
		const isImage = (model: Model<Api>) => model.provider === "my-gateway" && model.id === "gpt-image-2";
		register(
			"my-gateway",
			runtime({
				baseUrl: gatewayUrl,
				models: [
					spec("gpt-image-2", { api: "openai-images", kind: "image" }),
					spec("gemini-3.5-flash", { snapcompactShape: shape }),
				],
			}),
		);
		register(
			"custom-provider",
			runtime({ apiKey: "TEST_RUNTIME_KEY", api: "custom-runtime-api", streamSimple, models: [baseModel] }),
			"ext://b",
		);
		const check = () => {
			expect(registry.getAvailable("image").some(isImage)).toBe(true);
			expect(registry.getAll().some(isImage)).toBe(false);
			expect(registry.find("my-gateway", "gemini-3.5-flash")).toMatchObject({
				snapcompactShape: shape,
				baseUrl: gatewayUrl,
				api: "openai-completions",
			});
			expect(registry.find("custom-provider", "runtime-model")?.api).toBe("custom-runtime-api");
			expect(registry.authStorage.keys.source("custom-provider")).toBeDefined();
			expect(getCustomApi("custom-runtime-api")).toBeDefined();
		};
		try {
			check();
			await registry.refresh("offline");
			check();
			await registry.refresh("online");
			check();
		} finally {
			delete process.env.TEST_RUNTIME_KEY;
		}
	});

	test("fetchDynamicModels drops a row whose api cannot serve its kind", async () => {
		register(
			"my-gateway",
			runtime({
				fetchDynamicModels: async () => [
					spec("mismatched", { api: "openai-images", kind: "chat" }),
					spec("gpt-image-2", { api: "openai-images" }),
				],
			}),
		);
		await registry.refreshRuntimeProviders("online");
		expect(registry.find("my-gateway", "mismatched")).toBeUndefined();
		expect(registry.find("my-gateway", "gpt-image-2")).toMatchObject({ kind: "image" });
	});

	test("an automatic refresh serves the cached extension catalog even past the TTL; only an explicit online refresh refetches", async () => {
		const served = ["old-model"];
		register("ttl-gateway", runtime({ fetchDynamicModels: async () => served.map(id => spec(id)) }));
		const startedAt = Date.now();
		try {
			setSystemTime(new Date(startedAt));
			await registry.refreshRuntimeProviders("online");
			served.push("new-model");
			await registry.refreshRuntimeProviders();
			expect(registry.find("ttl-gateway", "new-model")).toBeUndefined();

			setSystemTime(new Date(startedAt + 3 * 60 * 60 * 1000));
			await registry.refreshRuntimeProviders();
			expect(registry.find("ttl-gateway", "new-model")).toBeUndefined();
			await registry.refreshRuntimeProviders("online");
			expect(registry.find("ttl-gateway", "new-model")).toBeDefined();
		} finally {
			setSystemTime();
		}
	});

	test("runtime reroutes and saved transport overrides rebuild OpenAI's inferred computer capability", async () => {
		const proxyBaseUrl = "https://runtime-proxy.example.com/v1";
		const computerUse = () => registry.find("openai", "gpt-5.4")?.supportsComputerUse;
		expect(computerUse()).toBe(true);
		register("openai", { baseUrl: proxyBaseUrl });
		await acrossRefresh("openai", () => expect(computerUse()).toBe(false));
		registry.clearSourceRegistrations("ext://runtime");
		expect(computerUse()).toBe(true);

		// config.models re-registration after a saved transport override keeps the proxy URL.
		register("openai", { baseUrl: proxyBaseUrl });
		register(
			"openai",
			runtime({ baseUrl: "https://api.openai.com/v1", api: "openai-responses", models: [spec("gpt-5.4")] }),
		);
		expect(registry.find("openai", "gpt-5.4")).toMatchObject({ baseUrl: proxyBaseUrl, supportsComputerUse: false });
		expect(registry.find("openai", "gpt-5.4")?.supportsComputerUseConfig).toBeUndefined();
	});

	test("fixed runtime models use provider transport across refresh until an ordinary registration restores per-model URLs", async () => {
		const gatewayUrl = "https://gateway.example.com/v1";
		const modelUrl = "https://model.example/v1";
		register("runtime-gateway", runtime({ baseUrl: gatewayUrl, transport: "pi-native", models: [baseModel] }));
		expect(registry.find("runtime-gateway", baseModel.id)).toMatchObject({
			baseUrl: gatewayUrl,
			transport: "pi-native",
		});
		await registry.refresh("offline");
		expect(registry.find("runtime-gateway", baseModel.id)?.transport).toBe("pi-native");

		register("runtime-gateway", runtime({ models: [baseModel, spec("special", { baseUrl: modelUrl })] }));
		expect(registry.find("runtime-gateway", baseModel.id)?.baseUrl).toBe(runtimeUrl);
		expect(registry.find("runtime-gateway", "special")?.baseUrl).toBe(modelUrl);
		expect(registry.find("runtime-gateway", "special")?.transport).toBeUndefined();
	});

	test("fixed gateway re-registration keeps the URL, bearer and roster from the same registration", async () => {
		const provider = "runtime-gateway";
		const requests: Array<[string, string | null]> = [];
		const fetch: FetchImpl = async (input, init) => {
			const request = new Request(input instanceof Request ? input.url : String(input), init);
			requests.push([request.url, request.headers.get("Authorization")]);
			return Response.json({ models: [{ ...spec("account-only"), provider, api: "openai-completions" }] });
		};
		const registerGateway = (target: ModelRegistry, baseUrl: string, apiKey: string) =>
			register(
				provider,
				runtime({ baseUrl, apiKey, transport: "pi-native", models: [baseModel] }),
				undefined,
				target,
			);
		const secondUrl = "https://second-gateway.example";

		const first = new ModelRegistry(authStorage, modelsJsonPath, { fetch });
		registerGateway(first, "https://first-gateway.example", "first-key");
		registerGateway(first, secondUrl, "second-key");
		const fixed = first.find(provider, baseModel.id);
		if (!fixed) throw new Error("Expected fixed gateway model");
		expect(fixed.baseUrl).toBe(secondUrl);
		expect(await first.getApiKey(fixed)).toBe("second-key");
		await first.refreshProvider(provider, "online");
		expect(requests).toEqual([[`${secondUrl}/v1/pi/models`, "Bearer second-key"]]);
		expect(first.find(provider, "account-only")).toBeDefined();

		const reopened = new ModelRegistry(authStorage, modelsJsonPath, { fetch });
		registerGateway(reopened, secondUrl, "second-key");
		await reopened.refreshProvider(provider, "offline");
		expect(reopened.find(provider, "account-only")).toBeDefined();
		registerGateway(reopened, secondUrl, "another-key");
		await reopened.refreshProvider(provider, "offline");
		expect(reopened.find(provider, "account-only")).toBeUndefined();
		expect(requests).toHaveLength(1);
	});

	test.each<[string, ProviderConfigInput, string, string]>([
		[
			"headers",
			{ headers: { "X-Runtime-Provider-Header": "runtime-header" } },
			"X-Runtime-Provider-Header",
			"runtime-header",
		],
		["authHeader", { apiKey: "RUNTIME_AUTH_KEY", authHeader: true }, "Authorization", "Bearer RUNTIME_AUTH_KEY"],
	])("%s-only overrides apply to existing provider models across refresh", async (_, config, header, value) => {
		expect(getProviderModels(registry, "anthropic").length).toBeGreaterThan(1);
		register("anthropic", config);
		await acrossRefresh("anthropic", () => expectHeader("anthropic", header, value));
		registry.clearSourceRegistrations("ext://runtime");
		await expectHeader("anthropic", header, undefined);
	});

	test("registerProvider keeps runtime header objects live for request-time reads", async () => {
		const providerHeaders: Record<string, string> = { "X-Request-ID": "request-1" };
		const modelHeaders: Record<string, string> = { "X-Message-ID": "message-1" };
		register(
			"runtime-provider",
			runtime({ headers: providerHeaders, models: [{ ...baseModel, headers: modelHeaders }] }),
		);
		Object.assign(providerHeaders, { "X-Request-ID": "request-2", "X-Turn-ID": "turn-2" });
		Object.assign(modelHeaders, { "X-Message-ID": "message-2", "X-Model-Turn-ID": "model-turn-2" });

		const model = registry.find("runtime-provider", "runtime-model");
		if (!model) throw new Error("Expected runtime model");
		expect(await registry.resolveModelHeaders(model)).toEqual({ ...providerHeaders, ...modelHeaders });
	});

	test("registerProvider applies remoteCompaction-only overrides to existing provider models across refresh", async () => {
		const endpoint = "https://runtime.example.com/v1/compact";
		expect(getProviderModels(registry, "anthropic").length).toBeGreaterThan(1);
		register("anthropic", { remoteCompaction: { enabled: false, endpoint } });
		await acrossRefresh("anthropic", () => {
			for (const model of getProviderModels(registry, "anthropic")) {
				expect(model.remoteCompaction).toMatchObject({ enabled: false, endpoint });
			}
		});
		registry.clearSourceRegistrations("ext://runtime");
		for (const model of getProviderModels(registry, "anthropic")) {
			expect(model.remoteCompaction?.endpoint).not.toBe(endpoint);
		}
	});

	test("refreshRuntimeProviders preserves model-level remoteCompaction over provider defaults", async () => {
		const modelEndpoint = "https://runtime.example.com/v1/responses/model-compact";
		register(
			"dynamic-compact-provider",
			runtime({
				api: "openai-responses",
				remoteCompaction: {
					enabled: true,
					api: "openai-responses",
					endpoint: "https://runtime.example.com/v1/responses/provider-compact",
					model: "provider-compact",
				},
				fetchDynamicModels: async () => [
					spec("dynamic-compact-model", { remoteCompaction: { endpoint: modelEndpoint, model: "model-compact" } }),
				],
			}),
		);
		await registry.refreshRuntimeProviders("online");
		expect(registry.find("dynamic-compact-provider", "dynamic-compact-model")?.remoteCompaction).toEqual({
			enabled: true,
			api: "openai-responses",
			endpoint: modelEndpoint,
			model: "model-compact",
		});
	});

	test("re-discovering one provider resends mirrors no catalog and keeps them in step", async () => {
		for (const provider of ["first-runtime-provider", "second-runtime-provider"]) {
			register(provider, runtime({ models: [], fetchDynamicModels: async () => [spec(`${provider}-model`)] }));
		}
		await registry.refreshRuntimeProviders("online");
		const runtimeIds = (catalog: ModelRegistry) =>
			catalog
				.getAll()
				.filter(model => model.provider.endsWith("-runtime-provider"))
				.map(model => model.id);
		const mirror = new ModelRegistry(authStorage, modelsJsonPath, { owner: registry });
		const batches: ModelRegistryMirrorBatch[] = [];
		const { snapshot, unsubscribe } = registry.subscribeMirror(batch => {
			batches.push(batch);
			mirror.applyMirrorBatch(batch);
		});
		mirror.applyMirrorBatch(snapshot);
		expect(runtimeIds(mirror)).toEqual(["first-runtime-provider-model", "second-runtime-provider-model"]);

		// The pass queues its mirror flush before it settles.
		await registry.refreshDiscoverableProviders(["first-runtime-provider"], "online");
		unsubscribe();

		// It re-landed the first provider unchanged: the mirror already holds every row.
		expect(batches.some(batch => batch.discovery?.catalog !== undefined)).toBe(false);
		expect(batches.some(batch => batch.discovery?.reorder !== undefined)).toBe(true);
		expect(runtimeIds(mirror)).toEqual(runtimeIds(registry));
	});

	test("static fallback models combine with dynamic discovery, which an explicit refresh recovers but retryUnavailableDiscovery never fetches", async () => {
		const provider = "flaky-runtime-provider";
		let failing = true;
		register(
			provider,
			runtime({
				models: [spec("fallback-model")],
				fetchDynamicModels: async () => {
					if (failing) throw new Error("transient discovery failure");
					return [spec("dynamic-model")];
				},
			}),
		);
		await registry.refreshRuntimeProviders("online");
		expect(ids(provider)).toEqual(["fallback-model"]);

		failing = false;
		await registry.retryUnavailableDiscovery();
		expect(registry.find(provider, "dynamic-model")).toBeUndefined();
		await registry.refreshRuntimeProviders("online");
		expect(registry.find(provider, "dynamic-model")).toBeDefined();
		expect(registry.find(provider, "fallback-model")).toBeDefined();
	});

	test("configured discovery suppresses extension fetchDynamicModels for the same provider", async () => {
		const provider = "runtime-configured-provider";
		const configured = withConfig(
			{
				[provider]: {
					baseUrl: "http://127.0.0.1:4893",
					api: "openai-completions",
					auth: "none",
					discovery: { type: "openai-models-list" },
				},
			},
			async input => {
				if (String(input) !== "http://127.0.0.1:4893/v1/models") throw new Error(`Unexpected URL: ${input}`);
				return Response.json({ data: [{ id: "shared-runtime-model", context_length: 32_768 }] });
			},
		);
		const runtimeFetch = vi.fn(async () => [spec("shared-runtime-model", { contextWindow: 999_999 })]);
		register(provider, runtime({ fetchDynamicModels: runtimeFetch }), undefined, configured);

		await configured.refreshProvider(provider, "online");
		expect(runtimeFetch).not.toHaveBeenCalled();
		expect(configured.find(provider, "shared-runtime-model")?.contextWindow).toBe(32_768);
	});

	test("runtime-discovered models retain their extended context window across offline policy reload", async () => {
		const provider = "runtime-extended-context";
		const settings = Settings.isolated();
		cfgExtendedContext.set(settings, false);
		const policyRegistry = new ModelRegistry(authStorage, modelsJsonPath, {
			settings,
			cacheDbPath: path.join(tempDir, "models.db"),
			fetch: offlineFetch,
		});
		const discover = vi.fn(async () => [{ ...baseModel, contextWindow: 272_000, maxContextWindow: 872_000 }]);
		register(
			provider,
			{ api: "openai-responses", baseUrl: "https://example.invalid/v1", fetchDynamicModels: discover },
			undefined,
			policyRegistry,
		);
		await policyRegistry.refreshProvider(provider, "online");
		const window = () => policyRegistry.find(provider, baseModel.id)?.contextWindow;
		expect(window()).toBe(272_000);

		for (const [extended, expected] of [
			[true, 872_000],
			[false, 272_000],
		] as const) {
			cfgExtendedContext.set(settings, extended);
			await policyRegistry.reapplyModelPolicies();
			expect(window()).toBe(expected);
		}
		expect(discover).toHaveBeenCalledTimes(1);
	});

	test("runtime provider manager supersedes the built-in shared catalog manager", async () => {
		const catalogFetch = vi.fn<FetchImpl>(async input => {
			throw new Error(`Unexpected built-in catalog fetch: ${String(input)}`);
		});
		const overrideRegistry = new ModelRegistry(authStorage, modelsJsonPath, { fetch: catalogFetch });
		const runtimeFetch = vi.fn(async () => [spec("runtime-anthropic-model")]);
		register(
			"anthropic",
			{ baseUrl: runtimeUrl, api: "anthropic-messages", fetchDynamicModels: runtimeFetch },
			undefined,
			overrideRegistry,
		);

		await overrideRegistry.refreshProvider("anthropic", "online");
		expect(runtimeFetch).toHaveBeenCalledTimes(1);
		expect(catalogFetch).not.toHaveBeenCalled();
		expect(getProviderModels(overrideRegistry, "anthropic").map(model => model.id)).toEqual([
			"runtime-anthropic-model",
		]);
	});

	test("refreshProvider aborts and retries inherited shared-catalog fetches", async () => {
		vi.useFakeTimers();
		// Pin the keyless premise: a host ANTHROPIC_API_KEY adds an endpoint fetch whose deadline timer
		// arms after the last advanceTimersByTime, hanging the refresh.
		vi.spyOn(authStorage.keys, "peek").mockResolvedValue(undefined);
		let catalogFetches = 0;
		let abortedFetches = 0;
		const stalledFetch: FetchImpl = (_input, init) => {
			catalogFetches++;
			const { promise, reject } = Promise.withResolvers<Response>();
			const signal = init?.signal;
			if (!signal) {
				reject(new Error("catalog fetch did not receive an abort signal"));
				return promise;
			}
			const onAbort = () => {
				abortedFetches++;
				reject(signal.reason);
			};
			if (signal.aborted) onAbort();
			else signal.addEventListener("abort", onAbort, { once: true });
			return promise;
		};
		const stalledRegistry = new ModelRegistry(authStorage, modelsJsonPath, { fetch: stalledFetch });

		const firstRefresh = stalledRegistry.refreshProvider("anthropic", "online");
		await drainMicrotasksUntil(() => catalogFetches === 1, "first shared-catalog fetch did not start");
		vi.advanceTimersByTime(9_999);
		await Promise.resolve();
		expect(abortedFetches).toBe(0);
		vi.advanceTimersByTime(1);
		await firstRefresh;
		expect(abortedFetches).toBe(1);

		const secondRefresh = stalledRegistry.refreshProvider("anthropic", "online");
		await drainMicrotasksUntil(() => catalogFetches === 2, "second shared-catalog fetch did not start");
		vi.advanceTimersByTime(10_000);
		await secondRefresh;
		expect([abortedFetches, catalogFetches]).toEqual([2, 2]);
	});

	test("refreshRuntimeProviders times out extension fetchDynamicModels that never resolves", async () => {
		vi.useFakeTimers();
		const hanging = Promise.withResolvers<readonly ModelSpec[]>();
		register("hanging-runtime-provider", runtime({ fetchDynamicModels: () => hanging.promise }));

		const baselineTimers = vi.getTimerCount();
		let settled = false;
		const refresh = registry.refreshRuntimeProviders("online").finally(() => {
			settled = true;
		});
		await drainMicrotasksUntil(
			() => vi.getTimerCount() > baselineTimers,
			"dynamic fetch timeout timer was not armed",
		);
		vi.advanceTimersByTime(14_999);
		await Promise.resolve();
		expect(settled).toBe(false);
		vi.advanceTimersByTime(1);
		await refresh;
		expect(ids("hanging-runtime-provider")).toEqual([]);
	});

	test("registerProvider preserves explicit thinking and backfills wire facts", () => {
		const efforts = [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High];
		register(
			"runtime-provider",
			runtime({
				api: "anthropic-messages",
				models: [
					spec("runtime-thinking-model", { reasoning: true, thinking: { mode: "anthropic-adaptive", efforts } }),
				],
			}),
		);
		// Adaptive ladders are wire-exact (no backfilled effortMap); only requiresEffort is backfilled.
		expect(registry.find("runtime-provider", "runtime-thinking-model")?.thinking).toEqual({
			mode: "anthropic-adaptive",
			efforts,
			requiresEffort: true,
		});
	});

	test.each([
		["runtime-codex", "gpt-5.6-sol"],
		["openai-codex", "gpt-5.4"],
	])("%s/%s keeps an extension WebSocket opt-out across refresh", async (provider, id) => {
		register(
			provider,
			runtime({
				baseUrl: "https://chatgpt.com/backend-api/codex",
				api: "openai-codex-responses",
				models: [spec(id, { preferWebsockets: false })],
			}),
		);
		expect(registry.find(provider, id)?.preferWebsockets).toBe(false);
		await registry.refresh("offline");
		expect(registry.find(provider, id)?.preferWebsockets).toBe(false);
	});

	test("headers-only runtime override preserves existing baseUrl across refresh", async () => {
		const overrideBaseUrl = "https://runtime-baseurl.example.com/v1";
		register("runtime-provider", runtime({ models: [baseModel] }));
		register("runtime-provider", { baseUrl: overrideBaseUrl });
		register("runtime-provider", { headers: { "X-Runtime-Headers-Only": "runtime-header" } });

		await expectTransport(
			"runtime-provider",
			baseModel.id,
			overrideBaseUrl,
			"X-Runtime-Headers-Only",
			"runtime-header",
		);
		registry.clearSourceRegistrations("ext://runtime");
		expect(registry.find("runtime-provider", baseModel.id)).toBeUndefined();
	});

	test("runtime headers override modelOverrides headers across refresh cycles", async () => {
		const modelId = firstAnthropic().id;
		const header = "X-Shared-Provider-Model-Header";
		const configured = withConfig({
			anthropic: { modelOverrides: { [modelId]: { headers: { [header]: "config-header" } } } },
		});
		const expectConfigHeader = async () => {
			const model = configured.find("anthropic", modelId);
			expect(model && (await configured.resolveModelHeaders(model))?.[header]).toBe("config-header");
		};
		await expectConfigHeader();

		register("anthropic", { headers: { [header]: "runtime-header" } }, undefined, configured);
		await acrossRefresh(
			"anthropic",
			() => expectHeader("anthropic", header, "runtime-header", configured),
			configured,
		);

		configured.clearSourceRegistrations("ext://runtime");
		await expectConfigHeader();
	});

	test("runtime-registered models inherit configured provider guardrails", () => {
		const guardrails = {
			guardrailIdentifier: "arn:aws:bedrock:eu-west-2:123456789012:guardrail/abcd1234",
			guardrailVersion: "1",
			guardrailTrace: "enabled",
		};
		const configured = withConfig({ "amazon-bedrock": guardrails });
		register(
			"amazon-bedrock",
			runtime({
				baseUrl: "https://bedrock-runtime.us-east-1.amazonaws.com",
				api: "bedrock-converse-stream",
				models: [spec("runtime-bedrock-model")],
			}),
			undefined,
			configured,
		);
		expect(configured.find("amazon-bedrock", "runtime-bedrock-model")).toMatchObject(guardrails);
	});

	test("re-registering a provider replaces overlays and keeps transport overrides stable", async () => {
		const header = "X-ReRegister-Provider-Header";
		const overrideBaseUrl = "https://runtime-override.example.com/v1";
		register("runtime-provider", runtime({ models: [spec("model-v1")] }));
		register("runtime-provider", { baseUrl: overrideBaseUrl, headers: { [header]: "runtime-header" } });
		register("runtime-provider", runtime({ baseUrl: "https://runtime.example.com/v2", models: [spec("model-v2")] }));

		expect(registry.find("runtime-provider", "model-v1")).toBeUndefined();
		await expectTransport("runtime-provider", "model-v2", overrideBaseUrl, header, "runtime-header");
	});

	test("provider source handoff does not retain previous source transport overrides or headers", async () => {
		const provider = "shared-runtime-provider";
		const header = "X-Old-Source-Header";
		const sourceBUrl = "https://source-b.example.com/v1";
		register(provider, runtime({ baseUrl: "https://source-a.example.com/v1", models: [spec("model-a")] }), "ext://a");
		register(
			provider,
			{ baseUrl: "https://override-a.example.com/v1", headers: { [header]: "from-source-a" } },
			"ext://a",
		);
		register(provider, runtime({ baseUrl: sourceBUrl, models: [spec("model-b")] }), "ext://b");

		expect(registry.find(provider, "model-a")).toBeUndefined();
		await expectTransport(provider, "model-b", sourceBUrl, header, undefined);

		// A transport-only handoff clears the previous source's headers immediately.
		register("anthropic", { headers: { "X-Source-A-Header": "from-source-a" } }, "ext://a");
		await expectHeader("anthropic", "X-Source-A-Header", "from-source-a");
		register("anthropic", { headers: { "X-Source-B-Header": "from-source-b" } }, "ext://b");
		await acrossRefresh("anthropic", () => expectHeader("anthropic", "X-Source-A-Header", undefined));
		await expectHeader("anthropic", "X-Source-B-Header", "from-source-b");
	});

	// `omp usage` probes credentials before discovery, so a discovery-only provider has no model to read
	// a URL from; and a provider-scoped accessor must not answer with some model's own baseUrl.
	test.each<[string, Record<string, unknown>, string | undefined]>([
		["before any model is discovered", {}, undefined],
		[
			"over a model-level one",
			{
				api: "openai-completions",
				auth: "none",
				models: [spec("glm-5.3", { baseUrl: "https://model-level.example/v1" })],
			},
			"https://model-level.example/v1",
		],
	])("resolves a configured provider base URL %s", (_, extra, modelUrl) => {
		const configured = withConfig({ "charm-hyper": { baseUrl: "https://gateway.internal", ...extra } });
		if (modelUrl) expect(configured.find("charm-hyper", "glm-5.3")?.baseUrl).toBe(modelUrl);
		else expect(configured.getAll().some(model => model.provider === "charm-hyper")).toBe(false);
		expect(configured.getProviderBaseUrl("charm-hyper")).toBe("https://gateway.internal");
	});

	describe("auth-gated discovery and the model cache", () => {
		const provider = "gated-runtime-provider";
		const fakeKey = "gated-fake-credential-abc123";
		const gatedModel = spec("gated-model");

		test("provider-scoped online refresh after login re-runs discovery past a fresh empty cache", async () => {
			register(provider, {
				baseUrl: runtimeUrl,
				api: "openai-completions",
				authHeader: true,
				fetchDynamicModels: async (apiKey?: string) => (apiKey ? [gatedModel] : []),
			});
			// Unauthenticated refresh stores a fresh, authoritative empty cache entry.
			await registry.refreshRuntimeProviders("online");
			expect(registry.find(provider, "gated-model")).toBeUndefined();

			await authStorage.credentials.set(provider, { type: "api_key", key: fakeKey });
			// Login flows run a provider-scoped online refresh that must bypass the fresh empty row.
			await registry.refreshProvider(provider, "online");
			expect(registry.find(provider, "gated-model")).toBeDefined();
		});

		test("model cache does not serialize provider credentials", async () => {
			register(
				provider,
				runtime({ apiKey: fakeKey, authHeader: true, fetchDynamicModels: async () => [gatedModel] }),
			);
			await registry.refreshProvider(provider, "online");
			expect(fs.readFileSync(path.join(tempDir, "models.db")).includes(fakeKey)).toBe(false);
		});
	});
});
