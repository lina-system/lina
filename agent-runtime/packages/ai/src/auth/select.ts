import { logger } from "@lina-agent-runtime/utils";
import * as AIError from "../error";
import { getOAuthApiKey, getOAuthProvider } from "../registry/oauth";
import type { Provider } from "../types";
import type { CredentialRankingContext, CredentialRankingStrategy, PlanGate, UsageLimit, UsageReport } from "../usage";
import { isWithinUsageReserve } from "../usage";
import type { RankingStrategyResolver } from "../usage/registry";
import type { SessionAffinity, SessionCredential } from "./affinity";
import {
	type CredentialBlocks,
	credentialBlockScopesForRequest,
	DEFAULT_BLOCK_MS,
	OAUTH_ORG_POLICY_BLOCK_SCOPE,
	OAUTH_REFRESH_FAILURE_BLOCK_SCOPE,
	providerTypeKey,
	serviceTierBlockScope,
} from "./blocks";
import { authCredentialEquals, type CredentialPool } from "./pool";
import { mergeRefreshedCredential, type OAuthRefresher, oauthRefreshSkewMs } from "./refresh";
import type { AuthCredentialStore } from "./store";
import {
	type ApiKeyCredential,
	type AuthAccountPolicies,
	type AuthAccountPolicy,
	type AuthAccountSelector,
	type AuthApiKeyOptions,
	type AuthCredential,
	DEFAULT_USAGE_RESERVE_PCT,
	type OAuthAccountIdentity,
	type OAuthCredential,
	oauthAccountKey,
	type StoredAuthCredential,
} from "./types";
import type { UsageService } from "./usage";
import {
	isUsageLimitReached,
	normalizeUsageFraction,
	remainingUsageFraction,
	scopedUsageLimits,
	usageResetAtMs,
	windowRequiredDrain,
} from "./usage-report";

const IDENTITY_FIELDS = ["email", "accountId", "projectId", "orgId"] as const;
const OAUTH_REFRESH_FAILURE_BACKOFF_MS = 5 * 60_000;
/**
 * Primary (short, e.g. 5h) window used-fraction at or above which a candidate
 * is demoted behind cooler siblings during ranking: a nearly exhausted short
 * window means an imminent mid-session block, so drain urgency defers to it.
 */
const PRIMARY_HOT_FRACTION = 0.85;
const RANK_EPS = 1e-9;

const matchesSelector = (selector: AuthAccountSelector, identity: OAuthAccountIdentity): boolean =>
	IDENTITY_FIELDS.every(f => selector[f] === undefined || selector[f] === identity[f]);

const assertPolicy = (cond: boolean, message: string): void => {
	if (!cond) throw new AIError.ConfigurationError(message);
};

/** Validated per-account routing policies (priority/reserve) plus the global reserve fallback. */
export class AccountPolicies {
	#accountPolicies: AuthAccountPolicies;
	#defaultReservePct: number;
	#warned = new Set<number>();

	constructor(policies: AuthAccountPolicies, defaultReservePct: number | undefined) {
		const effective =
			typeof defaultReservePct === "number" && Number.isFinite(defaultReservePct)
				? Math.max(0, Math.min(100, defaultReservePct))
				: DEFAULT_USAGE_RESERVE_PCT;
		for (let i = 0; i < policies.length; i++) {
			const policy = policies[i]!;
			const p = `auth.accountPolicies[${i}]`;
			assertPolicy(
				typeof policy.provider === "string" &&
					policy.provider.length > 0 &&
					policy.provider.trim() === policy.provider,
				`${p}.provider must be a non-empty string without surrounding whitespace`,
			);
			assertPolicy(Boolean(policy.account && typeof policy.account === "object"), `${p}.account must be an object`);
			assertPolicy(
				[policy.account.email, policy.account.accountId, policy.account.projectId].some(
					v => typeof v === "string" && v.length > 0,
				),
				`${p}.account must include at least one of email, accountId, or projectId`,
			);
			for (const f of IDENTITY_FIELDS) {
				const v = policy.account[f];
				assertPolicy(
					v === undefined || (typeof v === "string" && v.length > 0),
					`${p}.account.${f} must be a non-empty string`,
				);
			}
			assertPolicy(
				policy.priority === undefined || Number.isFinite(policy.priority),
				`${p}.priority must be a finite number`,
			);
			assertPolicy(
				policy.reservePct === undefined ||
					(Number.isFinite(policy.reservePct) && policy.reservePct >= 0 && policy.reservePct <= 100),
				`${p}.reservePct must be a finite number between 0 and 100`,
			);
			if (policy.reclaimAbovePct !== undefined) {
				const reserve = policy.reservePct ?? effective;
				assertPolicy(
					Number.isFinite(policy.reclaimAbovePct) &&
						policy.reclaimAbovePct > reserve &&
						policy.reclaimAbovePct <= 100,
					`${p}.reclaimAbovePct must be above reserve (${reserve}%) and at most 100`,
				);
			}
		}
		this.#accountPolicies = policies;
		this.#defaultReservePct = effective;
	}

	get defaultReservePct(): number {
		return this.#defaultReservePct;
	}

	replace(
		policies: AuthAccountPolicies,
		defaultReservePct: number | undefined,
		stored: ReadonlyMap<string, readonly AuthCredential[]> = new Map(),
	): void {
		const next = new AccountPolicies(policies, defaultReservePct);
		for (const [provider, creds] of stored) next.validateFor(provider, creds);
		this.#accountPolicies = next.#accountPolicies;
		this.#defaultReservePct = next.#defaultReservePct;
		this.#warned = next.#warned;
	}

