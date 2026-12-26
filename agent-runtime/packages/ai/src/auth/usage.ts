import { authPolicyFor } from "@lina-agent-runtime/catalog/compat/auth";
import { $pickenv, logger } from "@lina-agent-runtime/utils";
import { getEnvApiKey } from "../env-api-key";
import * as AIError from "../error";
import { providerPauseReason } from "../registry/oauth";
import type { OAuthCredentials } from "../registry/oauth/types";
import type { Provider } from "../types";
import { resolveUsedFraction } from "../usage";
import type {
	UsageCredential,
	UsageFetchParams,
	UsageHistoryEntry,
	UsageHistoryQuery,
	UsageLimit,
	UsageLogger,
	UsageProvider,
	UsageReport,
} from "../usage";
import { defaultUsageProviders, type RankingStrategyResolver } from "../usage/registry";
import { isRecord } from "../utils";
import type { SessionAffinity } from "./affinity";
import type { CredentialBlocks } from "./blocks";
import type { KeyOverrides } from "./cascade";
import type { CredentialPool } from "./pool";
import { mergeRefreshedOrganizationScope, oauthRefreshSkewMs, type OAuthRefresher } from "./refresh";
import { USAGE_REPORT_TTL_MS } from "./sqlite-credential-store";
import type { AuthCredentialStore } from "./store";
import type { AuthCredential, OAuthCredential, ObservedUsageInput, UsageApi } from "./types";
import {
	blockUsageReports,
	dedupeUsageReports,
	isUsageLimitExhausted,
	scopedUsageLimits,
	usageReportMetadataValue,
	usageReportScopeAccountId,
} from "./usage-report";

export const DEFAULT_USAGE_REQUEST_TIMEOUT_MS = 10_000;
const USAGE_CACHE_PREFIX = "usage_cache:";
const USAGE_REPORT_PREFIX = "report:";
const USAGE_FORCE_PREFIX = "force-refresh:";
const USAGE_HEADER_INGEST_INTERVAL_MS = 60_000;
const USAGE_LAST_GOOD_RETENTION_MS = 24 * 60 * 60_000;
const USAGE_FAILURE_BACKOFF_MS = 10_000;
const USAGE_FORCE_REFRESH_TTL_MS = 5 * 60_000;
const DEFAULT_CLAUDE_API_BASE_URL = "https://api.anthropic.com";

/** Race `promise` against `signal`; the underlying promise stays observed so peers are unaffected. */
export function raceSignal<T>(promise: Promise<T>, signal: AbortSignal | undefined, message: string): Promise<T> {
	if (!signal) return promise;
	if (signal.aborted) {
		void promise.catch(() => {});
		return Promise.reject(new AIError.AbortError(message));
	}
	const abort = Promise.withResolvers<never>();
	const onAbort = (): void => abort.reject(new AIError.AbortError(message));
	signal.addEventListener("abort", onAbort, { once: true });
	return Promise.race([promise, abort.promise]).finally(() => signal.removeEventListener("abort", onAbort));
}

export type UsageRequestDescriptor = {
	provider: Provider;
	credential: UsageCredential;
	baseUrl?: string;
	credentialId?: number;
};
type UsageCacheEntry<T> = { value: T; expiresAt: number };
type ForcedUsageRefresh = { all: boolean; providers: Set<Provider> };
type UsageReportsOptions = {
	provider?: Provider;
	baseUrlResolver?: (provider: Provider) => string | undefined;
	signal?: AbortSignal;
};

function parseEntry<T>(raw: string | null): UsageCacheEntry<T> | undefined {
	if (!raw) return undefined;
	try {
		const parsed = JSON.parse(raw) as { value?: T; expiresAt?: unknown };
		return typeof parsed.expiresAt === "number" && Number.isFinite(parsed.expiresAt)
			? { value: parsed.value as T, expiresAt: parsed.expiresAt }
			: undefined;
	} catch {
		return undefined;
	}
}

function retentionDeadline(value: unknown): number {
	const fetchedAt = isRecord(value) ? value.fetchedAt : undefined;
	return (
		(typeof fetchedAt === "number" && Number.isFinite(fetchedAt) && fetchedAt > 0 ? fetchedAt : Date.now()) +
		USAGE_LAST_GOOD_RETENTION_MS
	);
}

function normalizeClaudeBaseUrl(baseUrl?: string): string {
	if (!baseUrl?.trim()) return DEFAULT_CLAUDE_API_BASE_URL;
	try {
		const url = new URL(baseUrl.trim());
		let path = url.pathname.replace(/\/+$/, "");
		if (path === "/") path = "";
		const lower = path.toLowerCase();
		if (lower.endsWith("/api/oauth")) path = path.slice(0, -10);
		else if (lower.endsWith("/v1")) path = path.slice(0, -3);
		return `${url.origin}${path}`;
	} catch {
		return DEFAULT_CLAUDE_API_BASE_URL;
	}
}

