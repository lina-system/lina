import { authPolicyFor } from "@lina-agent-runtime/catalog/compat/auth";
import { $env, $envExact, logger } from "@lina-agent-runtime/utils";
import {
	type ApiKeyResolver,
	createOAuthProvenance,
	type ResolvedApiKey,
	refreshReasonFor,
	resolveAfterRotation,
} from "../auth-retry";
import { getEnvApiKey, getEnvApiKeyName } from "../env-api-key";
import * as AIError from "../error";
import { getProviderDefinition } from "../registry";
import { assertProviderEnabled, providerPauseReason } from "../registry/oauth";
import { AUTHENTICATED_SENTINEL } from "../registry/types";
import type { SessionAffinity, SessionCredential } from "./affinity";
import { type CredentialBlocks, providerTypeKey, serviceTierBlockScope } from "./blocks";
import type { CredentialPool } from "./pool";
import type { ApiKeySelection, CredentialSelector, OAuthResolutionResult } from "./select";
import type {
	ApiKeyCredential,
	AuthApiKeyOptions,
	AuthCredential,
	AuthPeekOptions,
	AuthSource,
	AuthSourceOptions,
	KeysApi,
	LimitsApi,
	OAuthCredential,
	OAuthRequestIdentity,
} from "./types";

const defaultConfigValueResolver = async (config: string): Promise<string | undefined> => $envExact(config) || config;

/** Runtime (--api-key) and config (models.yml) key overrides plus the config-value resolver. */
export class KeyOverrides {
	#runtime = new Map<string, string>();
	#config = new Map<string, string>();
	#fallback = new Map<string, string>();
	#resolver: (config: string) => Promise<string | undefined>;

	constructor(resolver?: (config: string) => Promise<string | undefined>) {
		this.#resolver = resolver ?? defaultConfigValueResolver;
	}

	has(provider: string): boolean {
		return this.#runtime.has(provider) || this.#config.has(provider);
	}
	// A config key still blocks OAuth for restricted sessions so pooled tokens never go to a proxy.
	suppressesOAuth(provider: string, restricted: boolean): boolean {
		return restricted ? this.#config.has(provider) : this.has(provider);
	}
	runtimeKey(provider: string): string | undefined {
		return this.#runtime.get(provider);
	}
	configKey(provider: string): string | undefined {
		return this.#config.get(provider);
	}
	fallbackKey(provider: string): string | undefined {
		return this.#fallback.get(provider);
	}
	resolve(config: string): Promise<string | undefined> {
		return this.#resolver(config);
	}
	setRuntime(provider: string, apiKey: string): void {
		this.#runtime.set(provider, apiKey);
	}
	removeRuntime(provider: string): void {
		this.#runtime.delete(provider);
	}
	setConfig(provider: string, apiKeyConfig: string, options?: { fallback?: boolean }): void {
		(options?.fallback ? this.#config : this.#fallback).delete(provider);
		(options?.fallback ? this.#fallback : this.#config).set(provider, apiKeyConfig);
	}
	removeConfig(provider: string): void {
		this.#config.delete(provider);
		this.#fallback.delete(provider);
	}
	clearConfig(): void {
		this.#config.clear();
		this.#fallback.clear();
	}
	setResolver(resolver: (config: string) => Promise<string | undefined>): void {
		this.#resolver = resolver;
	}
}

export interface KeyCascadeDeps {
	pool: CredentialPool;
	overrides: KeyOverrides;
	selector: CredentialSelector;
	blocks: CredentialBlocks;
	affinity: SessionAffinity;
	rotate: LimitsApi["rotate"];
	sourceLabel?: string;
}

/** Provider auth precedence cascade (runtime -> config -> OAuth -> login key -> env -> stored key). */
export class KeyCascade implements KeysApi {
	readonly #deps: KeyCascadeDeps;
	constructor(deps: KeyCascadeDeps) {
		this.#deps = deps;
	}

	#encodeOAuthKey(getApiKey: (c: OAuthCredential) => string, cred: OAuthCredential): string | undefined {
		try {
			return getApiKey(cred);
		} catch (error) {
			logger.debug("Stored OAuth credential skipped: provider cannot build its key", { error: String(error) });
			return undefined;
		}
	}

	isKeylessFallback(provider: string, credential: AuthCredential): boolean {
		if (credential.type !== "api_key") return false;
		const login = authPolicyFor(provider)?.login;
		return login?.kind === "api-key" && Boolean(login.emptyFallback) && credential.key === login.emptyFallback;
	}

	keyless(provider: string): boolean {
		const stored = this.#deps.pool.credentials(provider);
		return stored.length > 0 && stored.every(c => this.isKeylessFallback(provider, c));
	}

	#hasDedicatedEnv(provider: string): boolean {
		const oauthTokenEnv = authPolicyFor(provider)?.oauthTokenEnv;
		return oauthTokenEnv ? oauthTokenEnv.some(name => Boolean($env[name]?.trim())) : Boolean(getEnvApiKey(provider));
	}