	validateUsageCapability(provider: string, canFetchUsage: boolean): void {
		if (canFetchUsage) return;
		for (const field of ["reservePct", "reclaimAbovePct"] as const) {
			const idx = this.#accountPolicies.findIndex(p => p.provider === provider && p[field] !== undefined);
			assertPolicy(idx === -1, `auth.accountPolicies[${idx}].${field} requires a usage provider for ${provider}`);
		}
	}

	validateFor(provider: string, credentials: readonly AuthCredential[]): void {
		const policies = this.#accountPolicies
			.map((policy, index) => ({ policy, index }))
			.filter(p => p.policy.provider === provider);
		if (!policies.length) return;
		const oauth = credentials.filter((c): c is OAuthCredential => c.type === "oauth");
		if (!oauth.length) return;
		const claimed = new Map<number, number>();
		for (const { policy, index } of policies) {
			const matches = oauth.flatMap((c, i) => (matchesSelector(policy.account, c) ? [i] : []));
			if (!matches.length) {
				if (!this.#warned.has(index)) {
					this.#warned.add(index);
					logger.warn("Account policy matches no stored OAuth account; ignoring it", {
						provider,
						path: `auth.accountPolicies[${index}].account`,
					});
				}
				continue;
			}
			assertPolicy(
				matches.length === 1,
				`auth.accountPolicies[${index}].account matches ${matches.length} stored OAuth accounts for ${provider}`,
			);
			const prev = claimed.get(matches[0]!);
			assertPolicy(
				prev === undefined,
				`auth.accountPolicies[${prev}] and auth.accountPolicies[${index}] match the same stored OAuth account for ${provider}`,
			);
			claimed.set(matches[0]!, index);
		}
	}

	find(provider: string, identity: OAuthAccountIdentity): AuthAccountPolicy | undefined {
		return this.#accountPolicies.find(p => p.provider === provider && matchesSelector(p.account, identity));
	}
	forCredential(provider: string, cred: AuthCredential): AuthAccountPolicy | undefined {
		return cred.type === "oauth" ? this.find(provider, cred) : undefined;
	}
}

export type CredentialSelection<T extends AuthCredential> = { credential: T; index: number };
export type ApiKeySelection = CredentialSelection<ApiKeyCredential>;
export type OAuthSelection = CredentialSelection<OAuthCredential>;
export type OAuthResolutionResult = {
	apiKey: string;
	credential: OAuthCredential;
	credentialId?: number;
	serviceTierOffered?: boolean;
};
export type TryOAuthOptions = {
	checkUsage: boolean;
	allowBlocked: boolean;
	prefetchedUsage?: UsageReport | null;
	usagePrechecked?: boolean;
	planGate?: PlanGate;
	enforcePlanRequirement?: boolean;
	strategy?: CredentialRankingStrategy;
	rankingContext?: CredentialRankingContext;
	blockScope?: string;
	blockScopes?: readonly string[];
	allowFallback?: boolean;
	onTransientRefreshFailure?: (error: unknown) => void;
	sessionBasis?: SessionCredential;
};

type Ranked<T extends AuthCredential> = {
	selection: CredentialSelection<T>;
	usage: UsageReport | null;
	usageChecked: boolean;
	blocked: boolean;
	blockedUntil?: number;
	inReserve: boolean;
	reserveMeasured: boolean;
	accountPriority: number;
	hasPriorityBoost: boolean;
	allowanceSpent: boolean;
	reclaimReady?: boolean;
	serviceTierOffered?: boolean;
	usageMeasured: boolean;
	planPriority: number;
	secondaryUsed: number;
	secondaryRequiredDrain: number;
	primaryUsed: number;
	primaryRequiredDrain: number;
	orderPos: number;
};

const cmpMetric = (l: number, r: number): number => {
	if (l === r) return 0;
	if (!Number.isFinite(l) || !Number.isFinite(r)) return l < r ? -1 : 1;
	const d = l - r;
	return Math.abs(d) <= Math.max(RANK_EPS, Math.max(Math.abs(l), Math.abs(r)) * 1e-6) ? 0 : d;
};

