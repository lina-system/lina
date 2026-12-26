import type { ApiKeyResolver, ResolvedApiKey } from "../auth-retry";
import type { SessionCredential } from "./affinity";
import type {
	OAuthAuthInfo,
	OAuthController,
	OAuthCredentials,
	OAuthPrompt,
	OAuthProviderId,
} from "../registry/oauth/types";
import type { Provider, ServiceTier } from "../types";
import type {
	ClientUsageIdentity,
	CredentialRankingStrategy,
	UsageHistoryEntry,
	UsageHistoryQuery,
	UsageLogger,
	UsageProvider,
	UsageReport,
	UsageResetCredit,
	UsageResetCredits,
} from "../usage";

/** Default remaining quota protected for accounts without an explicit policy override. */
export const DEFAULT_USAGE_RESERVE_PCT = 10;

export type ApiKeyCredential = { type: "api_key"; key: string; source?: "login" };
export type OAuthCredential = { type: "oauth" } & OAuthCredentials;
export type AuthCredential = ApiKeyCredential | OAuthCredential;
export type AuthCredentialEntry = AuthCredential | AuthCredential[];
export type AuthStorageData = Record<string, AuthCredentialEntry>;

export interface AuthAccountSelector {
	readonly email?: string;
	readonly accountId?: string;
	readonly projectId?: string;
	/** Optional organization/workspace qualifier; not a base identity by itself. */
	readonly orgId?: string;
}

export interface AuthAccountPolicy {
	readonly provider: string;
	readonly account: AuthAccountSelector;
	/** Higher values win after hard, plan, reserve and hot-window safety checks, and ahead of missing usage reports. */
	readonly priority?: number;
	readonly reservePct?: number;
	/** Remaining quota percentage, above reserve, at which this account takes back lower-priority warm pins. */
	readonly reclaimAbovePct?: number;
}

export type AuthAccountPolicies = readonly AuthAccountPolicy[];

/** Cascade leg supplying a provider's active credential, highest precedence first (runtime -> config -> OAuth -> login key -> env -> stored key). */
export type CredentialOriginKind = "runtime" | "config" | "oauth" | "api_key" | "env";

export interface CredentialOrigin {
	kind: CredentialOriginKind;
	envVar?: string;
}

export interface StoredAuthCredential {
	id: number;
	provider: string;
	credential: AuthCredential;
	disabledCause: string | null;
}

export interface StoredCredentialBlock {
	credentialId: number;
	/** `${provider}:${credentialType}` — matches AuthStorage's in-memory providerKey. */
	providerKey: string;
	/** Block scope (e.g. "tier:fable"); empty string = unscoped. Never NUL-delimited. */
	blockScope: string;
	blockedUntilMs: number;
	updatedAtMs?: number;
}

/** Non-secret identity slice of a soft-disabled credential tombstone. */
export interface DisabledCredentialSummary {
	id: number;
	provider: string;
	type: AuthCredential["type"];
	email?: string;
	accountId?: string;
	orgId?: string;
	orgName?: string;
	cause: string;
	disabledAtMs?: number;
}

/** Sentinel placed in OAuth `refresh` fields so refresh secrets never leave the backing store/broker. */
export const REMOTE_REFRESH_SENTINEL = "__remote__" as const;
export type RemoteRefreshSentinel = typeof REMOTE_REFRESH_SENTINEL;

export type RemoteOAuthCredential = Omit<OAuthCredential, "refresh" | "kiroClientSecret" | "dpopKey"> & {
	refresh: RemoteRefreshSentinel;
	kiroClientSecret?: never;
	dpopKey?: never;
};

export type SnapshotCredential = ApiKeyCredential | RemoteOAuthCredential;

export interface AuthCredentialSnapshotEntry {
	id: number;
	provider: string;
	credential: SnapshotCredential;
	identityKey: string | null;
}

export interface AuthCredentialSnapshot {
	generation: number;
	generatedAt: number;
	credentials: AuthCredentialSnapshotEntry[];
}

export interface CredentialDisabledEvent {
	provider: string;
	disabledCause: string;
	credentialId?: number;
	email?: string;
	accountId?: string;
	orgId?: string;
	orgName?: string;
}

