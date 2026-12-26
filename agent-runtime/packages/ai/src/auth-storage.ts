/**
 * Credential storage for API keys and OAuth tokens.
 *
 * {@link AuthStorage} composes the credential modules under `./auth/` over one
 * {@link AuthCredentialStore} and exposes them as namespaces:
 * - `credentials` — stored rows, reload/poll, change and disable events, broker snapshot
 * - `keys` — the provider auth cascade (runtime → config → OAuth → login key → env → stored key)
 * - `oauth` — login, per-account access resolution, account listings, refresh
 * - `sessions` — session → account pins
 * - `usage` — usage reports, header ingestion, history
 * - `health` — model pool health and per-credential auth probes
 * - `limits` — usage-limit marking and credential rotation
 * - `resets` — saved rate-limit resets
 * - `blocks` — persisted rate-limit blocks (auth-broker server seam)
 *
 * Local module composition is deferred until a namespace method needing the
 * store is called, so `AuthStorage.create()` + `keys.setRuntime()` touches
 * neither SQLite nor the provider/usage registries.
 */
import { logger } from "@lina-agent-runtime/utils";
import { SessionAffinity, type SessionRestrictions } from "./auth/affinity";
import { BlockStoreHealth, CredentialBlocks } from "./auth/blocks";
import { KeyCascade, KeyOverrides } from "./auth/cascade";
import { CredentialHealth } from "./auth/health";
import { OAuthAccounts } from "./auth/oauth";
import { CredentialPool } from "./auth/pool";
import { OAuthRefresher } from "./auth/refresh";
import { RateLimits } from "./auth/rotation";
import { AccountPolicies, CredentialSelector } from "./auth/select";
import { SqliteAuthCredentialStore } from "./auth/sqlite-credential-store";
import type { AuthCredentialStore } from "./auth/store";
import type {
	AuthAccountPolicies,
	AuthApiKeyOptions,
	AuthCredential,
	AuthStorageOptions,
	BlocksApi,
	CredentialsApi,
	HealthApi,
	KeysApi,
	LimitsApi,
	OAuthApi,
	ResetsApi,
	SessionsApi,
	UsageApi,
} from "./auth/types";
import { DEFAULT_USAGE_REQUEST_TIMEOUT_MS, UsageCache, UsageService } from "./auth/usage";
import type { UsageLogger } from "./usage";
import { defaultRankingStrategy, defaultUsageProvider } from "./usage/registry";

export interface AuthAccountPolicyConfig {
	accountPolicies: AuthAccountPolicies;
	defaultReservePct: number;
}

export { isSqliteBusyError, isSqliteCorruptionError, SqliteAuthCredentialStore } from "./auth/sqlite-credential-store";
export * from "./auth/store";
export * from "./auth/types";

/** Store-bound credential modules. */
interface AuthStorageModules {
	pool: CredentialPool;
	refresher: OAuthRefresher;
	keys: KeyCascade;
	oauth: OAuthAccounts;
	sessions: SessionAffinity;
	usage: UsageService;
	health: CredentialHealth;
	limits: RateLimits;
	resets: ResetsApi;
	blocks: CredentialBlocks;
}

/**
 * Everything an {@link AuthStorage} delegates to: the namespaces plus store
 * lifecycle. Alternate backends provide the cross-thread forwarding seam.
 */
export interface AuthStorageBackend {
	readonly credentials: CredentialsApi;
	readonly keys: KeysApi;
	readonly oauth: OAuthApi;
	readonly sessions: SessionsApi;
	readonly usage: UsageApi;
	readonly health: HealthApi;
	readonly limits: LimitsApi;
	readonly resets: ResetsApi;
	readonly blocks: BlocksApi;
	setAccountPolicies(config: AuthAccountPolicyConfig): void;
	close(): void;
}

function isAuthStorageBackend(source: AuthCredentialStore | AuthStorageBackend): source is AuthStorageBackend {
	return typeof Reflect.get(source, "setAccountPolicies") === "function";
}

/**
 * Credential management over an {@link AuthCredentialStore}: multi-account
 * selection, rate-limit blocks, OAuth refresh, and usage reporting.
 */
export class AuthStorage {
	readonly #backend: AuthStorageBackend;

