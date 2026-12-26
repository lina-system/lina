import { extractHttpStatusFromError } from "@lina-agent-runtime/utils";
import type {
	CredentialRotation,
	LimitsApi,
	OAuthAccess,
	OAuthApi,
	OAuthRefreshReason,
	OAuthRequestIdentity,
} from "./auth/types";
import * as AIError from "./error";
import { isAuthRetryableError, isInvalidatedOAuthTokenError, isRevokedOAuthBearerError } from "./error/auth-classify";
import { isAccountPolicyError, isUsageLimit } from "./error/flags";
import { isConcurrencyCapExclusion, isUsageLimitOutcome } from "./error/rate-limit";
import type { ServiceTier } from "./types";

/**
 * Context passed to an {@link ApiKeyResolver} implementing the a/b/c policy:
 * `error === undefined` → initial resolve; `!lastChance` → refresh same account;
 * `lastChance` → rotate to a sibling credential (up to {@link AUTH_RETRY_MAX_ATTEMPTS}).
 */
export interface ApiKeyResolveContext {
	lastChance: boolean;
	error: unknown;
	previousKey?: string;
	signal?: AbortSignal;
	/** Stamped by {@link withRequestServiceTier} so resolution prefers a credential offering this tier. */
	serviceTier?: ServiceTier;
}

/** Resolved API key plus optional credential provenance and service-tier hints. */
export interface ResolvedApiKey {
	apiKey: string;
	credentialId?: number;
	/** Underlying OAuth access token when `apiKey` wraps it in a structured document. */
	oauthAccess?: string;
	/** Set after `LimitsApi.rotate` slept out a sibling block so the driver accepts resending an already-tried bearer. */
	afterSiblingWait?: boolean;
	oauthIdentity?: OAuthRequestIdentity;
	/** True when no credential offered the requested tier; driver omits the tier rather than provoking a rejection. */
	serviceTierUnavailable?: boolean;
}

export type ApiKeyResolution = string | ResolvedApiKey | undefined;
export type ApiKeyResolver = (ctx: ApiKeyResolveContext) => Promise<ApiKeyResolution> | ApiKeyResolution;

/** Stamp `serviceTier` on every resolve of a resolver key; static keys and tierless requests pass through. */
export function withRequestServiceTier<K extends ApiKey | undefined>(key: K, serviceTier: ServiceTier | undefined): K;
export function withRequestServiceTier(
	key: ApiKey | undefined,
	serviceTier: ServiceTier | undefined,
): ApiKey | undefined {
	if (!isApiKeyResolver(key) || serviceTier === undefined) return key;
	return ctx => key({ ...ctx, serviceTier });
}

/** Tag on `disabledFeatures` when the serving credential did not offer the requested service tier. */
export const SERVICE_TIER_UNAVAILABLE_FEATURE = "service-tier";

/** Extract the bearer string from an {@link ApiKeyResolution}. */
export function resolvedApiKeyBearer(resolved: ApiKeyResolution): string | undefined {
	return (typeof resolved === "string" ? resolved : resolved?.apiKey) || undefined;
}

function errorMessage(error: unknown): string | undefined {
	return error instanceof Error ? error.message : typeof error === "string" ? error : undefined;
}

function isUsageLimitFailure(error: unknown): boolean {
	return isUsageLimit(error) || isUsageLimitOutcome(AIError.status(error), errorMessage(error));
}

/**
 * Step (c) after {@link LimitsApi.rotate}: return `undefined` when quota exhaustion found no sibling so outer
 * backoff holds; other declines re-resolve in case a peer refreshed the bearer.
 */
