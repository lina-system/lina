import { scheduler } from "node:timers/promises";
import { authPolicyFor } from "@lina-agent-runtime/catalog/compat/auth";
import { isSqliteBusyError, logger, postmortem } from "@lina-agent-runtime/utils";
import * as AIError from "../error";
import { normalizeOAuthCredentialExpiry, refreshProviderOAuthToken } from "../registry/oauth";
import type { OAuthCredentials } from "../registry/oauth/types";
import type { Provider } from "../types";
import type { CredentialBlocks } from "./blocks";
import { authCredentialEquals, type CredentialPool, credentialDisabledEvent, redactCredentialForWire } from "./pool";
import { resolveCredentialIdentityKey, serializeCredential } from "./sqlite-credential-store";
import { type AuthCredentialStore, type CredentialRefreshLeaseHolder, type CredentialRefreshLeaseStore } from "./store";
import type {
	AuthCredentialSnapshotEntry,
	AuthStorageOptions,
	OAuthCredential,
	OAuthRefreshByIdOptions,
	OAuthRefreshReason,
	StoredAuthCredential,
	StoredOAuthRefreshOptions,
	StoredOAuthRefreshResult,
} from "./types";
import { raceSignal } from "./usage";

const OAUTH_REFRESH_SKEW_MS = 60_000;
const OAUTH_RENEWAL_RETRY_MS = 10_000;
const OAUTH_REMINT_COOLDOWN_MS = 5 * 60_000;
const LEASE_TTL_MS = 15_000;
const LEASE_POLL_MS = 50;
const LEASE_WAIT_MAX_MS = 250;
const LEASE_RENEW_MS = 5_000;
const REFRESH_TIMEOUT_MS = 10_000;
const EXCHANGE_BACKSTOP_MS = 60_000;
const PERSIST_TIMEOUT_MS = 60_000;
const PERSIST_RETRY_MAX_MS = 1_000;
const OAUTH_REFRESH_STALLED_OWNER_MS = EXCHANGE_BACKSTOP_MS + PERSIST_TIMEOUT_MS;
const SHUTDOWN_WAIT_MS = OAUTH_REFRESH_STALLED_OWNER_MS + 5_000;

export function oauthRefreshSkewMs(provider: string): number {
	const refresh = authPolicyFor(provider)?.refresh;
	return (refresh && refresh.kind !== "none" ? refresh.windowMs : undefined) ?? OAUTH_REFRESH_SKEW_MS;
}

const tokenFp = (token: unknown): string =>
	typeof token === "string" && token.length > 0
		? new Bun.CryptoHasher("sha256").update(token).digest("hex").slice(0, 8)
		: "none";

type OrganizationScope = Pick<
	OAuthCredentials,
	"orgId" | "region" | "inferenceRegion" | "activeOrganizationId" | "orgName"
>;

export function mergeRefreshedOrganizationScope(
	current: OrganizationScope,
	refreshed: OrganizationScope,
): OrganizationScope {
	const sameOrg =
		(refreshed.orgId === undefined || refreshed.orgId === current.orgId) &&
		(refreshed.activeOrganizationId === undefined || refreshed.activeOrganizationId === current.activeOrganizationId);
	return {
		orgId: refreshed.orgId ?? (sameOrg ? current.orgId : undefined),
		region: refreshed.region ?? (sameOrg ? current.region : undefined),
		inferenceRegion: refreshed.inferenceRegion ?? (sameOrg ? current.inferenceRegion : undefined),
		activeOrganizationId: refreshed.activeOrganizationId ?? current.activeOrganizationId,
		orgName: refreshed.orgName ?? (sameOrg ? current.orgName : undefined),
	};
}

export function mergeRefreshedCredential<T extends OAuthCredential>(current: T, refreshed: OAuthCredentials): T {
	return {
		...current,
		access: refreshed.access,
		refresh: refreshed.refresh,
		expires: refreshed.expires,
		accountId: refreshed.accountId ?? current.accountId,
		email: refreshed.email ?? current.email,
		projectId: refreshed.projectId ?? current.projectId,
		enterpriseUrl: refreshed.enterpriseUrl ?? current.enterpriseUrl,
		apiEndpoint: refreshed.apiEndpoint ?? current.apiEndpoint,
		kiroProfileArn: refreshed.kiroProfileArn ?? current.kiroProfileArn,
		dpopNonce: refreshed.dpopNonce ?? current.dpopNonce,
		...mergeRefreshedOrganizationScope(current, refreshed),
		authorizedAt: refreshed.authorizedAt ?? current.authorizedAt,
		refreshExpires:
			current.refreshExpires === undefined
				? undefined
				: Math.min(current.refreshExpires, refreshed.refreshExpires ?? current.refreshExpires),
	};
}

