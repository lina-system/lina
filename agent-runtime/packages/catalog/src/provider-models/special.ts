import { logger, once } from "@lina-agent-runtime/utils";
import { providerEntry, seedModels } from "../compat/providers";
import { type CodexModelDiscoveryResult, fetchCodexModels } from "../discovery/codex";
import type { DevinModelDiscoveryOptions } from "../discovery/devin";
import { fetchKiroModels } from "../discovery/kiro";
import { fetchPiNativeModels, type PiNativeModelDiscoveryOptions } from "../discovery/pi-native";
import { decodeKiroCredential } from "../wire/kiro";

import {
	type FactoryDroidModelDiscoveryOptions,
	factoryDroidSeedModels,
	fetchFactoryDroidModels,
} from "../discovery/factory-droid";
import type { ModelManagerOptions } from "../model-manager";
import type { Api, FetchImpl, ModelSpec } from "../types";
import { DEVIN_DEFAULT_BASE_URL } from "../wire/devin";
import { unionAccountCatalogs } from "./account-access";
import { resolveModelCacheProviderId } from "./cache-provider-id";

// ---------------------------------------------------------------------------
// OpenAI Codex
// ---------------------------------------------------------------------------

/** One Codex OAuth account to fetch a catalog for. */
export interface OpenAICodexAccount {
	/** OAuth access token used for `Authorization: Bearer ...`. */
	accessToken: string;
	/** ChatGPT account id sent as the `chatgpt-account-id` header. */
	accountId?: string;
}

export interface OpenAICodexModelManagerConfig {
	/**
	 * Resolves every configured Codex OAuth account at discovery time. Codex
	 * discovery is account-scoped — a model can be available to one account and
	 * absent from another — so each account's `/models` endpoint is fetched
	 * independently and the results unioned by id. Without this, discovery would
	 * surface only the account it happened to resolve and, being authoritative,
	 * prune every model the other accounts expose (#6265).
	 *
	 * Returns `null` to abort discovery entirely (e.g. an account's credential
	 * failed to refresh): a partial account set would be cached as the complete
	 * authoritative catalog and hide the missing account's models, so the caller
	 * keeps the previous/bundled catalog instead.
	 */
	resolveAccounts?: () => Promise<readonly OpenAICodexAccount[] | null>;
	/**
	 * Codex backend base URL (e.g. a Codex-compatible gateway from `models.yml`).
	 * Defaults to the official ChatGPT backend. Also scopes the discovery cache,
	 * so a gateway roster never serves the official endpoint and vice versa.
	 */
	baseUrl?: string;
	clientVersion?: string;
	fetch?: FetchImpl;
}

export function openaiCodexModelManagerOptions(
	config: OpenAICodexModelManagerConfig = {},
): ModelManagerOptions<"openai-codex-responses"> {
	const { resolveAccounts, baseUrl, clientVersion, fetch } = config;
	return {
		providerId: "openai-codex",
		cacheProviderId: resolveModelCacheProviderId("openai-codex", { baseUrl }),
		dynamicModelsAuthoritative: providerEntry("openai-codex")?.dynamicModelsAuthoritative === true,
		keepStaticNames: providerEntry("openai-codex")?.keepBundledNames === true,
		...(resolveAccounts
			? {
					fetchDynamicModels: async signal => {
						if (signal?.aborted) return null;
						const accounts = await resolveAccounts();
						if (!accounts || accounts.length === 0 || signal?.aborted) return null;
						const results = await Promise.all(
							accounts.map(async account => ({
								accountId: account.accountId,
								result: await fetchCodexModels({
									accessToken: account.accessToken,
									accountId: account.accountId,
									baseUrl,
									clientVersion,
									signal,
									fetchFn: fetch,
								}),
							})),
						);
						return unionCodexModels(results);
					},
				}
			: undefined),
	};
}

/**
 * Merge complete per-account Codex catalogs into one authoritative list via
 * {@link unionAccountCatalogs}.
 *
 * Returns `null` when any account's fetch failed transiently, so a partial list
 * cannot replace the previous or bundled authoritative catalog. A definitive
 * account denial (401/403 auth or 402 payment) contributes nothing and is skipped
 * instead: it would otherwise veto every sibling account's models until the
 * account recovers. If no account produced a catalog, discovery aborts.
 */
function unionCodexModels(
	results: readonly { accountId: string | undefined; result: CodexModelDiscoveryResult | null }[],
): ModelSpec<"openai-codex-responses">[] | null {
	const catalogs: ModelSpec<"openai-codex-responses">[][] = [];
	for (const { accountId, result } of results) {
		if (!result) return null;
		if (result.rejectedStatus !== undefined) {
			logger.warn("Codex model discovery skipped an account denied by the backend", {
				accountId,
				status: result.rejectedStatus,
			});
			continue;
		}
		catalogs.push(result.models);
	}
	return catalogs.length > 0 ? unionAccountCatalogs(catalogs) : null;
}

// ---------------------------------------------------------------------------
// Auth gateway (pi-native transport)
// ---------------------------------------------------------------------------

/** A provider whose traffic rides `transport: "pi-native"` through an auth gateway. */
export interface PiNativeModelManagerConfig extends PiNativeModelDiscoveryOptions {
	/** Namespace from {@link resolvePiNativeModelCacheProviderId}. */
	cacheProviderId: string;
}

/**
 * Model manager that takes a pi-native provider's roster from its gateway
 * (`GET /v1/pi/models`). Authoritative: the gateway lists exactly what it can
 * route for the provider, so bundled models it does not serve are pruned and
 * models it discovered at runtime appear.
 */
