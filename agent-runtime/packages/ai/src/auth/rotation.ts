import { scheduler } from "node:timers/promises";
import * as AIError from "../error";
import { isUsageLimitOutcome } from "../error/rate-limit";
import type { ServiceTier } from "../types";
import type { CredentialRankingContext, CredentialRankingStrategy } from "../usage";
import type { RankingStrategyResolver } from "../usage/registry";
import { extractProviderRetryHint } from "../utils/retry-after";
import type { SessionAffinity } from "./affinity";
import {
	ACCOUNT_POLICY_BLOCK_SCOPE,
	AUTH_BLOCK_SCOPE,
	type CredentialBlocks,
	credentialBlockScopesForRequest,
	DEFAULT_BLOCK_MS,
	modelAccountPolicyBlockScope,
	modelUsageLimitBlockScope,
	OAUTH_ORG_POLICY_BLOCK_SCOPE,
	providerTypeKey,
	serviceTierBlockScope,
} from "./blocks";
import type { KeyOverrides } from "./cascade";
import type { CredentialPool } from "./pool";
import type { AuthCredentialStore } from "./store";
import {
	type AuthCredential,
	type CredentialRotation,
	type LimitsApi,
	type MarkServiceTierUnavailableOptions,
	type MarkUsageLimitOptions,
	type RotateCredentialOptions,
	type UsageLimitMarkResult,
} from "./types";
import { raceSignal, type UsageService } from "./usage";
import {
	isUsageLimitExhausted,
	isUsageLimitReached,
	scopedUsageLimits,
	usageResetAtMs,
	windowResetAt,
} from "./usage-report";

const SIBLING_UNBLOCK_WAIT_MAX_MS = 5_000;
const SIBLING_UNBLOCK_SLACK_MS = 25;
const OAUTH_ORG_POLICY_BLOCK_MS = 7 * 24 * 60 * 60_000;
const SERVICE_TIER_BLOCK_MS = 30 * 60_000;

type Routing = {
	providerKey: string;
	strategy: CredentialRankingStrategy | undefined;
	rankingContext: CredentialRankingContext;
	blockScope: string | undefined;
	siblingBlockScopes: readonly string[];
};

export interface RateLimitsDeps {
	store: AuthCredentialStore;
	pool: CredentialPool;
	overrides: KeyOverrides;
	blocks: CredentialBlocks;
	affinity: SessionAffinity;
	usage: UsageService;
	strategies: RankingStrategyResolver;
}

/** Usage-limit marking, credential rotation after failures, and service-tier refusals. */
export class RateLimits implements LimitsApi {
	readonly #deps: RateLimitsDeps;
	constructor(deps: RateLimitsDeps) {
		this.#deps = deps;
	}