	constructor(backend: AuthStorageBackend);
	constructor(store: AuthCredentialStore, options?: AuthStorageOptions);
	constructor(source: AuthCredentialStore | AuthStorageBackend, options: AuthStorageOptions = {}) {
		this.#backend = isAuthStorageBackend(source) ? source : new LocalAuthStorageBackend(source, options);
	}

	get credentials(): CredentialsApi {
		return this.#backend.credentials;
	}
	get keys(): KeysApi {
		return this.#backend.keys;
	}
	get oauth(): OAuthApi {
		return this.#backend.oauth;
	}
	get sessions(): SessionsApi {
		return this.#backend.sessions;
	}
	get usage(): UsageApi {
		return this.#backend.usage;
	}
	get health(): HealthApi {
		return this.#backend.health;
	}
	get limits(): LimitsApi {
		return this.#backend.limits;
	}
	get resets(): ResetsApi {
		return this.#backend.resets;
	}
	get blocks(): BlocksApi {
		return this.#backend.blocks;
	}

	setAccountPolicies(config: AuthAccountPolicyConfig): void {
		this.#backend.setAccountPolicies(config);
	}

	static async create(dbPath: string, options: AuthStorageOptions = {}): Promise<AuthStorage> {
		const store = await SqliteAuthCredentialStore.open(dbPath, { signal: options.signal });
		return new AuthStorage(store, options);
	}

	close(): void {
		this.#backend.close();
	}

	/** @deprecated Use {@link AuthStorage.keys}`.get`. */
	getApiKey(provider: string, sessionId?: string, options?: AuthApiKeyOptions): Promise<string | undefined> {
		return this.keys.get(provider, sessionId, options);
	}
}

/** Single-process backend with lazy module composition so override-only starts avoid store work. */
class LocalAuthStorageBackend implements AuthStorageBackend {
	readonly #store: AuthCredentialStore;
	readonly #options: AuthStorageOptions;
	readonly #overrides: KeyOverrides;
	readonly #restrictions: SessionRestrictions = new Map();
	#policies: AccountPolicies | undefined;
	#modules: AuthStorageModules | undefined;
	#keysFacade: KeysApi | undefined;

	constructor(store: AuthCredentialStore, options: AuthStorageOptions) {
		this.#store = store;
		this.#options = options;
		this.#overrides = new KeyOverrides(options.configValueResolver);
		// Validate non-empty account policies eagerly so malformed config still fails at construction.
		if (options.accountPolicies && options.accountPolicies.length > 0) {
			this.#policies = new AccountPolicies(options.accountPolicies, options.defaultReservePct);
		}
	}