export function resolveAfterRotation(
	rotation: CredentialRotation,
	error: unknown,
	resolve: () => Promise<ResolvedApiKey | undefined>,
): Promise<ResolvedApiKey | undefined>;
export function resolveAfterRotation(
	rotation: CredentialRotation,
	error: unknown,
	resolve: () => Promise<ApiKeyResolution>,
): Promise<ApiKeyResolution>;
export async function resolveAfterRotation(
	rotation: CredentialRotation,
	error: unknown,
	resolve: () => Promise<ApiKeyResolution>,
): Promise<ApiKeyResolution> {
	if (!rotation.switched && isUsageLimitFailure(error)) return undefined;
	const resolved = await resolve();
	const apiKey = resolvedApiKeyBearer(resolved);
	if (!rotation.afterSiblingWait || apiKey === undefined) return resolved;
	return typeof resolved === "string"
		? { apiKey, afterSiblingWait: true }
		: { ...resolved, apiKey, afterSiblingWait: true };
}

const OAUTH_PROVENANCE_LIMIT = 8;

/** Bounded LRU map remembering which OAuth access token produced each served bearer for out-of-order 401 recovery. */
export function createOAuthProvenance(): {
	record: (resolved: ApiKeyResolution) => void;
	accessFor: (bearer: string | undefined) => string | undefined;
} {
	const byBearer = new Map<string, string>();
	return {
		record(resolved) {
			if (typeof resolved !== "object" || resolved === undefined || resolved.oauthAccess === undefined) return;
			byBearer.delete(resolved.apiKey);
			byBearer.set(resolved.apiKey, resolved.oauthAccess);
			while (byBearer.size > OAUTH_PROVENANCE_LIMIT) {
				const oldest = byBearer.keys().next();
				if (oldest.done) break;
				byBearer.delete(oldest.value);
			}
		},
		accessFor(bearer) {
			return bearer === undefined ? undefined : byBearer.get(bearer);
		},
	};
}

/** Return `"auth-recovery"` when the provider refused the bearer itself (401 or revoked-token 403). */
export function refreshReasonFor(error: unknown): OAuthRefreshReason | undefined {
	return AIError.status(error) === 401 || isRevokedOAuthBearerError(error) ? "auth-recovery" : undefined;
}

/** A static bearer string, or an {@link ApiKeyResolver} that mints/rotates one. */
export type ApiKey = string | ApiKeyResolver;

/** Keyless-provider credential marker; transports must not send it in authentication headers. */
export const NO_AUTH_SENTINEL = "N/A";

/** Narrows {@link ApiKey} to its resolver form. */
export function isApiKeyResolver(key: ApiKey | undefined): key is ApiKeyResolver {
	return typeof key === "function";
}

/** Perform the initial resolve of an {@link ApiKey}; static keys pass through unchanged. */
export async function resolveApiKeyOnce(
	key: ApiKey | undefined,
	signal?: AbortSignal,
	onResolved?: (resolved: ApiKeyResolution) => void,
): Promise<string | undefined> {
	if (key === undefined) return undefined;
	if (!isApiKeyResolver(key)) return key;
	const resolved = await key({ lastChance: false, error: undefined, signal });
	onResolved?.(resolved);
	return resolvedApiKeyBearer(resolved);
}

/** Reuse `seed` for the first initial resolution, delegating all subsequent resolutions to `resolver`. */
export function seedApiKeyResolver(seed: ApiKeyResolution, resolver: ApiKeyResolver): ApiKeyResolver {
	let seedPending = resolvedApiKeyBearer(seed) !== undefined;
	return ctx => {
		if (seedPending && ctx.error === undefined) {
			seedPending = false;
			return seed;
		}
		return resolver(ctx);
	};
}

// Re-exported from the error module (its new home); see error/auth-classify.ts.
export { isAuthRetryableError };

/** Legacy a/b/c retry sequence (`false` = refresh-same, `true` = rotate). */
export const AUTH_RETRY_STEPS: readonly boolean[] = [false, true];
export const AUTH_RETRY_MAX_ATTEMPTS = 64;