/** `usage-probe` is advisory: a definitive refresh failure never disables the credential. */
export type OAuthRefreshReason = "auth-recovery" | "usage-probe";

export type AuthStorageOptions = {
	usageProviderResolver?: (provider: Provider) => UsageProvider | undefined;
	rankingStrategyResolver?: (provider: Provider) => CredentialRankingStrategy | undefined;
	accountPolicies?: AuthAccountPolicies;
	defaultReservePct?: number;
	usageFetch?: typeof fetch;
	copilotBillingProbe?: boolean;
	usageRequestTimeoutMs?: number;
	usageLogger?: UsageLogger;
	configValueResolver?: (config: string) => Promise<string | undefined>;
	/** Optional abort signal to cancel waiting while opening the backing credential store. */
	signal?: AbortSignal;
	/** Fired on automatic disables only, never user-initiated `remove()` or duplicate pruning. */
	onCredentialDisabled?: (event: CredentialDisabledEvent) => void | Promise<void>;
	refreshOAuthCredential?: (
		provider: Provider,
		credentialId: number,
		credential: OAuthCredential,
		signal?: AbortSignal,
		reason?: OAuthRefreshReason,
	) => Promise<OAuthCredentials>;
	/** Set when `refreshOAuthCredential` exchanges tokens locally so its mints count for auth-recovery reuse. */
	refreshOAuthCredentialMints?: boolean;
	sourceLabel?: string;
};

export interface UsageLimitMarkResult {
	switched: boolean;
	retryAtMs?: number;
	blockedUntilMs?: number;
	/** Initial deadline before usage-report correction and longest-wins merging (`Math.max` masks shorter priors). */
	requestedBlockedUntilMs?: number;
	/** Pre-existing block deadline before this mark; callers keeping an authoritative report window must still honor timed priors. */
	priorBlockedUntilMs?: number;
	/** True only for provider-stated timing (parsed hint or report reset), never heuristic guesses or untimed persisted blocks. */
	priorBlockedUntilTimed?: boolean;
	/** Present only when every exhausted window in the usage report carries a future reset (heuristic alone never authorizes a wait). */
	reportResetAtMs?: number;
}

export type ModelUsageHealthState = "healthy" | "reserve" | "depleted" | "unknown";

export interface ModelUsageAccountHealth {
	credentialId: number;
	credentialType: AuthCredential["type"];
	selected?: true;
	state: ModelUsageHealthState;
	remainingFraction?: number;
	resetsAt?: number;
}

export interface ModelUsageHealth {
	state: ModelUsageHealthState;
	accounts: ModelUsageAccountHealth[];
}

export interface ModelUsageHealthOptions {
	modelId?: string;
	sessionId?: string;
	baseUrl?: string;
	reserveFraction: number;
	signal?: AbortSignal;
}

export type AuthApiKeyOptions = {
	baseUrl?: string;
	modelId?: string;
	/** {@link oauthAccountKey}s known to serve `modelId` from discovery. */
	accountIds?: readonly string[];
	serviceTier?: ServiceTier;
	serviceTierAccounts?: Readonly<Record<string, boolean>>;
	signal?: AbortSignal;
	/** Bypass the not-yet-expired short-circuit to re-mint the session-preferred OAuth token. */
	forceRefresh?: boolean;
	refreshReason?: OAuthRefreshReason;
	/** Rejected 401 token; refresh adopts a stored token that differs instead of re-exchanging (avoids revoking single-use peers). */
	rejectedAccessToken?: string;
	recordAffinity?: boolean;
};

/** Same precedence as the credential store's identity key: accountId -> email -> projectId. */
export function oauthAccountKey(identity: {
	accountId?: string;
	email?: string;
	projectId?: string;
}): string | undefined {
	return identity.accountId ?? identity.email ?? identity.projectId;
}

export interface OAuthRequestIdentity {
	accountId?: string;
	orgId?: string;
	region?: string;
	inferenceRegion?: "global" | "eu" | "us";
}

