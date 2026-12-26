import {
	authPolicyFor,
	providerDisabledReason,
	providerListedFrom,
	providerLoginWarning,
	scheduledDisablesInEffect,
} from "@lina-agent-runtime/catalog/compat/auth";
import type { CredentialsApi, OAuthRefreshReason } from "../../auth/types";
import * as AIError from "../../error";
import { jwtExpiryMs, NEVER_EXPIRES } from "../engine/common";
import { getProviderDefinition } from "../registry";
import type { OAuthCredentials, OAuthProviderId, OAuthProviderInfo, OAuthProviderInterface } from "./types";

export type * from "./types";

const customOAuthProviders = new Map<string, OAuthProviderInterface>();

/** Paused provider ids the end user turned back on (see {@link setUnpausedProviders}). */
let unpausedProviders: ReadonlySet<string> = new Set();

/** Bumped whenever {@link providerPauseReason} may answer differently for some id. */
let pauseRevision = 0;

/** Counter moving whenever paused-provider membership may have changed. */
export function providerPauseRevision(): number {
	return pauseRevision + scheduledDisablesInEffect();
}

function notePauseOverride(provider: string): void {
	if (providerDisabledReason(provider) !== undefined) pauseRevision++;
}

/** Turns paused providers back on so their stored or env credentials resolve. */
export function setUnpausedProviders(providers: Iterable<string>): void {
	const next = new Set(providers);
	if (next.size === unpausedProviders.size && [...next].every(provider => unpausedProviders.has(provider))) return;
	unpausedProviders = next;
	pauseRevision++;
}

/** Register a custom OAuth provider. */
export function registerOAuthProvider(provider: OAuthProviderInterface): void {
	customOAuthProviders.set(provider.id, provider);
	notePauseOverride(provider.id);
}

/** Remove a custom OAuth provider by ID. */
export function unregisterOAuthProvider(id: string): void {
	if (customOAuthProviders.delete(id)) notePauseOverride(id);
}

/** Get a custom OAuth provider by ID. */
export function getOAuthProvider(id: OAuthProviderId): OAuthProviderInterface | undefined {
	return customOAuthProviders.get(id);
}

/** Why `provider` is paused by its auth rules, or undefined when reachable. */
export function providerPauseReason(provider: string): string | undefined {
	if (customOAuthProviders.has(provider) || unpausedProviders.has(provider)) return undefined;
	return providerDisabledReason(provider);
}

/** Throws {@link AIError.ProviderDisabledError} when {@link providerPauseReason} pauses `provider`. */
export function assertProviderEnabled(provider: string): void {
	const reason = providerPauseReason(provider);
	if (reason !== undefined) throw new AIError.ProviderDisabledError(provider, reason);
}

/** Account risk warning for a built-in login, or undefined. */
export function loginRiskWarning(provider: string): string | undefined {
	return customOAuthProviders.has(provider) ? undefined : providerLoginWarning(provider);
}

/** Whether login pickers offer `provider` now. */
export function isLoginListed(provider: OAuthProviderInfo, credentials?: Pick<CredentialsApi, "has">): boolean {
	if (customOAuthProviders.has(provider.id)) return true;
	const listedFrom = providerListedFrom(provider.id);
	return (
		listedFrom === undefined ||
		listedFrom <= Date.now() ||
		credentials?.has(provider.storeCredentialsAs ?? provider.id) === true
	);
}

/** Remove all custom OAuth providers registered by a source. */
export function unregisterOAuthProviders(sourceId: string): void {
	for (const [id, provider] of customOAuthProviders.entries()) {
		if (provider.sourceId === sourceId) {
			customOAuthProviders.delete(id);
			notePauseOverride(id);
		}
	}
}

/** Refresh a built-in OAuth grant (built-ins carry no refresh flow in LINA). */
export async function refreshOAuthToken(
	provider: OAuthProviderId,
	credentials: OAuthCredentials,
	signal?: AbortSignal,
	reason?: OAuthRefreshReason,
): Promise<OAuthCredentials> {
	if (!credentials) {
		throw new AIError.OAuthError(`No OAuth credentials found for ${provider}`, {
			kind: "validation",
			provider,
		});
	}
	assertProviderEnabled(provider);
	const def = getProviderDefinition(provider);
	if (!def?.login) {
		throw new AIError.OAuthError(`Unknown OAuth provider: ${provider}`, {
			kind: "validation",
			provider,
		});
	}
	return def.refreshToken ? def.refreshToken(credentials, signal, reason) : credentials;
}

/** Refresh `credentials` through the custom OAuth provider owning `provider`, else built-in. */
export async function refreshProviderOAuthToken(
	provider: OAuthProviderId,
	credentials: OAuthCredentials,
	signal?: AbortSignal,
	reason?: OAuthRefreshReason,
): Promise<OAuthCredentials> {
	const custom = customOAuthProviders.get(provider);
	if (!custom) return refreshOAuthToken(provider, credentials, signal, reason);
	if (!custom.refreshToken) {
		throw new AIError.OAuthError(`OAuth provider "${provider}" does not support token refresh`, {
			kind: "configuration",
			provider,
		});
	}
	return custom.refreshToken(credentials, signal, reason);
}

const JWT_EXPIRY_SKEW_MS = 5 * 60_000;

export function normalizeOAuthCredentialExpiry<T extends OAuthCredentials>(provider: string, credentials: T): T {
	if (authPolicyFor(provider)?.expiry !== "jwt-or-never") return credentials;
	const normalizedExpires =
		credentials.expires > 0 && credentials.expires < 10_000_000_000
			? credentials.expires * 1000
			: credentials.expires;
	const expires = jwtExpiryMs(credentials.access, JWT_EXPIRY_SKEW_MS) ?? Math.max(normalizedExpires, NEVER_EXPIRES);
	return expires === credentials.expires ? credentials : ({ ...credentials, expires } as T);
}

/** Build API-key bytes for a provider from an already-fresh OAuth credential. */
export async function getOAuthApiKey(
	provider: OAuthProviderId,
	credentials: Record<string, OAuthCredentials>,
): Promise<{ newCredentials: OAuthCredentials; apiKey: string } | null> {
	let creds = credentials[provider];
	if (!creds) return null;

	const policy = authPolicyFor(provider);
	creds = normalizeOAuthCredentialExpiry(provider, creds);
	if (Date.now() >= creds.expires) {
		throw new AIError.OAuthError(
			`OAuth credential for ${provider} is expired and must be refreshed via AuthStorage before getOAuthApiKey is called`,
			{ kind: "validation", provider },
		);
	}
	const getApiKey = getProviderDefinition(provider)?.getApiKey;
	const apiKey = getApiKey
		? getApiKey(creds)
		: policy?.apiKeyFormat === "structured"
			? JSON.stringify({
					apiEndpoint: creds.apiEndpoint,
					token: creds.access,
					enterpriseUrl: creds.enterpriseUrl,
					projectId: creds.projectId,
					refreshToken: creds.refresh,
					expiresAt: creds.expires,
					email: creds.email,
					accountId: creds.accountId,
					tokenBasedBilling: creds.tokenBasedBilling,
				})
			: creds.access;
	return { newCredentials: creds, apiKey };
}

/** LINA offers no model-provider sign-in (#98), including extension-registered logins. */
export function getOAuthProviders(): OAuthProviderInfo[] {
	return [];
}

/** Provider id that stores `providerId`'s credentials. */
export function getOAuthCredentialProvider(providerId: string): string {
	return providerId;
}