function isDirectCredentialRotationError(error: unknown): boolean {
	// Revoked bearer gets the same-login refresh a 401 gets, whatever else its body says.
	if (isRevokedOAuthBearerError(error)) return false;
	if (isAccountPolicyError(error) || isUsageLimit(error) || isInvalidatedOAuthTokenError(error)) return true;
	const status = AIError.status(error);
	const message = errorMessage(error);
	// Concurrency-cap 403s are transient; do not burn a sibling before backoff can retry.
	const isForbidden =
		status === 403 ||
		(status === undefined && message !== undefined && extractHttpStatusFromError({ message }) === 403);
	if (isForbidden && !isConcurrencyCapExclusion(status, message)) return true;
	return isUsageLimitOutcome(status, message);
}

/** Keep a quota reset actionable when a rotated sibling fails with 401. */
export function preferAuthRetryError(reported: unknown, next: unknown): unknown {
	return isUsageLimitFailure(reported) && AIError.status(next) === 401 ? reported : next;
}

/** Resolve a single retry step, swallowing resolver failures into `undefined`. */
export async function resolveRetryKey(
	resolver: ApiKeyResolver,
	lastChance: boolean,
	error: unknown,
	signal?: AbortSignal,
	previousKey?: string,
	onResolved?: (resolved: ApiKeyResolution) => void,
): Promise<string | undefined> {
	try {
		const rotateSibling = lastChance || isDirectCredentialRotationError(error);
		const resolved = await resolver({ lastChance: rotateSibling, error, signal, previousKey });
		onResolved?.(resolved);
		return resolvedApiKeyBearer(resolved);
	} catch {
		return undefined;
	}
}

export interface AuthRetryKeyState {
	attemptedKeys: Set<string>;
	lastKey: string;
	refreshedCurrent: boolean;
	tokenRefreshReplayUsed?: boolean;
	attempts: number;
}

export function createAuthRetryKeyState(initialKey: string): AuthRetryKeyState {
	return {
		attemptedKeys: new Set([initialKey]),
		lastKey: initialKey,
		refreshedCurrent: false,
		tokenRefreshReplayUsed: false,
		attempts: 1,
	};
}

function acceptRetryKey(
	state: AuthRetryKeyState,
	key: string,
	refreshedCurrent: boolean,
	afterSiblingWait = false,
): string | undefined {
	if ((!afterSiblingWait && state.attemptedKeys.has(key)) || state.attempts >= AUTH_RETRY_MAX_ATTEMPTS) {
		return undefined;
	}
	state.attemptedKeys.add(key);
	state.attempts += 1;
	state.lastKey = key;
	state.refreshedCurrent = refreshedCurrent;
	return key;
}

export async function resolveNextAuthRetryKey(
	state: AuthRetryKeyState,
	resolver: ApiKeyResolver,
	error: unknown,
	signal?: AbortSignal,
	onResolved?: (resolved: ApiKeyResolution) => void,
): Promise<string | undefined> {
	if (signal?.aborted || state.attempts >= AUTH_RETRY_MAX_ATTEMPTS) return undefined;
	if (error instanceof AIError.OAuthError && error.kind === "token-refresh") {
		if (state.tokenRefreshReplayUsed) return undefined;
		state.tokenRefreshReplayUsed = true;
		const refreshed = await resolveRetryKey(resolver, false, error, signal, state.lastKey, onResolved);
		state.refreshedCurrent = true;
		if (signal?.aborted || refreshed === undefined) return undefined;
		return acceptRetryKey(state, refreshed, true);
	}
	const directRotation = isDirectCredentialRotationError(error);
	if (!directRotation && !state.refreshedCurrent) {
		const refreshed = await resolveRetryKey(resolver, false, error, signal, state.lastKey, onResolved);
		state.refreshedCurrent = true;
		if (signal?.aborted) return undefined;
		if (refreshed !== undefined) {
			const accepted = acceptRetryKey(state, refreshed, true);
			if (accepted !== undefined) return accepted;
		}
	}

	if (signal?.aborted) return undefined;
	let afterSiblingWait = false;
	const rotated = await resolveRetryKey(resolver, true, error, signal, state.lastKey, resolved => {
		afterSiblingWait = typeof resolved === "object" && resolved.afterSiblingWait === true;
		onResolved?.(resolved);
	});
	if (signal?.aborted || rotated === undefined) return undefined;
	return acceptRetryKey(state, rotated, !directRotation, afterSiblingWait);
}