	#envConcrete(provider: string): boolean {
		if ((provider === "amazon-bedrock" || provider === "bedrock-mantle") && $env.AWS_BEARER_TOKEN_BEDROCK?.trim())
			return true;
		const oauthTokenEnv = authPolicyFor(provider)?.oauthTokenEnv;
		if (oauthTokenEnv) return oauthTokenEnv.some(name => Boolean($env[name]?.trim()));
		const key = getEnvApiKey(provider);
		return key !== undefined && key !== AUTHENTICATED_SENTINEL;
	}

	source(provider: string, { env = "dedicated" }: AuthSourceOptions = {}): AuthSource | undefined {
		if (providerPauseReason(provider) !== undefined) return undefined;
		if (this.#deps.overrides.runtimeKey(provider) !== undefined) return { kind: "runtime", concrete: true };
		if (this.#deps.overrides.configKey(provider) !== undefined) return { kind: "config", concrete: true };
		const bearing = this.#deps.pool.credentials(provider).filter(c => !this.isKeylessFallback(provider, c));
		if (bearing.some(c => c.type === "oauth")) return { kind: "oauth", concrete: true };
		if (bearing.some(c => c.type === "api_key" && c.source === "login")) return { kind: "api_key", concrete: true };
		if (this.#deps.overrides.fallbackKey(provider) !== undefined) return { kind: "config", concrete: true };
		if (
			(env === "dedicated" && this.#hasDedicatedEnv(provider)) ||
			(env === "aliases" && (this.#hasDedicatedEnv(provider) || Boolean(getEnvApiKey(provider))))
		) {
			return {
				kind: "env",
				envVar: getEnvApiKeyName(provider),
				concrete: bearing.length > 0 || this.#envConcrete(provider),
			};
		}
		return bearing.some(c => c.type === "api_key") ? { kind: "api_key", concrete: true } : undefined;
	}

	async peek(provider: string, options?: AuthPeekOptions): Promise<string | undefined> {
		if (providerPauseReason(provider) !== undefined) return undefined;
		const runtimeKey = this.#deps.overrides.runtimeKey(provider);
		if (runtimeKey) return runtimeKey;
		const configKey = this.#deps.overrides.configKey(provider);
		if (configKey !== undefined) return this.#deps.overrides.resolve(configKey);
		await this.#deps.pool.adoptExternalChanges();
		const now = Date.now();
		const getApiKey = getProviderDefinition(provider)?.getApiKey;
		const servable = (c: AuthCredential): c is OAuthCredential =>
			c.type === "oauth" && (!getApiKey || this.#encodeOAuthKey(getApiKey, c) !== undefined);
		const oauth =
			this.#deps.selector.selectByType(
				provider,
				"oauth",
				undefined,
				c => servable(c) && Number.isFinite(c.expires) && c.expires > now,
			) ??
			(options?.includeExpired
				? this.#deps.selector.selectByType(provider, "oauth", undefined, servable)
				: undefined);
		if (oauth) {
			if (provider === "github-copilot") {
				return JSON.stringify({
					token: oauth.credential.access,
					enterpriseUrl: oauth.credential.enterpriseUrl,
					apiEndpoint: oauth.credential.apiEndpoint,
				});
			}
			return getApiKey ? this.#encodeOAuthKey(getApiKey, oauth.credential) : oauth.credential.access;
		}
		const loginKey = this.#deps.selector.selectByType(
			provider,
			"api_key",
			undefined,
			c => c.type === "api_key" && c.source === "login" && !this.isKeylessFallback(provider, c),
		);
		if (loginKey) return this.#deps.overrides.resolve(loginKey.credential.key);
		const fallback = this.#deps.overrides.fallbackKey(provider);
		if (fallback !== undefined) return this.#deps.overrides.resolve(fallback);
		const envKey = getEnvApiKey(provider);
		if (envKey) return envKey;
		const apiKey = this.#deps.selector.selectByType(provider, "api_key");
		return apiKey ? this.#deps.overrides.resolve(apiKey.credential.key) : undefined;
	}

	async getWithCredential(
		provider: string,
		sessionId?: string,
		options?: AuthApiKeyOptions,
	): Promise<ResolvedApiKey | undefined> {
		assertProviderEnabled(provider);
		return this.#resolve(provider, sessionId, options);
	}

	async get(provider: string, sessionId?: string, options?: AuthApiKeyOptions): Promise<string | undefined> {
		try {
			return (await this.#resolve(provider, sessionId, options))?.apiKey;
		} catch (error) {
			if (!(error instanceof AIError.OAuthRefreshUnavailableError)) throw error;
			logger.debug("API key probe skipped transient OAuth refresh failure", { provider, error: error.message });
			return undefined;
		}
	}

	#unstored(
		provider: string,
		apiKey: string | undefined,
		options: AuthApiKeyOptions | undefined,
	): ResolvedApiKey | undefined {
		if (apiKey === undefined) return undefined;
		const tierScope = serviceTierBlockScope(options?.serviceTier, options?.modelId);
		return tierScope !== undefined && this.#deps.blocks.isUnstoredKeyRefused(provider, tierScope)
			? { apiKey, serviceTierUnavailable: true }
			: { apiKey };
	}

	async #useKey(
		provider: string,
		sessionId: string | undefined,
		options: AuthApiKeyOptions | undefined,
		sessionBasis: SessionCredential | undefined,
		selection: ApiKeySelection,
		serviceTierUnavailable: boolean,
	): Promise<ResolvedApiKey | undefined> {
		if (options?.recordAffinity !== false)
			this.#deps.affinity.recordSelection(provider, sessionId, "api_key", selection.index, sessionBasis);
		const credentialId = this.#deps.pool.entries(provider)[selection.index]?.id;
		const apiKey = await this.#deps.overrides.resolve(selection.credential.key);
		return apiKey === undefined
			? undefined
			: { apiKey, credentialId, ...(serviceTierUnavailable ? { serviceTierUnavailable: true } : {}) };
	}

	async #selectStoredKey(
		provider: string,
		sessionId: string | undefined,
		options: AuthApiKeyOptions | undefined,
		filter: (c: ApiKeyCredential) => boolean,
	): Promise<{ selection: ApiKeySelection; serviceTierUnavailable: boolean } | undefined> {
		const offering = await this.#deps.selector.selectServiceTierApiKey(provider, sessionId, options, filter);
		if (offering) return { selection: offering, serviceTierUnavailable: false };
		const selection = await this.#deps.selector.selectApiKey(provider, sessionId, options, filter);
		if (!selection) return undefined;
		const tierScope = serviceTierBlockScope(options?.serviceTier, options?.modelId);
		const serviceTierUnavailable =
			tierScope !== undefined &&
			this.#deps.blocks.isScopeBlocked(provider, providerTypeKey(provider, "api_key"), selection.index, tierScope);
		return { selection, serviceTierUnavailable };
	}

	async #resolve(
		provider: string,
		sessionId?: string,
		options?: AuthApiKeyOptions,
	): Promise<ResolvedApiKey | undefined> {
		if (providerPauseReason(provider) !== undefined) return undefined;
		const restricted = this.#deps.affinity.isRestricted(provider, sessionId);
		const runtimeKey = restricted ? undefined : this.#deps.overrides.runtimeKey(provider);
		if (runtimeKey) return this.#unstored(provider, runtimeKey, options);
		if (restricted && this.#deps.overrides.configKey(provider) !== undefined) {
			throw new AIError.MissingApiKeyError(
				provider,
				`No API key for provider: ${provider} (session ${sessionId} is restricted to its OAuth account pool, but models.yml configures an apiKey for this provider, and pooled OAuth tokens are never sent past it)`,
			);
		}
		const configKey = restricted ? undefined : this.#deps.overrides.configKey(provider);
		if (configKey !== undefined)
			return this.#unstored(provider, await this.#deps.overrides.resolve(configKey), options);

		let oauthResolved: OAuthResolutionResult | undefined;
		let oauthError: AIError.OAuthRefreshUnavailableError | undefined;
		const tierPreferring = options?.serviceTier !== undefined;
		const sessionBasis = this.#deps.affinity.get(provider, sessionId);
		try {
			oauthResolved = await this.#deps.selector.resolveOAuth(
				provider,
				sessionId,
				tierPreferring ? { ...options, recordAffinity: false } : options,
			);
		} catch (error) {
			if (!(error instanceof AIError.OAuthRefreshUnavailableError)) throw error;
			oauthError = error;
		}
		if (oauthResolved) {
			const serviceTierUnavailable = oauthResolved.serviceTierOffered === false;
			if (serviceTierUnavailable && !restricted) {
				const tierScope = serviceTierBlockScope(options?.serviceTier, options?.modelId);
				if (tierScope !== undefined) {
					const loginKey = await this.#deps.selector.selectServiceTierApiKey(
						provider,
						sessionId,
						options,
						c => c.source === "login" && !this.isKeylessFallback(provider, c),
					);
					if (loginKey) return this.#useKey(provider, sessionId, options, sessionBasis, loginKey, false);
					const envKey = getEnvApiKey(provider);
					if (
						envKey &&
						envKey !== AUTHENTICATED_SENTINEL &&
						!this.#deps.blocks.isUnstoredKeyRefused(provider, tierScope)
					) {
						if (sessionId) this.#deps.affinity.forget(provider, sessionId);
						return { apiKey: envKey };
					}
					const storedKey = await this.#deps.selector.selectServiceTierApiKey(
						provider,
						sessionId,
						options,
						c => c.source !== "login" && !this.isKeylessFallback(provider, c),
					);
					if (storedKey) return this.#useKey(provider, sessionId, options, sessionBasis, storedKey, false);
				}
			}
			const { credentialId, credential } = oauthResolved;
			if (tierPreferring && options?.recordAffinity !== false && credentialId !== undefined) {
				const index = this.#deps.pool.entries(provider).findIndex(e => e.id === credentialId);
				if (index !== -1) this.#deps.affinity.recordSelection(provider, sessionId, "oauth", index, sessionBasis);
			}
			const oauthIdentity: OAuthRequestIdentity = {
				accountId: credential.accountId,
				orgId: credential.orgId,
				region: credential.region,
				inferenceRegion: credential.inferenceRegion,
			};
			return {
				apiKey: oauthResolved.apiKey,
				credentialId,
				...(credentialId !== undefined && credential.access ? { oauthAccess: credential.access } : {}),
				...(credentialId !== undefined ? { oauthIdentity } : {}),
				...(serviceTierUnavailable ? { serviceTierUnavailable: true } : {}),
			};
		}
		if (restricted) {
			if (oauthError) throw oauthError;
			throw new AIError.MissingApiKeyError(
				provider,
				`No API key for provider: ${provider} (session ${sessionId} is restricted to its OAuth account pool and none of those accounts is available)`,
			);
		}
		const loginKey = await this.#selectStoredKey(
			provider,
			sessionId,
			options,
			c => c.source === "login" && !this.isKeylessFallback(provider, c),
		);
		if (loginKey)
			return this.#useKey(
				provider,
				sessionId,
				options,
				sessionBasis,
				loginKey.selection,
				loginKey.serviceTierUnavailable,
			);
		if (sessionId) this.#deps.affinity.forget(provider, sessionId);
		const fallbackKey = this.#deps.overrides.fallbackKey(provider);
		if (fallbackKey !== undefined)
			return this.#unstored(provider, await this.#deps.overrides.resolve(fallbackKey), options);
		const envKey = getEnvApiKey(provider);
		if (envKey) return this.#unstored(provider, envKey, options);
		const storedKey = await this.#selectStoredKey(provider, sessionId, options, c => c.source !== "login");
		if (storedKey)
			return this.#useKey(
				provider,
				sessionId,
				options,
				sessionBasis,
				storedKey.selection,
				storedKey.serviceTierUnavailable,
			);
		if (oauthError) throw oauthError;
		return undefined;
	}

	resolver(provider: string, options?: { sessionId?: string; baseUrl?: string; modelId?: string }): ApiKeyResolver {
		const { sessionId, baseUrl, modelId } = options ?? {};
		const provenance = createOAuthProvenance();
		const resolve = async (extra: AuthApiKeyOptions): Promise<ResolvedApiKey | undefined> => {
			const resolved = await this.getWithCredential(provider, sessionId, { baseUrl, modelId, ...extra });
			provenance.record(resolved);
			return resolved;
		};
		return async ({ lastChance, error, signal, previousKey, serviceTier }) => {
			if (error === undefined) return resolve({ signal, serviceTier });
			if (lastChance) {
				const rotation = await this.#deps.rotate(provider, sessionId, {
					error,
					modelId,
					baseUrl,
					signal,
					apiKey: previousKey,
				});
				return resolveAfterRotation(rotation, error, () => resolve({ signal, serviceTier }));
			}
			return resolve({
				forceRefresh: true,
				refreshReason: refreshReasonFor(error),
				rejectedAccessToken: provenance.accessFor(previousKey),
				signal,
				serviceTier,
			});
		};
	}

	setRuntime(provider: string, apiKey: string): void {
		this.#deps.overrides.setRuntime(provider, apiKey);
	}
	removeRuntime(provider: string): void {
		this.#deps.overrides.removeRuntime(provider);
	}
	setConfig(provider: string, apiKeyConfig: string, options?: { fallback?: boolean }): void {
		this.#deps.overrides.setConfig(provider, apiKeyConfig, options);
	}
	removeConfig(provider: string): void {
		this.#deps.overrides.removeConfig(provider);
	}
	clearConfig(): void {
		this.#deps.overrides.clearConfig();
	}
	setResolver(resolver: (config: string) => Promise<string | undefined>): void {
		this.#deps.overrides.setResolver(resolver);
	}
}