function compareRanked<T extends AuthCredential>(a: Ranked<T>, b: Ranked<T>, planGated: boolean): number {
	if (a.blocked !== b.blocked) return a.blocked ? 1 : -1;
	if (a.blocked && b.blocked) {
		const la = a.blockedUntil ?? Infinity;
		const lb = b.blockedUntil ?? Infinity;
		return la !== lb ? la - lb : a.orderPos - b.orderPos;
	}
	if (planGated && a.planPriority !== b.planPriority) return a.planPriority - b.planPriority;
	// A requested service tier was asked for explicitly and only the accounts
	// confirmed to offer it can deliver it, so they keep serving past their
	// allowance and reserve, on paid overage if need be, until they are blocked.
	if ((a.serviceTierOffered === true) !== (b.serviceTierOffered === true))
		return a.serviceTierOffered === true ? -1 : 1;
	// Paid overage (Codex credits) never renews, so an account serving past its
	// allowance yields to any sibling whose renewable allowance is left (#13889).
	if (a.allowanceSpent !== b.allowanceSpent) return a.allowanceSpent ? 1 : -1;
	if (a.inReserve !== b.inReserve) return a.inReserve ? 1 : -1;
	// Neither is confirmed to offer the tier: one that may precedes one known not to.
	if (a.serviceTierOffered !== b.serviceTierOffered) return a.serviceTierOffered === false ? 1 : -1;
	if (a.hasPriorityBoost !== b.hasPriorityBoost) return a.hasPriorityBoost ? -1 : 1;
	// Short-window guard: candidates whose primary (e.g. 5h) window is
	// nearly exhausted rank behind cool ones regardless of drain urgency —
	// overflow lands on the next-most-urgent cool account instead.
	const aHot = a.primaryUsed >= PRIMARY_HOT_FRACTION;
	const bHot = b.primaryUsed >= PRIMARY_HOT_FRACTION;
	if (aHot !== bHot) return aHot ? 1 : -1;
	// Configured priority is the user's order; a failed usage fetch says nothing
	// about it, so it ranks ahead of measurement.
	if (a.accountPriority !== b.accountPriority) return b.accountPriority - a.accountPriority;
	// Within a priority, usage-backed candidates outrank unmeasured ones:
	// required-drain scores are only comparable between measured windows, and
	// the clockless headroom fallback (0..1) must not let an account whose
	// usage fetch failed shadow a measured sibling.
	if (a.usageMeasured !== b.usageMeasured) return a.usageMeasured ? -1 : 1;
	// Required drain, descending: the account whose remaining quota must
	// burn fastest to avoid expiring unused at its reset comes first, so
	// staggered resets land at ~100% utilization instead of stranding
	// headroom that a cooler sibling could have absorbed.
	return (
		cmpMetric(b.secondaryRequiredDrain, a.secondaryRequiredDrain) ||
		cmpMetric(a.secondaryUsed, b.secondaryUsed) ||
		cmpMetric(b.primaryRequiredDrain, a.primaryRequiredDrain) ||
		cmpMetric(a.primaryUsed, b.primaryUsed) ||
		a.orderPos - b.orderPos
	);
}

const isWarm = (strategy: CredentialRankingStrategy | undefined, lastUsedAtMs: number | undefined): boolean =>
	strategy?.stickyWarmMs === undefined ||
	lastUsedAtMs === undefined ||
	Date.now() - lastUsedAtMs < strategy.stickyWarmMs;

export interface CredentialSelectorDeps {
	store: AuthCredentialStore;
	pool: CredentialPool;
	policies: AccountPolicies;
	blocks: CredentialBlocks;
	affinity: SessionAffinity;
	usage: UsageService;
	refresher: OAuthRefresher;
	strategies: RankingStrategyResolver;
}

export class CredentialSelector {
	#roundRobin = new Map<string, number>();
	readonly #deps: CredentialSelectorDeps;
	constructor(deps: CredentialSelectorDeps) {
		this.#deps = deps;
	}