function oauthCredentialIdentity(access: OAuthAccess): string {
	return access.credentialId !== undefined ? `credential:${access.credentialId}` : `bearer:${access.accessToken}`;
}

async function runOAuthAttempt<T>(
	access: OAuthAccess,
	attempt: (access: OAuthAccess) => Promise<T>,
	isAuthError: (error: unknown) => boolean,
): Promise<{ ok: true; result: T } | { ok: false; error: unknown }> {
	try {
		return { ok: true, result: await attempt(access) };
	} catch (error) {
		if (!isAuthError(error)) throw error;
		return { ok: false, error };
	}
}

export type WithAuthOptions = {
	isAuthError?: (error: unknown) => boolean;
	signal?: AbortSignal;
	missingKeyMessage?: string;
};

/** Run an auth-protected operation through the a/b/c retry policy (static keys run once). */
export async function withAuth<T>(
	key: ApiKey | undefined,
	attempt: (key: string) => Promise<T>,
	opts?: WithAuthOptions,
): Promise<T> {
	const isAuthError = opts?.isAuthError ?? isAuthRetryableError;
	const missingKey = (): Error => new AIError.MissingApiKeyError(undefined, opts?.missingKeyMessage);

	if (!isApiKeyResolver(key)) {
		if (key === undefined) throw missingKey();
		return attempt(key);
	}

	const signal = opts?.signal;
	let initialKey: string | undefined;
	try {
		initialKey = await resolveApiKeyOnce(key, signal);
	} catch (error) {
		if (error instanceof AIError.MissingApiKeyError) throw error;
		// Surface broker/OAuth/network failures instead of masking them as "No API key".
		throw new AIError.ConfigurationError(
			`Failed to resolve API key: ${error instanceof Error ? error.message : String(error)}`,
			{ cause: error },
		);
	}
	if (initialKey === undefined) throw missingKey();

	const state = createAuthRetryKeyState(initialKey);
	let lastError: unknown;
	let reportedError: unknown;
	try {
		return await attempt(initialKey);
	} catch (error) {
		if (!isAuthError(error)) throw error;
		lastError = error;
		reportedError = error;
	}

	while (true) {
		const nextKey = await resolveNextAuthRetryKey(state, key, lastError, signal);
		if (nextKey === undefined) break;
		try {
			return await attempt(nextKey);
		} catch (error) {
			if (!isAuthError(error)) throw error;
			lastError = error;
			reportedError = preferAuthRetryError(reportedError, error);
		}
	}

	throw reportedError;
}

/** Structural slice of `AuthStorage` consumed by {@link withOAuthAccess} to avoid a runtime cycle. */
export interface OAuthAccessSource {
	readonly oauth: Pick<OAuthApi, "access">;
	readonly limits: Pick<LimitsApi, "rotate">;
}

export interface WithOAuthAccessOptions {
	sessionId?: string;
	signal?: AbortSignal;
	isAuthError?: (error: unknown) => boolean;
	seed?: OAuthAccess;
	missingAccessMessage?: string;
}