export interface OAuthRefresherDeps {
	store: AuthCredentialStore;
	pool: CredentialPool;
	blocks: CredentialBlocks;
	override?: AuthStorageOptions["refreshOAuthCredential"];
	overrideMints?: AuthStorageOptions["refreshOAuthCredentialMints"];
}

function hasRefreshLeases(store: AuthCredentialStore): store is AuthCredentialStore & CredentialRefreshLeaseStore {
	return (
		typeof store.tryAcquireCredentialRefreshLease === "function" &&
		typeof store.getCredentialRefreshLeaseExpiresAt === "function" &&
		typeof store.releaseCredentialRefreshLease === "function" &&
		typeof store.renewCredentialRefreshLease === "function"
	);
}

const snapshotEntry = (id: number, provider: string, credential: OAuthCredential): AuthCredentialSnapshotEntry => ({
	id,
	provider,
	credential: redactCredentialForWire(credential),
	identityKey: resolveCredentialIdentityKey(provider, credential),
});

const renewOrAcquire = (store: CredentialRefreshLeaseStore, id: number, owner: string): boolean => {
	const exp = Date.now() + LEASE_TTL_MS;
	return store.renewCredentialRefreshLease(id, owner, exp) || store.tryAcquireCredentialRefreshLease(id, owner, exp);
};

/** Single-flighted, lease-guarded OAuth refresh with CAS persistence and shutdown drain. */
export class OAuthRefresher {
	readonly #deps: OAuthRefresherDeps;
	#oauthRefreshInFlight = new Map<number, Promise<AuthCredentialSnapshotEntry>>();
	#inFlight = new Map<number, Promise<OAuthCredentials>>();
	#recentMints = new Map<number, { provider: string; access: string; at: number }>();
	/** Refresh tokens rejected after taking over a stalled refresher's lease; that refresher may still save until `until`. */
	#stalledRefreshes = new Map<number, { refresh: string; until: number }>();
	#heldBackRenewals = new Map<number, { access: string; retryAt: number }>();
	#pending = new Set<Promise<unknown>>();
	#cancelCleanup?: () => void;
	#shuttingDown = false;

	constructor(deps: OAuthRefresherDeps) {
		this.#deps = deps;
	}

