import { authPolicyFor } from "@lina-agent-runtime/catalog/compat/auth";
import { logger } from "@lina-agent-runtime/utils";
import { providerPauseReason, providerPauseRevision } from "../registry/oauth";
import type { UsageCredential } from "../usage";
import type { BlockStoreHealth } from "./blocks";
import type { AccountPolicies } from "./select";
import {
	resolveCredentialIdentityKey,
	serializeCredential,
	SqliteAuthCredentialStore,
} from "./sqlite-credential-store";
import type { AuthCredentialStore } from "./store";
import { REMOTE_REFRESH_SENTINEL } from "./types";
import type {
	ApiKeyCredential,
	AuthCredential,
	AuthCredentialEntry,
	AuthCredentialSnapshot,
	AuthCredentialSnapshotEntry,
	AuthStorageData,
	CredentialDisabledEvent,
	CredentialsApi,
	OAuthCredential,
	SnapshotCredential,
	StoredAuthCredential,
} from "./types";

const OAUTH_BEARER_FINGERPRINT_HISTORY_LIMIT = 8;
const MAX_PENDING_DISABLED_EVENTS = 32;

const fingerprintOAuthBearer = (bearer: string): string => Bun.SHA256.hash(bearer, "base64url");

/** Strip broker-invisible secrets before a credential crosses the wire. */
export function redactCredentialForWire(credential: AuthCredential): SnapshotCredential {
	if (credential.type === "api_key") return credential;
	const { kiroClientSecret: _k, dpopKey: _d, ...rest } = credential;
	return { ...rest, refresh: REMOTE_REFRESH_SENTINEL };
}

export type StoredCredential = { id: number; credential: AuthCredential };

export function credentialDisabledEvent(
	provider: string,
	row: StoredCredential,
	disabledCause: string,
): CredentialDisabledEvent {
	const { credential } = row;
	const event: CredentialDisabledEvent = { provider, disabledCause, credentialId: row.id };
	if (credential.type === "oauth") {
		for (const key of ["email", "accountId", "orgId", "orgName"] as const) {
			if (credential[key]) event[key] = credential[key];
		}
	}
	return event;
}

export function authCredentialEquals(a: AuthCredential, b: AuthCredential): boolean {
	if (a.type !== b.type) return false;
	if (a.type === "api_key") return b.type === "api_key" && a.key === b.key;
	return (
		b.type === "oauth" &&
		a.access === b.access &&
		a.refresh === b.refresh &&
		a.expires === b.expires &&
		a.accountId === b.accountId &&
		a.email === b.email &&
		a.projectId === b.projectId &&
		a.enterpriseUrl === b.enterpriseUrl
	);
}

function dedupeByIdentity<T>(
	provider: string,
	items: readonly T[],
	getCred: (item: T) => AuthCredential,
): { kept: T[]; removed: T[] } {
	const seen = new Set<string>();
	const kept: T[] = [];
	const removed: T[] = [];
	// Iterate backwards so the newest entry wins when duplicate OAuth identities exist.
	for (let i = items.length - 1; i >= 0; i--) {
		const item = items[i]!;
		const cred = getCred(item);
		const key = cred.type === "oauth" ? resolveCredentialIdentityKey(provider, cred) : null;
		if (key && seen.has(key)) removed.push(item);
		else {
			if (key) seen.add(key);
			kept.push(item);
		}
	}
	return { kept: kept.reverse(), removed };
}

export interface CredentialPoolOptions {
	policies: AccountPolicies;
	blockHealth: BlockStoreHealth;
	onReset: (provider: string) => void;
}

/** In-memory credential snapshot over an AuthCredentialStore: CRUD, change detection, events. */
export class CredentialPool implements CredentialsApi {
	#data = new Map<string, StoredCredential[]>();
	#loaded = new Map<string, StoredCredential[]>();
	#pauseRevision = providerPauseRevision();
	#bearerFps = new Map<string, Map<number, string[]>>();
	#disabledListeners = new Set<(event: CredentialDisabledEvent) => void | Promise<void>>();
	#pendingDisabled: CredentialDisabledEvent[] = [];
	#generation = 1;
	#closed = false;
	readonly #store: AuthCredentialStore;
	readonly #options: CredentialPoolOptions;

	constructor(store: AuthCredentialStore, options: CredentialPoolOptions) {
		this.#store = store;
		this.#options = options;
	}

