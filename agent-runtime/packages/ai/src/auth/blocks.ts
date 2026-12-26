import { getAgentDbPath, logger, sanitizeText } from "@lina-agent-runtime/utils";
import type { Provider, ServiceTier } from "../types";
import type { CredentialRankingContext, CredentialRankingStrategy, UsageReport } from "../usage";
import type { RankingStrategyResolver } from "../usage/registry";
import type { SessionAffinity } from "./affinity";
import type { CredentialPool } from "./pool";
import { isSqliteCorruptionError, resolveCredentialIdentityKey, USAGE_REPORT_TTL_MS } from "./sqlite-credential-store";
import type { AuthCredentialStore } from "./store";
import type { AuthCredential, BlocksApi, StoredCredentialBlock } from "./types";
import type { UsageCache, UsageRequestDescriptor } from "./usage";
import { isUsageLimitReached, matchesUsageAccount } from "./usage-report";

export const DEFAULT_BLOCK_MS = 60_000;
const BLOCK_RESET_MATCH_TOLERANCE_MS = 60_000;
export const AUTH_BLOCK_SCOPE = "auth";
export const OAUTH_REFRESH_FAILURE_BLOCK_SCOPE = "oauth-refresh-failure";
export const ACCOUNT_POLICY_BLOCK_SCOPE = "account-policy";
export const OAUTH_ORG_POLICY_BLOCK_SCOPE = "oauth-org-policy";
const PROTECTED_BLOCK_SCOPES = [
	AUTH_BLOCK_SCOPE,
	OAUTH_REFRESH_FAILURE_BLOCK_SCOPE,
	ACCOUNT_POLICY_BLOCK_SCOPE,
	OAUTH_ORG_POLICY_BLOCK_SCOPE,
] as const;
const MODEL_POLICY_PREFIX = "model-policy:";
const MODEL_LIMIT_PREFIX = "model-limit:";

export const providerTypeKey = (provider: string, type: AuthCredential["type"]): string => `${provider}:${type}`;
export const scopedBackoffKey = (providerKey: string, scope: string | undefined): string =>
	scope ? `${providerKey}\0${scope}` : providerKey;
const prefixedScope = (prefix: string, id: string | undefined): string | undefined =>
	id && !id.includes("\0") ? `${prefix}${id}` : undefined;
export const modelAccountPolicyBlockScope = (modelId: string | undefined) =>
	prefixedScope(MODEL_POLICY_PREFIX, modelId);
export const modelUsageLimitBlockScope = (modelId: string | undefined) => prefixedScope(MODEL_LIMIT_PREFIX, modelId);
export const serviceTierBlockScope = (serviceTier: ServiceTier | undefined, modelId: string | undefined) =>
	serviceTier ? prefixedScope(`service-tier:${serviceTier}:`, modelId) : undefined;

export function credentialBlockScopesForRequest(
	strategy: CredentialRankingStrategy | undefined,
	ctx: CredentialRankingContext,
	blockScope: string | undefined,
): readonly string[] {
	const scopes = strategy?.blockScopes?.(ctx) ?? (blockScope ? [blockScope] : []);
	const extra = [modelAccountPolicyBlockScope(ctx.modelId), modelUsageLimitBlockScope(ctx.modelId)].filter(
		(s): s is string => s !== undefined && !scopes.includes(s),
	);
	return extra.length ? [...scopes, ...extra] : scopes;
}

const expandScopes = (scope: string | readonly string[] | undefined): string[] => {
	const list = typeof scope === "string" ? [scope] : (scope ?? []);
	return ["", ...PROTECTED_BLOCK_SCOPES, ...list.filter(s => s.length > 0)];
};

type CredentialBackoff = { until: number; timed: boolean; persisted?: boolean; probeAfter?: number };
type PersistedBlockScopes = ReadonlyMap<string, number> | null | undefined;
type ReadResult<T> = { ok: true; value: T } | { ok: false };
export interface UsageLimitBlock {
	credentialId: number;
	modelId?: string;
	blockedUntilMs: number;
}