	#recentMint(id: number): { provider: string; credential: OAuthCredential } | undefined {
		const mint = this.#recentMints.get(id);
		if (!mint) return undefined;
		const now = Date.now();
		if (now - mint.at >= OAUTH_REMINT_COOLDOWN_MS) {
			this.#recentMints.delete(id);
			return undefined;
		}
		const credential = this.#deps.pool.entries(mint.provider).find(entry => entry.id === id)?.credential;
		if (
			credential?.type !== "oauth" ||
			credential.access !== mint.access ||
			credential.expires <= now + oauthRefreshSkewMs(mint.provider)
		) {
			this.#recentMints.delete(id);
			return undefined;
		}
		return { provider: mint.provider, credential };
	}

	#rememberMint(provider: string, id: number, credential: OAuthCredentials): void {
		const now = Date.now();
		for (const [cachedId, mint] of this.#recentMints) {
			if (now - mint.at >= OAUTH_REMINT_COOLDOWN_MS) this.#recentMints.delete(cachedId);
		}
		this.#recentMints.set(id, { provider, access: credential.access, at: now });
	}

	#mintsLocally(): boolean {
		return this.#deps.override ? this.#deps.overrideMints === true : true;
	}

	async #handBackLease(
		leaseStore: CredentialRefreshLeaseStore,
		credentialId: number,
		owner: string,
		holder: CredentialRefreshLeaseHolder,
	): Promise<boolean> {
		const deadline = Date.now() + PERSIST_TIMEOUT_MS;
		for (let attempt = 0; ; attempt++) {
			try {
				return leaseStore.handBackCredentialRefreshLease?.(credentialId, owner, holder) ?? false;
			} catch (error) {
				if (!isSqliteBusyError(error)) throw error;
				if (Date.now() >= deadline) return false;
			}
			await Bun.sleep(Math.min(PERSIST_RETRY_MAX_MS, LEASE_POLL_MS * 2 ** attempt));
		}
	}

	async #leaveLease(
		leaseStore: CredentialRefreshLeaseStore,
		credentialId: number,
		owner: string,
		takenOverFrom: CredentialRefreshLeaseHolder | undefined,
	): Promise<void> {
		if (!takenOverFrom) {
			leaseStore.releaseCredentialRefreshLease(credentialId, owner);
			return;
		}
		try {
			await this.#handBackLease(leaseStore, credentialId, owner, takenOverFrom);
		} catch (error) {
			// The lease then expires still naming this refresher, a recent holder.
			logger.warn("OAuth refresh could not hand a taken-over lease back", { credentialId, error: String(error) });
		}
	}

	#track<R>(pending: Promise<R>): Promise<R> {
		// Add before registering: postmortem during exit drains synchronously registered work immediately.
		this.#pending.add(pending);
		this.#armShutdownDrain();
		const done = () => {
			this.#pending.delete(pending);
			if (!this.#pending.size && !this.#shuttingDown) this.#disarmShutdownDrain();
		};
		void pending.then(done, done);
		return pending;
	}

	#armShutdownDrain(): void {
		this.#cancelCleanup ??= postmortem.register("oauth-refresh", () => this.#drain(), {
			exitOnly: true,
			deadlineMs: SHUTDOWN_WAIT_MS,
			waitMessage: "Waiting for the login refresh to finish saving",
		});
	}

	#disarmShutdownDrain(): void {
		this.#cancelCleanup?.();
		this.#cancelCleanup = undefined;
	}

	async #drain(): Promise<void> {
		this.#shuttingDown = true;
		while (this.#pending.size > 0) await Promise.allSettled(this.#pending);
	}

	close(closeStore: () => void): void {
		this.#shuttingDown = true;
		if (!this.#pending.size) {
			this.#disarmShutdownDrain();
			closeStore();
			return;
		}
		void this.#drain().then(() => {
			this.#disarmShutdownDrain();
			try {
				closeStore();
			} catch (error) {
				logger.warn("Credential store close after OAuth refresh drain failed", { error: String(error) });
			}
		});
	}

	#storedTarget<T extends OAuthCredential>(
		provider: string,
		options: StoredOAuthRefreshOptions<T>,
		skewMs: number,
	): { settled: StoredOAuthRefreshResult<T> } | { row: StoredAuthCredential; current: T } {
		const rows = this.#deps.store.listAuthCredentials(provider);
		this.#deps.pool.replace(
			provider,
			rows.map(r => ({ id: r.id, credential: r.credential })),
		);
		const row = rows.find(
			e => e.credential.type === "oauth" && (options.credentialId === undefined || e.id === options.credentialId),
		);
		const current = row?.credential.type === "oauth" ? options.credentialFromRow(row.credential) : undefined;
		if (!row || !current)
			return { settled: { credential: undefined, refreshed: false, removed: false } as StoredOAuthRefreshResult<T> };
		const fresh = Date.now() + skewMs < current.expires;
		const obs = options.observedCredential;
		const newer =
			options.rejectedAccess !== undefined
				? current.access !== options.rejectedAccess
				: obs
					? options.forceRefresh
						? current.access !== obs.access || current.refresh !== obs.refresh
						: !authCredentialEquals(current, obs)
					: false;
		if ((fresh && (newer || !options.forceRefresh)) || (options.canRefresh && !options.canRefresh(current))) {
			return { settled: { credential: current, refreshed: false, removed: false } as StoredOAuthRefreshResult<T> };
		}
		return { row, current };
	}

	async #storedOutcome<T extends OAuthCredential>(
		provider: string,
		id: number,
		options: StoredOAuthRefreshOptions<T>,
	) {
		await this.#deps.pool.reload();
		const latest = this.#deps.pool.entries(provider).find(e => e.id === id)?.credential;
		return {
			result: {
				credential: latest?.type === "oauth" ? options.credentialFromRow(latest) : undefined,
				refreshed: false,
				removed: false,
			},
		};
	}

	async #persistExchanged(
		provider: string,
		id: number,
		expectedData: string,
		cred: OAuthCredential,
		lease: { store: CredentialRefreshLeaseStore; owner: string } | undefined,
		fps: Record<string, unknown>,
	): Promise<boolean> {
		const deadline = Date.now() + PERSIST_TIMEOUT_MS;
		let refused = false;
		for (let attempt = 0; ; attempt++) {
			if (attempt > 0 && Date.now() >= deadline) {
				if (refused) {
					logger.warn("OAuth exchanged token not saved before the save deadline", fps);
					return false;
				}
				throw new AIError.ConfigurationError("OAuth exchanged token could not be saved: store stayed busy");
			}
			let renewed = true;
			try {
				if (lease) renewed = renewOrAcquire(lease.store, id, lease.owner);
				const saved =
					this.#deps.store.tryUpdateAuthCredentialIfMatches?.(
						id,
						expectedData,
						cred,
						lease ? { owner: lease.owner, nowMs: Date.now() } : undefined,
					) ?? false;
				if (saved) return true;
				const stored = this.#deps.store.listAuthCredentials(provider).find(e => e.id === id);
				if (!stored || serializeCredential(provider, stored.credential)?.data !== expectedData) {
					logger.warn("OAuth exchanged token not saved", { ...fps, leaseHeld: renewed });
					return false;
				}
				if (!lease) {
					logger.warn("OAuth exchanged token save refused without a refresh lease", {
						...fps,
						leaseHeld: false,
					});
					return false;
				}
				const holder = lease.store.getCredentialRefreshLeaseHolder?.(id);
				if (holder?.owner === lease.owner && holder.expiresAtMs > Date.now()) {
					logger.warn("OAuth exchanged token save refused under our own live lease", {
						...fps,
						leaseHeld: true,
					});
					return false;
				}
				if (!refused) {
					logger.warn("OAuth exchanged token save refused while a peer holds the lease; retrying", {
						...fps,
						leaseHeld: renewed,
					});
				}
				refused = true;
			} catch (error) {
				if (!isSqliteBusyError(error)) {
					logger.error("OAuth exchanged token could not be saved", { ...fps, error: String(error) });
					throw error;
				}
				refused = false;
				logger.warn("OAuth exchanged token save hit a busy store; retrying", { ...fps, attempt });
			}
			await Bun.sleep(Math.min(PERSIST_RETRY_MAX_MS, LEASE_POLL_MS * 2 ** attempt));
		}
	}

	#fail<T extends OAuthCredential>(
		options: StoredOAuthRefreshOptions<T>,
		current: T,
		error: unknown,
	): StoredOAuthRefreshResult<T> {
		options.onRefreshFailure?.(error);
		const keep =
			typeof options.keepCredentialOnRefreshFailure === "function"
				? options.keepCredentialOnRefreshFailure(error)
				: options.keepCredentialOnRefreshFailure === true;
		if (keep) return { credential: current, refreshed: false, removed: false };
		throw error;
	}

	refreshStored<T extends OAuthCredential = OAuthCredential>(
		provider: string,
		options: StoredOAuthRefreshOptions<T>,
	): Promise<StoredOAuthRefreshResult<T>> {
		if (this.#shuttingDown) return Promise.reject(new AIError.AbortError("OAuth refresh stopped during shutdown"));
		return this.#track(this.#refreshStored(provider, options));
	}

	async #refreshStored<T extends OAuthCredential>(
		provider: string,
		options: StoredOAuthRefreshOptions<T>,
	): Promise<StoredOAuthRefreshResult<T>> {
		const skewMs = options.refreshSkewMs ?? oauthRefreshSkewMs(provider);
		const leaseStore = hasRefreshLeases(this.#deps.store) ? this.#deps.store : undefined;
		const owner = crypto.randomUUID();
		let leasedId: number | undefined;
		let takenOverFrom: CredentialRefreshLeaseHolder | undefined;
		const deadline = Date.now() + (options.refreshTimeoutMs ?? REFRESH_TIMEOUT_MS);
		const timeoutErr = () =>
			new AIError.OAuthError(`OAuth token refresh timed out for provider: ${provider}`, {
				kind: "timeout",
				provider,
			});

		while (leaseStore) {
			if (this.#shuttingDown) throw new AIError.AbortError("OAuth refresh stopped during shutdown");
			if (options.signal?.aborted) throw new AIError.AbortError("OAuth refresh ownership aborted by caller");
			const target = this.#storedTarget(provider, options, skewMs);
			if ("settled" in target) return target.settled;
			if (Date.now() >= deadline) return this.#fail(options, target.current, timeoutErr());
			// Wait out a stalled refresher whose token was just rejected instead of replaying it.
			const stalled = this.#stalledRefreshes.get(target.row.id);
			if (stalled) {
				const stalledMs = stalled.until - Date.now();
				if (stalled.refresh === target.current.refresh && stalledMs > 0) {
					await raceSignal(
						Bun.sleep(Math.min(stalledMs, deadline - Date.now(), LEASE_WAIT_MAX_MS)),
						options.signal,
						"OAuth refresh wait for a stalled refresher aborted by caller",
					);
					continue;
				}
				this.#stalledRefreshes.delete(target.row.id);
			}
			const priorHolder = leaseStore.getCredentialRefreshLeaseHolder?.(target.row.id);
			if (leaseStore.tryAcquireCredentialRefreshLease(target.row.id, owner, Date.now() + LEASE_TTL_MS)) {
				leasedId = target.row.id;
				if (
					priorHolder &&
					priorHolder.owner !== owner &&
					Date.now() - priorHolder.expiresAtMs < OAUTH_REFRESH_STALLED_OWNER_MS
				) {
					takenOverFrom = priorHolder;
				}
				break;
			}
			const exp = leaseStore.getCredentialRefreshLeaseExpiresAt(target.row.id);
			const waitMs =
				exp === undefined ? LEASE_POLL_MS : Math.min(Math.max(exp - Date.now(), LEASE_POLL_MS), LEASE_WAIT_MAX_MS);
			const remaining = deadline - Date.now();
			if (remaining <= 0) return this.#fail(options, target.current, timeoutErr());
			await raceSignal(
				Bun.sleep(Math.min(waitMs, remaining)),
				options.signal,
				"OAuth refresh ownership wait aborted by caller",
			);
		}
		try {
			const target = this.#storedTarget(provider, options, skewMs);
			if ("settled" in target) return target.settled;
			// Arm the drain first: once exit has begun, arming it sets `#shuttingDown`, stopping before token exchange.
			this.#armShutdownDrain();
			if (this.#shuttingDown || options.signal?.aborted)
				throw new AIError.AbortError("OAuth refresh stopped before token exchange");
			const serialized = serializeCredential(provider, target.row.credential);
			if (!serialized) return { credential: target.current, refreshed: false, removed: false };
			if (Date.now() >= deadline) return this.#fail(options, target.current, timeoutErr());
			const exchange = this.#track(
				this.#exchangeLeased(
					provider,
					options,
					target.row,
					target.current,
					serialized.data,
					leaseStore,
					leasedId,
					owner,
					takenOverFrom,
				),
			);
			leasedId = undefined;
			const budget = Promise.withResolvers<"timeout">();
			const timer = setTimeout(() => budget.resolve("timeout"), Math.max(deadline - Date.now(), 0));
			const outcome = await Promise.race([exchange, budget.promise]).finally(() => clearTimeout(timer));
			if (outcome === "timeout") return this.#fail(options, target.current, timeoutErr());
			return "result" in outcome ? outcome.result : this.#fail(options, target.current, outcome.failure);
		} finally {
			if (leasedId !== undefined && leaseStore) {
				void this.#track(this.#leaveLease(leaseStore, leasedId, owner, takenOverFrom));
			}
		}
	}

	async #exchangeLeased<T extends OAuthCredential>(
		provider: string,
		options: StoredOAuthRefreshOptions<T>,
		row: StoredAuthCredential,
		current: T,
		expectedData: string,
		leaseStore: CredentialRefreshLeaseStore | undefined,
		leasedId: number | undefined,
		owner: string,
		takenOverFrom: CredentialRefreshLeaseHolder | undefined,
	): Promise<{ result: StoredOAuthRefreshResult<T> } | { failure: unknown }> {
		let keepLease = false;
		let saved = false;
		try {
			const renewStop = new AbortController();
			let leaseRenewalError: unknown;
			const renewal =
				leasedId !== undefined && leaseStore
					? (async () => {
							let delayMs = LEASE_RENEW_MS;
							while (!renewStop.signal.aborted) {
								await scheduler.wait(delayMs, { signal: renewStop.signal }).catch(() => undefined);
								if (renewStop.signal.aborted) return;
								try {
									if (!renewOrAcquire(leaseStore, leasedId, owner))
										throw new AIError.ConfigurationError(
											"OAuth refresh ownership was lost before persistence",
										);
									delayMs = LEASE_RENEW_MS;
								} catch (error) {
									if (!isSqliteBusyError(error)) throw error;
									delayMs = LEASE_POLL_MS;
								}
							}
						})().catch(error => {
							leaseRenewalError = error;
						})
					: undefined;
			const refreshAbort = new AbortController();
			const backstopReached = Promise.withResolvers<never>();
			const backstop = setTimeout(() => {
				const err = new AIError.OAuthError(`OAuth token refresh timed out for provider: ${provider}`, {
					kind: "timeout",
					provider,
				});
				refreshAbort.abort(err);
				backstopReached.reject(err);
			}, EXCHANGE_BACKSTOP_MS);
			let refreshed: OAuthCredentials;
			try {
				refreshed = await Promise.race([options.refresh(current, refreshAbort.signal), backstopReached.promise]);
			} catch (error) {
				if (!options.isDefinitiveFailure?.(error)) return { failure: error };
				if (takenOverFrom && leaseStore && leasedId !== undefined) {
					this.#stalledRefreshes.set(row.id, {
						refresh: current.refresh,
						until: takenOverFrom.expiresAtMs + OAUTH_REFRESH_STALLED_OWNER_MS,
					});
					renewStop.abort();
					await renewal;
					keepLease = true;
					const handedBack = await this.#handBackLease(leaseStore, leasedId, owner, takenOverFrom).catch(
						(handBackError: unknown) => {
							logger.warn("OAuth refresh could not hand a taken-over lease back", {
								credentialId: row.id,
								error: String(handBackError),
							});
							return false;
						},
					);
					logger.warn("OAuth refresh token rejected after taking over a stalled refresher; not disabling", {
						provider,
						credentialId: row.id,
						spentRefresh: tokenFp(current.refresh),
						handedBack,
					});
					return {
						failure: new AIError.OAuthError(
							`OAuth refresh for ${provider} waits for a stalled refresher that may still save its token`,
							{ kind: "token-refresh", provider },
						),
					};
				}
				const cause = options.disabledCause?.(error) ?? `oauth refresh failed: ${String(error)}`;
				if (
					this.#deps.store.tryDisableAuthCredentialIfMatches(
						row.id,
						expectedData,
						cause,
						leasedId !== undefined ? { owner, nowMs: Date.now() } : undefined,
					)
				) {
					this.#deps.pool.replace(
						provider,
						this.#deps.store
							.listAuthCredentials(provider)
							.filter(e => e.id !== row.id)
							.map(e => ({ id: e.id, credential: e.credential })),
					);
					this.#deps.pool.reset(provider);
					this.#deps.pool.emitDisabled(credentialDisabledEvent(provider, row, cause));
					return { result: { credential: undefined, refreshed: false, removed: true } };
				}
				return this.#storedOutcome(provider, row.id, options);
			} finally {
				renewStop.abort();
				await renewal;
				clearTimeout(backstop);
			}
			const merged: T = options.mergeRefreshedCredential
				? options.mergeRefreshedCredential(current, refreshed)
				: mergeRefreshedCredential(current, refreshed);
			const fps = {
				provider,
				credentialId: row.id,
				spentRefresh: tokenFp(current.refresh),
				access: tokenFp(merged.access),
				refresh: tokenFp(merged.refresh),
				expires: merged.expires,
			};
			logger.info("OAuth token exchange succeeded", fps);
			if (leaseRenewalError) {
				logger.warn("OAuth refresh lost its lease before saving the exchanged token", fps);
				if (!this.#deps.store.tryUpdateAuthCredentialIfMatches) throw leaseRenewalError;
			}
			if (this.#deps.store.tryUpdateAuthCredentialIfMatches) {
				if (
					!(await this.#persistExchanged(
						provider,
						row.id,
						expectedData,
						merged,
						leasedId !== undefined && leaseStore ? { store: leaseStore, owner } : undefined,
						fps,
					))
				) {
					logger.warn("OAuth refresh lost its compare-and-set; exchanged token not saved", fps);
					return this.#storedOutcome(provider, row.id, options);
				}
			} else {
				this.#deps.store.updateAuthCredential(row.id, merged);
			}
			saved = true;
			this.#deps.blocks.clearOAuthRefreshFailure(provider, row.id);
			if (this.#mintsLocally()) this.#rememberMint(provider, row.id, merged);
			this.#deps.pool.replace(
				provider,
				this.#deps.store.listAuthCredentials(provider).map(e => ({ id: e.id, credential: e.credential })),
			);
			return { result: { credential: merged, refreshed: true, removed: false } };
		} finally {
			if (leasedId !== undefined && leaseStore && !keepLease) {
				if (saved) leaseStore.releaseCredentialRefreshLease(leasedId, owner);
				else await this.#leaveLease(leaseStore, leasedId, owner, takenOverFrom);
			}
		}
	}

	async disableDefinitiveFailure(
		provider: string,
		id: number | undefined,
		attempted: OAuthCredential,
		index: number,
		errorMsg: string,
	): Promise<"disabled" | "peer-rotated" | "cas-lost"> {
		if (id !== undefined) {
			const latest = this.#deps.store.listAuthCredentials(provider).find(r => r.id === id)?.credential;
			if (latest?.type === "oauth" && latest.refresh !== attempted.refresh) {
				logger.debug("OAuth refresh race detected; another process rotated token first", {
					provider,
					index,
					credentialId: id,
				});
				await this.#deps.pool.reload();
				return "peer-rotated";
			}
		}
		if (id === undefined) {
			await this.#deps.pool.reload();
			return "cas-lost";
		}
		if (!this.#deps.pool.disableIfMatches(provider, id, attempted, `oauth refresh failed: ${errorMsg}`)) {
			logger.debug("OAuth refresh disable lost CAS; reloading after peer rotation", { provider, index });
			await this.#deps.pool.reload();
			return "cas-lost";
		}
		return "disabled";
	}

	refresh(
		provider: Provider,
		credential: OAuthCredential,
		id: number | undefined,
		signal?: AbortSignal,
		reason?: OAuthRefreshReason,
		rejectedAccess?: string,
	): Promise<OAuthCredentials> {
		if (this.#shuttingDown) {
			const inFlight = id === undefined ? undefined : this.#inFlight.get(id);
			if (inFlight) return raceSignal(inFlight, signal, "credential refresh aborted");
			const current = normalizeOAuthCredentialExpiry(provider, credential);
			if (Date.now() + oauthRefreshSkewMs(provider) < current.expires) return Promise.resolve(current);
			return Promise.reject(new AIError.AbortError("OAuth refresh stopped during shutdown"));
		}
		if (reason === "auth-recovery" && id !== undefined && !this.#inFlight.has(id)) {
			const recent = this.#recentMint(id);
			if (recent && recent.credential.access !== rejectedAccess) return Promise.resolve(recent.credential);
		}
		const current = normalizeOAuthCredentialExpiry(provider, credential);
		const held = reason === undefined && id !== undefined ? this.#heldBackRenewals.get(id) : undefined;
		if (held?.access === current.access && Date.now() < Math.min(held.retryAt, current.expires)) {
			return Promise.resolve(current);
		}
		const refreshed = this.#track(
			this.#refreshSingleFlight(provider, credential, id, signal, reason, rejectedAccess),
		);
		if (reason !== undefined || id === undefined) return refreshed;
		return refreshed.catch(error => {
			if (signal?.aborted) throw error;
			return this.#keepUnexpired(provider, current, id, error);
		});
	}

	#keepUnexpired(provider: Provider, current: OAuthCredential, credentialId: number, error: unknown): OAuthCredential {
		const stored = this.#deps.pool.entries(provider).find(entry => entry.id === credentialId)?.credential;
		if (
			(error instanceof Error && error.name === "AbortError") ||
			AIError.isDefinitiveOAuthFailure(error) ||
			Date.now() >= current.expires ||
			stored?.type !== "oauth" ||
			stored.access !== current.access
		) {
			throw error;
		}
		this.#heldBackRenewals.set(credentialId, {
			access: current.access,
			retryAt: Date.now() + OAUTH_RENEWAL_RETRY_MS,
		});
		logger.warn("OAuth refresh failed; serving the unexpired access token", {
			provider,
			credentialId,
			expires: current.expires,
			error: String(error),
		});
		return current;
	}

	async #refreshSingleFlight(
		provider: Provider,
		credential: OAuthCredential,
		id: number | undefined,
		signal?: AbortSignal,
		reason?: OAuthRefreshReason,
		rejectedAccess?: string,
	): Promise<OAuthCredentials> {
		const current = normalizeOAuthCredentialExpiry(provider, credential);
		if (id !== undefined) {
			const existing = this.#inFlight.get(id);
			if (existing) {
				const joined = await raceSignal(existing, signal, "credential refresh aborted");
				return rejectedAccess === undefined || joined.access !== rejectedAccess
					? joined
					: this.#refreshSingleFlight(provider, credential, id, signal, reason, rejectedAccess);
			}
		}
		if (Date.now() + oauthRefreshSkewMs(provider) < current.expires) return current;
		if (signal?.aborted) throw new AIError.AbortError("credential refresh aborted");
		const run = async (): Promise<OAuthCredentials> => {
			if (id !== undefined && hasRefreshLeases(this.#deps.store)) {
				const result = await this.refreshStored(provider, {
					credentialId: id,
					observedCredential: current,
					credentialFromRow: row => row,
					forceRefresh: current.expires === 0,
					rejectedAccess: reason === "auth-recovery" ? rejectedAccess : undefined,
					signal,
					refresh: (cur, sig) => this.#requestRefresh(provider, cur, id, sig, reason, undefined),
					isDefinitiveFailure: reason === "usage-probe" ? undefined : err => AIError.isDefinitiveOAuthFailure(err),
					disabledCause: err => `oauth refresh failed: ${String(err)}`,
				});
				if (!result.credential)
					throw new AIError.OAuthError(`OAuth credential no longer exists for provider: ${provider}`, {
						kind: "token-refresh",
						provider,
					});
				if ((result.refreshed ? Date.now() : Date.now() + oauthRefreshSkewMs(provider)) < result.credential.expires)
					return result.credential;
				throw new AIError.OAuthError(
					`OAuth refresh did not produce a usable credential for provider: ${provider}`,
					{ kind: "token-refresh", provider },
				);
			}
			const refreshed = await this.#requestRefresh(provider, current, id, signal, reason, REFRESH_TIMEOUT_MS);
			if (id !== undefined) this.#deps.blocks.clearOAuthRefreshFailure(provider, id);
			return refreshed;
		};
		if (id === undefined) return run();
		const promise = this.#track(
			run()
				.then(refreshed => {
					if (!hasRefreshLeases(this.#deps.store) && this.#mintsLocally()) {
						this.#rememberMint(provider, id, refreshed);
					}
					return refreshed;
				})
				.finally(() => this.#inFlight.delete(id)),
		);
		this.#inFlight.set(id, promise);
		return raceSignal(promise, signal, "credential refresh aborted");
	}

	async #requestRefresh(
		provider: Provider,
		credential: OAuthCredential,
		id: number | undefined,
		signal: AbortSignal | undefined,
		reason: OAuthRefreshReason | undefined,
		timeoutMs: number | undefined,
	): Promise<OAuthCredentials> {
		const work =
			this.#deps.override && id !== undefined
				? this.#deps.override(provider, id, credential, signal, reason)
				: refreshProviderOAuthToken(provider, credential, signal, reason);
		if (timeoutMs === undefined) return work;
		const cancel = Promise.withResolvers<never>();
		const timer = setTimeout(
			() =>
				cancel.reject(
					new AIError.OAuthError(`OAuth token refresh timed out for provider: ${provider}`, {
						kind: "timeout",
						provider,
					}),
				),
			timeoutMs,
		);
		const onAbort = () => cancel.reject(new AIError.AbortError("OAuth token refresh aborted by caller"));
		if (signal) signal.aborted ? onAbort() : signal.addEventListener("abort", onAbort, { once: true });
		try {
			return await Promise.race([work, cancel.promise]);
		} finally {
			clearTimeout(timer);
			signal?.removeEventListener("abort", onAbort);
		}
	}

	async refreshById(
		id: number,
		signal?: AbortSignal,
		options?: OAuthRefreshByIdOptions,
	): Promise<AuthCredentialSnapshotEntry> {
		if (this.#shuttingDown) throw new AIError.AbortError("OAuth refresh stopped during shutdown");
		const existing = this.#oauthRefreshInFlight.get(id);
		if (existing) {
			const joined = await raceSignal(existing, signal, "credential refresh aborted");
			if (
				options?.rejectedAccess === undefined ||
				joined.credential.type !== "oauth" ||
				joined.credential.access !== options.rejectedAccess
			) {
				return joined;
			}
			return this.refreshById(id, signal, options);
		}
		const recent = options?.reuseRecentMint ? this.#recentMint(id) : undefined;
		if (recent && recent.credential.access !== options?.rejectedAccess) {
			return snapshotEntry(id, recent.provider, recent.credential);
		}
		if (signal?.aborted) throw new AIError.AbortError("credential refresh aborted");

		const promise = (async () => {
			this.#deps.pool.bump("credential-refresh-start");
			try {
				return await this.#forceRefreshByIdUnshared(id, signal, options?.reason, options?.rejectedAccess);
			} catch (error) {
				this.#deps.pool.bump("credential-refresh-failure");
				throw error;
			} finally {
				this.#oauthRefreshInFlight.delete(id);
			}
		})();
		this.#oauthRefreshInFlight.set(id, this.#track(promise));
		return raceSignal(promise, signal, "credential refresh aborted");
	}

	async #forceRefreshByIdUnshared(
		id: number,
		signal?: AbortSignal,
		reason?: OAuthRefreshReason,
		rejectedAccess?: string,
	): Promise<AuthCredentialSnapshotEntry> {
		for (const provider of this.#deps.pool.providers()) {
			const target = this.#deps.pool.entries(provider).find(e => e.id === id);
			if (!target) continue;
			if (target.credential.type !== "oauth")
				throw new AIError.ValidationError(
					`Credential ${id} is not OAuth (provider=${provider}, type=${target.credential.type})`,
				);
			const attempted = target.credential;
			const refreshed = await this.#refreshSingleFlight(
				provider as Provider,
				{ ...attempted, expires: 0 },
				id,
				signal,
				reason,
				rejectedAccess,
			).catch(async error => {
				if (
					reason !== "usage-probe" &&
					AIError.isDefinitiveOAuthFailure(error) &&
					!this.#deps.pool.disableIfMatches(provider, id, attempted, `oauth refresh failed: ${String(error)}`)
				) {
					await this.#deps.pool.reload();
				}
				throw error;
			});
			const updated = mergeRefreshedCredential(attempted, refreshed);
			if (this.#deps.pool.replaceById(provider, id, updated) === -1)
				throw new AIError.ValidationError(`No credential with id=${id}`);
			return snapshotEntry(id, provider, updated);
		}
		throw new AIError.ValidationError(`No credential with id=${id}`);
	}
}