export function piNativeModelManagerOptions(config: PiNativeModelManagerConfig): ModelManagerOptions<Api> {
	const { cacheProviderId, ...discovery } = config;
	return {
		providerId: config.providerId,
		cacheProviderId,
		dynamicModelsAuthoritative: true,
		fetchDynamicModels: () => fetchPiNativeModels(discovery),
	};
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

export interface CursorModelManagerConfig {
	apiKey?: string;
	baseUrl?: string;
	clientVersion?: string;
}

export function cursorModelManagerOptions(config: CursorModelManagerConfig = {}): ModelManagerOptions<"cursor-agent"> {
	const { apiKey, baseUrl, clientVersion } = config;
	return {
		providerId: "cursor",
		dynamicModelsAuthoritative: true,
		cacheProviderId: resolveModelCacheProviderId("cursor", { apiKey, baseUrl }),
		...(apiKey
			? {
					fetchDynamicModels: async () => {
						const { fetchCursorUsableModels } = await cursorDiscovery();
						return fetchCursorUsableModels({ apiKey, baseUrl, clientVersion });
					},
				}
			: undefined),
	};
}

const cursorDiscovery = once(() => import("../discovery/cursor"));

// ---------------------------------------------------------------------------
// Devin (Codeium Cascade)
// ---------------------------------------------------------------------------

export interface DevinModelManagerConfig {
	apiKey?: string;
	baseUrl?: string;
	fetch?: DevinModelDiscoveryOptions["fetch"];
}

export function devinModelManagerOptions(config: DevinModelManagerConfig = {}): ModelManagerOptions<"devin-agent"> {
	const { apiKey, baseUrl, fetch } = config;
	const staticModels = seedModels<"devin-agent">("devin");
	return {
		providerId: "devin",
		cacheProviderId: resolveModelCacheProviderId("devin"),
		// A configured host serves its own Cascade deployment; keep the seed on it.
		staticModels:
			baseUrl === undefined || baseUrl === DEVIN_DEFAULT_BASE_URL
				? staticModels
				: staticModels.map(model => ({ ...model, baseUrl })),
		...(apiKey ? { dynamicModelsAuthoritative: true } : undefined),
		...(apiKey
			? {
					fetchDynamicModels: async () => {
						const { fetchDevinModels } = await devinDiscovery();
						return fetchDevinModels({ apiKey, baseUrl, fetch });
					},
				}
			: undefined),
	};
}

const devinDiscovery = once(() => import("../discovery/devin"));

// ---------------------------------------------------------------------------
// Factory Droid
// ---------------------------------------------------------------------------

export function factoryDroidModelManagerOptions(
	config: FactoryDroidModelDiscoveryOptions = {},
): ModelManagerOptions<"factory-droid-agent"> {
	return {
		providerId: "factory-droid",
		cacheProviderId: resolveModelCacheProviderId("factory-droid", config),
		// No model-listing endpoint exists; the registry narrowed offline is the seed.
		staticModels: factoryDroidSeedModels(config),
		dynamicModelsAuthoritative: true,
		fetchDynamicModels: () => fetchFactoryDroidModels(config),
		// Refresh current policy online; cached eligibility is not current entitlement.
		alwaysRefetchDynamicModels: true,
	};
}

// ---------------------------------------------------------------------------
// Synthetic role providers
// ---------------------------------------------------------------------------

function staticProviderManagerOptions<TApi extends Api>(providerId: "local" | "web"): ModelManagerOptions<TApi> {
	return {
		providerId,
		cacheProviderId: resolveModelCacheProviderId(providerId),
		staticModels: seedModels<TApi>(providerId),
	};
}

export const localModelManagerOptions = () => staticProviderManagerOptions<"local-inference">("local");
export const webModelManagerOptions = () => staticProviderManagerOptions<"web-search">("web");

// ---------------------------------------------------------------------------
// Kiro
// ---------------------------------------------------------------------------

export interface KiroDiscoveryAccount {
	apiKey: string;
	accountKey?: string;
}

export interface KiroModelManagerConfig {
	apiKey?: string;
	fetch?: FetchImpl;
	resolveAccounts?: () => Promise<readonly KiroDiscoveryAccount[] | null>;
}

export function kiroModelManagerOptions(config: KiroModelManagerConfig = {}): ModelManagerOptions<"kiro-api"> {
	const { apiKey, fetch, resolveAccounts } = config;
	const discover = (key: string) => fetchKiroModels({ credential: decodeKiroCredential(key), fetch });
	return {
		providerId: "kiro",
		staticModels: [],
		dynamicModelsAuthoritative: true,
		cacheProviderId: resolveModelCacheProviderId("kiro", { apiKey }),
		// A credential that does not decode throws; the model manager keeps the last cache.
		...(resolveAccounts
			? {
					fetchDynamicModels: async () => {
						const accounts = await resolveAccounts();
						if (!accounts || accounts.length === 0) return null;
						const rosters = await Promise.all(accounts.map(account => discover(account.apiKey)));
						const tagAccess = accounts.every(account => account.accountKey !== undefined);
						const catalogs: ModelSpec<"kiro-api">[][] = [];
						for (const [i, models] of rosters.entries()) {
							if (!models) return null;
							const accountKey = accounts[i].accountKey;
							catalogs.push(
								tagAccess && accountKey !== undefined
									? models.map(model => ({ ...model, accountAccess: { [accountKey]: {} } }))
									: models,
							);
						}
						return unionAccountCatalogs(catalogs);
					},
				}
			: apiKey
				? { fetchDynamicModels: async () => discover(apiKey) }
				: undefined),
	};
}