/** Latch for unrecoverably corrupt persisted block stores, shared with the credential pool. */
export class BlockStoreHealth {
	readonly #sourceLabel: string | undefined;
	#damaged = false;
	constructor(sourceLabel: string | undefined) {
		this.#sourceLabel = sourceLabel;
	}
	get damaged(): boolean {
		return this.#damaged;
	}
	handle(err: unknown): boolean {
		if (!isSqliteCorruptionError(err)) return false;
		if (!this.#damaged) {
			this.#damaged = true;
			const store = this.#sourceLabel ?? `local ${getAgentDbPath()}`;
			logger.error(
				"Persistent credential store is corrupt; cross-process rate-limit persistence is disabled for this process. In-memory backoff still applies. Repair the store with `sqlite3 <path> '.recover'` or delete it to recreate on next login.",
				{ err, store },
			);
		}
		return true;
	}
	assertWritable(): void {
		if (this.#damaged) {
			throw new Error(
				`Persistent credential block store ${this.#sourceLabel ?? `local ${getAgentDbPath()}`} is unavailable after SQLite corruption`,
			);
		}
	}
}

export interface CredentialBlocksDeps {
	store: AuthCredentialStore;
	pool: CredentialPool;
	health: BlockStoreHealth;
	usageCache: UsageCache;
	strategies: RankingStrategyResolver;
}

/** Temporary rate-limit blocks: id-keyed in memory, mirrored to the store. */
export class CredentialBlocks implements BlocksApi {
	readonly #deps: CredentialBlocksDeps;
	#backoff = new Map<string, Map<number, CredentialBackoff>>();
	#unstoredKeyRefusals = new Map<string, number>();

	constructor(deps: CredentialBlocksDeps) {
		this.#deps = deps;
		try {
			this.#deps.store.cleanExpiredCredentialBlocks?.(Date.now());
		} catch (err) {
			this.#deps.health.handle(err);
		}
	}