	get closed(): boolean {
		return this.#closed;
	}
	get generation(): number {
		this.#syncPause();
		return this.#generation;
	}
	providers(): IterableIterator<string> {
		this.#syncPause();
		return this.#data.keys();
	}
	reset(provider: string): void {
		this.#options.onReset(provider);
	}
	close(): void {
		if (this.#closed) return;
		this.#closed = true;
		this.#store.close();
	}

	async storeLoginApiKey(provider: string, key: string): Promise<void> {
		const credential: ApiKeyCredential = { type: "api_key", key, source: "login" };
		this.#applyStored(provider, await this.#store.upsertAuthCredential(provider, credential));
	}

	async poll(): Promise<boolean> {
		if (!this.#store.pollExternalChanges?.()) return false;
		const prev = this.#generation;
		await this.reload();
		if (this.#generation === prev) this.bump("external-store");
		return true;
	}

	async adoptExternalChanges(): Promise<void> {
		if (this.#closed || !this.#store.pollExternalChanges) return;
		try {
			await this.poll();
		} catch (error) {
			logger.debug("External credential poll failed", { error: String(error) });
		}
	}

	bump(_reason: string, localMutation = true): void {
		this.#generation += 1;
		if (localMutation) this.#store.acknowledgeLocalChanges?.();
	}

	onDisabled(listener: (event: CredentialDisabledEvent) => void | Promise<void>): () => void {
		const wasEmpty = this.#disabledListeners.size === 0;
		this.#disabledListeners.add(listener);
		if (wasEmpty && this.#pendingDisabled.length > 0) {
			const drained = this.#pendingDisabled;
			this.#pendingDisabled = [];
			for (const event of drained) this.#invokeListener(listener, event);
		}
		return () => {
			this.#disabledListeners.delete(listener);
		};
	}

	async reload(): Promise<void> {
		let records: StoredAuthCredential[];
		try {
			// Deferred SQLite stores run async busy-retry, corruption recovery, and unlock before reading.
			if (this.#store instanceof SqliteAuthCredentialStore) await this.#store.prepareForRead();
			records = this.#store.listAuthCredentials();
		} catch (err) {
			this.#options.blockHealth.handle(err);
			throw err;
		}
		const grouped = new Map<string, StoredCredential[]>();
		for (const record of records) {
			const list = grouped.get(record.provider) ?? [];
			list.push({ id: record.id, credential: record.credential });
			grouped.set(record.provider, list);
		}
		const dedupedGrouped = new Map<string, StoredCredential[]>();
		for (const [provider, entries] of grouped.entries()) {
			const deduped = entries.length > 1 ? await this.pruneDuplicates(provider, entries) : entries;
			this.#options.policies.validateFor(
				provider,
				deduped.map(e => e.credential),
			);
			if (deduped.length > 0) {
				dedupedGrouped.set(provider, deduped);
			}
		}
		const removed = new Set(this.#loaded.keys());
		for (const [provider, entries] of dedupedGrouped) {
			this.replace(provider, entries, false);
			removed.delete(provider);
		}
		for (const provider of removed) this.replace(provider, [], false);
	}

	entries(provider: string): StoredCredential[] {
		this.#syncPause();
		return this.#data.get(provider) ?? [];
	}

	replace(provider: string, stored: StoredCredential[], localMutation = true): void {
		if (stored.length === 0) this.#loaded.delete(provider);
		else this.#loaded.set(provider, stored);
		this.#cache(provider, stored, localMutation);
	}

	#applyStored(provider: string, stored: StoredAuthCredential[]): void {
		this.replace(
			provider,
			stored.map(r => ({ id: r.id, credential: r.credential })),
		);
		this.reset(provider);
	}

	#syncPause(): void {
		const revision = providerPauseRevision();
		if (revision === this.#pauseRevision) return;
		this.#pauseRevision = revision;
		for (const [provider, stored] of this.#loaded) this.#cache(provider, stored);
	}

	#cache(provider: string, stored: StoredCredential[], localMutation = true): void {
		const creds = providerPauseReason(provider) === undefined ? stored : [];
		const prev = this.#data.get(provider) ?? [];
		if (
			prev.length === creds.length &&
			prev.every((e, i) => e.id === creds[i]!.id && authCredentialEquals(e.credential, creds[i]!.credential))
		) {
			return;
		}
		const tracked = this.#bearerFps.get(provider);
		if (tracked) {
			const active = new Set(creds.filter(e => e.credential.type === "oauth").map(e => e.id));
			for (const id of tracked.keys()) if (!active.has(id)) tracked.delete(id);
			if (!tracked.size) this.#bearerFps.delete(provider);
		}
		if (!creds.length) this.#data.delete(provider);
		else this.#data.set(provider, creds);
		this.bump("credentials", localMutation);
	}

	noteBearer(provider: string, bearer: string, credentialId: number | undefined): void {
		if (credentialId === undefined) return;
		const fp = fingerprintOAuthBearer(bearer);
		const byId = this.#bearerFps.get(provider) ?? new Map<number, string[]>();
		const next = (byId.get(credentialId) ?? []).filter(prev => prev !== fp);
		next.push(fp);
		if (next.length > OAUTH_BEARER_FINGERPRINT_HISTORY_LIMIT) next.shift();
		byId.set(credentialId, next);
		this.#bearerFps.set(provider, byId);
	}

	idForBearer(provider: string, bearer: string): number | undefined {
		const fp = fingerprintOAuthBearer(bearer);
		for (const [id, history] of this.#bearerFps.get(provider) ?? []) {
			if (history.includes(fp)) return id;
		}
		return undefined;
	}

	dedupe(provider: string, credentials: AuthCredential[]): AuthCredential[] {
		return dedupeByIdentity(provider, credentials, c => c).kept;
	}

	async pruneDuplicates(provider: string, entries: StoredCredential[]): Promise<StoredCredential[]> {
		if (entries.length < 2) return entries;
		const { kept, removed } = dedupeByIdentity(provider, entries, e => e.credential);
		if (removed.length > 0) {
			for (const entry of removed)
				await this.#store.deleteAuthCredential(entry.id, "deduplicated duplicate credential");
			this.#store.acknowledgeLocalChanges?.();
			this.reset(provider);
		}
		return kept;
	}

	credentials(provider: string): AuthCredential[] {
		return this.entries(provider).map(e => e.credential);
	}
	get(provider: string): AuthCredential | undefined {
		return this.credentials(provider)[0];
	}
	has(provider: string): boolean {
		return this.credentials(provider).length > 0;
	}
	hasOAuth(provider: string): boolean {
		return this.credentials(provider).some(c => c.type === "oauth");
	}
	hasSubscription(provider: string): boolean {
		const creds = this.credentials(provider);
		return (
			creds.some(c => c.type === "oauth") ||
			(authPolicyFor(provider)?.loginSubscription === true &&
				creds.some(c => c.type === "api_key" && c.source === "login"))
		);
	}
	getOAuth(provider: string): OAuthCredential | undefined {
		return this.credentials(provider).find((c): c is OAuthCredential => c.type === "oauth");
	}

	#tryDisableAt(provider: string, index: number, expected: AuthCredential, cause: string): boolean {
		const entries = this.entries(provider);
		const target = entries[index];
		const serialized = target && serializeCredential(provider, expected);
		if (!target || !serialized || !this.#store.tryDisableAuthCredentialIfMatches(target.id, serialized.data, cause))
			return false;
		this.replace(
			provider,
			entries.filter((_, i) => i !== index),
		);
		this.reset(provider);
		this.emitDisabled(credentialDisabledEvent(provider, target, cause));
		return true;
	}

	replaceById(provider: string, id: number, credential: AuthCredential): number {
		const entries = this.entries(provider);
		const index = entries.findIndex(entry => entry.id === id);
		if (index === -1) return -1;
		const expected = serializeCredential(provider, entries[index]!.credential);
		if (this.#store.tryUpdateAuthCredentialIfMatches && expected) {
			if (!this.#store.tryUpdateAuthCredentialIfMatches(id, expected.data, credential)) {
				const latest = this.#store.listAuthCredentials(provider);
				this.replace(
					provider,
					latest.map(r => ({ id: r.id, credential: r.credential })),
				);
				return latest.findIndex(row => row.id === id);
			}
		} else if (serializeCredential(provider, credential)?.data !== expected?.data) {
			this.#store.updateAuthCredential(id, credential);
		}
		const updated = [...entries];
		updated[index] = { id, credential };
		this.replace(provider, updated);
		return index;
	}

	disableIfMatches(provider: string, id: number, expected: AuthCredential, disabledCause: string): boolean {
		const index = this.entries(provider).findIndex(entry => entry.id === id);
		return index !== -1 && this.#tryDisableAt(provider, index, expected, disabledCause);
	}

	emitDisabled(event: CredentialDisabledEvent): void {
		logger.warn("Auth credential disabled", { ...event });
		if (this.#disabledListeners.size === 0) {
			if (this.#pendingDisabled.length >= MAX_PENDING_DISABLED_EVENTS) this.#pendingDisabled.shift();
			this.#pendingDisabled.push(event);
			return;
		}
		for (const listener of [...this.#disabledListeners]) this.#invokeListener(listener, event);
	}

	#invokeListener(
		listener: (event: CredentialDisabledEvent) => void | Promise<void>,
		event: CredentialDisabledEvent,
	): void {
		const onErr = (error: unknown) =>
			logger.warn("onCredentialDisabled listener threw", { provider: event.provider, error: String(error) });
		try {
			const res = listener(event);
			if (res && typeof (res as PromiseLike<void>).then === "function") (res as Promise<void>).catch(onErr);
		} catch (error) {
			onErr(error);
		}
	}

	async set(provider: string, credential: AuthCredentialEntry): Promise<void> {
		const deduped = this.dedupe(provider, Array.isArray(credential) ? credential : [credential]);
		this.#options.policies.validateFor(provider, deduped);
		this.#applyStored(provider, await this.#store.replaceAuthCredentials(provider, deduped));
	}

	list(provider?: string): StoredAuthCredential[] {
		if (provider !== undefined)
			return this.entries(provider).map(e => ({
				id: e.id,
				provider,
				credential: e.credential,
				disabledCause: null,
			}));
		this.#syncPause();
		const rows: StoredAuthCredential[] = [];
		for (const [p, entries] of this.#data)
			for (const e of entries) rows.push({ id: e.id, provider: p, credential: e.credential, disabledCause: null });
		return rows;
	}

	async remove(provider: string): Promise<void> {
		await this.#store.deleteAuthCredentials(provider, "deleted by user");
		this.replace(provider, []);
		this.reset(provider);
	}

	async removeById(provider: string, credentialId: number): Promise<boolean> {
		const entries = this.entries(provider);
		const index = entries.findIndex(e => e.id === credentialId);
		if (index === -1 || !(await this.#store.deleteAuthCredential(credentialId, "deleted by user"))) return false;
		this.replace(
			provider,
			entries.filter((_, i) => i !== index),
		);
		this.reset(provider);
		return true;
	}

	all(): AuthStorageData {
		this.#syncPause();
		const result: AuthStorageData = {};
		for (const [provider, entries] of this.#data) {
			const creds = entries.map(e => e.credential);
			if (creds.length === 1) result[provider] = creds[0]!;
			else if (creds.length > 1) result[provider] = creds;
		}
		return result;
	}

	#toSnapshotEntry(provider: string, entry: StoredCredential): AuthCredentialSnapshotEntry {
		return {
			id: entry.id,
			provider,
			credential: redactCredentialForWire(entry.credential),
			identityKey: resolveCredentialIdentityKey(provider, entry.credential),
		};
	}

	snapshot(): AuthCredentialSnapshot {
		this.#syncPause();
		const credentials: AuthCredentialSnapshotEntry[] = [];
		for (const [provider, stored] of this.#data)
			for (const entry of stored) credentials.push(this.#toSnapshotEntry(provider, entry));
		return { generation: this.#generation, generatedAt: Date.now(), credentials };
	}

	async revalidate(): Promise<void> {
		if (this.#store.refreshSnapshot) await this.#store.refreshSnapshot();
		await this.reload();
	}

	#findById(id: number): { provider: string; entries: StoredCredential[]; index: number } | undefined {
		this.#syncPause();
		for (const [provider, entries] of this.#data) {
			const index = entries.findIndex(e => e.id === id);
			if (index !== -1) return { provider, entries, index };
		}
		return undefined;
	}

	async disable(id: number, disabledCause: string): Promise<boolean> {
		const hit = this.#findById(id);
		if (!hit || !(await this.#store.deleteAuthCredential(id, disabledCause))) return false;
		this.replace(
			hit.provider,
			hit.entries.filter((_, i) => i !== hit.index),
		);
		this.reset(hit.provider);
		this.emitDisabled(credentialDisabledEvent(hit.provider, hit.entries[hit.index]!, disabledCause));
		return true;
	}

	async upsert(provider: string, credential: AuthCredential): Promise<AuthCredentialSnapshotEntry[]> {
		const stored = await this.#store.upsertAuthCredential(provider, credential);
		this.#applyStored(provider, stored);
		return stored.map(entry => this.#toSnapshotEntry(entry.provider, entry));
	}

	findIdForUsageCredential(provider: string, prev: UsageCredential): number | undefined {
		const prevRefresh =
			prev.refreshToken && prev.refreshToken !== REMOTE_REFRESH_SENTINEL ? prev.refreshToken : undefined;
		return this.entries(provider).find(entry => {
			const c = entry.credential;
			if (c.type !== "oauth") return false;
			if (prevRefresh && c.refresh === prevRefresh) return true;
			if (prev.accessToken && c.access === prev.accessToken) return true;
			return (
				c.accountId === prev.accountId &&
				c.email === prev.email &&
				c.projectId === prev.projectId &&
				c.orgId === prev.orgId
			);
		})?.id;
	}
}