	#ensurePolicies(): AccountPolicies {
		this.#policies ??= new AccountPolicies(this.#options.accountPolicies ?? [], this.#options.defaultReservePct);
		return this.#policies;
	}

	#ensureModules(): AuthStorageModules {
		if (!this.#modules) {
			this.#modules = this.#compose(this.#store, this.#options.sourceLabel);
			if (this.#options.onCredentialDisabled) {
				this.#modules.pool.onDisabled(this.#options.onCredentialDisabled);
			}
		}
		return this.#modules;
	}

	#getKeysFacade(): KeysApi {
		if (this.#keysFacade) return this.#keysFacade;
		const overrides = this.#overrides;
		const facade: KeysApi = {
			get: (provider, sessionId, options) => this.#ensureModules().keys.get(provider, sessionId, options),
			getWithCredential: (provider, sessionId, options) =>
				this.#ensureModules().keys.getWithCredential(provider, sessionId, options),
			peek: (provider, options) => this.#ensureModules().keys.peek(provider, options),
			source: (provider, options) => this.#ensureModules().keys.source(provider, options),
			keyless: provider => this.#ensureModules().keys.keyless(provider),
			setRuntime: (provider, apiKey) => overrides.setRuntime(provider, apiKey),
			removeRuntime: provider => overrides.removeRuntime(provider),
			setConfig: (provider, apiKeyConfig, options) => overrides.setConfig(provider, apiKeyConfig, options),
			removeConfig: provider => overrides.removeConfig(provider),
			clearConfig: () => overrides.clearConfig(),
			setResolver: resolver => overrides.setResolver(resolver),
			resolver: (provider, options) => this.#ensureModules().keys.resolver(provider, options),
		};
		this.#keysFacade = facade;
		return facade;
	}

	get credentials(): CredentialsApi {
		return this.#ensureModules().pool;
	}
	get keys(): KeysApi {
		return this.#getKeysFacade();
	}
	get oauth(): OAuthApi {
		return this.#ensureModules().oauth;
	}
	get sessions(): SessionsApi {
		return this.#ensureModules().sessions;
	}
	get usage(): UsageApi {
		return this.#ensureModules().usage;
	}
	get health(): HealthApi {
		return this.#ensureModules().health;
	}
	get limits(): LimitsApi {
		return this.#ensureModules().limits;
	}
	get resets(): ResetsApi {
		return this.#ensureModules().resets;
	}
	get blocks(): BlocksApi {
		return this.#ensureModules().blocks;
	}

	setAccountPolicies(config: AuthAccountPolicyConfig): void {
		const policies = this.#ensurePolicies();
		const stored = new Map<string, AuthCredential[]>();
		if (this.#modules) {
			const pool = this.#modules.pool;
			for (const provider of pool.providers()) stored.set(provider, pool.credentials(provider));
		}
		policies.replace(config.accountPolicies, config.defaultReservePct, stored);
	}

	#compose(store: AuthCredentialStore, sourceLabel: string | undefined): AuthStorageModules {
		const options = this.#options;
		const overrides = this.#overrides;
		const policies = this.#ensurePolicies();
		const blockHealth = new BlockStoreHealth(sourceLabel);
		const strategies = options.rankingStrategyResolver ?? defaultRankingStrategy;
		const pool = new CredentialPool(store, {
			policies,
			blockHealth,
			onReset: provider => {
				selector.resetRoundRobin(provider);
				affinity.clearProvider(provider);
			},
		});
		const usageProviders = options.usageProviderResolver ?? defaultUsageProvider;
		const usageCache = new UsageCache(store, pool, provider => usage.providerFor(provider));
		const blocks = new CredentialBlocks({ store, pool, health: blockHealth, usageCache, strategies });
		const refresher = new OAuthRefresher({
			store,
			pool,
			blocks,
			override: options.refreshOAuthCredential,
			overrideMints: options.refreshOAuthCredentialMints,
		});
		const affinity = new SessionAffinity(store, pool, overrides, this.#restrictions);
		const usage = new UsageService({
			store,
			pool,
			overrides,
			refresher,
			cache: usageCache,
			blocks,
			affinity,
			strategies,
			usageProviders,
			fetch: options.usageFetch ?? fetch,
			requestTimeoutMs: options.usageRequestTimeoutMs ?? DEFAULT_USAGE_REQUEST_TIMEOUT_MS,
			requestKey: provider => keys.peek(provider),
			logger:
				options.usageLogger ??
				({
					debug: (message, meta) => logger.debug(message, meta),
					warn: (message, meta) => logger.warn(message, meta),
				} satisfies UsageLogger),
		});
		const selector = new CredentialSelector({
			store,
			pool,
			policies,
			blocks,
			affinity,
			usage,
			refresher,
			strategies,
		});
		const limits = new RateLimits({ store, pool, overrides, blocks, affinity, usage, strategies });
		const keys = new KeyCascade({
			pool,
			overrides,
			selector,
			blocks,
			affinity,
			rotate: (provider, sessionId, rotateOptions) => limits.rotate(provider, sessionId, rotateOptions),
			sourceLabel,
		});
		const oauth = new OAuthAccounts({ pool, overrides, selector, affinity, refresher });

		return {
			pool,
			refresher,
			keys,
			oauth,
			sessions: affinity,
			usage,
			health: new CredentialHealth({
				pool,
				keys,
				policies,
				blocks,
				affinity,
				usage,
				strategies,
			}),
			limits,
			resets: {
				list: async () => [],
				redeem: async ({ target: { provider, accountId, email, orgId } }) => ({
					provider,
					accountId,
					email,
					orgId,
					ok: false,
					code: provider === "openai-codex" || provider === "anthropic" ? "no_account" : "unsupported_provider",
				}),
			},
			blocks,
		};
	}

	close(): void {
		if (this.#modules) retire(this.#modules);
		else this.#store.close();
	}
}

function retire(modules: AuthStorageModules): void {
	modules.refresher.close(() => modules.pool.close());
}