export interface OAuthAccess {
	accessToken: string;
	credentialId?: number;
	accountId?: string;
	email?: string;
	projectId?: string;
	enterpriseUrl?: string;
	apiEndpoint?: string;
	orgId?: string;
	orgName?: string;
	region?: string;
	inferenceRegion?: "global" | "eu" | "us";
}

export interface OAuthLoginIdentity {
	type: "oauth" | "api_key";
	email?: string;
	accountId?: string;
	orgId?: string;
	orgName?: string;
	accessOff?: boolean;
}

export interface OAuthAccessFailure {
	credentialId?: number;
	accountId?: string;
	email?: string;
	projectId?: string;
	enterpriseUrl?: string;
	apiEndpoint?: string;
	orgId?: string;
	orgName?: string;
	error: string;
}

export interface OAuthAccountIdentity {
	accountId?: string;
	email?: string;
	projectId?: string;
	orgId?: string;
	orgName?: string;
}

export type OAuthAccessResolution = ({ ok: true; apiKey: string } & OAuthAccess) | ({ ok: false } & OAuthAccessFailure);

export interface OAuthAccountSummary {
	position: number;
	credentialId: number;
	accountId?: string;
	email?: string;
	projectId?: string;
	enterpriseUrl?: string;
	orgId?: string;
	orgName?: string;
	active: boolean;
	lastUsedAtMs?: number;
}

export interface StoredOAuthRefreshOptions<T extends OAuthCredential = OAuthCredential> {
	credentialId?: number;
	observedCredential?: T;
	credentialFromRow: (credential: OAuthCredential) => T | undefined;
	forceRefresh?: boolean;
	/** Adopts a still-fresh stored row whose access token differs from this rejected token. */
	rejectedAccess?: string;
	canRefresh?: (credential: T) => boolean;
	refreshSkewMs?: number;
	signal?: AbortSignal;
	keepCredentialOnRefreshFailure?: boolean | ((error: unknown) => boolean);
	onRefreshFailure?: (error: unknown) => void;
	refreshTimeoutMs?: number;
	refresh: (credential: T, signal?: AbortSignal) => Promise<OAuthCredentials>;
	mergeRefreshedCredential?: (credential: T, refreshed: OAuthCredentials) => T;
	isDefinitiveFailure?: (error: unknown) => boolean;
	disabledCause?: (error: unknown) => string;
}

export interface StoredOAuthRefreshResult<T extends OAuthCredential = OAuthCredential> {
	credential: T | undefined;
	refreshed: boolean;
	removed: boolean;
}

export interface ResetCreditTarget {
	provider: string;
	credentialId: number;
	creditId?: string;
	accountId?: string;
	email?: string;
	orgId?: string;
}

export interface ResetCreditRedeemOutcome {
	ok: boolean;
	code: string;
	provider?: string;
	accountId?: string;
	email?: string;
	orgId?: string;
	reason?: string;
	cleared?: string[];
	creditId?: string;
}

export interface ResetCreditAccountStatus extends UsageResetCredits {
	provider: string;
	report?: UsageReport;
	retryAfterMs?: number;
	credentialId: number;
	accountId?: string;
	email?: string;
	orgId?: string;
	orgName?: string;
	credits: UsageResetCredit[];
	active: boolean;
	error?: string;
}

export interface AuthSourceOptions {
	/** `"dedicated"` ignores cross-provider aliases; `"none"` ignores env vars entirely. */
	env?: "dedicated" | "aliases" | "none";
}

export interface AuthPeekOptions {
	/** Fall back to an expired OAuth access token (offline cache lookups only, never sent). */
	includeExpired?: boolean;
}

export interface AuthSource extends CredentialOrigin {
	/** False when backed only by an ambient AUTHENTICATED_SENTINEL source (AWS profile, ADC). */
	concrete: boolean;
}

export type ObservedUsageInput = {
	provider: Provider;
	model: string;
	usage: {
		input: number;
		output: number;
		cacheRead: number;
		cacheWrite: number;
	};
	costUsd?: number;
	at?: number;
	client?: ClientUsageIdentity;
};

export type MarkUsageLimitOptions = {
	retryAfterMs?: number;
	providerTimed?: boolean;
	/** Block only `modelId` on this credential instead of the entire account. */
	modelScoped?: boolean;
	baseUrl?: string;
	modelId?: string;
	apiKey?: string;
	credentialId?: number;
	signal?: AbortSignal;
};

