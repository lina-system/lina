import type { Provider } from "../types";
import { isWithinUsageReserve, resolveUsedFraction } from "../usage";
import type { CredentialRankingContext, UsageReport } from "../usage";
import type { RankingStrategyResolver } from "../usage/registry";
import type { SessionAffinity } from "./affinity";
import { type CredentialBlocks, credentialBlockScopesForRequest, providerTypeKey } from "./blocks";
import type { KeyCascade } from "./cascade";
import type { CredentialPool } from "./pool";
import type { AccountPolicies } from "./select";
import type { HealthApi, ModelUsageAccountHealth, ModelUsageHealth, ModelUsageHealthOptions } from "./types";
import { raceSignal, type UsageService } from "./usage";
import { isUsageLimitExhausted, reserveUsageLimits } from "./usage-report";

export interface CredentialHealthDeps {
	pool: CredentialPool;
	keys: KeyCascade;
	policies: AccountPolicies;
	blocks: CredentialBlocks;
	affinity: SessionAffinity;
	usage: UsageService;
	strategies: RankingStrategyResolver;
}

/** Model-level pool health. */
export class CredentialHealth implements HealthApi {
	readonly #deps: CredentialHealthDeps;
	constructor(deps: CredentialHealthDeps) {
		this.#deps = deps;
	}

	async model(provider: Provider, options: ModelUsageHealthOptions): Promise<ModelUsageHealth> {
		options.signal?.throwIfAborted();
		const origin = this.#deps.keys.source(provider);
		const strategy = this.#deps.strategies(provider);
		if (
			!origin ||
			(origin.kind !== "oauth" && origin.kind !== "api_key") ||
			(!strategy && (origin.kind !== "oauth" || !this.#deps.usage.canFetchOAuthUsage(provider)))
		) {
			return { state: "unknown", accounts: [] };
		}
		const pool = this.#deps.pool
			.entries(provider)
			.map((entry, index) => ({ entry, index }))
			.filter(({ entry }) =>
				origin.kind === "oauth"
					? entry.credential.type === "oauth"
					: entry.credential.type === "api_key" && entry.credential.source === "login",
			);
		if (!pool.length) return { state: "unknown", accounts: [] };

		const session = this.#deps.affinity.get(provider, options.sessionId);
		const selectedId =
			session?.type === origin.kind ? this.#deps.pool.entries(provider)[session.index]?.id : undefined;
		const ctx: CredentialRankingContext = { modelId: options.modelId };
		const planGate = strategy?.planGate?.(ctx);
		const eligibility = new Map<number, boolean | undefined>();
		const scopes = credentialBlockScopesForRequest(strategy, ctx, strategy?.blockScope?.(ctx));
		const baseReserve = Number.isFinite(options.reserveFraction)
			? Math.max(0, Math.min(1, options.reserveFraction))
			: this.#deps.policies.defaultReservePct / 100;
		const nowMs = Date.now();

		let accounts = await Promise.all(
			pool.map(async ({ entry, index }): Promise<ModelUsageAccountHealth> => {
				const credentialType = entry.credential.type;
				const pk = providerTypeKey(provider, credentialType);
				let blockedUntil = this.#deps.blocks.blockedUntil(provider, pk, index, scopes);
				if (blockedUntil !== undefined && !this.#deps.blocks.canHeal(provider, pk, index, scopes))
					return { credentialId: entry.id, credentialType, state: "depleted", resetsAt: blockedUntil };
				let report: UsageReport | null;
				try {
					report = await raceSignal(
						this.#deps.usage.report(provider, entry.credential, {
							baseUrl: options.baseUrl,
							timeoutMs: this.#deps.usage.requestTimeoutMs,
							signal: options.signal,
						}),
						options.signal,
						"usage fetch aborted",
					);
				} catch (error) {
					if (options.signal?.aborted) throw error;
					report = null;
				}
				if (planGate) eligibility.set(entry.id, planGate(report));
				if (this.#deps.blocks.supportsHealing(provider))
					blockedUntil = this.#deps.blocks.blockedUntil(provider, pk, index, scopes);
				if (blockedUntil !== undefined)
					return { credentialId: entry.id, credentialType, state: "depleted", resetsAt: blockedUntil };
				const current = (report ? reserveUsageLimits(strategy, report, ctx) : []).filter(
					l =>
						l.window?.resetsAt === undefined ||
						l.window.resetsAt > nowMs ||
						report!.fetchedAt >= l.window.resetsAt,
				);
				if (!report || !current.length) return { credentialId: entry.id, credentialType, state: "unknown" };
				const exhausted = current.filter(isUsageLimitExhausted);
				if (exhausted.length) {
					const resets = exhausted
						.map(l => l.window?.resetsAt)
						.filter((r): r is number => r !== undefined && r > nowMs);
					return {
						credentialId: entry.id,
						credentialType,
						state: "depleted",
						resetsAt: resets.length ? Math.min(...resets) : undefined,
					};
				}
				const used = current.map(resolveUsedFraction).filter((f): f is number => f !== undefined);
				if (!used.length) return { credentialId: entry.id, credentialType, state: "unknown" };
				const remainingFraction = Math.max(0, 1 - Math.max(...used));
				const pct = this.#deps.policies.forCredential(provider, entry.credential)?.reservePct;
				const reserve =
					pct === undefined || !Number.isFinite(pct) ? baseReserve : Math.max(0, Math.min(1, pct / 100));
				return {
					credentialId: entry.id,
					credentialType,
					state: isWithinUsageReserve(remainingFraction, reserve) ? "reserve" : "healthy",
					remainingFraction,
				};
			}),
		);
		if (planGate) accounts = accounts.filter(a => eligibility.get(a.credentialId) !== false);
		const selected = selectedId === undefined ? undefined : accounts.find(a => a.credentialId === selectedId);
		if (selected) selected.selected = true;
		return {
			state: (["healthy", "unknown", "reserve"] as const).find(s => accounts.some(a => a.state === s)) ?? "depleted",
			accounts,
		};
	}
}