	#resync(provider: string): void {
		this.#deps.pool.replace(
			provider,
			this.#deps.store.listAuthCredentials(provider).map(r => ({ id: r.id, credential: r.credential })),
		);
	}

	#releaseAffinity(
		provider: string,
		sessionId: string | undefined,
		failed: { type: AuthCredential["type"]; index: number; explicit: boolean },
	): void {
		const sticky = this.#deps.affinity.get(provider, sessionId);
		if (!failed.explicit || (sticky?.type === failed.type && sticky.index === failed.index))
			this.#deps.affinity.clear(provider, sessionId);
	}

	async #matchesKey(cred: AuthCredential, apiKey: string): Promise<boolean> {
		if (cred.type === "api_key") return (await this.#deps.overrides.resolve(cred.key)) === apiKey;
		if (cred.access === apiKey) return true;
		if (!apiKey.startsWith("{")) return false;
		try {
			return (JSON.parse(apiKey) as { token?: unknown }).token === cred.access;
		} catch {
			return false;
		}
	}

	async #resolveTarget(
		provider: string,
		sessionId: string | undefined,
		options?: { credentialId?: number; apiKey?: string; allowStaleOAuthBearer?: boolean },
	): Promise<{ type: AuthCredential["type"]; index: number; explicit: boolean } | undefined> {
		const explicit = options?.credentialId !== undefined || options?.apiKey !== undefined;
		if (explicit) this.#resync(provider);
		const stored = this.#deps.pool.entries(provider);
		if (options?.credentialId !== undefined) {
			const idx = stored.findIndex(e => e.id === options.credentialId);
			if (idx !== -1) return { type: stored[idx]!.credential.type, index: idx, explicit: true };
		}
		if (options?.apiKey !== undefined) {
			for (let i = 0; i < stored.length; i++) {
				if (await this.#matchesKey(stored[i]!.credential, options.apiKey))
					return { type: stored[i]!.credential.type, index: i, explicit: true };
			}
			if (options.allowStaleOAuthBearer && options.credentialId === undefined) {
				const id = this.#deps.pool.idForBearer(provider, options.apiKey);
				const idx = id === undefined ? -1 : stored.findIndex(e => e.id === id && e.credential.type === "oauth");
				if (idx >= 0) return { type: "oauth", index: idx, explicit: true };
			}
		}
		if (explicit) return undefined;
		const session = this.#deps.affinity.get(provider, sessionId);
		return session ? { ...session, explicit: false } : undefined;
	}

	#routing(
		provider: string,
		type: AuthCredential["type"],
		modelId: string | undefined,
		blockScopeOverride?: string,
	): Routing {
		const providerKey = providerTypeKey(provider, type);
		const strategy = this.#deps.strategies(provider);
		const rankingContext: CredentialRankingContext = { modelId };
		const defaultScope = strategy?.blockScope?.(rankingContext);
		const blockScope = blockScopeOverride ?? defaultScope;
		const requestScopes = credentialBlockScopesForRequest(strategy, rankingContext, defaultScope);
		return {
			providerKey,
			strategy,
			rankingContext,
			blockScope,
			siblingBlockScopes:
				blockScopeOverride && !requestScopes.includes(blockScopeOverride)
					? [...requestScopes, blockScopeOverride]
					: requestScopes,
		};
	}

	#siblingAvailability(
		provider: string,
		routing: Routing,
		targetIndex: number,
		siblings: readonly { credential: AuthCredential; index: number }[],
	): { free: true } | { free: false; retryAtMs?: number } {
		const modelPolicyScope = modelAccountPolicyBlockScope(routing.rankingContext.modelId);
		let retryAtMs: number | undefined;
		for (const sibling of siblings) {
			if (sibling.index === targetIndex) continue;
			const until = this.#deps.blocks.blockedUntil(
				provider,
				routing.providerKey,
				sibling.index,
				routing.siblingBlockScopes,
			);
			if (until === undefined) return { free: true };
			if (
				this.#deps.blocks.isScopeBlocked(provider, routing.providerKey, sibling.index, OAUTH_ORG_POLICY_BLOCK_SCOPE)
			)
				continue;
			if (
				modelPolicyScope !== undefined &&
				this.#deps.blocks.isScopeBlocked(provider, routing.providerKey, sibling.index, modelPolicyScope)
			)
				continue;
			if (retryAtMs === undefined || until < retryAtMs) retryAtMs = until;
		}
		return { free: false, retryAtMs };
	}

	async #probeHealableSiblings(
		provider: string,
		routing: Routing,
		siblings: readonly { credential: AuthCredential; index: number }[],
		probe: { baseUrl?: string; signal?: AbortSignal },
	): Promise<boolean> {
		const reports = await raceSignal(
			Promise.all(
				siblings
					.filter(sibling => sibling.credential.type === "oauth")
					.map(sibling =>
						this.#deps.usage.probeBlocked(
							provider,
							routing.providerKey,
							sibling.index,
							sibling.credential,
							routing.siblingBlockScopes,
							probe,
						),
					),
			),
			probe.signal,
			"usage fetch aborted",
		);
		return reports.some(report => report !== undefined);
	}

	async #blockForRotation(
		provider: string,
		sessionId: string | undefined,
		type: AuthCredential["type"],
		targetIndex: number,
		blockedUntil: number,
		routing: Routing,
		providerTimed: boolean,
		probe: { baseUrl?: string; signal?: AbortSignal } = {},
	): Promise<UsageLimitMarkResult> {
		const priorBlockedUntilMs =
			targetIndex >= 0
				? this.#deps.blocks.blockedUntil(provider, routing.providerKey, targetIndex, routing.blockScope)
				: undefined;
		const targetId = targetIndex >= 0 ? this.#deps.pool.entries(provider)[targetIndex]?.id : undefined;
		const priorBlockedUntilTimed =
			targetId !== undefined &&
			priorBlockedUntilMs !== undefined &&
			this.#deps.blocks.isTimed(routing.providerKey, routing.blockScope, targetId, priorBlockedUntilMs);
		if (targetIndex >= 0)
			this.#deps.blocks.mark(
				provider,
				routing.providerKey,
				targetIndex,
				blockedUntil,
				routing.blockScope,
				providerTimed,
			);
		const blockedUntilMs =
			targetIndex >= 0
				? (this.#deps.blocks.blockedUntil(provider, routing.providerKey, targetIndex, routing.blockScope) ??
					blockedUntil)
				: blockedUntil;
		const siblings = this.#deps.pool
			.credentials(provider)
			.map((credential, index) => ({ credential, index }))
			.filter(
				entry =>
					entry.credential.type === type &&
					entry.index !== targetIndex &&
					this.#deps.affinity.allows(provider, sessionId, entry.credential),
			);
		let availability = this.#siblingAvailability(provider, routing, targetIndex, siblings);
		if (!availability.free && (await this.#probeHealableSiblings(provider, routing, siblings, probe))) {
			availability = this.#siblingAvailability(provider, routing, targetIndex, siblings);
		}
		return availability.free
			? { switched: true, blockedUntilMs, priorBlockedUntilMs, priorBlockedUntilTimed }
			: {
					switched: false,
					retryAtMs: availability.retryAtMs,
					blockedUntilMs,
					priorBlockedUntilMs,
					priorBlockedUntilTimed,
				};
	}

	async markReached(
		provider: string,
		sessionId: string | undefined,
		options?: MarkUsageLimitOptions,
	): Promise<UsageLimitMarkResult> {
		await this.#deps.pool.adoptExternalChanges();
		const targetRef = await this.#resolveTarget(provider, sessionId, {
			credentialId: options?.credentialId,
			apiKey: options?.apiKey,
			allowStaleOAuthBearer: true,
		});
		const target = targetRef ? this.#deps.pool.entries(provider)[targetRef.index] : undefined;
		if (!targetRef || !target || target.credential.type !== targetRef.type) return { switched: false };
		const modelLimitScope = options?.modelScoped ? modelUsageLimitBlockScope(options.modelId) : undefined;
		const routing = this.#routing(provider, targetRef.type, options?.modelId, modelLimitScope);
		const requestedBlockedUntilMs = Date.now() + (options?.retryAfterMs ?? DEFAULT_BLOCK_MS);
		let blockedUntil = requestedBlockedUntilMs;
		let providerTimed = options?.providerTimed === true;
		let reportResetAtMs: number | undefined;
		if (routing.strategy && modelLimitScope === undefined) {
			const report = await raceSignal(
				this.#deps.usage.report(provider, target.credential, options),
				options?.signal,
				"usage fetch aborted",
			);
			if (report) {
				const scopedLimits = scopedUsageLimits(routing.strategy, report, routing.rankingContext);
				if (isUsageLimitReached(scopedLimits)) {
					const nowMs = Date.now();
					const resetAtMs = usageResetAtMs(scopedLimits, nowMs);
					if (resetAtMs && resetAtMs > blockedUntil) {
						blockedUntil = resetAtMs;
						providerTimed = true;
					}
					const exhausted = scopedLimits.filter(isUsageLimitExhausted);
					const future = exhausted
						.map(l => windowResetAt(l.window))
						.filter((r): r is number => r !== undefined && r > nowMs);
					if (exhausted.length > 0 && future.length === exhausted.length) reportResetAtMs = Math.max(...future);
				}
			}
		}
		options?.signal?.throwIfAborted();
		const targetIndex = this.#deps.pool
			.entries(provider)
			.findIndex(e => e.id === target.id && e.credential.type === targetRef.type);
		const rotation = await this.#blockForRotation(
			provider,
			sessionId,
			targetRef.type,
			targetIndex,
			blockedUntil,
			routing,
			providerTimed,
			{ baseUrl: options?.baseUrl, signal: options?.signal },
		);
		return { ...rotation, requestedBlockedUntilMs, ...(reportResetAtMs === undefined ? {} : { reportResetAtMs }) };
	}

	async markServiceTierUnavailable(provider: string, options: MarkServiceTierUnavailableOptions): Promise<boolean> {
		const scope = serviceTierBlockScope(options.serviceTier, options.modelId);
		if (!scope) return false;
		const until = Date.now() + (options.retryAfterMs ?? SERVICE_TIER_BLOCK_MS);
		if (options.credentialId === undefined) {
			if (this.#deps.blocks.isUnstoredKeyRefused(provider, scope)) return false;
			this.#deps.blocks.markUnstoredKeyRefused(provider, scope, until);
			return true;
		}
		await this.#deps.pool.adoptExternalChanges();
		const entries = this.#deps.pool.entries(provider);
		const index = entries.findIndex(e => e.id === options.credentialId);
		const entry = entries[index];
		if (!entry) return false;
		const pk = providerTypeKey(provider, entry.credential.type);
		if (this.#deps.blocks.isScopeBlocked(provider, pk, index, scope)) return false;
		this.#deps.blocks.mark(provider, pk, index, until, scope, options.retryAfterMs !== undefined);
		return true;
	}

	async rearmServiceTier(provider: string, serviceTier: ServiceTier, modelId: string): Promise<void> {
		const scope = serviceTierBlockScope(serviceTier, modelId);
		if (!scope) return;
		await this.#deps.pool.adoptExternalChanges();
		this.#deps.blocks.clearServiceTierRefusals(provider, scope);
	}

	async rotate(
		provider: string,
		sessionId: string | undefined,
		options?: RotateCredentialOptions,
	): Promise<CredentialRotation> {
		await this.#deps.pool.adoptExternalChanges();
		const error = options?.error;
		const status = AIError.status(error);
		const message = error instanceof Error ? error.message : typeof error === "string" ? error : undefined;
		if (AIError.isMismatchedModelEntitlementDenial(error, provider, options?.modelId)) return { switched: false };
		const modelPolicy = AIError.isModelEntitlementDenial(error, provider, options?.modelId);
		const accountPolicy = modelPolicy || AIError.isAccountPolicyError(error);
		if (!accountPolicy && (AIError.isUsageLimit(error) || isUsageLimitOutcome(status, message))) {
			const retryAfterMs = extractProviderRetryHint(provider, message, options?.baseUrl);
			const mark = await this.markReached(provider, sessionId, {
				retryAfterMs,
				providerTimed: retryAfterMs !== undefined,
				modelScoped: AIError.isModelScopedLimit(error),
				baseUrl: options?.baseUrl,
				modelId: options?.modelId,
				apiKey: options?.apiKey,
				credentialId: options?.credentialId,
				signal: options?.signal,
			});
			return awaitSiblingUnblock(mark, options?.signal, options?.waitForSibling);
		}
		const targetRef = await this.#resolveTarget(provider, sessionId, {
			credentialId: options?.credentialId,
			apiKey: options?.apiKey,
			allowStaleOAuthBearer: accountPolicy,
		});
		if (accountPolicy) {
			const modelPolicyScope = modelPolicy ? modelAccountPolicyBlockScope(options?.modelId) : undefined;
			if (modelPolicy && !modelPolicyScope) return { switched: false };
			const routing = this.#routing(provider, targetRef?.type ?? "oauth", options?.modelId, modelPolicyScope);
			const poolReason = () => {
				const reason = this.#deps.blocks.describeOrgPolicyPoolExhaustion(
					provider,
					sessionId,
					this.#deps.affinity,
					routing.siblingBlockScopes,
				);
				return reason ? { switched: false, poolUnavailableReason: reason } : { switched: false };
			};
			if (!targetRef) return poolReason();
			const orgPolicy =
				!modelPolicy && targetRef.type === "oauth" && AIError.isAnthropicOAuthOrganizationDenial(provider, error);
			routing.blockScope =
				modelPolicyScope ?? (orgPolicy ? OAUTH_ORG_POLICY_BLOCK_SCOPE : ACCOUNT_POLICY_BLOCK_SCOPE);
			this.#releaseAffinity(provider, sessionId, targetRef);
			const mark = await this.#blockForRotation(
				provider,
				sessionId,
				targetRef.type,
				targetRef.index,
				Date.now() + (orgPolicy ? OAUTH_ORG_POLICY_BLOCK_MS : DEFAULT_BLOCK_MS),
				routing,
				false,
				{ signal: options?.signal },
			);
			const rotation = await awaitSiblingUnblock(mark, options?.signal, options?.waitForSibling);
			return rotation.switched || targetRef.type !== "oauth" ? rotation : poolReason();
		}
		if (!targetRef) return { switched: false };
		const pk = providerTypeKey(provider, targetRef.type);
		const hasSibling = this.#deps.pool
			.credentials(provider)
			.some(
				(c, i) =>
					c.type === targetRef.type &&
					i !== targetRef.index &&
					!this.#deps.blocks.isBlocked(provider, pk, i) &&
					this.#deps.affinity.allows(provider, sessionId, c),
			);
		const target = this.#deps.pool.entries(provider)[targetRef.index];
		this.#releaseAffinity(provider, sessionId, targetRef);
		this.#deps.blocks.mark(provider, pk, targetRef.index, Date.now() + DEFAULT_BLOCK_MS, AUTH_BLOCK_SCOPE);
		if (target && AIError.isInvalidatedOAuthTokenError(error)) {
			const deleted = await this.#deps.pool.disable(
				target.id,
				message ?? "upstream reported invalidated OAuth token",
			);
			if (deleted) this.#resync(provider);
			return { switched: deleted && hasSibling };
		}
		if (target) {
			await this.#deps.pool.reload();
			this.#resync(provider);
		}
		return { switched: hasSibling };
	}
}

async function awaitSiblingUnblock(
	mark: UsageLimitMarkResult,
	signal?: AbortSignal,
	waitForSibling = true,
): Promise<CredentialRotation> {
	if (mark.switched) return { switched: true };
	if (!waitForSibling || mark.retryAtMs === undefined) return { switched: false };
	const waitMs = mark.retryAtMs - Date.now() + SIBLING_UNBLOCK_SLACK_MS;
	if (waitMs > SIBLING_UNBLOCK_WAIT_MAX_MS) return { switched: false };
	if (waitMs > 0) await scheduler.wait(waitMs, { signal });
	return { switched: true, afterSiblingWait: true };
}