/** {@link withAuth} for full {@link OAuthAccess} objects, applying refresh-same then sibling rotation. */
export async function withOAuthAccess<T>(
	storage: OAuthAccessSource,
	provider: string,
	attempt: (access: OAuthAccess) => Promise<T>,
	opts?: WithOAuthAccessOptions,
): Promise<T> {
	const isAuthError = opts?.isAuthError ?? isAuthRetryableError;
	const { sessionId, signal } = opts ?? {};

	let lastAccess = opts?.seed ?? (await storage.oauth.access(provider, sessionId, { signal }));
	if (!lastAccess) {
		throw new AIError.MissingApiKeyError(
			provider,
			opts?.missingAccessMessage ?? `No OAuth credential available for provider: ${provider}`,
		);
	}

	const attemptedBearers = new Set([lastAccess.accessToken]);
	const attemptedIdentities = new Set([oauthCredentialIdentity(lastAccess)]);
	let attemptCount = 1;
	let refreshedCurrent = false;
	let tokenRefreshReplayUsed = false;
	const attemptResult = await runOAuthAttempt(lastAccess, attempt, isAuthError);
	if (attemptResult.ok) return attemptResult.result;

	let lastError = attemptResult.error;
	let reportedError: unknown = lastError;

	const tryAccess = async (
		next: OAuthAccess,
		checkIdentity: boolean,
		afterSiblingWait: boolean,
		nextRefreshedCurrent?: boolean,
	): Promise<{ tried: false } | { tried: true; ok: true; result: T } | { tried: true; ok: false }> => {
		const id = oauthCredentialIdentity(next);
		if (
			(!afterSiblingWait &&
				(attemptedBearers.has(next.accessToken) || (checkIdentity && attemptedIdentities.has(id)))) ||
			attemptCount >= AUTH_RETRY_MAX_ATTEMPTS
		) {
			return { tried: false };
		}
		attemptedIdentities.add(id);
		attemptedBearers.add(next.accessToken);
		attemptCount += 1;
		lastAccess = next;
		if (nextRefreshedCurrent !== undefined) refreshedCurrent = nextRefreshedCurrent;
		const res = await runOAuthAttempt(next, attempt, isAuthError);
		if (res.ok) return { tried: true, ok: true, result: res.result };
		lastError = res.error;
		reportedError = preferAuthRetryError(reportedError, res.error);
		return { tried: true, ok: false };
	};

	const safeRefresh = async (rejectedAccessToken: string, withReason: boolean): Promise<OAuthAccess | undefined> => {
		try {
			return await storage.oauth.access(provider, sessionId, {
				forceRefresh: true,
				...(withReason ? { refreshReason: refreshReasonFor(lastError) } : {}),
				rejectedAccessToken,
				signal,
			});
		} catch {
			return undefined;
		}
	};

	while (!signal?.aborted && attemptCount < AUTH_RETRY_MAX_ATTEMPTS) {
		if (lastError instanceof AIError.OAuthError && lastError.kind === "token-refresh") {
			if (tokenRefreshReplayUsed) break;
			tokenRefreshReplayUsed = true;
			refreshedCurrent = true;
			const next = await safeRefresh(lastAccess.accessToken, false);
			if (signal?.aborted || !next) break;
			const outcome = await tryAccess(next, false, false);
			if (!outcome.tried) break;
			if (outcome.ok) return outcome.result;
			continue;
		}

		const directRotation = isDirectCredentialRotationError(lastError);
		if (!directRotation && !refreshedCurrent) {
			refreshedCurrent = true;
			const next = await safeRefresh(lastAccess.accessToken, true);
			if (signal?.aborted) break;
			if (next) {
				const outcome = await tryAccess(next, false, false);
				if (outcome.tried) {
					if (outcome.ok) return outcome.result;
					continue;
				}
			}
		}

		if (signal?.aborted || attemptCount >= AUTH_RETRY_MAX_ATTEMPTS) break;
		let afterSiblingWait = false;
		let next: OAuthAccess | undefined;
		try {
			const rotation = await storage.limits.rotate(provider, sessionId, {
				error: lastError,
				signal,
				apiKey: lastAccess.accessToken,
				credentialId: lastAccess.credentialId,
			});
			if (!rotation.switched) break;
			afterSiblingWait = rotation.afterSiblingWait === true;
			next = await storage.oauth.access(provider, sessionId, { signal });
		} catch {
			next = undefined;
		}
		if (signal?.aborted || !next) break;
		const outcome = await tryAccess(next, true, afterSiblingWait, !directRotation);
		if (!outcome.tried) break;
		if (outcome.ok) return outcome.result;
	}

	throw reportedError;
}
