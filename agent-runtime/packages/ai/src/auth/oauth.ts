import * as AIError from "../error";
import type { OAuthProviderId } from "../registry/oauth/types";
import type { SessionAffinity } from "./affinity";
import { providerTypeKey } from "./blocks";
import type { KeyOverrides } from "./cascade";
import type { CredentialPool } from "./pool";
import type { OAuthRefresher } from "./refresh";
import type { CredentialSelector } from "./select";
import type {
	OAuthAccountIdentity,
	AuthApiKeyOptions,
	AuthCredentialSnapshotEntry,
	OAuthAccess,
	OAuthAccessResolution,
	OAuthAccountSummary,
	OAuthApi,
	OAuthCredential,
	OAuthLoginController,
	OAuthLoginIdentity,
	OAuthRefreshByIdOptions,
	StoredOAuthRefreshOptions,
	StoredOAuthRefreshResult,
} from "./types";

export interface OAuthAccountsDeps {
	pool: CredentialPool;
	overrides: KeyOverrides;
	selector: CredentialSelector;
	affinity: SessionAffinity;
	refresher: OAuthRefresher;
}

const identityOf = (cred: OAuthCredential) => ({
	accountId: cred.accountId,
	email: cred.email,
	projectId: cred.projectId,
	enterpriseUrl: cred.enterpriseUrl,
	orgId: cred.orgId,
	orgName: cred.orgName,
});

/** OAuth access resolution, account listings, and refusal of provider sign-ins (#98). */
export class OAuthAccounts implements OAuthApi {
	readonly #deps: OAuthAccountsDeps;
	constructor(deps: OAuthAccountsDeps) {
		this.#deps = deps;
	}

	async login(provider: OAuthProviderId, _ctrl: OAuthLoginController): Promise<OAuthLoginIdentity | undefined> {
		// LINA offers no provider sign-in (#98): neither built-in nor extension logins run.
		throw new AIError.ConfigurationError(`Unknown OAuth provider: ${provider}`);
	}

	async access(provider: string, sessionId?: string, options?: AuthApiKeyOptions): Promise<OAuthAccess | undefined> {
		if (this.#deps.overrides.suppressesOAuth(provider, this.#deps.affinity.isRestricted(provider, sessionId)))
			return undefined;
		const resolved = await this.#deps.selector.resolveOAuth(provider, sessionId, options);
		if (!resolved) return undefined;
		const { credential, credentialId } = resolved;
		return {
			accessToken: credential.access,
			credentialId,
			...identityOf(credential),
			apiEndpoint: credential.apiEndpoint,
			region: credential.region,
			inferenceRegion: credential.inferenceRegion,
		};
	}

	#selections(provider: string) {
		return this.#deps.pool
			.entries(provider)
			.map((entry, index) => ({ credentialId: entry.id, credential: entry.credential, index }))
			.filter(
				(e): e is { credentialId: number; credential: OAuthCredential; index: number } =>
					e.credential.type === "oauth",
			);
	}

	async accessAll(provider: string, options?: AuthApiKeyOptions): Promise<OAuthAccessResolution[]> {
		if (this.#deps.overrides.has(provider)) return [];
		const pk = providerTypeKey(provider, "oauth");
		return Promise.all(
			this.#selections(provider).map(async sel => {
				const fail = (error: string): OAuthAccessResolution => ({
					ok: false,
					credentialId: sel.credentialId,
					...identityOf(sel.credential),
					error,
				});
				try {
					let index = sel.index;
					if (options?.forceRefresh) {
						await this.refresh(sel.credentialId, options.signal, {
							reuseRecentMint: options.refreshReason === "auth-recovery",
							reason: options.refreshReason,
							rejectedAccess: options.rejectedAccessToken,
						});
						index = this.#deps.pool.entries(provider).findIndex(e => e.id === sel.credentialId);
						if (index === -1) throw new Error(`OAuth credential ${sel.credentialId} was removed during refresh`);
					}
					const resolved = await this.#deps.selector.tryOAuth(
						provider,
						{ credential: sel.credential, index },
						pk,
						undefined,
						options,
						{ checkUsage: false, allowBlocked: true, allowFallback: false },
					);
					if (!resolved) return fail("OAuth access unavailable");
					return {
						ok: true,
						credentialId: sel.credentialId,
						accessToken: resolved.credential.access,
						apiKey: resolved.apiKey,
						...identityOf(resolved.credential),
						region: resolved.credential.region,
						inferenceRegion: resolved.credential.inferenceRegion,
					};
				} catch (error) {
					return fail(error instanceof Error ? error.message : String(error));
				}
			}),
		);
	}

	accounts(provider: string, sessionId?: string): OAuthAccountSummary[] {
		if (this.#deps.overrides.suppressesOAuth(provider, this.#deps.affinity.isRestricted(provider, sessionId)))
			return [];
		const session = this.#deps.affinity.get(provider, sessionId);
		const activeId = session?.type === "oauth" ? this.#deps.pool.entries(provider)[session.index]?.id : undefined;
		return this.#selections(provider).map((sel, position) => {
			const active = sel.credentialId === activeId;
			return {
				position,
				credentialId: sel.credentialId,
				...identityOf(sel.credential),
				active,
				...(active && session?.lastUsedAtMs !== undefined ? { lastUsedAtMs: session.lastUsedAtMs } : {}),
			};
		});
	}

	identity(provider: string, sessionId?: string): OAuthAccountIdentity | undefined {
		const pref = this.#deps.affinity.activeOAuth(provider, sessionId);
		if (!pref) return undefined;
		const id: OAuthAccountIdentity = {};
		for (const key of ["accountId", "email", "projectId", "orgId", "orgName"] as const) {
			if (typeof pref[key] === "string" && pref[key]!.length > 0) id[key] = pref[key];
		}
		return id.accountId || id.email || id.projectId || id.orgId ? id : undefined;
	}

	refresh(id: number, signal?: AbortSignal, options?: OAuthRefreshByIdOptions): Promise<AuthCredentialSnapshotEntry> {
		return this.#deps.refresher.refreshById(id, signal, options);
	}
	refreshStored<T extends OAuthCredential = OAuthCredential>(
		provider: string,
		options: StoredOAuthRefreshOptions<T>,
	): Promise<StoredOAuthRefreshResult<T>> {
		return this.#deps.refresher.refreshStored(provider, options);
	}
}