function buildUsageCredential(credential: AuthCredential): UsageCredential {
	if (credential.type === "api_key") return { type: "api_key", apiKey: credential.key };
	const { type: _type, access, refresh, expires, ...meta } = credential;
	return { type: "oauth", accessToken: access, refreshToken: refresh, expiresAt: expires, ...meta };
}

function usageCacheIdentity(credential: UsageCredential): string {
	const parts: string[] = [credential.type];
	const add = (label: string, value: string | undefined) => {
		if (value) parts.push(`${label}:${value}`);
	};
	const accountId = credential.accountId?.trim();
	const email = credential.email?.trim().toLowerCase();
	const orgId = credential.orgId?.trim();
	add("account", accountId);
	add("email", email);
	add("org", orgId);
	add("project", credential.projectId?.trim());
	add("enterprise", credential.enterpriseUrl?.trim().toLowerCase());
	add("region", credential.region);
	add("inference", credential.inferenceRegion);
	add("selected-org", credential.activeOrganizationId);
	// Only hash tokens when no stable account identity exists (avoid cache misses on refresh).
	if (!accountId && !email && !orgId) {
		const secret = credential.apiKey?.trim() || credential.refreshToken?.trim() || credential.accessToken?.trim();
		parts.push(secret ? `secret:${Bun.hash(secret).toString(16)}` : "anonymous");
	}
	return parts.join("|");
}

function mergeRefreshedUsage(credential: UsageCredential, refreshed: OAuthCredentials): UsageCredential {
	return {
		...credential,
		accessToken: refreshed.access,
		refreshToken: refreshed.refresh,
		expiresAt: refreshed.expires,
		accountId: refreshed.accountId ?? credential.accountId,
		projectId: refreshed.projectId ?? credential.projectId,
		email: refreshed.email ?? credential.email,
		enterpriseUrl: refreshed.enterpriseUrl ?? credential.enterpriseUrl,
		apiEndpoint: refreshed.apiEndpoint ?? credential.apiEndpoint,
		kiroProfileArn: refreshed.kiroProfileArn ?? credential.kiroProfileArn,
		...mergeRefreshedOrganizationScope(credential, refreshed),
	};
}

/** Store-backed usage report cache: keys, epochs, force-refresh markers, invalidation. */
export class UsageCache {
	#epoch = 0;
	#refreshEpochs = new Map<Provider, number>();
	#allRefreshEpoch = 0;
	#keysByProvider = new Map<Provider, Set<string>>();
	readonly #store: AuthCredentialStore;
	readonly #pool: CredentialPool;
	readonly #usageProviders: (provider: Provider) => UsageProvider | undefined;

	constructor(
		store: AuthCredentialStore,
		pool: CredentialPool,
		usageProviders: (provider: Provider) => UsageProvider | undefined,
	) {
		this.#store = store;
		this.#pool = pool;
		this.#usageProviders = usageProviders;
		try {
			this.#store.cleanExpiredCache();
		} catch {}
	}