	#deleteBackoff(key: string, credentialId: number): void {
		const map = this.#backoff.get(key);
		map?.delete(credentialId);
		if (map?.size === 0) this.#backoff.delete(key);
	}

	#readPersistedScopes(credentialId: number, providerKey: string): PersistedBlockScopes {
		const fn = this.#deps.store.getCredentialBlockScopes;
		if (!fn) return undefined;
		if (this.#deps.health.damaged) return null;
		try {
			return fn.call(this.#deps.store, credentialId, providerKey);
		} catch (err) {
			if (!this.#deps.health.handle(err)) {
				logger.debug("Failed to read credential blocks", { err, credentialId, providerKey });
			}
			return null;
		}
	}

	#readPersisted(
		credentialId: number,
		providerKey: string,
		scope: string | undefined,
		scopes: PersistedBlockScopes,
		logFailure = true,
	): ReadResult<number | undefined> {
		if (scopes === null) return { ok: false };
		if (scopes !== undefined) return { ok: true, value: scopes.get(scope ?? "") };
		if (this.#deps.health.damaged) return { ok: false };
		const fn = this.#deps.store.getCredentialBlock;
		if (!fn) return { ok: true, value: undefined };
		try {
			return { ok: true, value: fn.call(this.#deps.store, credentialId, providerKey, scope ?? "") };
		} catch (err) {
			if (!this.#deps.health.handle(err) && logFailure) {
				logger.debug("Failed to read credential block", { err, credentialId, providerKey, scope });
			}
			return { ok: false };
		}
	}

	#getMemoryBlock(key: string, credentialId: number, nowMs: number, scopes: PersistedBlockScopes): number | undefined {
		const block = this.#backoff.get(key)?.get(credentialId);
		if (!block) return undefined;
		// Once mirrored, a shorter or deleted store row supersedes the local entry.
		// Failed reads must never collapse to "row deleted" and clear the local block.
		if (
			block.persisted &&
			!this.#deps.health.damaged &&
			scopes !== null &&
			(scopes !== undefined || this.#deps.store.getCredentialBlock)
		) {
			const sep = key.indexOf("\0");
			const persisted = this.#readPersisted(
				credentialId,
				sep < 0 ? key : key.slice(0, sep),
				sep < 0 ? "" : key.slice(sep + 1),
				scopes,
				false,
			);
			if (persisted.ok && (persisted.value === undefined || persisted.value < block.until)) {
				this.#deleteBackoff(key, credentialId);
				return undefined;
			}
		}
		if (block.until <= nowMs) {
			this.#deleteBackoff(key, credentialId);
			return undefined;
		}
		return block.until;
	}

	#exactUntil(
		credentialId: number,
		providerKey: string,
		scope: string | undefined,
		scopes = this.#readPersistedScopes(credentialId, providerKey),
	): number | undefined {
		const mem = this.#getMemoryBlock(scopedBackoffKey(providerKey, scope), credentialId, Date.now(), scopes);
		const persistedRes = this.#readPersisted(credentialId, providerKey, scope, scopes);
		const persisted = persistedRes.ok ? persistedRes.value : undefined;
		return mem === undefined ? persisted : persisted === undefined ? mem : Math.max(mem, persisted);
	}

	#blockedUntilById(
		credentialId: number,
		providerKey: string,
		scope: string | readonly string[] | undefined,
		scopes: PersistedBlockScopes,
	): number | undefined {
		const nowMs = Date.now();
		let max: number | undefined;
		for (const s of expandScopes(scope)) {
			const persistedRes = this.#readPersisted(credentialId, providerKey, s, scopes);
			for (const v of [
				this.#getMemoryBlock(scopedBackoffKey(providerKey, s || undefined), credentialId, nowMs, scopes),
				persistedRes.ok ? persistedRes.value : undefined,
			]) {
				if (v !== undefined && (max === undefined || v > max)) max = v;
			}
		}
		return max;
	}

	blockedUntil(
		provider: string,
		providerKey: string,
		index: number,
		scope?: string | readonly string[],
	): number | undefined {
		const id = this.#deps.pool.entries(provider)[index]?.id;
		return id === undefined
			? undefined
			: this.#blockedUntilById(id, providerKey, scope, this.#readPersistedScopes(id, providerKey));
	}
	isBlocked(provider: string, providerKey: string, index: number, scope?: string | readonly string[]): boolean {
		return this.blockedUntil(provider, providerKey, index, scope) !== undefined;
	}
	isScopeBlocked(provider: string, providerKey: string, index: number, scope: string): boolean {
		const id = this.#deps.pool.entries(provider)[index]?.id;
		return id !== undefined && this.#exactUntil(id, providerKey, scope) !== undefined;
	}
	isTimed(
		providerKey: string,
		scope: string | readonly string[] | undefined,
		credentialId: number,
		deadline: number,
	): boolean {
		return expandScopes(scope).some(s => {
			const block = this.#backoff.get(scopedBackoffKey(providerKey, s || undefined))?.get(credentialId);
			return block?.until === deadline && block.timed;
		});
	}

	usageLimitBlocks(provider: string): UsageLimitBlock[] {
		const blocks: UsageLimitBlock[] = [];
		for (const { id, credential } of this.#deps.pool.entries(provider)) {
			const pk = providerTypeKey(provider, credential.type);
			const persisted = this.#readPersistedScopes(id, pk);
			const scopes = new Set<string>(persisted?.keys()).add("");
			for (const key of this.#backoff.keys()) if (key.startsWith(`${pk}\0`)) scopes.add(key.slice(pk.length + 1));
			for (const scope of scopes) {
				const modelId = scope.startsWith(MODEL_LIMIT_PREFIX) ? scope.slice(MODEL_LIMIT_PREFIX.length) : undefined;
				if (scope !== "" && modelId === undefined) continue;
				const blockedUntilMs = this.#exactUntil(id, pk, scope, persisted);
				if (blockedUntilMs !== undefined) blocks.push({ credentialId: id, modelId, blockedUntilMs });
			}
		}
		return blocks;
	}

	describeOrgPolicyPoolExhaustion(
		provider: string,
		sessionId: string | undefined,
		affinity: SessionAffinity,
		requestScopes: readonly string[],
	): string | undefined {
		if (!affinity.isRestricted(provider, sessionId)) return undefined;
		const pk = providerTypeKey(provider, "oauth");
		const reasons: string[] = [];
		let hasOrgRejection = false;
		for (const { id, credential } of this.#deps.pool.entries(provider)) {
			if (!affinity.allows(provider, sessionId, credential)) continue;
			const scopes = this.#readPersistedScopes(id, pk);
			const orgRejection = this.#exactUntil(id, pk, OAUTH_ORG_POLICY_BLOCK_SCOPE, scopes);
			const until = orgRejection ?? this.#blockedUntilById(id, pk, requestScopes, scopes);
			if (until === undefined) return undefined;
			const label = sanitizeText(resolveCredentialIdentityKey(provider, credential) ?? `credential ${id}`);
			if (orgRejection !== undefined) {
				hasOrgRejection = true;
				reasons.push(`${label} rejected by org policy`);
			} else {
				const blocked = [
					AUTH_BLOCK_SCOPE,
					OAUTH_REFRESH_FAILURE_BLOCK_SCOPE,
					ACCOUNT_POLICY_BLOCK_SCOPE,
					...requestScopes.filter(s => s.startsWith(MODEL_POLICY_PREFIX)),
				].some(s => this.#exactUntil(id, pk, s, scopes) !== undefined);
				reasons.push(`${label} ${blocked ? "blocked" : "usage-limited"} until ${new Date(until).toISOString()}`);
			}
		}
		return hasOrgRejection
			? `All accounts allowed by the session OAuth account pool for ${provider} are unusable: ${reasons.join("; ")}`
			: undefined;
	}

	mark(
		provider: string,
		providerKey: string,
		index: number,
		blockedUntilMs: number,
		blockScope?: string,
		providerTimed = false,
	): void {
		const credentialId = this.#deps.pool.entries(provider)[index]?.id;
		if (credentialId === undefined) return;
		const key = scopedBackoffKey(providerKey, blockScope);
		this.#getMemoryBlock(key, credentialId, Date.now(), undefined);
		const map = this.#backoff.get(key) ?? new Map<number, CredentialBackoff>();
		const prev = map.get(credentialId);
		const prevUntil = prev?.until ?? 0;
		const until = Math.max(prevUntil, blockedUntilMs);
		const timed =
			blockedUntilMs > prevUntil
				? providerTimed
				: blockedUntilMs === prevUntil
					? Boolean(prev?.timed || providerTimed)
					: Boolean(prev?.timed);
		map.set(credentialId, {
			until,
			timed,
			probeAfter: Math.min(until, Date.now() + USAGE_REPORT_TTL_MS),
		});
		this.#backoff.set(key, map);
		this.#deps.usageCache.invalidate(provider);
		const upsert = this.#deps.store.upsertCredentialBlock;
		if (!upsert || this.#deps.health.damaged) return;
		try {
			upsert.call(this.#deps.store, {
				credentialId,
				providerKey,
				blockScope: blockScope ?? "",
				blockedUntilMs: until,
			});
			const block = map.get(credentialId);
			if (block) block.persisted = true;
		} catch (err) {
			if (!this.#deps.health.handle(err)) {
				logger.debug("Failed to persist credential block", {
					err,
					credentialId,
					provider,
					providerKey,
					blockScope,
					blockedUntilMs: until,
				});
			}
		}
	}

	clearAll(provider: string, credentialId: number): void {
		try {
			this.deleteAll(credentialId);
		} catch (err) {
			logger.debug("Failed to clear persisted credential blocks", { err, provider, credentialId });
		}
		const pk = providerTypeKey(provider, "oauth");
		for (const key of this.#backoff.keys())
			if (key === pk || key.startsWith(`${pk}\0`)) this.#deleteBackoff(key, credentialId);
	}

	clearScope(provider: string, credentialId: number, providerKey: string, blockScope: string | undefined): boolean {
		if (this.#deps.health.damaged) {
			this.#deleteBackoff(scopedBackoffKey(providerKey, blockScope), credentialId);
			return true;
		}
		try {
			this.delete(credentialId, providerKey, blockScope ?? "", false);
			this.#deleteBackoff(scopedBackoffKey(providerKey, blockScope), credentialId);
			return true;
		} catch (err) {
			logger.debug("Failed to clear persisted credential block", { err, provider, credentialId, blockScope });
			return false;
		}
	}

	isUnstoredKeyRefused(provider: string, blockScope: string): boolean {
		const key = `${provider}\0${blockScope}`;
		const until = this.#unstoredKeyRefusals.get(key);
		if (until === undefined) return false;
		if (until > Date.now()) return true;
		this.#unstoredKeyRefusals.delete(key);
		return false;
	}
	markUnstoredKeyRefused(provider: string, blockScope: string, untilMs: number): void {
		this.#unstoredKeyRefusals.set(`${provider}\0${blockScope}`, untilMs);
	}
	clearServiceTierRefusals(provider: string, blockScope: string): void {
		this.#unstoredKeyRefusals.delete(`${provider}\0${blockScope}`);
		for (const entry of this.#deps.pool.entries(provider)) {
			const pk = providerTypeKey(provider, entry.credential.type);
			if (this.#exactUntil(entry.id, pk, blockScope) !== undefined)
				this.clearScope(provider, entry.id, pk, blockScope);
		}
		this.#deps.usageCache.invalidate(provider);
	}
	clearOAuthRefreshFailure(provider: string, credentialId: number): void {
		const pk = providerTypeKey(provider, "oauth");
		if (this.#exactUntil(credentialId, pk, OAUTH_REFRESH_FAILURE_BLOCK_SCOPE) !== undefined) {
			this.clearScope(provider, credentialId, pk, OAUTH_REFRESH_FAILURE_BLOCK_SCOPE);
		}
	}

	#readPersistedReconcileAfter(credentialId: number, providerKey: string, blockScope: string): number {
		if (this.#deps.health.damaged) return 0;
		const fn = this.#deps.store.getCredentialBlockReconcileAfter;
		if (!fn) return 0;
		try {
			return fn.call(this.#deps.store, credentialId, providerKey, blockScope) ?? 0;
		} catch (err) {
			if (!this.#deps.health.handle(err)) {
				logger.debug("Failed to read credential block reconcile-after time", {
					err,
					credentialId,
					providerKey,
					blockScope,
				});
			}
			return 0;
		}
	}

	supportsHealing(provider: Provider): boolean {
		return this.#deps.strategies(provider)?.healableBlockScopes !== undefined;
	}

	canHeal(
		provider: Provider,
		providerKey: string,
		credentialIndex: number,
		blockScopeOrScopes: string | readonly string[] | undefined,
	): boolean {
		if (!this.supportsHealing(provider)) return false;
		const credentialId = this.#deps.pool.entries(provider)[credentialIndex]?.id;
		if (credentialId === undefined) return false;
		const persistedScopes = this.#readPersistedScopes(credentialId, providerKey);
		if (
			PROTECTED_BLOCK_SCOPES.some(
				scope => this.#exactUntil(credentialId, providerKey, scope, persistedScopes) !== undefined,
			)
		)
			return false;
		if (
			!this.#deps.strategies(provider)?.healsGlobalBlocks &&
			this.#blockedUntilById(credentialId, providerKey, undefined, persistedScopes) !== undefined
		)
			return false;
		return this.#blockedUntilById(credentialId, providerKey, blockScopeOrScopes, persistedScopes) !== undefined;
	}

	reconcile(provider: Provider, credentialId: number, report: UsageReport): void {
		const providerKey = providerTypeKey(provider, "oauth");
		const credentialIndex = this.#deps.pool.entries(provider).findIndex(entry => entry.id === credentialId);
		if (credentialIndex < 0) return;
		const strategy = this.#deps.strategies(provider);
		if (!Number.isFinite(report.fetchedAt) || Date.now() - report.fetchedAt > USAGE_REPORT_TTL_MS) return;
		for (const { blockScope, limits, healthy, resetMatchRequired } of strategy?.healableBlockScopes?.(report) ?? []) {
			if (healthy === false || isUsageLimitReached(limits) || (healthy === undefined && limits.length === 0))
				continue;
			if (resetMatchRequired) {
				const blockedUntilMs = this.#exactUntil(credentialId, providerKey, blockScope);
				if (blockedUntilMs === undefined) continue;
				const resetMatchesBlock = limits.some(resetLimit => {
					if (resetLimit.scope.shared !== true) return false;
					const resetsAt = resetLimit.window?.resetsAt;
					return (
						typeof resetsAt === "number" &&
						Number.isFinite(resetsAt) &&
						Math.abs(resetsAt - blockedUntilMs) <= BLOCK_RESET_MATCH_TOLERANCE_MS
					);
				});
				if (!resetMatchesBlock) continue;
			}
			this.#clearHealedBlockScope(provider, providerKey, credentialId, blockScope, report.fetchedAt);
		}
	}

	#clearHealedBlockScope(
		provider: Provider,
		providerKey: string,
		credentialId: number,
		blockScope: string | undefined,
		fetchedAt: number,
	): void {
		const blockedUntilMs = this.#exactUntil(credentialId, providerKey, blockScope);
		if (blockedUntilMs === undefined) return;
		const nowMs = Date.now();
		const scopedProbeAfterMs =
			this.#backoff.get(scopedBackoffKey(providerKey, blockScope))?.get(credentialId)?.probeAfter ?? 0;
		const storeScopedProbeAfterMs = this.#readPersistedReconcileAfter(credentialId, providerKey, blockScope ?? "");
		if (Math.max(scopedProbeAfterMs, storeScopedProbeAfterMs) > Math.min(nowMs, fetchedAt)) return;
		if (!this.clearScope(provider, credentialId, providerKey, blockScope)) return;
		logger.info("Cleared stale usage-limit block after healthy live usage report", {
			credentialId,
			provider,
			blockScope,
			clearedBlockedUntilMs: blockedUntilMs,
		});
	}

	reconcileRequest(request: UsageRequestDescriptor, report: UsageReport): void {
		if (!this.supportsHealing(request.provider)) return;
		const credentialId = this.#deps.pool.findIdForUsageCredential(request.provider, request.credential);
		if (credentialId === undefined) return;
		this.reconcile(request.provider, credentialId, report);
	}

	reconcileReports(reports: UsageReport[]): void {
		const reconciled = new Set<number>();
		for (const report of reports) {
			if (!this.supportsHealing(report.provider)) continue;
			for (const entry of this.#deps.pool.entries(report.provider)) {
				if (entry.credential.type !== "oauth") continue;
				if (!matchesUsageAccount(report, entry.credential, { allowMissingOrg: true })) continue;
				if (reconciled.has(entry.id)) continue;
				reconciled.add(entry.id);
				this.reconcile(report.provider, entry.id, report);
			}
		}
	}

	#mutate(fn: () => void, invalidateProviderKey?: string): void {
		this.#deps.health.assertWritable();
		try {
			fn();
		} catch (err) {
			if (this.#deps.health.handle(err)) this.#deps.health.assertWritable();
			throw err;
		}
		if (invalidateProviderKey) this.#deps.usageCache.invalidateProviderKey(invalidateProviderKey);
		this.#deps.pool.bump("credential-block");
	}

	list(credentialIds: readonly number[]): StoredCredentialBlock[] {
		if (this.#deps.health.damaged) return [];
		const fn = this.#deps.store.listCredentialBlocks;
		if (!fn) return [];
		try {
			return fn.call(this.#deps.store, credentialIds);
		} catch (err) {
			if (this.#deps.health.handle(err)) return [];
			throw err;
		}
	}
	upsert(block: StoredCredentialBlock): void {
		const fn = this.#deps.store.upsertCredentialBlock;
		if (fn) this.#mutate(() => fn.call(this.#deps.store, block), block.providerKey);
	}
	delete(credentialId: number, providerKey: string, blockScope: string, invalidateUsage = true): void {
		const fn = this.#deps.store.deleteCredentialBlock;
		if (!fn) return;
		this.#mutate(
			() => {
				fn.call(this.#deps.store, credentialId, providerKey, blockScope);
				this.#deleteBackoff(scopedBackoffKey(providerKey, blockScope), credentialId);
			},
			invalidateUsage ? providerKey : undefined,
		);
	}
	deleteAll(credentialId: number): void {
		const fn = this.#deps.store.deleteCredentialBlocks;
		if (fn) this.#mutate(() => fn.call(this.#deps.store, credentialId));
	}
}
