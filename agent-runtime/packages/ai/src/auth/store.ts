import type { AuthCredential, DisabledCredentialSummary, StoredAuthCredential, StoredCredentialBlock } from "./types";

/** Owner and timestamp that fence a durable credential refresh lease. */
export interface CredentialRefreshLeaseFence {
	owner: string;
	nowMs: number;
}

/** Persisted credential rows and their transactional writes. */
export interface CredentialRowStore {
	close(): void;
	/** Stateful probe for commits made by another process; returns true once per observed change. */
	pollExternalChanges?(): boolean;
	acknowledgeLocalChanges?(): void;
	listAuthCredentials(provider?: string): StoredAuthCredential[];
	refreshSnapshot?(): Promise<unknown>;
	listDisabledCredentials?(provider?: string, signal?: AbortSignal): Promise<DisabledCredentialSummary[]>;
	updateAuthCredential(id: number, credential: AuthCredential): void;
	deleteAuthCredential(id: number, disabledCause: string): Promise<boolean>;
	tryDisableAuthCredentialIfMatches(
		id: number,
		expectedData: string,
		disabledCause: string,
		lease?: CredentialRefreshLeaseFence,
	): boolean;
	tryUpdateAuthCredentialIfMatches?(
		id: number,
		expectedData: string,
		credential: AuthCredential,
		lease?: CredentialRefreshLeaseFence,
	): boolean;
	replaceAuthCredentials(provider: string, credentials: AuthCredential[]): Promise<StoredAuthCredential[]>;
	upsertAuthCredential(provider: string, credential: AuthCredential): Promise<StoredAuthCredential[]>;
	deleteAuthCredentials(provider: string, disabledCause: string): Promise<void>;
}

export interface CredentialCacheStore {
	getCache(key: string, options?: { includeExpired?: boolean }): string | null;
	setCache(key: string, value: string, expiresAtSec: number): void;
	deleteCachePrefix?(prefix: string): void;
	cleanExpiredCache(): void;
}

export interface CredentialBlockStore {
	getCredentialBlock(credentialId: number, providerKey: string, blockScope: string): number | undefined;
	getCredentialBlockScopes?(credentialId: number, providerKey: string): ReadonlyMap<string, number>;
	getCredentialBlockReconcileAfter?(credentialId: number, providerKey: string, blockScope: string): number | undefined;
	/** Upsert with MAX semantics: keep the later blockedUntilMs on conflict. */
	upsertCredentialBlock(block: StoredCredentialBlock): void;
	deleteCredentialBlock(credentialId: number, providerKey: string, blockScope: string): void;
	deleteCredentialBlocks(credentialId: number): void;
	cleanExpiredCredentialBlocks(nowMs: number): void;
	listCredentialBlocks(credentialIds: readonly number[]): StoredCredentialBlock[];
}

/** Owner and expiry of a stored refresh lease row. */
export interface CredentialRefreshLeaseHolder {
	owner: string;
	expiresAtMs: number;
}

export interface CredentialRefreshLeaseStore {
	tryAcquireCredentialRefreshLease(credentialId: number, owner: string, expiresAtMs: number): boolean;
	getCredentialRefreshLeaseExpiresAt(credentialId: number): number | undefined;
	releaseCredentialRefreshLease(credentialId: number, owner: string): void;
	renewCredentialRefreshLease(credentialId: number, owner: string, expiresAtMs: number): boolean;
	/** The lease row as stored, expired or not; `undefined` when no lease row exists. */
	getCredentialRefreshLeaseHolder?(credentialId: number): CredentialRefreshLeaseHolder | undefined;
	/**
	 * Give a lease this owner took back to the holder it replaced, with that
	 * holder's own expiry, so the holder can still renew it and save the token
	 * it may have exchanged. Returns false when `owner` no longer holds it.
	 */
	handBackCredentialRefreshLease?(credentialId: number, owner: string, holder: CredentialRefreshLeaseHolder): boolean;
}

/** Persistence abstraction consumed by {@link AuthStorage}. */
export interface AuthCredentialStore
	extends
		CredentialRowStore,
		CredentialCacheStore,
		Partial<CredentialBlockStore>,
		Partial<CredentialRefreshLeaseStore> {}