	get epoch(): number {
		return this.#epoch;
	}
	refreshEpoch(provider: Provider): number {
		return this.#allRefreshEpoch + (this.#refreshEpochs.get(provider) ?? 0);
	}
	#bumpRefresh(provider?: Provider): void {
		if (provider === undefined) this.#allRefreshEpoch++;
		else this.#refreshEpochs.set(provider, (this.#refreshEpochs.get(provider) ?? 0) + 1);
	}
	failureKey(reportKey: string): string {
		return `failure:${reportKey}`;
	}
	get<T>(key: string): UsageCacheEntry<T> | undefined {
		return parseEntry<T>(this.#store.getCache(`${USAGE_CACHE_PREFIX}${key}`));
	}
	getStale<T>(key: string): UsageCacheEntry<T> | undefined {
		return parseEntry<T>(this.#store.getCache(`${USAGE_CACHE_PREFIX}${key}`, { includeExpired: true }));
	}
	lastGood(key: string): UsageReport | null {
		const report = this.getStale<UsageReport | null>(key)?.value;
		return report && Date.now() < retentionDeadline(report) ? report : null;
	}
	set<T>(key: string, entry: UsageCacheEntry<T>): void {
		const rawVal = entry.value;
		const value =
			rawVal !== null && typeof rawVal === "object" && "raw" in rawVal
				? (({ raw: _, ...rest }) => rest)(rawVal)
				: rawVal;
		const deadline = value === null ? undefined : retentionDeadline(value);
		const expiresAt = deadline === undefined ? entry.expiresAt : Math.min(entry.expiresAt, deadline);
		this.#store.setCache(
			`${USAGE_CACHE_PREFIX}${key}`,
			JSON.stringify({ value, expiresAt }),
			Math.floor((deadline ?? expiresAt) / 1000),
		);
	}
	deletePrefix(prefix: string): boolean {
		if (!this.#store.deleteCachePrefix) return false;
		this.#store.deleteCachePrefix(`${USAGE_CACHE_PREFIX}${prefix}`);
		return true;
	}
	#providerKey(provider: Provider): string {
		const v = this.#usageProviders(provider)?.cacheVersion;
		return v === undefined ? provider : `${v}:${provider}`;
	}
	#reportBaseUrl(req: Pick<UsageRequestDescriptor, "provider" | "baseUrl">): string {
		if (req.provider !== "anthropic") return req.baseUrl?.trim().replace(/\/+$/, "") || "default";
		const root = normalizeClaudeBaseUrl(req.baseUrl);
		return root === DEFAULT_CLAUDE_API_BASE_URL ? "default" : root;
	}
	throttleKey(req: Pick<UsageRequestDescriptor, "provider" | "baseUrl">): string {
		return `usage-throttle:${this.#providerKey(req.provider)}:${this.#reportBaseUrl(req)}`;
	}
	#forceKey(provider?: Provider): string {
		return provider ? `${USAGE_FORCE_PREFIX}provider:${provider}` : `${USAGE_FORCE_PREFIX}all`;
	}
	markForceRefresh(provider?: Provider): void {
		this.set(this.#forceKey(provider), { value: true, expiresAt: Date.now() + USAGE_FORCE_REFRESH_TTL_MS });
	}
	#hasForceRefresh(provider?: Provider): boolean {
		const entry = this.get<boolean>(this.#forceKey(provider));
		if (entry?.value !== true) return false;
		if (entry.expiresAt > Date.now()) return true;
		this.set(this.#forceKey(provider), { value: null, expiresAt: 0 });
		return false;
	}
	forcedRefresh(requests: readonly UsageRequestDescriptor[]): ForcedUsageRefresh {
		const all = this.#hasForceRefresh();
		const providers = new Set<Provider>(requests.map(r => r.provider));
		if (!all) for (const p of providers) if (!this.#hasForceRefresh(p)) providers.delete(p);
		return { all, providers };
	}
	clearForceRefresh(refresh: ForcedUsageRefresh): void {
		if (refresh.all) this.set(this.#forceKey(), { value: null, expiresAt: 0 });
		for (const p of refresh.providers) this.set(this.#forceKey(p), { value: null, expiresAt: 0 });
	}
	reportKey(request: UsageRequestDescriptor): string {
		const key = `${USAGE_REPORT_PREFIX}${this.#providerKey(request.provider)}:${this.#reportBaseUrl(request)}:${usageCacheIdentity(request.credential)}`;
		const keys = this.#keysByProvider.get(request.provider) ?? new Set<string>();
		keys.add(key);
		this.#keysByProvider.set(request.provider, keys);
		return key;
	}
	reportsKey(requests: readonly UsageRequestDescriptor[]): string {
		return `reports:${Bun.hash(
			requests
				.map(r => `${this.#providerKey(r.provider)}:${this.#reportBaseUrl(r)}:${usageCacheIdentity(r.credential)}`)
				.sort()
				.join("\n"),
		).toString(16)}`;
	}
	#expireKeys(
		provider: Provider,
		baseUrl: string | undefined,
		expiresAt: number,
		mapKey?: (k: string) => string,
	): void {
		const keys = new Set(this.#keysByProvider.get(provider));
		for (const entry of this.#pool.entries(provider)) {
			keys.add(this.reportKey({ provider, credential: buildUsageCredential(entry.credential), baseUrl }));
		}
		for (const key of keys) this.set(mapKey ? mapKey(key) : key, { value: null, expiresAt });
	}
	invalidate(provider: string, baseUrl?: string): void {
		this.#epoch++;
		const expired = Date.now() - 1;
		for (const entry of this.#pool.entries(provider)) {
			if (entry.credential.type !== "oauth") continue;
			const key = this.reportKey({ provider, credential: buildUsageCredential(entry.credential), baseUrl });
			this.set(key, { value: this.getStale<UsageReport | null>(key)?.value ?? null, expiresAt: expired });
		}
	}
	invalidateForProvider(provider: Provider): void {
		this.#epoch++;
		this.#bumpRefresh(provider);
		if (!this.deletePrefix(`${USAGE_REPORT_PREFIX}${this.#providerKey(provider)}:`)) {
			this.#expireKeys(provider, undefined, Date.now() - 1);
		}
	}
	async clearReports(provider: string | undefined, collect: () => Promise<UsageRequestDescriptor[]>): Promise<void> {
		this.#epoch++;
		this.#bumpRefresh(provider);
		const prefix = provider ? `${USAGE_REPORT_PREFIX}${this.#providerKey(provider)}:` : USAGE_REPORT_PREFIX;
		if (!this.deletePrefix(prefix)) {
			for (const req of await collect()) {
				if (!provider || req.provider === provider) this.set(this.reportKey(req), { value: null, expiresAt: 0 });
			}
		}
		this.markForceRefresh(provider);
	}
	invalidateProviderKey(providerKey: string): void {
		if (providerKey.endsWith(":oauth")) this.invalidate(providerKey.slice(0, -6));
	}
}

export interface UsageServiceDeps {
	store: AuthCredentialStore;
	pool: CredentialPool;
	overrides: KeyOverrides;
	refresher: OAuthRefresher;
	cache: UsageCache;
	blocks: CredentialBlocks;
	affinity: SessionAffinity;
	strategies: RankingStrategyResolver;
	usageProviders: (provider: Provider) => UsageProvider | undefined;
	fetch: typeof fetch;
	requestTimeoutMs: number;
	requestKey: (provider: Provider) => Promise<string | undefined>;
	logger: UsageLogger;
}

/** Usage reports: per-credential cached fetches, aggregate reports, header ingestion. */
export class UsageService implements UsageApi {
	readonly #deps: UsageServiceDeps;
	#runtimeOverrides = new Map<Provider, { provider: UsageProvider; apiKey?: string }>();
	#configuredProviders = new Map<Provider, UsageProvider>();
	#requestInFlight = new Map<string, { refreshEpoch: number; promise: Promise<UsageReport | null> }>();
	#headerIngestAt = new Map<string, number>();
	#reportsInFlight = new Map<string, Promise<UsageReport[] | null>>();
	#refreshIntervalMs: number | null = USAGE_REPORT_TTL_MS;
	#offProbedEpochs = new Map<string, number>();
	readonly fetch: typeof fetch;
	readonly logger: UsageLogger;
	readonly requestTimeoutMs: number;

	constructor(deps: UsageServiceDeps) {
		this.#deps = deps;
		this.fetch = deps.fetch;
		this.logger = deps.logger;
		this.requestTimeoutMs = deps.requestTimeoutMs;
	}

	history(_query?: UsageHistoryQuery): UsageHistoryEntry[] {
		return [];
	}
	observe(_entry: ObservedUsageInput): void {}
	canFetchOAuthUsage(provider: Provider): boolean {
		return this.providerFor(provider) !== undefined;
	}
	providerFor(provider: Provider): UsageProvider | undefined {
		if (providerPauseReason(provider) !== undefined) return undefined;
		return (
			this.#runtimeOverrides.get(provider)?.provider ??
			this.#configuredProviders.get(provider) ??
			this.#deps.usageProviders(provider)
		);
	}
	setProvider(provider: Provider, usageProvider: UsageProvider, apiKey?: string): void {
		const before = this.providerFor(provider);
		this.#runtimeOverrides.set(provider, { provider: usageProvider, apiKey });
		if (before !== undefined && before !== usageProvider) this.#deps.cache.invalidateForProvider(provider);
	}
	setRefreshInterval(intervalMs: number | null): void {
		this.#refreshIntervalMs = intervalMs;
	}
	replaceConfiguredProviders(providers: ReadonlyMap<Provider, UsageProvider>): void {
		const prev = this.#configuredProviders;
		for (const p of new Set([...prev.keys(), ...providers.keys()])) {
			if (this.#runtimeOverrides.has(p)) continue;
			const before = prev.get(p) ?? this.#deps.usageProviders(p);
			const after = providers.get(p) ?? this.#deps.usageProviders(p);
			if (before !== undefined && before !== after) this.#deps.cache.invalidateForProvider(p);
		}
		this.#configuredProviders = new Map(providers);
	}
	removeProvider(provider: Provider): void {
		if (!this.#runtimeOverrides.has(provider)) return;
		this.#deps.cache.invalidateForProvider(provider);
		this.#runtimeOverrides.delete(provider);
	}

	async #fetchUncached(request: UsageRequestDescriptor, timeoutMs?: number): Promise<UsageReport | 401 | 403 | null> {
		const impl = this.providerFor(request.provider);
		if (!impl) return null;
		const signal =
			typeof timeoutMs === "number" && Number.isFinite(timeoutMs) && timeoutMs > 0
				? AbortSignal.timeout(timeoutMs)
				: undefined;
		let params: UsageFetchParams = { ...request, accountKey: usageCacheIdentity(request.credential), signal };
		if (
			request.credential.type === "oauth" &&
			request.credential.expiresAt !== undefined &&
			Date.now() + oauthRefreshSkewMs(request.provider) >= request.credential.expiresAt &&
			request.credential.accessToken &&
			request.credential.refreshToken
		) {
			const { type: _, accessToken, refreshToken, expiresAt, apiKey: _k, ...meta } = request.credential;
			const refreshable: OAuthCredential = {
				type: "oauth",
				access: accessToken,
				refresh: refreshToken,
				expires: expiresAt,
				...meta,
			};
			try {
				const credId = this.#deps.pool.findIdForUsageCredential(request.provider, request.credential);
				const refreshed = await this.#deps.refresher.refresh(
					request.provider,
					refreshable,
					credId,
					signal,
					"usage-probe",
				);
				const next = mergeRefreshedUsage(request.credential, refreshed);
				if (credId !== undefined) {
					const cur = this.#deps.pool.entries(request.provider).find(c => c.id === credId)?.credential;
					if (cur?.type === "oauth") {
						this.#deps.pool.replaceById(request.provider, credId, {
							...cur,
							access: next.accessToken ?? cur.access,
							refresh: next.refreshToken ?? cur.refresh,
							expires: next.expiresAt ?? cur.expires,
							accountId: next.accountId ?? cur.accountId,
							projectId: next.projectId ?? cur.projectId,
							email: next.email ?? cur.email,
							enterpriseUrl: next.enterpriseUrl ?? cur.enterpriseUrl,
							apiEndpoint: next.apiEndpoint ?? cur.apiEndpoint,
							kiroProfileArn: next.kiroProfileArn ?? cur.kiroProfileArn,
							orgId: next.orgId,
							orgName: next.orgName,
							region: next.region,
							inferenceRegion: next.inferenceRegion,
							activeOrganizationId: next.activeOrganizationId,
						});
					}
				}
				params = { ...request, credential: next, accountKey: usageCacheIdentity(next), signal };
			} catch (error) {
				if (request.credential.expiresAt <= Date.now() && AIError.isDefinitiveOAuthFailure(error)) {
					this.#deps.cache.set(this.#deps.cache.reportKey(request), { value: null, expiresAt: 0 });
				}
				this.logger?.debug("Usage credential refresh failed, using original credential", {
					provider: request.provider,
					error: String(error),
				});
			}
		}
		if (impl.supports && !impl.supports(params)) return null;
		try {
			const previousReport = this.#deps.cache.getStale<UsageReport | null>(
				this.#deps.cache.reportKey(request),
			)?.value;
			const report = await impl.fetchUsage(params, {
				fetch: this.fetch,
				logger: this.logger,
				onRateLimit: retryAfter => this.#recordRateLimit(request, retryAfter),
				...(previousReport ? { previousReport } : {}),
			});
			if (report && params.credential.orgId !== undefined) {
				const metadata = report.metadata ?? {};
				const needsOrgId = metadata.orgId === undefined;
				const needsOrgName =
					(needsOrgId || metadata.orgId === params.credential.orgId) &&
					params.credential.orgName !== undefined &&
					metadata.orgName === undefined;
				if (needsOrgId || needsOrgName) {
					report.metadata = {
						...metadata,
						...(needsOrgId ? { orgId: params.credential.orgId } : {}),
						...(needsOrgName ? { orgName: params.credential.orgName } : {}),
					};
				}
			}
			return report;
		} catch (error) {
			logger.debug("AuthStorage usage fetch failed", { provider: request.provider, error: String(error) });
			if (error instanceof AIError.ProviderHttpError && (error.status === 401 || error.status === 403)) {
				this.#deps.cache.set(this.#deps.cache.reportKey(request), { value: null, expiresAt: 0 });
				return error.status;
			}
			return null;
		}
	}

	#recordRateLimit(request: UsageRequestDescriptor, retryAfter: string | null): void {
		const key = this.#deps.cache.throttleKey(request);
		const now = Date.now();
		const seconds = Number(retryAfter ?? Number.NaN);
		const headerUntil = Number.isFinite(seconds) ? now + seconds * 1000 : Date.parse(retryAfter ?? "");
		const expiresAt = Math.max(
			now + (this.providerFor(request.provider)?.failureBackoffMs ?? USAGE_FAILURE_BACKOFF_MS),
			Number.isFinite(headerUntil) ? headerUntil : 0,
			this.#deps.cache.get<null>(key)?.expiresAt ?? 0,
		);
		this.#deps.cache.set(key, { value: null, expiresAt });
	}

	#offProbeDue(provider: Provider, cacheKey: string, lastGood: UsageReport | null, now: number): boolean {
		if (this.#requestInFlight.has(cacheKey)) return true;
		if (lastGood?.limits.some(l => isUsageLimitExhausted(l) && (l.window?.resetsAt ?? now) < now)) return true;
		const epoch = this.#deps.cache.refreshEpoch(provider);
		if ((this.#offProbedEpochs.get(cacheKey) ?? 0) >= epoch) return false;
		this.#offProbedEpochs.set(cacheKey, epoch);
		return true;
	}

	async #fetchCached(
		request: UsageRequestDescriptor,
		options: { timeoutMs?: number } = {},
	): Promise<UsageReport | null> {
		const cacheKey = this.#deps.cache.reportKey(request);
		const failureKey = this.#deps.cache.failureKey(cacheKey);
		const now = Date.now();
		const cached = this.#deps.cache.get<UsageReport | null>(cacheKey);
		const interval = this.#refreshIntervalMs;
		if (cached && cached.expiresAt > now && (interval === null || cached.expiresAt - now <= interval))
			return cached.value;
		if (interval === null) {
			const lastGood = this.#deps.cache.lastGood(cacheKey);
			if (!this.#offProbeDue(request.provider, cacheKey, lastGood, now)) return lastGood;
		}
		const failure = this.#deps.cache.get<number | null>(failureKey);
		const throttle = this.#deps.cache.get<null>(this.#deps.cache.throttleKey(request));
		if ((failure && failure.expiresAt > now) || (throttle && throttle.expiresAt > now))
			return this.#deps.cache.lastGood(cacheKey);

		const inFlight = this.#requestInFlight.get(cacheKey);
		if (inFlight) {
			const report = await inFlight.promise;
			return inFlight.refreshEpoch === this.#deps.cache.refreshEpoch(request.provider)
				? report
				: this.#fetchCached(request, options);
		}
		const cacheEpoch = this.#deps.cache.epoch;
		const refreshEpoch = this.#deps.cache.refreshEpoch(request.provider);
		const promise = (async () => {
			const result = await this.#fetchUncached(request, options.timeoutMs);
			const invalidated = cacheEpoch !== this.#deps.cache.epoch;
			if (result !== null && typeof result !== "number") {
				if (invalidated) return result;
				this.#deps.blocks.reconcileRequest(request, result);
				this.#deps.cache.set(cacheKey, {
					value: result,
					expiresAt: Date.now() + (this.#refreshIntervalMs ?? USAGE_REPORT_TTL_MS) * (1 - Math.random() * 0.25),
				});
				return result;
			}
			const impl = this.providerFor(request.provider);
			const lastGood =
				!invalidated && impl?.retainLastGoodOnFailure !== false ? this.#deps.cache.lastGood(cacheKey) : null;
			const backoff = impl?.failureBackoffMs ?? USAGE_FAILURE_BACKOFF_MS;
			const coolDown = Date.now() + backoff + backoff * (Math.random() * 0.5 - 0.25);
			this.#deps.cache.set(failureKey, { value: result, expiresAt: coolDown });
			if (!invalidated) this.#deps.cache.set(cacheKey, { value: lastGood, expiresAt: coolDown });
			return lastGood;
		})().finally(() => this.#requestInFlight.delete(cacheKey));
		this.#requestInFlight.set(cacheKey, { refreshEpoch, promise });
		const report = await promise;
		return refreshEpoch === this.#deps.cache.refreshEpoch(request.provider)
			? report
			: this.#fetchCached(request, options);
	}

	ingestHeaders(
		provider: Provider,
		headers: Record<string, string>,
		options?: { sessionId?: string; baseUrl?: string; responseStatus?: number },
	): boolean {
		const parseHeaders = this.providerFor(provider)?.parseRateLimitHeaders;
		const credential = parseHeaders ? this.#deps.affinity.activeOAuth(provider, options?.sessionId) : undefined;
		if (!parseHeaders || !credential) return false;
		const cacheKey = this.#deps.cache.reportKey({
			provider,
			credential: buildUsageCredential(credential),
			baseUrl: options?.baseUrl,
		});
		const now = Date.now();
		const parsed = parseHeaders(headers, now, { responseStatus: options?.responseStatus });
		if (!parsed) return false;
		const last = this.#headerIngestAt.get(cacheKey);
		if (
			!parsed.limits.some(isUsageLimitExhausted) &&
			last !== undefined &&
			now - last < USAGE_HEADER_INGEST_INTERVAL_MS
		)
			return false;
		const metadata: Record<string, unknown> = { ...parsed.metadata };
		for (const key of ["accountId", "email", "projectId", "orgId", "orgName"] as const) {
			if (credential[key] && metadata[key] === undefined) metadata[key] = credential[key];
		}
		const priorEntry = this.#deps.cache.getStale<UsageReport | null>(cacheKey);
		const prior = priorEntry?.value;
		let merged: UsageReport = { ...parsed, metadata };
		if (prior && Array.isArray(prior.limits)) {
			const byId = new Map(parsed.limits.map(l => [l.id, l]));
			const limits: UsageLimit[] = prior.limits.map(limit => {
				const rep = byId.get(limit.id);
				if (rep) byId.delete(limit.id);
				return rep ?? limit;
			});
			limits.push(...byId.values());
			merged = {
				...prior,
				fetchedAt: now,
				limits,
				metadata: { ...metadata, ...prior.metadata, source: prior.metadata?.source, headersUpdatedAt: now },
			};
		}
		this.#deps.cache.set(cacheKey, { value: merged, expiresAt: Math.max(priorEntry?.expiresAt ?? now - 1, now - 1) });
		this.#headerIngestAt.set(cacheKey, now);
		return true;
	}

	async #collectRequests(
		options?: UsageReportsOptions,
		providerFilter?: ReadonlySet<Provider>,
	): Promise<UsageRequestDescriptor[]> {
		const requests: UsageRequestDescriptor[] = [];
		const push = (impl: UsageProvider, req: UsageRequestDescriptor, credentialId?: number) => {
			if (impl.supports && !impl.supports(req)) return false;
			if (credentialId !== undefined) req.credentialId = credentialId;
			requests.push(req);
			return true;
		};
		const providers =
			providerFilter ??
			new Set<string>([
				...this.#deps.pool.providers(),
				...this.#runtimeOverrides.keys(),
				...this.#configuredProviders.keys(),
				...defaultUsageProviders().map(p => p.id),
			]);
		for (const providerId of providers) {
			const provider = providerId as Provider;
			const impl = this.providerFor(provider);
			if (!impl) continue;
			const baseUrl = options?.baseUrlResolver?.(provider);
			if (impl.usesRequestKey === true) {
				let apiKey: string | undefined;
				try {
					apiKey = await this.#deps.requestKey(provider);
				} catch {
					this.logger?.debug("Usage request key resolution failed", { provider });
					continue;
				}
				if (!apiKey) continue;
				const req: UsageRequestDescriptor = { provider, credential: { type: "api_key", apiKey }, baseUrl };
				for (const entry of this.#deps.pool.entries(providerId)) {
					if (entry.credential.type !== "api_key") continue;
					if (
						entry.credential.key === apiKey ||
						(await this.#deps.overrides.resolve(entry.credential.key)) === apiKey
					) {
						req.credentialId = entry.id;
						break;
					}
				}
				push(impl, req);
				continue;
			}
			const runtimeKey = this.#deps.overrides.runtimeKey(providerId);
			const configKey = this.#deps.overrides.configKey(providerId);
			const oauthTokenEnv = authPolicyFor(providerId)?.oauthTokenEnv;
			let entries = this.#deps.pool.entries(providerId);
			if (entries.length > 0 && !runtimeKey && configKey === undefined) {
				const deduped = await this.#deps.pool.pruneDuplicates(providerId, entries);
				if (deduped.length !== entries.length) this.#deps.pool.replace(providerId, deduped);
				entries = deduped;
			}
			if (runtimeKey || configKey !== undefined || (!oauthTokenEnv && entries.length === 0)) {
				if (
					configKey !== undefined &&
					!this.#runtimeOverrides.has(provider) &&
					!this.#configuredProviders.has(provider)
				)
					continue;
				const extKey = this.#runtimeOverrides.get(provider)?.apiKey;
				const apiKey = runtimeKey
					? runtimeKey
					: configKey !== undefined
						? await this.#deps.overrides.resolve(configKey)
						: ((extKey ? await this.#deps.overrides.resolve(extKey) : undefined) ?? getEnvApiKey(providerId));
				if (apiKey) push(impl, { provider, credential: { type: "api_key", apiKey }, baseUrl });
				continue;
			}
			if (oauthTokenEnv) {
				let anyOAuth = false;
				for (const entry of entries) {
					if (
						entry.credential.type === "oauth" &&
						push(impl, { provider, credential: buildUsageCredential(entry.credential), baseUrl }, entry.id)
					) {
						anyOAuth = true;
					}
				}
				const token = $pickenv(...oauthTokenEnv);
				if (!anyOAuth && token)
					push(impl, { provider, credential: { type: "oauth", accessToken: token }, baseUrl });
				continue;
			}
			for (const entry of entries) {
				if (entry.credential.type === "api_key") {
					const apiKey = await this.#deps.overrides.resolve(entry.credential.key);
					if (apiKey) push(impl, { provider, credential: { type: "api_key", apiKey }, baseUrl }, entry.id);
				} else {
					push(impl, { provider, credential: buildUsageCredential(entry.credential), baseUrl }, entry.id);
				}
			}
		}
		return requests;
	}

	async probeBlocked(
		provider: Provider,
		providerKey: string,
		credentialIndex: number,
		credential: AuthCredential,
		blockScopes: string | readonly string[] | undefined,
		options?: { baseUrl?: string; signal?: AbortSignal },
	): Promise<UsageReport | null | undefined> {
		if (!this.#deps.blocks.canHeal(provider, providerKey, credentialIndex, blockScopes)) return undefined;
		return this.report(provider, credential, { ...options, timeoutMs: this.requestTimeoutMs });
	}

	async report(
		provider: Provider,
		credential: AuthCredential,
		options?: { baseUrl?: string; timeoutMs?: number; signal?: AbortSignal },
	): Promise<UsageReport | null> {
		if (providerPauseReason(provider) !== undefined) return null;
		const usageCred = buildUsageCredential(credential);
		if (credential.type === "api_key") {
			const resolved = await this.#deps.overrides.resolve(credential.key);
			if (!resolved) return null;
			usageCred.apiKey = resolved;
		}
		return this.#fetchCached(
			{ provider, credential: usageCred, baseUrl: options?.baseUrl },
			{ timeoutMs: options?.timeoutMs ?? this.requestTimeoutMs },
		);
	}

	reportingModelIds(provider: Provider, modelIds: readonly string[], reports: readonly UsageReport[]): string[] {
		const strategy = this.#deps.strategies(provider);
		const providerReports = reports.filter(r => r.provider === provider);
		if (!providerReports.length) return [];
		const out: string[] = [];
		for (const modelId of new Set(modelIds)) {
			if (
				providerReports.some(report => {
					const limits = strategy
						? scopedUsageLimits(strategy, report, { modelId })
						: report.limits.filter(l => l.scope.shared === true || l.scope.modelId === modelId);
					return limits.some(l => isUsageLimitExhausted(l) || resolveUsedFraction(l) !== undefined);
				})
			) {
				out.push(modelId);
			}
		}
		return out;
	}

	async reports(options?: UsageReportsOptions): Promise<UsageReport[] | null> {
		const requests = await this.#collectRequests(
			options,
			options?.provider !== undefined ? new Set([options.provider]) : undefined,
		);
		let fetched: UsageReport[] = [];
		if (requests.length > 0) {
			const forced = this.#deps.cache.forcedRefresh(requests);
			const epoch = this.#deps.cache.epoch;
			const key = `${this.#deps.cache.reportsKey(requests)}\0${epoch}`;
			let promise = this.#reportsInFlight.get(key);
			if (!promise) {
				promise = (async () => {
					const tails = new Map<Provider, Promise<void>>();
					const results = await Promise.all(
						requests.map(req => {
							if (!forced.providers.has(req.provider))
								return this.#fetchCached(req, { timeoutMs: this.requestTimeoutMs });
							const cur = (tails.get(req.provider) ?? Promise.resolve()).then(() =>
								this.#fetchCached(req, { timeoutMs: this.requestTimeoutMs }),
							);
							tails.set(
								req.provider,
								cur.then(
									() => undefined,
									() => undefined,
								),
							);
							return cur;
						}),
					);
					const tagged = results
						.map((r, i) =>
							!r ||
							requests[i]!.credentialId === undefined ||
							r.metadata?.credentialId === requests[i]!.credentialId
								? r
								: { ...r, metadata: { ...r.metadata, credentialId: requests[i]!.credentialId } },
						)
						.filter((r): r is UsageReport => r !== null);
					const deduped = dedupeUsageReports(tagged, this.logger);
					this.logger?.debug("Usage fetch resolved", {
						reports: deduped.map(r => ({
							provider: r.provider,
							limits: r.limits.length,
							account:
								usageReportMetadataValue(r, "email") ??
								usageReportMetadataValue(r, "accountId") ??
								usageReportScopeAccountId(r),
						})),
					});
					if (epoch === this.#deps.cache.epoch) this.#deps.cache.clearForceRefresh(forced);
					return deduped;
				})().finally(() => this.#reportsInFlight.delete(key));
				this.#reportsInFlight.set(key, promise);
			}
			fetched = (await raceSignal(promise, options?.signal, "usage fetch aborted")) ?? [];
		}
		// Copy before pushing block reports so concurrent callers sharing the in-flight promise never mutate each other's result.
		const reports = [...fetched];
		const reported = new Set(reports.map(r => r.provider));
		const nowMs = Date.now();
		for (const provider of this.#deps.pool.providers()) {
			if (
				(options?.provider !== undefined && provider !== options.provider) ||
				reported.has(provider) ||
				this.providerFor(provider)
			)
				continue;
			reports.push(
				...blockUsageReports(
					provider,
					this.#deps.pool.entries(provider),
					this.#deps.blocks.usageLimitBlocks(provider),
					nowMs,
				),
			);
		}
		return reports;
	}

	async invalidate(provider?: string): Promise<void> {
		await this.#deps.cache.clearReports(provider, () => this.#collectRequests());
	}
}