export type MarkServiceTierUnavailableOptions = {
	credentialId?: number;
	serviceTier: ServiceTier;
	modelId: string;
	retryAfterMs?: number;
};

export type RotateCredentialOptions = {
	error?: unknown;
	modelId?: string;
	baseUrl?: string;
	apiKey?: string;
	credentialId?: number;
	signal?: AbortSignal;
	waitForSibling?: boolean;
};

export interface CredentialRotation {
	switched: boolean;
	/** True when rotation waited out a sibling's short block so attempted-bearer dedupe allows it once. */
	afterSiblingWait?: boolean;
	poolUnavailableReason?: string;
}

export type ListResetCreditsOptions = {
	provider?: string;
	sessionId?: string;
	baseUrlResolver?: (provider: string) => string | undefined;
	signal?: AbortSignal;
};

export type RedeemResetCreditOptions = {
	target: ResetCreditTarget;
	baseUrlResolver?: (provider: string) => string | undefined;
	signal?: AbortSignal;
};

export type OAuthLoginController = OAuthController & {
	onAuth: (info: OAuthAuthInfo) => void;
	onPrompt: (prompt: OAuthPrompt) => Promise<string>;
};

export interface CredentialsApi {
	readonly generation: number;
	/** Replays buffered disable events once on empty -> non-empty subscriber transition. */
	onDisabled(listener: (event: CredentialDisabledEvent) => void | Promise<void>): () => void;
	reload(): Promise<void>;
	poll(): Promise<boolean>;
	revalidate(): Promise<void>;
	get(provider: string): AuthCredential | undefined;
	all(): AuthStorageData;
	list(provider?: string): StoredAuthCredential[];
	has(provider: string): boolean;
	hasOAuth(provider: string): boolean;
	hasSubscription(provider: string): boolean;
	getOAuth(provider: string): OAuthCredential | undefined;
	set(provider: string, credential: AuthCredentialEntry): Promise<void>;
	upsert(provider: string, credential: AuthCredential): Promise<AuthCredentialSnapshotEntry[]>;
	remove(provider: string): Promise<void>;
	removeById(provider: string, credentialId: number): Promise<boolean>;
	disable(id: number, disabledCause: string): Promise<boolean>;
	snapshot(): AuthCredentialSnapshot;
}

export interface KeysApi {
	/** Precedence: runtime -> config -> OAuth -> login API key -> env -> stored API key. */
	get(provider: string, sessionId?: string, options?: AuthApiKeyOptions): Promise<string | undefined>;
	/** Like `get`, but rejects with `OAuthRefreshUnavailableError` on transient refresh failure. */
	getWithCredential(
		provider: string,
		sessionId?: string,
		options?: AuthApiKeyOptions,
	): Promise<ResolvedApiKey | undefined>;
	peek(provider: string, options?: AuthPeekOptions): Promise<string | undefined>;
	source(provider: string, options?: AuthSourceOptions): AuthSource | undefined;
	/** True when the provider holds only an empty-fallback keyless-mode marker (configured-but-keyless, like `auth: none`). */
	keyless(provider: string): boolean;
	setRuntime(provider: string, apiKey: string): void;
	removeRuntime(provider: string): void;
	/** `fallback: true` ranks below stored OAuth and `/login` credentials. */
	setConfig(provider: string, apiKeyConfig: string, options?: { fallback?: boolean }): void;
	removeConfig(provider: string): void;
	clearConfig(): void;
	setResolver(resolver: (config: string) => Promise<string | undefined>): void;
	resolver(provider: string, options?: { sessionId?: string; baseUrl?: string; modelId?: string }): ApiKeyResolver;
}

export interface OAuthRefreshByIdOptions {
	reuseRecentMint?: boolean;
	reason?: OAuthRefreshReason;
	rejectedAccess?: string;
}