	resetRoundRobin(provider: string): void {
		for (const key of this.#roundRobin.keys()) if (key.startsWith(`${provider}:`)) this.#roundRobin.delete(key);
	}

	#getOrder(providerKey: string, sessionId: string | undefined, total: number): number[] {
		if (total <= 1) return [0];
		const start = sessionId
			? Bun.hash.xxHash32(sessionId) % total
			: ((this.#roundRobin.get(providerKey) ?? -1) + 1) % total;
		if (!sessionId) this.#roundRobin.set(providerKey, start);
		return Array.from({ length: total }, (_, i) => (start + i) % total);
	}

	#typed<T extends AuthCredential["type"]>(
		provider: string,
		type: T,
		filter?: (c: Extract<AuthCredential, { type: T }>) => boolean,
	): CredentialSelection<Extract<AuthCredential, { type: T }>>[] {
		return this.#deps.pool
			.credentials(provider)
			.map((credential, index) => ({ credential, index }))
			.filter(
				(e): e is CredentialSelection<Extract<AuthCredential, { type: T }>> =>
					e.credential.type === type && (filter?.(e.credential as Extract<AuthCredential, { type: T }>) ?? true),
			);
	}

	selectByType<T extends AuthCredential["type"]>(
		provider: string,
		type: T,
		sessionId?: string,
		filter?: (c: AuthCredential) => boolean,
	): CredentialSelection<Extract<AuthCredential, { type: T }>> | undefined {
		const creds = this.#typed(provider, type, filter);
		if (creds.length <= 1) return creds[0];
		const pk = providerTypeKey(provider, type);
		const order = sessionId ? this.#getOrder(pk, sessionId, creds.length) : creds.map((_, i) => i);
		return creds[order.find(i => !this.#deps.blocks.isBlocked(provider, pk, creds[i]!.index)) ?? order[0]!];
	}

	#blockIfExhausted(
		provider: string,
		pk: string,
		index: number,
		limits: UsageLimit[],
		scope: string | undefined,
		nowMs: number,
	): number | undefined {
		if (!isUsageLimitReached(limits)) return undefined;
		const resetAtMs = usageResetAtMs(limits, nowMs);
		const until = resetAtMs ?? Date.now() + DEFAULT_BLOCK_MS;
		this.#deps.blocks.mark(provider, pk, index, until, scope, resetAtMs !== undefined);
		return until;
	}

	async #rank<T extends AuthCredential>(
		provider: string,
		pk: string,
		order: number[],
		creds: CredentialSelection<T>[],
		strategy: CredentialRankingStrategy | undefined,
		ctx: CredentialRankingContext,
		blockScope: string | undefined,
		blockScopes: readonly string[],
		options: AuthApiKeyOptions | undefined,
		opts: {
			planGate?: PlanGate;
			defaultReservePct?: number;
			tierScope?: string;
			tierGate?: PlanGate;
			checkBlockedOnTimeout: boolean;
		},
	): Promise<Ranked<T>[]> {
		const nowMs = Date.now();
		const blockedFor = (sel: CredentialSelection<T>) =>
			this.#deps.blocks.blockedUntil(provider, pk, sel.index, blockScopes);
		const pending = Promise.all(
			order.map(async idx => {
				const selection = creds[idx];
				if (!selection) return null;
				if (selection.credential.type === "oauth") {
					let usage: UsageReport | null = null;
					let usageChecked = false;
					const probed = await this.#deps.usage.probeBlocked(
						provider,
						pk,
						selection.index,
						selection.credential,
						blockScopes,
						options,
					);
					if (probed !== undefined) {
						usage = probed;
						usageChecked = true;
					}
					const blockedUntil = blockedFor(selection);
					if (blockedUntil === undefined && !usageChecked) {
						usage = await this.#deps.usage.report(provider, selection.credential, {
							...options,
							timeoutMs: this.#deps.usage.requestTimeoutMs,
						});
						usageChecked = true;
					}
					return { selection, usage, usageChecked, blockedUntil };
				}
				const blockedUntil = blockedFor(selection);
				if (blockedUntil !== undefined) return { selection, usage: null, usageChecked: false, blockedUntil };
				return {
					selection,
					usage: await this.#deps.usage.report(provider, selection.credential, {
						...options,
						timeoutMs: this.#deps.usage.requestTimeoutMs,
					}),
					usageChecked: true,
					blockedUntil: undefined,
				};
			}),
		);
		const timeout = Promise.withResolvers<null>();
		const timer = setTimeout(() => timeout.resolve(null), Math.max(5000, this.#deps.usage.requestTimeoutMs * 1.5));
		timer.unref?.();
		const raw = await Promise.race([pending, timeout.promise]).finally(() => clearTimeout(timer));
		const results =
			raw ??
			order.map(idx =>
				creds[idx]
					? {
							selection: creds[idx]!,
							usage: null,
							usageChecked: false,
							blockedUntil: opts.checkBlockedOnTimeout ? blockedFor(creds[idx]!) : undefined,
						}
					: null,
			);
		const ranked: Ranked<T>[] = [];
		for (let orderPos = 0; orderPos < results.length; orderPos++) {
			const r = results[orderPos];
			if (!r) continue;
			const scoped = r.usage && strategy ? scopedUsageLimits(strategy, r.usage, ctx) : undefined;
			const blockedUntil =
				r.blockedUntil ??
				(scoped && this.#blockIfExhausted(provider, pk, r.selection.index, scoped, blockScope, nowMs));
			const windows = r.usage && strategy ? strategy.findWindowLimits(r.usage, ctx) : undefined;
			const remaining = remainingUsageFraction(strategy, r.usage, ctx, nowMs);
			const policy =
				r.selection.credential.type === "oauth"
					? this.#deps.policies.forCredential(provider, r.selection.credential)
					: undefined;
			const reservePct = policy?.reservePct ?? opts.defaultReservePct;
			const reserveFrac =
				reservePct !== undefined && Number.isFinite(reservePct)
					? Math.max(0, Math.min(1, reservePct / 100))
					: undefined;
			const blocked = blockedUntil !== undefined;
			let serviceTierOffered: boolean | undefined;
			if (opts.tierScope !== undefined && r.selection.credential.type === "oauth") {
				if (this.#deps.blocks.isScopeBlocked(provider, pk, r.selection.index, opts.tierScope))
					serviceTierOffered = false;
				else {
					const k = oauthAccountKey(r.selection.credential);
					serviceTierOffered =
						(k === undefined ? undefined : options?.serviceTierAccounts?.[k]) ?? opts.tierGate?.(r.usage);
				}
			}
			const elig = opts.planGate ? opts.planGate(r.usage) : undefined;
			ranked.push({
				selection: r.selection,
				usage: r.usage,
				usageChecked: r.usageChecked,
				blocked,
				blockedUntil,
				inReserve:
					reserveFrac !== undefined && remaining !== undefined && isWithinUsageReserve(remaining, reserveFrac),
				reserveMeasured: reserveFrac !== undefined && remaining !== undefined,
				accountPriority: policy?.priority !== undefined && Number.isFinite(policy.priority) ? policy.priority : 0,
				allowanceSpent: remaining === 0,
				reclaimReady:
					!blocked &&
					policy?.reclaimAbovePct !== undefined &&
					remaining !== undefined &&
					remaining * 100 >= policy.reclaimAbovePct,
				serviceTierOffered,
				usageMeasured: strategy
					? windows?.primary !== undefined || windows?.secondary !== undefined
					: remaining !== undefined,
				hasPriorityBoost:
					strategy?.hasPriorityBoost?.(
						windows?.primary,
						windows?.primary === undefined && windows?.secondary !== undefined,
						ctx,
					) ?? false,
				planPriority: !opts.planGate ? 0 : elig === true ? 0 : elig === undefined ? 1 : 2,
				secondaryUsed: strategy ? normalizeUsageFraction(windows?.secondary) : 0,
				secondaryRequiredDrain: strategy
					? windowRequiredDrain(windows?.secondary, nowMs, strategy.windowDefaults.secondaryMs)
					: 0,
				primaryUsed: strategy ? normalizeUsageFraction(windows?.primary) : 0,
				primaryRequiredDrain: strategy
					? windowRequiredDrain(windows?.primary, nowMs, strategy.windowDefaults.primaryMs)
					: 0,
				orderPos,
			});
		}
		return ranked.sort((a, b) => compareRanked(a, b, opts.planGate !== undefined));
	}

	async selectApiKey(
		provider: string,
		sessionId: string | undefined,
		options: AuthApiKeyOptions | undefined,
		filter?: (c: ApiKeyCredential) => boolean,
	): Promise<ApiKeySelection | undefined> {
		const creds = this.#typed(provider, "api_key", filter);
		if (creds.length <= 1) return creds[0];
		const pk = providerTypeKey(provider, "api_key");
		const order = this.#getOrder(pk, sessionId, creds.length);
		const fallback = creds[order[0]!];
		const strategy = this.#deps.strategies(provider);
		const ctx: CredentialRankingContext = { modelId: options?.modelId };
		const blockScope = strategy?.blockScope?.(ctx);
		const blockScopes = credentialBlockScopesForRequest(strategy, ctx, blockScope);
		if (!strategy)
			return (
				order.map(i => creds[i]!).find(c => !this.#deps.blocks.isBlocked(provider, pk, c.index, blockScopes)) ??
				fallback
			);
		const pin = this.#deps.affinity.get(provider, sessionId);
		const pinned = pin?.type === "api_key" ? creds.find(e => e.index === pin.index) : undefined;
		if (
			pinned &&
			!this.#deps.blocks.isBlocked(provider, pk, pinned.index, blockScopes) &&
			isWarm(strategy, pin?.lastUsedAtMs)
		)
			return pinned;
		return (
			(
				await this.#rank(provider, pk, order, creds, strategy, ctx, blockScope, blockScopes, options, {
					checkBlockedOnTimeout: true,
				})
			)[0]?.selection ?? fallback
		);
	}

	async selectServiceTierApiKey(
		provider: string,
		sessionId: string | undefined,
		options: AuthApiKeyOptions | undefined,
		filter?: (c: ApiKeyCredential) => boolean,
	): Promise<ApiKeySelection | undefined> {
		const tierScope = serviceTierBlockScope(options?.serviceTier, options?.modelId);
		if (!tierScope) return undefined;
		const pk = providerTypeKey(provider, "api_key");
		const strategy = this.#deps.strategies(provider);
		const ctx: CredentialRankingContext = { modelId: options?.modelId };
		const blockScopes = credentialBlockScopesForRequest(strategy, ctx, strategy?.blockScope?.(ctx));
		const offering = new Set<ApiKeyCredential>();
		this.#deps.pool.credentials(provider).forEach((c, idx) => {
			if (
				c.type === "api_key" &&
				filter?.(c) !== false &&
				!this.#deps.blocks.isBlocked(provider, pk, idx, blockScopes) &&
				!this.#deps.blocks.isScopeBlocked(provider, pk, idx, tierScope)
			)
				offering.add(c);
		});
		return offering.size ? this.selectApiKey(provider, sessionId, options, c => offering.has(c)) : undefined;
	}

	#reloadRows(provider: string): StoredAuthCredential[] {
		const latest = this.#deps.store.listAuthCredentials(provider);
		this.#deps.pool.replace(
			provider,
			latest.map(r => ({ id: r.id, credential: r.credential })),
		);
		return latest;
	}

	#rebind(rows: readonly StoredAuthCredential[], sel: OAuthSelection, id: number): boolean {
		const idx = rows.findIndex(r => r.id === id);
		const latest = idx === -1 ? undefined : rows[idx];
		if (latest?.credential.type !== "oauth") return false;
		sel.index = idx;
		sel.credential = latest.credential;
		return true;
	}

	#blockFailedRefresh(provider: Provider, pk: string, id: number | undefined): void {
		if (id === undefined) return;
		const idx = this.#deps.pool.entries(provider).findIndex(e => e.id === id);
		if (idx !== -1)
			this.#deps.blocks.mark(
				provider,
				pk,
				idx,
				Date.now() + OAUTH_REFRESH_FAILURE_BACKOFF_MS,
				OAUTH_REFRESH_FAILURE_BLOCK_SCOPE,
			);
	}

	async resolveOAuth(
		provider: string,
		sessionId?: string,
		options?: AuthApiKeyOptions,
	): Promise<OAuthResolutionResult | undefined> {
		await this.#deps.pool.adoptExternalChanges();
		const stored = this.#typed(provider, "oauth");
		this.#deps.policies.validateFor(
			provider,
			stored.map(e => e.credential),
		);
		const creds = stored.filter(e => this.#deps.affinity.allows(provider, sessionId, e.credential));
		if (!creds.length) return undefined;
		const ids = this.#deps.pool.entries(provider).map(e => e.id);
		this.#deps.policies.validateUsageCapability(provider, this.#deps.usage.canFetchOAuthUsage(provider));

		const pk = providerTypeKey(provider, "oauth");
		const strategy = this.#deps.strategies(provider);
		const ctx: CredentialRankingContext = { modelId: options?.modelId, serviceTier: options?.serviceTier };
		const blockScope = strategy?.blockScope?.(ctx);
		const blockScopes = credentialBlockScopesForRequest(strategy, ctx, blockScope);
		const planGate = strategy?.planGate?.(ctx);
		const tierScope = serviceTierBlockScope(options?.serviceTier, options?.modelId);
		const tierGate = tierScope ? strategy?.tierGate?.(ctx) : undefined;
		const accountIds = options?.accountIds?.length ? new Set(options.accountIds) : undefined;
		const enforceAccounts =
			accountIds !== undefined &&
			creds.some(c => {
				const k = oauthAccountKey(c.credential);
				return k !== undefined && accountIds.has(k);
			});
		const hasPolicy = creds.some(c => this.#deps.policies.forCredential(provider, c.credential) !== undefined);
		const policyReserve = hasPolicy && (strategy !== undefined || this.#deps.usage.canFetchOAuthUsage(provider));
		const checkUsage =
			(strategy !== undefined || policyReserve) &&
			(creds.length > 1 || planGate !== undefined || tierGate !== undefined);
		const session = this.#deps.affinity.get(provider, sessionId);
		const preferredIdx = session?.type === "oauth" ? session.index : undefined;
		const preferredCred =
			preferredIdx !== undefined ? creds.find(e => e.index === preferredIdx)?.credential : undefined;
		const preferredWarm = isWarm(strategy, session?.type === "oauth" ? session.lastUsedAtMs : undefined);
		const pinIsExplicit = session?.type === "oauth" && session.explicit === true;
		const tierDiscriminates =
			tierScope !== undefined &&
			(tierGate !== undefined ||
				options?.serviceTierAccounts !== undefined ||
				creds.some(c => this.#deps.blocks.isScopeBlocked(provider, pk, c.index, tierScope)));
		const preferredOk =
			preferredIdx !== undefined &&
			preferredCred !== undefined &&
			(preferredCred.refresh.trim().length > 0 ||
				Date.now() + oauthRefreshSkewMs(provider) < preferredCred.expires) &&
			!this.#deps.blocks.isBlocked(provider, pk, preferredIdx, blockScopes);
		const rankDespitePin =
			!preferredOk ||
			!preferredWarm ||
			planGate !== undefined ||
			((policyReserve || tierDiscriminates) && !pinIsExplicit);
		const preferredUsage =
			checkUsage && !rankDespitePin && !pinIsExplicit && preferredCred
				? await this.#deps.usage.report(provider, preferredCred, {
						...options,
						timeoutMs: this.#deps.usage.requestTimeoutMs,
					})
				: undefined;
		const shouldRank =
			checkUsage &&
			(rankDespitePin ||
				(preferredUsage !== undefined && remainingUsageFraction(strategy, preferredUsage, ctx, Date.now()) === 0));

		const baseOrder = creds.map((_, i) => i);
		const policyOrder = creds.some(
			c => this.#deps.policies.forCredential(provider, c.credential)?.priority !== undefined,
		)
			? [...baseOrder].sort(
					(a, b) =>
						(this.#deps.policies.forCredential(provider, creds[b]!.credential)?.priority ?? 0) -
							(this.#deps.policies.forCredential(provider, creds[a]!.credential)?.priority ?? 0) || a - b,
				)
			: this.#getOrder(pk, sessionId, creds.length);

		let rankingOrder = shouldRank && sessionId ? baseOrder : policyOrder;
		const sessionPreferredRankingPos =
			shouldRank && sessionId && preferredIdx !== undefined && planGate === undefined
				? creds.findIndex(e => e.index === preferredIdx)
				: -1;
		if (sessionPreferredRankingPos > 0) {
			rankingOrder = [
				sessionPreferredRankingPos,
				...baseOrder.filter(index => index !== sessionPreferredRankingPos),
			];
		}

		const candidates: Ranked<OAuthCredential>[] = shouldRank
			? await this.#rank(provider, pk, rankingOrder, creds, strategy, ctx, blockScope, blockScopes, options, {
					planGate,
					defaultReservePct: policyReserve ? this.#deps.policies.defaultReservePct : undefined,
					tierScope,
					tierGate,
					checkBlockedOnTimeout: false,
				})
			: policyOrder.map((i, orderPos): Ranked<OAuthCredential> => {
					const sel = creds[i]!;
					const usage = sel.index === preferredIdx ? (preferredUsage ?? null) : null;
					const k = oauthAccountKey(sel.credential);
					return {
						selection: sel,
						usage,
						usageChecked: sel.index === preferredIdx && preferredUsage !== undefined,
						blocked: false,
						inReserve: false,
						reserveMeasured: false,
						accountPriority: 0,
						hasPriorityBoost: false,
						allowanceSpent: false,
						usageMeasured: false,
						planPriority: 0,
						secondaryUsed: 0,
						secondaryRequiredDrain: 0,
						primaryUsed: 0,
						primaryRequiredDrain: 0,
						orderPos,
						serviceTierOffered: tierScope
							? this.#deps.blocks.isScopeBlocked(provider, pk, sel.index, tierScope)
								? false
								: ((k === undefined ? undefined : options?.serviceTierAccounts?.[k]) ?? tierGate?.(usage))
							: undefined,
					};
				});

		// Capture pin candidates before preflight: refresh can clear a refresh-failure
		// block or rebind pool indices, which must not retroactively promote or lose the pin.
		const explicitPin = pinIsExplicit ? candidates.find(c => c.selection.index === preferredIdx) : undefined;
		const failed = new Set<Ranked<OAuthCredential>>();
		let transientErr: unknown;
		const recordTransient = (e: unknown) => {
			if (AIError.retriable(AIError.classify(e))) transientErr = e;
		};
		const preferred = candidates.find(
			c =>
				!this.#deps.blocks.isBlocked(provider, pk, c.selection.index, blockScopes) &&
				c.selection.index === preferredIdx,
		);
		const evicted = (excludeFailed: boolean) => {
			if (pinIsExplicit || !preferred) return false;
			const ok = (c: Ranked<OAuthCredential>) =>
				!this.#deps.blocks.isBlocked(provider, pk, c.selection.index, blockScopes);
			const others = candidates.filter(c => c !== preferred && !(excludeFailed && failed.has(c)));
			const pinTier = preferred.serviceTierOffered === true;
			const winner = others.find(ok);
			if (
				winner?.reclaimReady &&
				winner.accountPriority > preferred.accountPriority &&
				!(pinTier && winner.serviceTierOffered !== true)
			)
				return true;
			return others.some(c => {
				if (c.serviceTierOffered !== true) {
					if (pinTier) return false;
				} else if (!pinTier && ok(c)) return true;
				return (
					(preferred.inReserve && c.reserveMeasured && !c.inReserve) ||
					(preferred.allowanceSpent && c.usage !== null && !c.allowanceSpent && ok(c))
				);
			});
		};
		const moveFront = (c: Ranked<OAuthCredential>) => {
			const i = candidates.indexOf(c);
			if (i > 0) {
				candidates.splice(i, 1);
				candidates.unshift(c);
			}
		};
		if (!planGate && preferred && (!shouldRank || pinIsExplicit || (preferredWarm && !evicted(false))))
			moveFront(preferred);
		const forceIdx = options?.forceRefresh ? (preferredIdx ?? candidates[0]?.selection.index) : undefined;
		let rows: StoredAuthCredential[] | undefined;
		await Promise.all(
			candidates.map(async c => {
				const force = forceIdx !== undefined && c.selection.index === forceIdx;
				const initialId = ids[c.selection.index];
				const beforeSync = c.selection.credential;
				if (
					initialId === undefined ||
					!this.#rebind((rows ??= this.#reloadRows(provider)), c.selection, initialId)
				) {
					failed.add(c);
					return;
				}
				const rejected = force ? options?.rejectedAccessToken : undefined;
				const syncedPeer =
					!authCredentialEquals(beforeSync, c.selection.credential) &&
					(rejected === undefined || c.selection.credential.access !== rejected);
				if ((!force || syncedPeer) && Date.now() + oauthRefreshSkewMs(provider) < c.selection.credential.expires)
					return;
				if (this.#deps.blocks.isScopeBlocked(provider, pk, c.selection.index, OAUTH_ORG_POLICY_BLOCK_SCOPE)) return;
				const credId = this.#deps.pool.entries(provider)[c.selection.index]?.id;
				try {
					const refreshed = await this.#deps.refresher.refresh(
						provider,
						force ? { ...c.selection.credential, expires: 0 } : c.selection.credential,
						credId,
						options?.signal,
						force ? options?.refreshReason : undefined,
						rejected,
					);
					const updated = mergeRefreshedCredential(c.selection.credential, refreshed);
					if (credId !== undefined && authCredentialEquals(c.selection.credential, updated)) {
						if (!this.#rebind(this.#reloadRows(provider), c.selection, credId)) failed.add(c);
						return;
					}
					c.selection.credential = updated;
					if (credId !== undefined) {
						const idx = this.#deps.pool.replaceById(provider, credId, updated);
						if (idx !== -1) c.selection.index = idx;
					}
				} catch (error) {
					const errorMsg = String(error);
					const isDefinitiveFailure = AIError.isDefinitiveOAuthFailure(error);
					logger.debug("OAuth preflight refresh failed", {
						provider,
						index: c.selection.index,
						error: errorMsg,
						isDefinitiveFailure,
					});
					if (isDefinitiveFailure) {
						const outcome = await this.#deps.refresher.disableDefinitiveFailure(
							provider,
							credId,
							c.selection.credential,
							c.selection.index,
							errorMsg,
						);
						if (
							outcome !== "disabled" &&
							credId !== undefined &&
							this.#rebind(this.#reloadRows(provider), c.selection, credId)
						)
							return;
					} else if (!(error instanceof Error && error.name === "AbortError")) {
						recordTransient(error);
						this.#blockFailedRefresh(provider, pk, credId);
					}
					failed.add(c);
				}
			}),
		);

		const evictedAfter = evicted(true);
		if (!planGate && preferred && !failed.has(preferred) && preferredWarm && !pinIsExplicit && !evictedAfter)
			moveFront(preferred);
		const enforcePlan = planGate !== undefined && candidates.some(c => planGate(c.usage) === true);
		if (
			planGate &&
			preferred &&
			!evictedAfter &&
			(planGate(preferred.usage) === true || (!enforcePlan && planGate(preferred.usage) !== false))
		)
			moveFront(preferred);

		const passes = [{ allowBlocked: false, enforcePlan, enforceAccounts }];
		if (enforceAccounts) passes.push({ allowBlocked: false, enforcePlan, enforceAccounts: false });
		passes.push({ allowBlocked: true, enforcePlan, enforceAccounts });
		if (enforcePlan) passes.push({ allowBlocked: true, enforcePlan: false, enforceAccounts });
		if (enforceAccounts) passes.push({ allowBlocked: true, enforcePlan: false, enforceAccounts: false });
		const lastResort = explicitPin ? [explicitPin, ...candidates.filter(c => c !== explicitPin)] : candidates;

		let checkedPool = this.#deps.affinity.isRestricted(provider, sessionId);
		for (const pass of passes) {
			if (pass.allowBlocked && checkedPool) {
				checkedPool = false;
				const reason = this.#deps.blocks.describeOrgPolicyPoolExhaustion(
					provider,
					sessionId,
					this.#deps.affinity,
					blockScopes,
				);
				if (reason) throw new AIError.MissingApiKeyError(provider, reason);
			}
			for (const c of pass.allowBlocked ? lastResort : candidates) {
				if (failed.has(c)) continue;
				const k = oauthAccountKey(c.selection.credential);
				if (pass.enforceAccounts && (k === undefined || !accountIds?.has(k))) continue;
				const resolved = await this.tryOAuth(provider, c.selection, pk, sessionId, options, {
					checkUsage,
					allowBlocked: pass.allowBlocked,
					prefetchedUsage: c.usage,
					usagePrechecked: c.usageChecked,
					planGate,
					enforcePlanRequirement: pass.enforcePlan,
					strategy,
					rankingContext: ctx,
					blockScope,
					blockScopes,
					onTransientRefreshFailure: recordTransient,
					sessionBasis: session,
				});
				if (!resolved) continue;
				const sameRow =
					resolved.credentialId !== undefined &&
					resolved.credentialId === this.#deps.pool.entries(provider)[c.selection.index]?.id;
				return sameRow && c.serviceTierOffered !== undefined
					? { ...resolved, serviceTierOffered: c.serviceTierOffered }
					: resolved;
			}
		}
		if (transientErr !== undefined) throw new AIError.OAuthRefreshUnavailableError(provider, transientErr);
		return undefined;
	}

	async tryOAuth(
		provider: Provider,
		selection: OAuthSelection,
		pk: string,
		sessionId: string | undefined,
		options: AuthApiKeyOptions | undefined,
		opts: TryOAuthOptions,
	): Promise<OAuthResolutionResult | undefined> {
		if (
			!opts.allowBlocked &&
			this.#deps.blocks.isBlocked(provider, pk, selection.index, opts.blockScopes ?? opts.blockScope)
		)
			return undefined;
		const selected = this.#deps.pool.entries(provider)[selection.index];
		if (selected?.credential.type !== "oauth" || !this.#rebind(this.#reloadRows(provider), selection, selected.id))
			return undefined;
		if (
			opts.allowBlocked &&
			this.#deps.blocks.isScopeBlocked(provider, pk, selection.index, OAUTH_ORG_POLICY_BLOCK_SCOPE)
		)
			return undefined;
		const credentialId = this.#deps.pool.entries(provider)[selection.index]?.id;
		const planGate = opts.planGate ?? this.#deps.strategies(provider)?.planGate?.({ modelId: options?.modelId });
		const applyPlan = opts.enforcePlanRequirement ?? planGate !== undefined;
		const rejects = (report: UsageReport | null) =>
			(applyPlan && planGate?.(report) !== true) ||
			(opts.checkUsage &&
				!opts.allowBlocked &&
				report !== null &&
				opts.strategy !== undefined &&
				opts.rankingContext !== undefined &&
				this.#blockIfExhausted(
					provider,
					pk,
					selection.index,
					scopedUsageLimits(opts.strategy, report, opts.rankingContext),
					opts.blockScope,
					Date.now(),
				) !== undefined);
		let usage: UsageReport | null = null;
		let checked = false;
		if ((opts.checkUsage && !opts.allowBlocked) || planGate !== undefined) {
			usage = opts.usagePrechecked
				? (opts.prefetchedUsage ?? null)
				: await this.#deps.usage.report(provider, selection.credential, {
						...options,
						timeoutMs: this.#deps.usage.requestTimeoutMs,
					});
			checked = true;
			if (rejects(usage)) return undefined;
		}
		try {
			const refreshed = mergeRefreshedCredential(
				selection.credential,
				await this.#deps.refresher.refresh(provider, selection.credential, credentialId, options?.signal),
			);
			const custom = getOAuthProvider(provider);
			const result = custom
				? { newCredentials: refreshed, apiKey: custom.getApiKey ? custom.getApiKey(refreshed) : refreshed.access }
				: await getOAuthApiKey(provider, { [provider]: refreshed });
			if (!result) return undefined;
			const updated = mergeRefreshedCredential(selection.credential, result.newCredentials);
			const rowId = credentialId ?? this.#deps.pool.entries(provider)[selection.index]?.id;
			if (rowId !== undefined) {
				const idx = this.#deps.pool.replaceById(provider, rowId, updated);
				if (credentialId !== undefined && idx !== -1) selection.index = idx;
			}
			if ((opts.checkUsage && !opts.allowBlocked) || planGate !== undefined) {
				if (!checked || selection.credential.accountId !== updated.accountId)
					usage = await this.#deps.usage.report(provider, updated, {
						...options,
						timeoutMs: this.#deps.usage.requestTimeoutMs,
					});
				if (rejects(usage)) return undefined;
			}
			this.#deps.pool.noteBearer(provider, result.apiKey, credentialId);
			if (options?.recordAffinity !== false)
				this.#deps.affinity.recordSelection(provider, sessionId, "oauth", selection.index, opts.sessionBasis);
			return { apiKey: result.apiKey, credential: updated, credentialId };
		} catch (error) {
			const errorMsg = String(error);
			const isDefinitiveFailure = AIError.isDefinitiveOAuthFailure(error);
			logger.warn("OAuth token refresh failed", {
				provider,
				index: selection.index,
				error: errorMsg,
				isDefinitiveFailure,
			});
			if (isDefinitiveFailure) {
				const outcome = await this.#deps.refresher.disableDefinitiveFailure(
					provider,
					credentialId,
					selection.credential,
					selection.index,
					errorMsg,
				);
				if (outcome === "peer-rotated")
					return opts.allowFallback !== false ? this.resolveOAuth(provider, sessionId, options) : undefined;
				if (outcome === "cas-lost") return undefined;
				if (opts.allowFallback !== false && this.#deps.pool.credentials(provider).some(c => c.type === "oauth"))
					return this.resolveOAuth(provider, sessionId, options);
			} else if (!(error instanceof Error && error.name === "AbortError")) {
				opts.onTransientRefreshFailure?.(error);
				this.#blockFailedRefresh(provider, pk, credentialId);
			}
		}
		return undefined;
	}
}