export interface OAuthApi {
	login(provider: OAuthProviderId, ctrl: OAuthLoginController): Promise<OAuthLoginIdentity | undefined>;
	access(provider: string, sessionId?: string, options?: AuthApiKeyOptions): Promise<OAuthAccess | undefined>;
	accessAll(provider: string, options?: AuthApiKeyOptions): Promise<OAuthAccessResolution[]>;
	accounts(provider: string, sessionId?: string): OAuthAccountSummary[];
	identity(provider: string, sessionId?: string): OAuthAccountIdentity | undefined;
	refresh(id: number, signal?: AbortSignal, options?: OAuthRefreshByIdOptions): Promise<AuthCredentialSnapshotEntry>;
	refreshStored<T extends OAuthCredential = OAuthCredential>(
		provider: string,
		options: StoredOAuthRefreshOptions<T>,
	): Promise<StoredOAuthRefreshResult<T>>;
}

export type SessionRestrictionLease = symbol;

export interface SessionsApi {
	/** Explicit user pin (never evicted by ranking/reserve); `restoredAtMs` restores automatic affinity keeping warm-window TTL semantics. */
	pin(provider: string, sessionId: string, credentialId: number, options?: { restoredAtMs?: number }): boolean;
	inherit(
		sourceSessionId: string,
		targetSessionId: string,
		include?: (provider: string, explicit: boolean) => boolean,
	): number;
	/** Restricts `sessionId` to listed identity keys (fallback/rotation/overrides never leave the list); never evicted and not copied by `inherit`. */
	restrict(provider: string, sessionId: string, identityKeys: readonly string[]): SessionRestrictionLease;
	unrestrict(provider: string, sessionId: string, lease: SessionRestrictionLease): void;
	permits(provider: string, sessionId: string, credentialId: number): boolean;
	release(provider: string, sessionId: string): boolean;
	sticky?(provider: string, sessionId: string | undefined): SessionCredential | undefined;
}

export interface UsageApi {
	reports(options?: {
		provider?: Provider;
		baseUrlResolver?: (provider: Provider) => string | undefined;
		signal?: AbortSignal;
	}): Promise<UsageReport[] | null>;
	ingestHeaders(
		provider: Provider,
		headers: Record<string, string>,
		options?: { sessionId?: string; baseUrl?: string; responseStatus?: number },
	): boolean;
	invalidate(provider?: string, signal?: AbortSignal): Promise<void>;
	history(query?: UsageHistoryQuery): UsageHistoryEntry[];
	observe(entry: ObservedUsageInput): void;
	providerFor(provider: Provider): UsageProvider | undefined;
	reportingModelIds(provider: Provider, modelIds: readonly string[], reports: readonly UsageReport[]): string[];
	setProvider(provider: Provider, usageProvider: UsageProvider, apiKey?: string): void;
	/** `null` turns polling off so reads serve the last known report until invalidate/reset/window expiry. */
	setRefreshInterval(intervalMs: number | null): void;
	removeProvider(provider: Provider): void;
	replaceConfiguredProviders(providers: ReadonlyMap<Provider, UsageProvider>): void;
}

export interface HealthApi {
	model(provider: Provider, options: ModelUsageHealthOptions): Promise<ModelUsageHealth>;
}

export interface LimitsApi {
	markReached(
		provider: string,
		sessionId: string | undefined,
		options?: MarkUsageLimitOptions,
	): Promise<UsageLimitMarkResult>;
	rotate(
		provider: string,
		sessionId: string | undefined,
		options?: RotateCredentialOptions,
	): Promise<CredentialRotation>;
	markServiceTierUnavailable(provider: string, options: MarkServiceTierUnavailableOptions): Promise<boolean>;
	rearmServiceTier(provider: string, serviceTier: ServiceTier, modelId: string): Promise<void>;
}

export interface ResetsApi {
	list(options?: ListResetCreditsOptions): Promise<ResetCreditAccountStatus[]>;
	redeem(options: RedeemResetCreditOptions): Promise<ResetCreditRedeemOutcome>;
}

export interface BlocksApi {
	list(credentialIds: readonly number[]): StoredCredentialBlock[];
	upsert(block: StoredCredentialBlock): void;
	delete(credentialId: number, providerKey: string, blockScope: string): void;
	deleteAll(credentialId: number): void;
}
