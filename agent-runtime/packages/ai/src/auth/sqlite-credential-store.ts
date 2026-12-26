/**
 * SQLite-backed credential persistence for AuthStorage.
 *
 * The AuthCredentialStore contract lives in ./store so local and remote stores
 * share the same interface.
 */
import { Database, type Statement } from "bun:sqlite";
import * as fsSync from "node:fs";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { authPolicyFor } from "@lina-agent-runtime/catalog/compat/auth";
import { parseCloudflareCredential } from "@lina-agent-runtime/catalog/wire/cloudflare";
import {
	getAgentDbPath,
	getDbBusyTimeoutMs,
	initializeSqliteSchema,
	isSqliteBusyError,
	isSqliteCorruptionError,
	logger,
	openQuarantinedStoreForSalvage,
	openSqliteDatabase,
	isInitLockActive,
	openSqliteDatabaseSync,
	readSalvageableRows,
} from "@lina-agent-runtime/utils";
import type { OAuthCredentials } from "../registry/oauth/types";
import type { Provider } from "../types";
import {
	CredentialCipher,
	credentialVaultAvailable,
	loadCredentialCipher,
	readCredentialMasterKey,
	storeCredentialMasterKey,
	unlockedCredentialCipher,
} from "./credential-cipher";
import type { AuthCredentialStore, CredentialRefreshLeaseFence, CredentialRefreshLeaseHolder } from "./store";
import type {
	AuthCredential,
	DisabledCredentialSummary,
	OAuthCredential,
	StoredAuthCredential,
	StoredCredentialBlock,
} from "./types";

/**
 * `rekey` stored the new master key but could not commit the re-sealed rows, nor
 * put the previous key back in the vault: the rows stay sealed under
 * `previousMasterKey` (base64), its only remaining copy. Kept out of `message` and
 * off the error's own properties, so logging the error does not leak it.
 */
class CredentialRekeyError extends Error {
	readonly #previousMasterKey: string;

	constructor(previousMasterKey: string, cause: unknown) {
		super(
			"The OS vault now holds the new master key, but the credentials are still sealed under the previous one, which could not be put back",
			{ cause },
		);
		this.name = "CredentialRekeyError";
		this.#previousMasterKey = previousMasterKey;
	}

	get previousMasterKey(): string {
		return this.#previousMasterKey;
	}
}

interface OpenedSealedRow {
	table: "auth_credentials" | "user_secrets";
	id: number | string;
	plaintext: string;
}

// 5 min stale tolerance avoids rate-limiting /usage across N credentials every cycle.
export const USAGE_REPORT_TTL_MS = 5 * 60_000;

type AuthRow = {
	id: number;
	provider: string;
	credential_type: string;
	data: string;
	salt: string | null;
	disabled_cause: string | null;
	identity_key: string | null;
};

type DisabledAuthRow = AuthRow & { updated_at: number | null };

type CredentialBlockRow = {
	credential_id: number;
	provider_key: string;
	block_scope: string;
	blocked_until_ms: number;
	updated_at: number;
};

type SerializedCredentialRecord = {
	credentialType: AuthCredential["type"];
	data: string;
	identityKey: string | null;
};

type CredentialStateRow = {
	provider: string;
	credential_type: string;
	data: string;
	salt: string | null;
	identity_key: string | null;
	disabled_cause: string | null;
};

const AUTH_SCHEMA_VERSION = 9;
const SQLITE_NOW_EPOCH = "CAST(strftime('%s','now') AS INTEGER)";
/** Minimum spacing between read-path sweeps of expired block rows. */
const CREDENTIAL_BLOCK_SWEEP_INTERVAL_MS = 60_000;

const SQL_LIST_ACTIVE =
	"SELECT id, provider, credential_type, data, salt, disabled_cause, identity_key FROM auth_credentials WHERE disabled_cause IS NULL ORDER BY id ASC";
const SQL_LIST_ACTIVE_BY_PROVIDER =
	"SELECT id, provider, credential_type, data, salt, disabled_cause, identity_key FROM auth_credentials WHERE provider = ? AND disabled_cause IS NULL ORDER BY id ASC";
const SQL_LIST_DISABLED =
	"SELECT id, provider, credential_type, data, salt, disabled_cause, identity_key, updated_at FROM auth_credentials WHERE disabled_cause IS NOT NULL ORDER BY id ASC";
const SQL_LIST_DISABLED_BY_PROVIDER =
	"SELECT id, provider, credential_type, data, salt, disabled_cause, identity_key, updated_at FROM auth_credentials WHERE provider = ? AND disabled_cause IS NOT NULL ORDER BY id ASC";
const SQL_INSERT = `INSERT INTO auth_credentials (provider, credential_type, data, salt, identity_key, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ${SQLITE_NOW_EPOCH}, ${SQLITE_NOW_EPOCH}) RETURNING id`;
const SQL_UPDATE = `UPDATE auth_credentials SET credential_type = ?, data = ?, salt = ?, identity_key = ?, updated_at = ${SQLITE_NOW_EPOCH} WHERE id = ?`;
const SQL_DISABLE = `UPDATE auth_credentials SET disabled_cause = ?, updated_at = ${SQLITE_NOW_EPOCH} WHERE id = ? AND disabled_cause IS NULL`;
const SQL_DISABLE_PROVIDER = `UPDATE auth_credentials SET disabled_cause = ?, updated_at = ${SQLITE_NOW_EPOCH} WHERE provider = ? AND disabled_cause IS NULL`;
const SQL_HARD_DELETE = "DELETE FROM auth_credentials WHERE id = ?";
const SQL_GET_STATE =
	"SELECT provider, credential_type, data, salt, identity_key, disabled_cause FROM auth_credentials WHERE id = ?";
const SQL_GET_CACHE = `SELECT value FROM cache WHERE key = ? AND expires_at > ${SQLITE_NOW_EPOCH}`;
const SQL_GET_CACHE_ALL = "SELECT value FROM cache WHERE key = ?";
const SQL_UPSERT_CACHE =
	"INSERT INTO cache (key, value, expires_at) VALUES (?, ?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at";
const SQL_DELETE_CACHE_PREFIX = "DELETE FROM cache WHERE substr(key, 1, ?) = ?";
const SQL_DELETE_EXPIRED_CACHE = `DELETE FROM cache WHERE expires_at <= ${SQLITE_NOW_EPOCH}`;
const SQL_GET_BLOCK =
	"SELECT blocked_until_ms, updated_at FROM auth_credential_blocks WHERE credential_id = ? AND provider_key = ? AND block_scope = ? AND blocked_until_ms > ?";
const SQL_LIST_BLOCK_SCOPES =
	"SELECT block_scope, blocked_until_ms FROM auth_credential_blocks WHERE credential_id = ? AND provider_key = ? AND blocked_until_ms > ?";
const SQL_LIST_BLOCKS = `SELECT b.credential_id, b.provider_key, b.block_scope, b.blocked_until_ms, b.updated_at
	FROM json_each(?) AS ids
	JOIN auth_credential_blocks AS b ON b.credential_id = ids.value
	WHERE b.blocked_until_ms > ?
	ORDER BY ids.key ASC, b.provider_key ASC, b.block_scope ASC`;
const SQL_UPSERT_BLOCK = `INSERT INTO auth_credential_blocks (credential_id, provider_key, block_scope, blocked_until_ms, updated_at)
	VALUES (?, ?, ?, ?, ${SQLITE_NOW_EPOCH})
	ON CONFLICT(credential_id, provider_key, block_scope) DO UPDATE SET
		blocked_until_ms = MAX(blocked_until_ms, excluded.blocked_until_ms),
		updated_at = excluded.updated_at`;
const SQL_DELETE_BLOCKS = "DELETE FROM auth_credential_blocks WHERE credential_id = ?";
const SQL_DELETE_BLOCK =
	"DELETE FROM auth_credential_blocks WHERE credential_id = ? AND provider_key = ? AND block_scope = ?";
const SQL_DELETE_EXPIRED_BLOCKS = "DELETE FROM auth_credential_blocks WHERE blocked_until_ms <= ?";
const SQL_ACQUIRE_LEASE = `INSERT INTO auth_credential_refresh_leases (credential_id, owner, expires_at_ms, updated_at)
	VALUES (?, ?, ?, ${SQLITE_NOW_EPOCH})
	ON CONFLICT(credential_id) DO UPDATE SET
		owner = excluded.owner,
		expires_at_ms = excluded.expires_at_ms,
		updated_at = excluded.updated_at
	WHERE auth_credential_refresh_leases.expires_at_ms <= ?`;
const SQL_GET_LEASE = "SELECT expires_at_ms FROM auth_credential_refresh_leases WHERE credential_id = ?";
const SQL_GET_LEASE_HOLDER = "SELECT owner, expires_at_ms FROM auth_credential_refresh_leases WHERE credential_id = ?";
const SQL_HAND_BACK_LEASE = `UPDATE auth_credential_refresh_leases SET owner = ?, expires_at_ms = ?, updated_at = ${SQLITE_NOW_EPOCH} WHERE credential_id = ? AND owner = ?`;
const SQL_RENEW_LEASE = `UPDATE auth_credential_refresh_leases SET expires_at_ms = ?, updated_at = ${SQLITE_NOW_EPOCH} WHERE credential_id = ? AND owner = ?`;
const SQL_RELEASE_LEASE = "DELETE FROM auth_credential_refresh_leases WHERE credential_id = ? AND owner = ?";
const SQL_HOLDS_LEASE =
	"SELECT 1 FROM auth_credential_refresh_leases WHERE credential_id = ? AND owner = ? AND expires_at_ms > ?";
const COLD_LIST_DISABLED = 0;
const COLD_LIST_DISABLED_BY_PROVIDER = 1;
const COLD_HARD_DELETE = 2;
const COLD_GET_CACHE_ALL = 3;
const COLD_DELETE_CACHE_PREFIX = 4;
const COLD_DELETE_EXPIRED_CACHE = 5;
const COLD_GET_BLOCK = 6;
const COLD_LIST_BLOCK_SCOPES = 7;
const COLD_LIST_BLOCKS = 8;
const COLD_UPSERT_BLOCK = 9;
const COLD_DELETE_BLOCKS = 10;
const COLD_DELETE_BLOCK = 11;
const COLD_DELETE_EXPIRED_BLOCKS = 12;
const COLD_ACQUIRE_LEASE = 13;
const COLD_GET_LEASE = 14;
const COLD_RENEW_LEASE = 15;
const COLD_RELEASE_LEASE = 16;
const COLD_HOLDS_LEASE = 17;
const COLD_DATA_VERSION = 18;
const COLD_AUTH_REVISION = 19;
const COLD_LOCAL_AUTH_REVISION = 20;
const COLD_GET_LEASE_HOLDER = 21;
const COLD_HAND_BACK_LEASE = 22;
const SQL_DATA_VERSION = "PRAGMA data_version";
const SQL_AUTH_REVISION = "SELECT revision FROM auth_change_revision WHERE id = 1";
const SQL_LOCAL_AUTH_REVISION = "SELECT revision FROM auth_local_change_revision WHERE id = 1";

export { isSqliteBusyError, isSqliteCorruptionError };

function storesSerializedCredential(row: CredentialStateRow, serialized: SerializedCredentialRecord): boolean {
	return (
		row.data === serialized.data &&
		row.credential_type === serialized.credentialType &&
		(row.identity_key ?? null) === serialized.identityKey
	);
}

function normalizeText(value: string | null | undefined, lower = false): string | null {
	const trimmed = value?.trim();
	if (!trimmed) return null;
	return lower ? trimmed.toLowerCase() : trimmed;
}

function normalizeDisabledCause(disabledCause: string): string {
	return disabledCause.trim() || "disabled";
}

function toStoredAuthCredential(row: AuthRow, credential: AuthCredential): StoredAuthCredential {
	return { id: row.id, provider: row.provider, credential, disabledCause: row.disabled_cause };
}

export function serializeCredential(provider: string, credential: AuthCredential): SerializedCredentialRecord | null {
	// LINA stores no provider sign-in token (#98); only MCP server OAuth rows keep OAuth.
	if (credential.type === "oauth" && !provider.startsWith("mcp_oauth")) {
		throw new Error(`Provider sign-in tokens cannot be stored (${provider})`);
	}
	if (credential.type === "api_key") {
		const data = credential.source === "login" ? { key: credential.key, source: "login" } : { key: credential.key };
		return { credentialType: "api_key", data: JSON.stringify(data), identityKey: null };
	}
	if (credential.type === "oauth") {
		const { type: _type, ...rest } = credential;
		return {
			credentialType: "oauth",
			data: JSON.stringify(rest),
			identityKey: resolveCredentialIdentityKey(provider, credential),
		};
	}
	return null;
}

/** Whether `credential` serializes to the same stored `data` as `expectedData` (ignoring key order). */
export function credentialDataMatches(provider: string, credential: AuthCredential, expectedData: string): boolean {
	const canonical = serializeCredential(provider, credential)?.data;
	if (!canonical) return false;
	if (canonical === expectedData) return true;
	try {
		return Bun.deepEquals(JSON.parse(canonical), JSON.parse(expectedData));
	} catch {
		return false;
	}
}

function deserializeCredential(row: AuthRow): AuthCredential | null {
	let parsed: unknown;
	try {
		parsed = JSON.parse(row.data);
	} catch {
		return null;
	}
	if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
	if (row.credential_type === "api_key") {
		const data = parsed as Record<string, unknown>;
		if (typeof data.key === "string") {
			return data.source === "login"
				? { type: "api_key", key: data.key, source: "login" }
				: { type: "api_key", key: data.key };
		}
	}
	if (row.credential_type === "oauth") {
		return { type: "oauth", ...(parsed as Record<string, unknown>) } as AuthCredential;
	}
	return null;
}

function resolveProviderCredentialIdentityKey(orgScoped: boolean, identifiers: string[]): string | null {
	const find = (prefix: string) => identifiers.find(id => id.startsWith(prefix));
	const email = find("email:");
	const account = find("account:");
	const project = find("project:");
	if (orgScoped) {
		const base = email ?? account ?? project;
		const org = find("org:");
		return base ? (org ? `${base}|${org}` : base) : (org ?? null);
	}
	return account ?? email ?? project ?? null;
}

/**
 * Identity key of a credential (`email:<address>|org:<id>` for org-scoped providers),
 * or `null` for API keys and anonymous OAuth credentials.
 */
export function resolveCredentialIdentityKey(provider: string, credential: AuthCredential): string | null {
	if (credential.type === "api_key") return null;
	const orgScoped = authPolicyFor(provider)?.orgScopedIdentity === true;
	if (orgScoped) {
		const email = normalizeText(credential.email, true);
		if (email) {
			const org = normalizeText(credential.orgId);
			return org ? `email:${email}|org:${org}` : `email:${email}`;
		}
	} else {
		const account = normalizeText(credential.accountId);
		if (account) return `account:${account}`;
	}
	return resolveProviderCredentialIdentityKey(orgScoped, extractOAuthCredentialIdentifiers(credential));
}

function resolveRowCredentialIdentityKey(provider: string, row: AuthRow): string | null {
	const identityKey = normalizeText(row.identity_key);
	if (identityKey) return identityKey;
	const credential = deserializeCredential(row);
	return credential?.type === "oauth" ? resolveCredentialIdentityKey(provider, credential) : null;
}

/** Whether upserting `incoming` replaces the active row holding `existing` instead of inserting beside it. */
function matchesReplacementCredential(
	provider: string,
	existing: AuthCredential | null,
	existingIdentityKey: string | null,
	incoming: AuthCredential,
): boolean {
	if (!existing || existing.type !== incoming.type) return false;
	if (incoming.type === "api_key") {
		if (existing.type !== "api_key") return false;
		if (existing.key === incoming.key) return true;
		if (provider === "cloudflare-ai-gateway" || provider === "cloudflare-workers-ai") {
			const existingToken = parseCloudflareCredential(existing.key)?.token;
			const incomingToken = parseCloudflareCredential(incoming.key)?.token;
			return existingToken !== undefined && existingToken === incomingToken;
		}
		return false;
	}
	const incomingIds = extractOAuthCredentialIdentifiers(incoming);
	const incomingKey = resolveProviderCredentialIdentityKey(
		authPolicyFor(provider)?.orgScopedIdentity === true,
		incomingIds,
	);
	if (incomingKey === null) return false;
	if (incomingKey === existingIdentityKey) return true;
	if (existingIdentityKey === null) return false;
	// One-way upgrade: an org-qualified login claims org-only, legacy bare-base, or same-org rows.
	const orgId = incomingIds.find(id => id.startsWith("org:"));
	if (!orgId || (incomingKey !== orgId && !incomingKey.endsWith(`|${orgId}`))) return false;
	if (existingIdentityKey === orgId) return true;
	const existingIds =
		existing.type === "oauth" && existingIdentityKey.endsWith(`|${orgId}`)
			? extractOAuthCredentialIdentifiers(existing)
			: null;
	const orgQualifier = orgId.slice("org:".length);
	for (const id of incomingIds) {
		if (!id.startsWith("email:") && !id.startsWith("account:") && !id.startsWith("project:")) continue;
		// Skip workspace ids duplicated as accountId (shared across members).
		if (id.slice(id.indexOf(":") + 1) === orgQualifier) continue;
		if (existingIdentityKey === id || existingIdentityKey === `${id}|${orgId}` || existingIds?.includes(id)) {
			return true;
		}
	}
	return false;
}

function extractOAuthCredentialIdentifiers(credential: OAuthCredential): string[] {
	const ids = new Set<string>();
	const add = (prefix: string, val: string | null) => {
		if (val) ids.add(`${prefix}:${val}`);
	};
	add("account", normalizeText(credential.accountId));
	add("email", normalizeText(credential.email, true));
	add("project", normalizeText(credential.projectId));
	add("org", normalizeText(credential.orgId));
	for (const token of [credential.access, credential.refresh]) {
		const parts = token?.split(".");
		if (!parts || parts.length !== 3) continue;
		try {
			const payload = JSON.parse(
				new TextDecoder("utf-8").decode(Uint8Array.fromBase64(parts[1], { alphabet: "base64url" })),
			) as Record<string, unknown>;
			const profile =
				typeof payload["https://api.openai.com/profile"] === "object" &&
				payload["https://api.openai.com/profile"] !== null &&
				!Array.isArray(payload["https://api.openai.com/profile"])
					? (payload["https://api.openai.com/profile"] as Record<string, unknown>)
					: undefined;
			const auth =
				typeof payload["https://api.openai.com/auth"] === "object" &&
				payload["https://api.openai.com/auth"] !== null &&
				!Array.isArray(payload["https://api.openai.com/auth"])
					? (payload["https://api.openai.com/auth"] as Record<string, unknown>)
					: undefined;
			const str = (v: unknown) => (typeof v === "string" ? v : undefined);
			add("email", normalizeText(str(payload.email), true));
			add("email", normalizeText(str(profile?.email), true));
			add(
				"account",
				normalizeText(
					str(payload.account_id) ??
						str(payload.accountId) ??
						str(payload.user_id) ??
						str(payload.sub) ??
						str(auth?.chatgpt_account_id),
				),
			);
		} catch {}
	}
	return [...ids];
}

export type CredentialEncryption = boolean | "auto";

export interface SqliteAuthCredentialStoreOptions {
	cipher?: CredentialCipher;
	encrypt?: boolean;
	borrowConnection?: boolean;
}

/**
 * Default SQLite-backed implementation of {@link AuthCredentialStore}.
 * Uses lazy creation for absent file paths so override-only starts never touch disk.
 */
export class SqliteAuthCredentialStore implements AuthCredentialStore {
	#db: Database | undefined;
	#dbPath: string | undefined;
	#openOptions: { encrypt?: CredentialEncryption; signal?: AbortSignal } = {};
	#openingPromise: Promise<void> | undefined;
	#unlocked = false;
	#borrowConnection: boolean;
	#stmtListActive: Statement | undefined;
	#stmtListActiveByProvider: Statement | undefined;
	#stmtInsert: Statement | undefined;
	#stmtUpdate: Statement | undefined;
	#stmtDisable: Statement | undefined;
	#stmtDisableProvider: Statement | undefined;
	#stmtGetState: Statement | undefined;
	#stmtGetCache: Statement | undefined;
	#stmtUpsertCache: Statement | undefined;
	#cold: Array<Statement | undefined> = [];
	#cipher: CredentialCipher | undefined;
	#encrypt: boolean;
	#warnedUnopenable = false;
	#lastCredentialBlockSweepMs = Number.NEGATIVE_INFINITY;
	#credentialBlockReconcileAfter = new Map<string, number>();
	#dataVersion = 0;
	#authRevision = 0;
	#localAuthRevision = 0;
	#closed = false;

	constructor(
		db: Database | undefined,
		options: SqliteAuthCredentialStoreOptions = {},
		deferred?: { dbPath: string; options: { encrypt?: CredentialEncryption; signal?: AbortSignal } },
	) {
		this.#borrowConnection = options.borrowConnection === true;
		this.#cipher = options.cipher;
		this.#encrypt = options.encrypt === true && options.cipher !== undefined;
		if (deferred) {
			this.#dbPath = deferred.dbPath;
			this.#openOptions = deferred.options;
			this.#unlocked = false;
			return;
		}
		if (!db) throw new TypeError("SqliteAuthCredentialStore requires a Database");
		this.#unlocked = true;
		this.#attachDatabase(db);
	}

	static #createDeferred(
		dbPath: string,
		options: { encrypt?: CredentialEncryption; signal?: AbortSignal },
	): SqliteAuthCredentialStore {
		return new SqliteAuthCredentialStore(undefined, {}, { dbPath, options });
	}

	#coldStmt(idx: number, sql: string): Statement {
		return (this.#cold[idx] ??= this.#db!.prepare(sql));
	}

	#finalizeStatements(): void {
		this.#stmtListActive?.finalize();
		this.#stmtListActiveByProvider?.finalize();
		this.#stmtInsert?.finalize();
		this.#stmtUpdate?.finalize();
		this.#stmtDisable?.finalize();
		this.#stmtDisableProvider?.finalize();
		this.#stmtGetState?.finalize();
		this.#stmtGetCache?.finalize();
		this.#stmtUpsertCache?.finalize();
		this.#stmtListActive = undefined;
		this.#stmtListActiveByProvider = undefined;
		this.#stmtInsert = undefined;
		this.#stmtUpdate = undefined;
		this.#stmtDisable = undefined;
		this.#stmtDisableProvider = undefined;
		this.#stmtGetState = undefined;
		this.#stmtGetCache = undefined;
		this.#stmtUpsertCache = undefined;
		for (let i = 0; i < this.#cold.length; i++) this.#cold[i]?.finalize();
		this.#cold.length = 0;
	}

	#existsOnDisk(): boolean {
		return this.#dbPath !== undefined && fsSync.existsSync(this.#dbPath);
	}

	#hasDb(): boolean {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		if (this.#db) return true;
		// Another opener may still be creating the store. It holds nothing to read yet, and setting it up here would race.
		if (!this.#existsOnDisk() || isInitLockActive(this.#dbPath!)) return false;
		this.#materializeSync();
		return true;
	}

	#ensureDbSync(): Database {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		if (!this.#db) this.#materializeSync();
		return this.#db!;
	}

	/** Async read-path preparation for deferred stores: no-op when absent, full recovery otherwise. */
	async prepareForRead(): Promise<void> {
		if (this.#closed || (!this.#db && !this.#existsOnDisk())) return;
		await this.#ensureOpenAsync();
	}

	#materializeSync(): void {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		if (this.#db || !this.#dbPath) return;
		const dbPath = this.#dbPath;
		if (isInitLockActive(dbPath)) {
			throw Object.assign(new Error("Credential store is busy: another opener is still creating it"), {
				code: "SQLITE_BUSY",
			});
		}
		const dir = path.dirname(dbPath);
		if (!fsSync.existsSync(dir)) fsSync.mkdirSync(dir, { recursive: true, mode: 0o700 });
		// Pick up an already-unlocked vault cipher so sync reads open sealed rows and preserve encrypt: true.
		this.#cipher ??= unlockedCredentialCipher();
		if (this.#openOptions.encrypt === true && this.#cipher) this.#encrypt = true;
		let preservedPath: string | undefined;
		openSqliteDatabaseSync(
			dbPath,
			db => {
				try {
					fsSync.chmodSync(dbPath, 0o600);
				} catch {}
				try {
					SqliteAuthCredentialStore.#installBusyTimeout(db);
					SqliteAuthCredentialStore.#ensureLeasesTable(db);
					this.#attachDatabase(db);
					return this;
				} catch (err) {
					this.#finalizeStatements();
					this.#db = undefined;
					throw err;
				}
			},
			{
				retryBusy: true,
				recoverCorruption: true,
				onCorruptionPreserved: backupPath => {
					preservedPath = backupPath;
				},
			},
		);
		if (preservedPath) this.salvageQuarantinedCredentials(preservedPath);
	}

	async #ensureOpenAsync(): Promise<void> {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		if (this.#db) {
			if (!this.#unlocked) await this.unlock(this.#openOptions);
			return;
		}
		if (!this.#dbPath) return;
		this.#openingPromise ??= (async () => {
			const dbPath = this.#dbPath!;
			const options = this.#openOptions;
			await ensureDirAsync(path.dirname(dbPath));
			let preservedPath: string | undefined;
			await openSqliteDatabase(
				dbPath,
				async db => {
					await chmodQuietAsync(dbPath, 0o600);
					SqliteAuthCredentialStore.#installBusyTimeout(db);
					SqliteAuthCredentialStore.#ensureLeasesTable(db);
					this.#attachDatabase(db);
					return this;
				},
				{
					signal: options.signal,
					recoverCorruption: true,
					onCorruptionPreserved: backupPath => {
						preservedPath = backupPath;
					},
				},
			);
			if (preservedPath) this.salvageQuarantinedCredentials(preservedPath);
			await this.unlock(options);
		})().finally(() => {
			this.#openingPromise = undefined;
		});
		await this.#openingPromise;
	}

	#attachDatabase(db: Database): void {
		this.#db = db;
		try {
			this.#initializeSchema();
			this.#dataVersion = this.#readDataVersion();
			this.#authRevision = this.#readAuthRevision();
			this.#localAuthRevision = this.#readLocalAuthRevision();
		} catch (error) {
			this.#finalizeStatements();
			this.#db = undefined;
			throw error;
		}
	}

	static async open(
		dbPath: string = getAgentDbPath(),
		options: { encrypt?: CredentialEncryption; signal?: AbortSignal } = {},
	): Promise<SqliteAuthCredentialStore> {
		if (dbPath !== ":memory:" && !fsSync.existsSync(dbPath)) {
			return SqliteAuthCredentialStore.#createDeferred(dbPath, options);
		}
		await ensureDirAsync(path.dirname(dbPath));
		let preservedPath: string | undefined;
		const store = await openSqliteDatabase(
			dbPath,
			async db => {
				await chmodQuietAsync(dbPath, 0o600);
				SqliteAuthCredentialStore.#ensureLeasesTable(db);
				return new SqliteAuthCredentialStore(db);
			},
			{
				recoverCorruption: true,
				signal: options.signal,
				onCorruptionPreserved: backupPath => {
					preservedPath = backupPath;
				},
			},
		);
		store.#dbPath = dbPath;
		store.#openOptions = options;
		if (preservedPath) store.salvageQuarantinedCredentials(preservedPath);
		await store.unlock(options);
		return store;
	}

	async unlock(options: { encrypt?: CredentialEncryption } = {}): Promise<void> {
		if (!this.#db) {
			if (options.encrypt !== undefined) this.#openOptions = { ...this.#openOptions, encrypt: options.encrypt };
			await this.#ensureOpenAsync();
			return;
		}
		const db = this.#db;
		const sealedRows = db.query("SELECT 1 FROM auth_credentials WHERE salt IS NOT NULL LIMIT 1").get() !== null;
		let encrypt = options.encrypt === true;
		if (options.encrypt === "auto") {
			encrypt =
				sealedRows ||
				(db.query("SELECT 1 FROM auth_credentials LIMIT 1").get() === null && (await credentialVaultAvailable()));
		}
		if (!this.#cipher && (encrypt || sealedRows)) {
			this.#cipher = await loadCredentialCipher({ create: encrypt });
		}
		this.#encrypt = encrypt && this.#cipher !== undefined;
		this.#unlocked = true;
		if (options.encrypt === false && sealedRows && this.#cipher) this.#unseal(this.#cipher);
	}

	#sealedTables(): readonly ("auth_credentials" | "user_secrets")[] {
		const hasSecrets =
			this.#db!.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'user_secrets' LIMIT 1").get() !==
			null;
		return hasSecrets ? ["auth_credentials", "user_secrets"] : ["auth_credentials"];
	}

	#unseal(cipher: CredentialCipher): void {
		const db = this.#db!;
		db.transaction(() => {
			for (const table of this.#sealedTables()) {
				const rows = db
					.query<{ id: number | string; data: string; salt: string }, []>(
						`SELECT id, data, salt FROM ${table} WHERE salt IS NOT NULL`,
					)
					.all();
				for (const row of rows) {
					let data: string;
					try {
						data = cipher.open(row);
					} catch {
						continue;
					}
					db.run(`UPDATE ${table} SET data = ?, salt = NULL WHERE id = ?`, [data, row.id]);
				}
			}
		}).immediate();
	}

	async rekey(masterKey: Uint8Array): Promise<number> {
		await this.#ensureOpenAsync();
		const db = this.#db!;
		const next = new CredentialCipher(masterKey);
		this.#cipher ??= await loadCredentialCipher();
		const current = this.#cipher;
		this.#openSealedRows(current, next);
		const previousKey = current ? await readCredentialMasterKey() : null;
		const stored = await storeCredentialMasterKey(masterKey);
		let resealed: number;
		try {
			resealed = db
				.transaction(() => {
					const rows = this.#openSealedRows(current, next);
					for (const row of rows) {
						const sealed = next.seal(row.plaintext);
						db.run(`UPDATE ${row.table} SET data = ?, salt = ? WHERE id = ?`, [sealed.data, sealed.salt, row.id]);
					}
					return rows.length;
				})
				.immediate();
		} catch (error) {
			if (previousKey !== null) {
				try {
					await storeCredentialMasterKey(Buffer.from(previousKey, "base64"));
				} catch (restoreError) {
					logger.error("Could not put the previous credential master key back in the OS vault", {
						error: restoreError,
					});
					throw new CredentialRekeyError(previousKey, error);
				}
			}
			throw error;
		}
		this.#cipher = stored;
		return resealed;
	}

	#openSealedRows(current: CredentialCipher | undefined, next: CredentialCipher): OpenedSealedRow[] {
		const opened: OpenedSealedRow[] = [];
		const db = this.#db!;
		for (const table of this.#sealedTables()) {
			const rows = db
				.query<{ id: number | string; data: string; salt: string }, []>(
					`SELECT id, data, salt FROM ${table} WHERE salt IS NOT NULL`,
				)
				.all();
			for (const row of rows) {
				let plaintext: string | undefined;
				for (const cipher of [current, next]) {
					if (!cipher || plaintext !== undefined) continue;
					try {
						plaintext = cipher.open(row);
					} catch {}
				}
				if (plaintext === undefined) {
					const kind = table === "auth_credentials" ? "Credential" : "Named secret";
					throw new Error(`${kind} ${row.id} is sealed under a key that is neither the current nor the new one`);
				}
				opened.push({ table, id: row.id, plaintext });
			}
		}
		return opened;
	}

	#reveal<T extends { data: string; salt: string | null }>(row: T): T {
		if (row.salt === null) return row;
		try {
			if (this.#cipher) return { ...row, data: this.#cipher.open({ data: row.data, salt: row.salt }) };
		} catch {}
		if (!this.#warnedUnopenable) {
			this.#warnedUnopenable = true;
			logger.warn(
				"Stored credentials are sealed under a master key this machine's credential vault does not hold; log in again to replace them",
			);
		}
		return { ...row, data: "" };
	}

	#activeRows(provider?: string): AuthRow[] {
		if (!this.#hasDb()) return [];
		const rows = (
			provider
				? (this.#stmtListActiveByProvider ??= this.#db!.prepare(SQL_LIST_ACTIVE_BY_PROVIDER)).all(provider)
				: (this.#stmtListActive ??= this.#db!.prepare(SQL_LIST_ACTIVE)).all()
		) as AuthRow[];
		return rows.map(row => this.#reveal(row));
	}

	#disabledRows(provider?: string): DisabledAuthRow[] {
		if (!this.#hasDb()) return [];
		const rows = (
			provider
				? this.#coldStmt(COLD_LIST_DISABLED_BY_PROVIDER, SQL_LIST_DISABLED_BY_PROVIDER).all(provider)
				: this.#coldStmt(COLD_LIST_DISABLED, SQL_LIST_DISABLED).all()
		) as DisabledAuthRow[];
		return rows.map(row => this.#reveal(row));
	}

	#credentialState(id: number): CredentialStateRow | null {
		if (!this.#hasDb()) return null;
		const row = (this.#stmtGetState ??= this.#db!.prepare(SQL_GET_STATE)).get(id) as CredentialStateRow | null;
		return row && this.#reveal(row);
	}

	#assertSealReady(): void {
		if (this.#openOptions.encrypt === true && !this.#unlocked && (!this.#encrypt || !this.#cipher)) {
			throw new Error("Cannot write credential before encryption is unlocked (encrypt: true)");
		}
		if (this.#encrypt && !this.#cipher) {
			throw new Error("Cannot encrypt credential without an unlocked cipher (encrypt: true)");
		}
	}

	#seal(data: string): { data: string; salt: string | null } {
		this.#assertSealReady();
		return this.#encrypt && this.#cipher ? this.#cipher.seal(data) : { data, salt: null };
	}

	#insertRow(provider: string, serialized: SerializedCredentialRecord): number | null {
		const { data, salt } = this.#seal(serialized.data);
		const row = (this.#stmtInsert ??= this.#db!.prepare(SQL_INSERT)).get(
			provider,
			serialized.credentialType,
			data,
			salt,
			serialized.identityKey,
		) as { id?: number } | undefined;
		return row?.id ?? null;
	}

	#updateRow(id: number, serialized: SerializedCredentialRecord): void {
		const { data, salt } = this.#seal(serialized.data);
		(this.#stmtUpdate ??= this.#db!.prepare(SQL_UPDATE)).run(
			serialized.credentialType,
			data,
			salt,
			serialized.identityKey,
			id,
		);
	}

	salvageQuarantinedCredentials(backupPath: string): number {
		const columns = [
			"id",
			"provider",
			"credential_type",
			"data",
			"salt",
			"disabled_cause",
			"disabled",
			"identity_key",
			"created_at",
			"updated_at",
		];
		try {
			using source = openQuarantinedStoreForSalvage(backupPath);
			const present = new Set(
				source.db
					.query<{ name: string }, []>("PRAGMA table_info(auth_credentials)")
					.all()
					.map(column => column.name),
			);
			if (!["id", "provider", "credential_type", "data"].every(column => present.has(column))) {
				throw new Error("quarantined store has no readable auth_credentials table");
			}
			const rows = readSalvageableRows<Record<string, unknown>>(
				source.db,
				"auth_credentials",
				columns.filter(column => present.has(column)).join(", "),
			).filter(
				row =>
					Number.isSafeInteger(row.id) &&
					typeof row.provider === "string" &&
					typeof row.credential_type === "string" &&
					typeof row.data === "string",
			);
			const text = (v: unknown): string | null => (typeof v === "string" ? v : null);
			const epoch = (v: unknown): number | null => (Number.isSafeInteger(v) ? (v as number) : null);
			// Every non-NULL cause disables a row at runtime; a damaged non-text cause must not revive it.
			const disabledCause = (v: unknown): string | null =>
				v === null || v === undefined ? null : typeof v === "string" ? v : "disabled";
			let restored = 0;
			const db = this.#ensureDbSync();
			db.transaction(() => {
				using insert = db.prepare(
					`INSERT OR IGNORE INTO auth_credentials (id, provider, credential_type, data, salt, disabled_cause, identity_key, created_at, updated_at)
					VALUES (?, ?, ?, ?, ?, ?, ?, COALESCE(?, ${SQLITE_NOW_EPOCH}), COALESCE(?, ${SQLITE_NOW_EPOCH}))`,
				);
				for (const row of rows) {
					restored += insert.run(
						row.id as number,
						row.provider as string,
						row.credential_type as string,
						row.data as string,
						text(row.salt),
						present.has("disabled_cause")
							? disabledCause(row.disabled_cause)
							: row.disabled === 1
								? "disabled"
								: null,
						text(row.identity_key),
						epoch(row.created_at),
						epoch(row.updated_at),
					).changes;
				}
			})();
			try {
				const providers = readSalvageableRows<Record<string, unknown>>(
					source.db,
					"auth_broker_local_providers",
					"provider, created_at",
				);
				for (const row of providers) {
					if (typeof row.provider !== "string") continue;
					db.run(
						`INSERT OR IGNORE INTO auth_broker_local_providers (provider, created_at) VALUES (?, COALESCE(?, ${SQLITE_NOW_EPOCH}))`,
						[row.provider, epoch(row.created_at)],
					);
				}
			} catch (error) {
				logger.debug("No local-provider markers salvaged from the quarantined auth database", {
					error: error instanceof Error ? error.message : String(error),
				});
			}
			const log = restored > 0 ? logger.warn : logger.error;
			log("Restored credentials from the quarantined auth database", {
				quarantinedPath: backupPath,
				restored,
				readable: rows.length,
				headerRepaired: source.headerRepaired,
			});
			return restored;
		} catch (error) {
			logger.error(
				"Could not restore credentials from the quarantined auth database; stored credentials are missing until you log in again or recover them manually",
				{
					quarantinedPath: backupPath,
					error: error instanceof Error ? error.message : String(error),
					recover: `sqlite3 '${backupPath}' '.recover'`,
				},
			);
			return 0;
		}
	}

	static #ensureLeasesTable(db: Database): void {
		db.run(`
			CREATE TABLE IF NOT EXISTS auth_credential_refresh_leases (
				credential_id INTEGER PRIMARY KEY,
				owner TEXT NOT NULL,
				expires_at_ms INTEGER NOT NULL,
				updated_at INTEGER NOT NULL
			);
			CREATE INDEX IF NOT EXISTS idx_auth_credential_refresh_leases_expires ON auth_credential_refresh_leases(expires_at_ms);
		`);
	}

	/** Must run before any lock-taking statement so concurrent starts wait out WAL recovery (#2421, #7298). */
	static #installBusyTimeout(db: Database): void {
		db.run(`PRAGMA busy_timeout = ${getDbBusyTimeoutMs()}`);
	}

	#initializeSchema(): void {
		const db = this.#db!;
		SqliteAuthCredentialStore.#installBusyTimeout(db);
		db.run("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
		initializeSqliteSchema(db, () => this.#applySchema());
		this.#createChangeTriggers(true);
	}

	#applySchema(): void {
		const db = this.#db!;
		db.run(`
			CREATE TABLE IF NOT EXISTS auth_schema_version (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
			CREATE TABLE IF NOT EXISTS cache (key TEXT PRIMARY KEY, value TEXT NOT NULL, expires_at INTEGER NOT NULL);
			CREATE INDEX IF NOT EXISTS idx_cache_expires ON cache(expires_at);
			CREATE TABLE IF NOT EXISTS auth_broker_local_providers (provider TEXT PRIMARY KEY, created_at INTEGER NOT NULL);
			CREATE TABLE IF NOT EXISTS usage_history (
				id INTEGER PRIMARY KEY AUTOINCREMENT,
				recorded_at INTEGER NOT NULL,
				provider TEXT NOT NULL,
				account_key TEXT NOT NULL,
				email TEXT,
				account_id TEXT,
				limit_id TEXT NOT NULL,
				label TEXT NOT NULL,
				window_label TEXT,
				used_fraction REAL,
				status TEXT,
				resets_at INTEGER
			);
			CREATE INDEX IF NOT EXISTS idx_usage_history_series ON usage_history(provider, account_key, limit_id, recorded_at);
			CREATE INDEX IF NOT EXISTS idx_usage_history_recorded ON usage_history(recorded_at);
		`);
		const hasCredentialsTable =
			(
				db
					.query("SELECT 1 AS present FROM sqlite_master WHERE type = 'table' AND name = 'auth_credentials'")
					.get() as { present?: number } | null
			)?.present === 1;
		if (!hasCredentialsTable) {
			this.#createAuthCredentialsTable();
			this.#createAuthCredentialBlocksTable();
			SqliteAuthCredentialStore.#ensureLeasesTable(db);
			this.#createChangeTriggers(false);
			db.run("INSERT OR REPLACE INTO auth_schema_version(id, version) VALUES (1, ?)", [AUTH_SCHEMA_VERSION]);
			return;
		}
		const recordedVersion =
			(db.query("SELECT version FROM auth_schema_version WHERE id = 1").get() as { version?: number } | null)
				?.version ?? null;
		const schemaVersion = recordedVersion ?? this.#inferAuthSchemaVersion();
		if (schemaVersion > AUTH_SCHEMA_VERSION) {
			logger.warn("SqliteAuthCredentialStore schema version mismatch", {
				current: schemaVersion,
				expected: AUTH_SCHEMA_VERSION,
			});
		} else if (schemaVersion < AUTH_SCHEMA_VERSION) {
			this.#migrateAuthSchema(schemaVersion);
		}
		// Checked on every open because stores exist that record v9 without the `salt` column.
		const columns = db.query("PRAGMA table_info(auth_credentials)").all() as Array<{ name: string }>;
		if (!columns.some(c => c.name === "salt")) {
			db.run("ALTER TABLE auth_credentials ADD COLUMN salt TEXT DEFAULT NULL");
		}
		this.#createAuthCredentialIndexes();
		this.#createAuthCredentialBlocksTable();
		SqliteAuthCredentialStore.#ensureLeasesTable(db);
		this.#createChangeTriggers(false);
		this.#backfillCredentialIdentityKeys();
		if (recordedVersion !== AUTH_SCHEMA_VERSION && schemaVersion <= AUTH_SCHEMA_VERSION) {
			db.run("INSERT OR REPLACE INTO auth_schema_version(id, version) VALUES (1, ?)", [AUTH_SCHEMA_VERSION]);
		}
	}

	#inferAuthSchemaVersion(): number {
		const cols = this.#db!.query("PRAGMA table_info(auth_credentials)").all() as Array<{ name?: string }>;
		if (cols.some(c => c.name === "identity_key")) return 3;
		if (cols.some(c => c.name === "account_id" || c.name === "email")) return 2;
		if (cols.some(c => c.name === "disabled_cause")) return 1;
		return 0;
	}

	#createAuthCredentialsTable(): void {
		this.#db!.run(`
			CREATE TABLE IF NOT EXISTS auth_credentials (
				id INTEGER PRIMARY KEY AUTOINCREMENT,
				provider TEXT NOT NULL,
				credential_type TEXT NOT NULL,
				data TEXT NOT NULL,
				salt TEXT DEFAULT NULL,
				disabled_cause TEXT DEFAULT NULL,
				identity_key TEXT DEFAULT NULL,
				created_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH}),
				updated_at INTEGER NOT NULL DEFAULT (${SQLITE_NOW_EPOCH})
			);
		`);
		this.#createAuthCredentialIndexes();
	}

	#createAuthCredentialIndexes(): void {
		this.#db!.run(`
			CREATE INDEX IF NOT EXISTS idx_auth_provider ON auth_credentials(provider);
			CREATE INDEX IF NOT EXISTS idx_auth_provider_identity ON auth_credentials(provider, identity_key) WHERE identity_key IS NOT NULL;
		`);
	}

	#createAuthCredentialBlocksTable(): void {
		this.#db!.run(`
			CREATE TABLE IF NOT EXISTS auth_credential_blocks (
				credential_id INTEGER NOT NULL,
				provider_key TEXT NOT NULL,
				block_scope TEXT NOT NULL DEFAULT '',
				blocked_until_ms INTEGER NOT NULL,
				updated_at INTEGER NOT NULL,
				PRIMARY KEY (credential_id, provider_key, block_scope)
			);
			CREATE INDEX IF NOT EXISTS idx_auth_credential_blocks_expires ON auth_credential_blocks(blocked_until_ms);
		`);
	}

	#migrateAuthSchema(fromVersion: number): void {
		const db = this.#db!;
		const setVersion = (v: number) =>
			db.run("INSERT OR REPLACE INTO auth_schema_version(id, version) VALUES (1, ?)", [v]);
		const rebuildCredentialsTable = (tempName: string, disabledExpr: string, identityExpr: string) => {
			db.run(`ALTER TABLE auth_credentials RENAME TO ${tempName}`);
			this.#createAuthCredentialsTable();
			db.run(`
				INSERT INTO auth_credentials (id, provider, credential_type, data, disabled_cause, identity_key, created_at, updated_at)
				SELECT id, provider, credential_type, data, ${disabledExpr}, ${identityExpr}, created_at, updated_at
				FROM ${tempName}
			`);
			db.run(`DROP TABLE ${tempName}`);
		};
		if (fromVersion < 1) {
			db.transaction(() => {
				const cols = db.query("PRAGMA table_info(auth_credentials)").all() as Array<{ name?: string }>;
				const hasDisabled = cols.some(col => col.name === "disabled");
				rebuildCredentialsTable(
					"auth_credentials_v0",
					hasDisabled ? "CASE WHEN disabled = 1 THEN 'disabled' ELSE NULL END" : "NULL",
					"NULL",
				);
			})();
		}
		if (fromVersion < 3) {
			db.transaction(() => rebuildCredentialsTable("auth_credentials_legacy", "disabled_cause", "NULL"))();
		}
		if (fromVersion < 4) {
			db.transaction(() => rebuildCredentialsTable("auth_credentials_v3", "disabled_cause", "identity_key"))();
		}
		if (fromVersion < 5) {
			db.transaction(() => this.#createAuthCredentialBlocksTable())();
		}
		if (fromVersion < 6) {
			db.transaction(() => SqliteAuthCredentialStore.#ensureLeasesTable(db))();
		}
		if (fromVersion < 7) {
			db.transaction(() => {
				this.#createAuthCredentialBlocksTable();
				db.run(`
					CREATE TABLE IF NOT EXISTS auth_credential_block_mirror_guard (credential_id INTEGER PRIMARY KEY);
					DELETE FROM auth_credential_block_mirror_guard;
					INSERT OR IGNORE INTO auth_credential_block_mirror_guard (credential_id)
					SELECT DISTINCT credential_id FROM auth_credential_blocks WHERE provider_key = 'openai-codex:oauth';
					INSERT INTO auth_credential_blocks (credential_id, provider_key, block_scope, blocked_until_ms, updated_at)
					SELECT credential_id, provider_key, 'chat', blocked_until_ms, updated_at
					FROM auth_credential_blocks WHERE provider_key = 'openai-codex:oauth' AND block_scope = 'shared'
					ON CONFLICT(credential_id, provider_key, block_scope) DO UPDATE SET
						blocked_until_ms = MAX(auth_credential_blocks.blocked_until_ms, excluded.blocked_until_ms),
						updated_at = MAX(auth_credential_blocks.updated_at, excluded.updated_at);
					INSERT INTO auth_credential_blocks (credential_id, provider_key, block_scope, blocked_until_ms, updated_at)
					SELECT credential_id, provider_key, 'spark', blocked_until_ms, updated_at
					FROM auth_credential_blocks WHERE provider_key = 'openai-codex:oauth' AND block_scope = 'shared'
					ON CONFLICT(credential_id, provider_key, block_scope) DO UPDATE SET
						blocked_until_ms = MAX(auth_credential_blocks.blocked_until_ms, excluded.blocked_until_ms),
						updated_at = MAX(auth_credential_blocks.updated_at, excluded.updated_at);
					INSERT INTO auth_credential_blocks (credential_id, provider_key, block_scope, blocked_until_ms, updated_at)
					SELECT credential_id, provider_key, 'shared', MAX(blocked_until_ms), MAX(updated_at)
					FROM auth_credential_blocks WHERE provider_key = 'openai-codex:oauth' AND block_scope IN ('chat', 'spark')
					GROUP BY credential_id, provider_key
					ON CONFLICT(credential_id, provider_key, block_scope) DO UPDATE SET
						blocked_until_ms = excluded.blocked_until_ms,
						updated_at = excluded.updated_at;
					DELETE FROM auth_credential_block_mirror_guard;
				`);
				setVersion(7);
			}).immediate();
		}
		if (fromVersion < 8) {
			db.transaction(() => {
				const rows = db
					.query("SELECT id, credential_type, data FROM auth_credentials WHERE provider = 'singularityapi'")
					.all() as Array<{ id: number; credential_type: string; data: string }>;
				for (const row of rows) {
					let provider = "singularityapi-tech";
					try {
						const parsed = JSON.parse(row.data) as { key?: unknown };
						if (typeof parsed.key === "string" && parsed.key.startsWith("sk-sapi-")) {
							provider = "singularityapi-dev";
						}
					} catch {
						// Unparsable payload takes the lane default.
					}
					db.run("UPDATE auth_credentials SET provider = ? WHERE id = ?", [provider, row.id]);
					db.run(
						"UPDATE auth_credential_blocks SET provider_key = ? WHERE credential_id = ? AND provider_key = ?",
						[`${provider}:${row.credential_type}`, row.id, `singularityapi:${row.credential_type}`],
					);
				}
				setVersion(8);
			}).immediate();
		}
	}

	#createChangeTriggers(temp: boolean): void {
		const db = this.#db!;
		const table = temp ? "auth_local_change_revision" : "auth_change_revision";
		const scope = temp ? "TEMP " : "";
		const targetPrefix = temp ? "main." : "";
		db.run(
			`CREATE ${scope}TABLE IF NOT EXISTS ${table} (id INTEGER PRIMARY KEY CHECK (id = 1), revision INTEGER NOT NULL);`,
		);
		if (db.query(`SELECT 1 FROM ${table} WHERE id = 1`).get() === null) {
			db.run(`INSERT INTO ${table} (id, revision) VALUES (1, 0)`);
		}
		for (const watched of ["auth_credentials", "auth_credential_blocks"] as const) {
			for (const event of ["INSERT", "UPDATE", "DELETE"] as const) {
				db.run(`
					CREATE ${scope}TRIGGER IF NOT EXISTS ${table}_${watched}_${event.toLowerCase()}
					AFTER ${event} ON ${targetPrefix}${watched}
					BEGIN
						UPDATE ${table} SET revision = revision + 1 WHERE id = 1;
					END;
				`);
			}
		}
	}

	#backfillCredentialIdentityKeys(): void {
		const rows = (
			this.#db!.query(
				"SELECT id, provider, credential_type, data, salt, disabled_cause, identity_key FROM auth_credentials WHERE credential_type = 'oauth' AND identity_key IS NULL ORDER BY id ASC",
			).all() as AuthRow[]
		).map(row => this.#reveal(row));
		for (const row of rows) {
			const identityKey = resolveRowCredentialIdentityKey(row.provider, row);
			if (identityKey === null) continue;
			this.#db!.run("UPDATE auth_credentials SET identity_key = ? WHERE id = ?", [identityKey, row.id]);
		}
	}

	// ─── AuthCredentialStore interface ──────────────────────────────────────

	listAuthCredentials(provider?: string): StoredAuthCredential[] {
		return this.#toStoredList(this.#activeRows(provider));
	}

	listAllAuthCredentials(provider?: string): StoredAuthCredential[] {
		if (!this.#hasDb()) return [];
		const rows = [...this.#activeRows(provider), ...this.#disabledRows(provider)].sort((a, b) => a.id - b.id);
		return this.#toStoredList(rows);
	}

	#toStoredList(rows: AuthRow[]): StoredAuthCredential[] {
		const results: StoredAuthCredential[] = [];
		for (const row of rows) {
			const credential = deserializeCredential(row);
			if (credential) results.push(toStoredAuthCredential(row, credential));
		}
		return results;
	}

	async listDisabledCredentials(provider?: string): Promise<DisabledCredentialSummary[]> {
		if (!this.#hasDb()) return [];
		return this.#disabledRows(provider).map(row => {
			const credential = deserializeCredential(row);
			const summary: DisabledCredentialSummary = {
				id: row.id,
				provider: row.provider,
				type: row.credential_type === "api_key" ? "api_key" : "oauth",
				cause: row.disabled_cause ?? "disabled",
			};
			if (credential?.type === "oauth") {
				if (credential.email) summary.email = credential.email;
				if (credential.accountId) summary.accountId = credential.accountId;
				if (credential.orgId) summary.orgId = credential.orgId;
				if (credential.orgName) summary.orgName = credential.orgName;
			}
			if (typeof row.updated_at === "number" && Number.isFinite(row.updated_at)) {
				summary.disabledAtMs = row.updated_at * 1000;
			}
			return summary;
		});
	}

	async replaceAuthCredentials(provider: string, credentials: AuthCredential[]): Promise<StoredAuthCredential[]> {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		// Validate before opening SQLite so refused non-MCP OAuth writes never create a DB file.
		for (const credential of credentials) serializeCredential(provider, credential);
		// Clearing a provider needs no file. An existing one is opened in turn, so the removal is never lost.
		if (credentials.length === 0) await this.prepareForRead();
		else await this.#ensureOpenAsync();
		if (!this.#db) return [];
		const result = this.#db!.transaction((providerName: string, items: AuthCredential[]) => {
			const existing = this.#activeRows(providerName).map(row => ({
				id: row.id,
				credential: deserializeCredential(row),
				identityKey: resolveRowCredentialIdentityKey(providerName, row),
			}));
			const stored: StoredAuthCredential[] = [];
			const matched = new Set<number>();
			for (const credential of items) {
				const serialized = serializeCredential(providerName, credential);
				if (!serialized) continue;
				const match = existing.find(
					entry =>
						!matched.has(entry.id) &&
						matchesReplacementCredential(providerName, entry.credential, entry.identityKey, credential),
				);
				if (match) {
					matched.add(match.id);
					this.#updateRow(match.id, serialized);
					stored.push({ id: match.id, provider: providerName, credential, disabledCause: null });
				} else {
					const id = this.#insertRow(providerName, serialized);
					if (id) stored.push({ id, provider: providerName, credential, disabledCause: null });
				}
			}
			for (const row of existing) {
				if (!matched.has(row.id))
					(this.#stmtDisable ??= this.#db!.prepare(SQL_DISABLE)).run("replaced by newer credential", row.id);
			}
			return stored;
		})(provider, credentials);
		this.#purgeSupersededDisabledRows(provider, result);
		this.#purgeAnonymousOAuthTombstones(provider, result);
		return result;
	}

	async upsertAuthCredential(provider: string, credential: AuthCredential): Promise<StoredAuthCredential[]> {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		serializeCredential(provider, credential);
		await this.#ensureOpenAsync();
		const result = this.#db!.transaction((providerName: string, item: AuthCredential) => {
			const serialized = serializeCredential(providerName, item);
			if (!serialized) return this.listAuthCredentials(providerName);
			const existing = this.#activeRows(providerName).map(row => ({
				id: row.id,
				credential: deserializeCredential(row),
				identityKey: resolveRowCredentialIdentityKey(providerName, row),
			}));
			if (item.type === "oauth") {
				for (const row of existing) {
					if (row.credential?.type === "api_key")
						(this.#stmtDisable ??= this.#db!.prepare(SQL_DISABLE)).run("replaced by oauth login", row.id);
				}
			}
			let targetId: number | null = null;
			for (const row of existing) {
				if (!matchesReplacementCredential(providerName, row.credential, row.identityKey, item)) continue;
				if (targetId === null) {
					targetId = row.id;
					this.#updateRow(row.id, serialized);
				} else {
					(this.#stmtDisable ??= this.#db!.prepare(SQL_DISABLE)).run("replaced by newer credential", row.id);
				}
			}
			if (targetId === null) this.#insertRow(providerName, serialized);
			return this.listAuthCredentials(providerName);
		})(provider, credential);
		this.#purgeSupersededDisabledRows(provider, result);
		return result;
	}

	#purgeSupersededDisabledRows(provider: string, activeRows: StoredAuthCredential[]): void {
		try {
			let hasActiveApiKey = false;
			const activeIdentityKeys = new Set<string>();
			const activeOAuth: AuthCredential[] = [];
			for (const row of activeRows) {
				if (row.credential.type === "api_key") {
					hasActiveApiKey = true;
					continue;
				}
				activeOAuth.push(row.credential);
				const identityKey = resolveCredentialIdentityKey(provider, row.credential);
				if (identityKey) activeIdentityKeys.add(identityKey);
			}
			if (!hasActiveApiKey && activeIdentityKeys.size === 0) return;
			for (const row of this.#disabledRows(provider)) {
				if (hasActiveApiKey && row.credential_type === "api_key") {
					this.#coldStmt(COLD_HARD_DELETE, SQL_HARD_DELETE).run(row.id);
					continue;
				}
				const identityKey = resolveRowCredentialIdentityKey(provider, row);
				if (identityKey && activeIdentityKeys.has(identityKey)) {
					this.#coldStmt(COLD_HARD_DELETE, SQL_HARD_DELETE).run(row.id);
					continue;
				}
				const disabled = deserializeCredential(row);
				if (disabled && activeOAuth.some(a => matchesReplacementCredential(provider, disabled, identityKey, a))) {
					this.#coldStmt(COLD_HARD_DELETE, SQL_HARD_DELETE).run(row.id);
				}
			}
		} catch {}
	}

	#purgeAnonymousOAuthTombstones(provider: string, stored: StoredAuthCredential[]): void {
		if (
			!stored.some(
				row => row.credential.type === "oauth" && resolveCredentialIdentityKey(provider, row.credential) === null,
			)
		) {
			return;
		}
		try {
			for (const row of this.#coldStmt(COLD_LIST_DISABLED_BY_PROVIDER, SQL_LIST_DISABLED_BY_PROVIDER).all(
				provider,
			) as AuthRow[]) {
				if (row.credential_type !== "api_key" && resolveRowCredentialIdentityKey(provider, row) === null) {
					this.#coldStmt(COLD_HARD_DELETE, SQL_HARD_DELETE).run(row.id);
				}
			}
		} catch {}
	}

	updateAuthCredential(id: number, credential: AuthCredential): void {
		if (this.#closed || !this.#hasDb()) return;
		this.#assertSealReady();
		try {
			const row = this.#credentialState(id);
			const provider = row?.provider ?? "";
			const serialized = serializeCredential(provider, credential);
			if (!serialized || (row && storesSerializedCredential(row, serialized))) return;
			this.#updateRow(id, serialized);
			if (provider) this.#purgeSupersededDisabledRows(provider, this.listAuthCredentials(provider));
		} catch {}
	}

	#rowDataMatches(id: number, row: CredentialStateRow, expectedData: string): boolean {
		if (row.data === expectedData) return true;
		const credential = deserializeCredential({ id, ...row });
		return credential !== null && credentialDataMatches(row.provider, credential, expectedData);
	}

	#casRow(
		id: number,
		expectedData: string,
		lease: CredentialRefreshLeaseFence | undefined,
		apply: (row: CredentialStateRow) => string | true | false,
	): boolean {
		if (!this.#hasDb()) return false;
		let rewrittenProvider: string | undefined;
		const matched = this.#db!.transaction((): boolean => {
			const row = this.#credentialState(id);
			if (!row || row.disabled_cause !== null || !this.#rowDataMatches(id, row, expectedData)) return false;
			if (lease && !this.#coldStmt(COLD_HOLDS_LEASE, SQL_HOLDS_LEASE).get(id, lease.owner, lease.nowMs))
				return false;
			const outcome = apply(row);
			if (outcome === false) return false;
			if (typeof outcome === "string") rewrittenProvider = outcome;
			return true;
		}).immediate();
		if (rewrittenProvider) {
			this.#purgeSupersededDisabledRows(rewrittenProvider, this.listAuthCredentials(rewrittenProvider));
		}
		return matched;
	}

	tryUpdateAuthCredentialIfMatches(
		id: number,
		expectedData: string,
		credential: AuthCredential,
		lease?: CredentialRefreshLeaseFence,
	): boolean {
		if (!this.#hasDb()) return false;
		this.#assertSealReady();
		return this.#casRow(id, expectedData, lease, row => {
			const serialized = serializeCredential(row.provider, credential);
			if (!serialized) return false;
			if (storesSerializedCredential(row, serialized)) return true;
			this.#updateRow(id, serialized);
			return row.provider;
		});
	}

	tryDisableAuthCredentialIfMatches(
		id: number,
		expectedData: string,
		disabledCause: string,
		lease?: CredentialRefreshLeaseFence,
	): boolean {
		return this.#casRow(id, expectedData, lease, () => {
			return (
				(this.#stmtDisable ??= this.#db!.prepare(SQL_DISABLE)).run(normalizeDisabledCause(disabledCause), id)
					.changes > 0
			);
		});
	}

	async deleteAuthCredential(id: number, disabledCause: string): Promise<boolean> {
		if (this.#closed) return false;
		try {
			if (!this.#hasDb()) return false;
			return (
				(this.#stmtDisable ??= this.#db!.prepare(SQL_DISABLE)).run(normalizeDisabledCause(disabledCause), id)
					.changes > 0
			);
		} catch {
			return false;
		}
	}

	async deleteAuthCredentials(provider: string, disabledCause: string): Promise<void> {
		if (this.#closed) return;
		if (!this.#db) await this.prepareForRead();
		if (!this.#db) return;
		try {
			(this.#stmtDisableProvider ??= this.#db.prepare(SQL_DISABLE_PROVIDER)).run(
				normalizeDisabledCause(disabledCause),
				provider,
			);
		} catch {}
	}

	getCache(key: string, options?: { includeExpired?: boolean }): string | null {
		try {
			if (!this.#hasDb()) return null;
			const stmt =
				options?.includeExpired === true
					? this.#coldStmt(COLD_GET_CACHE_ALL, SQL_GET_CACHE_ALL)
					: (this.#stmtGetCache ??= this.#db!.prepare(SQL_GET_CACHE));
			return (stmt.get(key) as { value?: string } | undefined)?.value ?? null;
		} catch {
			return null;
		}
	}

	setCache(key: string, value: string, expiresAtSec: number): void {
		if (this.#closed) return;
		try {
			this.#ensureDbSync();
			(this.#stmtUpsertCache ??= this.#db!.prepare(SQL_UPSERT_CACHE)).run(key, value, expiresAtSec);
		} catch {}
	}

	deleteCachePrefix(prefix: string): void {
		try {
			if (!this.#hasDb()) return;
			this.#coldStmt(COLD_DELETE_CACHE_PREFIX, SQL_DELETE_CACHE_PREFIX).run(prefix.length, prefix);
		} catch {}
	}

	cleanExpiredCache(): void {
		// Opportunistic housekeeping must not materialize a deferred store.
		if (!this.#db) return;
		try {
			this.#coldStmt(COLD_DELETE_EXPIRED_CACHE, SQL_DELETE_EXPIRED_CACHE).run();
		} catch {}
	}

	getCredentialBlock(credentialId: number, providerKey: string, blockScope: string): number | undefined {
		if (!this.#hasDb()) return undefined;
		this.#sweepExpiredCredentialBlocks();
		const row = this.#coldStmt(COLD_GET_BLOCK, SQL_GET_BLOCK).get(
			credentialId,
			providerKey,
			blockScope,
			Date.now(),
		) as { blocked_until_ms?: number } | undefined;
		return typeof row?.blocked_until_ms === "number" ? row.blocked_until_ms : undefined;
	}

	getCredentialBlockScopes(credentialId: number, providerKey: string): Map<string, number> {
		if (!this.#hasDb()) return new Map();
		this.#sweepExpiredCredentialBlocks();
		const rows = this.#coldStmt(COLD_LIST_BLOCK_SCOPES, SQL_LIST_BLOCK_SCOPES).all(
			credentialId,
			providerKey,
			Date.now(),
		) as Array<Pick<CredentialBlockRow, "block_scope" | "blocked_until_ms">>;
		return new Map(rows.map(row => [row.block_scope, row.blocked_until_ms]));
	}

	getCredentialBlockReconcileAfter(credentialId: number, providerKey: string, blockScope: string): number | undefined {
		if (!this.#hasDb()) return undefined;
		this.#sweepExpiredCredentialBlocks();
		const nowMs = Date.now();
		const row = this.#coldStmt(COLD_GET_BLOCK, SQL_GET_BLOCK).get(credentialId, providerKey, blockScope, nowMs) as
			| { blocked_until_ms?: number; updated_at?: number }
			| undefined;
		if (typeof row?.blocked_until_ms !== "number") return undefined;
		const memoryReconcileAfter =
			this.#credentialBlockReconcileAfter.get(`${credentialId}\0${providerKey}\0${blockScope}`) ?? 0;
		const persistedReconcileAfter =
			typeof row.updated_at === "number" ? row.updated_at * 1000 + USAGE_REPORT_TTL_MS : 0;
		const reconcileAfter = Math.max(memoryReconcileAfter, persistedReconcileAfter);
		return reconcileAfter > nowMs ? Math.min(row.blocked_until_ms, reconcileAfter) : undefined;
	}

	upsertCredentialBlock(block: StoredCredentialBlock): void {
		const db = this.#ensureDbSync();
		const nowMs = Date.now();
		db.transaction(() => {
			this.#coldStmt(COLD_DELETE_EXPIRED_BLOCKS, SQL_DELETE_EXPIRED_BLOCKS).run(nowMs);
			this.#coldStmt(COLD_UPSERT_BLOCK, SQL_UPSERT_BLOCK).run(
				block.credentialId,
				block.providerKey,
				block.blockScope,
				block.blockedUntilMs,
			);
		}).immediate();
		this.#lastCredentialBlockSweepMs = nowMs;
		this.#pruneCredentialBlockReconcileAfter(nowMs);
		this.#credentialBlockReconcileAfter.set(
			`${block.credentialId}\0${block.providerKey}\0${block.blockScope}`,
			Math.min(block.blockedUntilMs, nowMs + USAGE_REPORT_TTL_MS),
		);
	}

	deleteCredentialBlock(credentialId: number, providerKey: string, blockScope: string): void {
		if (this.#hasDb()) this.#coldStmt(COLD_DELETE_BLOCK, SQL_DELETE_BLOCK).run(credentialId, providerKey, blockScope);
		this.#credentialBlockReconcileAfter.delete(`${credentialId}\0${providerKey}\0${blockScope}`);
	}

	deleteCredentialBlocks(credentialId: number): void {
		if (this.#hasDb()) this.#coldStmt(COLD_DELETE_BLOCKS, SQL_DELETE_BLOCKS).run(credentialId);
		for (const key of this.#credentialBlockReconcileAfter.keys()) {
			if (key.startsWith(`${credentialId}\0`)) this.#credentialBlockReconcileAfter.delete(key);
		}
	}

	cleanExpiredCredentialBlocks(nowMs: number): void {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		if (!this.#db) return;
		this.#lastCredentialBlockSweepMs = Date.now();
		this.#coldStmt(COLD_DELETE_EXPIRED_BLOCKS, SQL_DELETE_EXPIRED_BLOCKS).run(nowMs);
		this.#pruneCredentialBlockReconcileAfter(nowMs);
	}

	#pruneCredentialBlockReconcileAfter(nowMs: number): void {
		for (const [key, reconcileAfterMs] of this.#credentialBlockReconcileAfter) {
			if (reconcileAfterMs <= nowMs) this.#credentialBlockReconcileAfter.delete(key);
		}
	}

	#sweepExpiredCredentialBlocks(): void {
		const nowMs = Date.now();
		if (nowMs - this.#lastCredentialBlockSweepMs < CREDENTIAL_BLOCK_SWEEP_INTERVAL_MS) return;
		try {
			this.cleanExpiredCredentialBlocks(nowMs);
		} catch (err) {
			if (!isSqliteBusyError(err)) throw err;
		}
	}

	listCredentialBlocks(credentialIds: readonly number[]): StoredCredentialBlock[] {
		if (credentialIds.length === 0 || !this.#hasDb()) return [];
		this.#sweepExpiredCredentialBlocks();
		const rows = this.#coldStmt(COLD_LIST_BLOCKS, SQL_LIST_BLOCKS).all(
			JSON.stringify([...new Set(credentialIds)]),
			Date.now(),
		) as CredentialBlockRow[];
		return rows.map(row => ({
			credentialId: row.credential_id,
			providerKey: row.provider_key,
			blockScope: row.block_scope,
			blockedUntilMs: row.blocked_until_ms,
			updatedAtMs: row.updated_at * 1000,
		}));
	}

	tryAcquireCredentialRefreshLease(credentialId: number, owner: string, expiresAtMs: number): boolean {
		this.#ensureDbSync();
		return (
			this.#coldStmt(COLD_ACQUIRE_LEASE, SQL_ACQUIRE_LEASE).run(credentialId, owner, expiresAtMs, Date.now())
				.changes === 1
		);
	}

	getCredentialRefreshLeaseExpiresAt(credentialId: number): number | undefined {
		if (!this.#hasDb()) return undefined;
		const row = this.#coldStmt(COLD_GET_LEASE, SQL_GET_LEASE).get(credentialId) as
			| { expires_at_ms?: number }
			| undefined;
		return typeof row?.expires_at_ms === "number" && row.expires_at_ms > Date.now() ? row.expires_at_ms : undefined;
	}

	renewCredentialRefreshLease(credentialId: number, owner: string, expiresAtMs: number): boolean {
		if (!this.#hasDb()) return false;
		return this.#coldStmt(COLD_RENEW_LEASE, SQL_RENEW_LEASE).run(expiresAtMs, credentialId, owner).changes === 1;
	}

	getCredentialRefreshLeaseHolder(credentialId: number): CredentialRefreshLeaseHolder | undefined {
		if (!this.#hasDb()) return undefined;
		const row = this.#coldStmt(COLD_GET_LEASE_HOLDER, SQL_GET_LEASE_HOLDER).get(credentialId) as
			| { owner?: string; expires_at_ms?: number }
			| undefined;
		if (typeof row?.owner !== "string" || typeof row.expires_at_ms !== "number") return undefined;
		return { owner: row.owner, expiresAtMs: row.expires_at_ms };
	}

	handBackCredentialRefreshLease(credentialId: number, owner: string, holder: CredentialRefreshLeaseHolder): boolean {
		if (!this.#hasDb()) return false;
		return (
			this.#coldStmt(COLD_HAND_BACK_LEASE, SQL_HAND_BACK_LEASE).run(
				holder.owner,
				holder.expiresAtMs,
				credentialId,
				owner,
			).changes === 1
		);
	}

	releaseCredentialRefreshLease(credentialId: number, owner: string): void {
		if (this.#closed) return;
		try {
			if (!this.#hasDb()) return;
			this.#coldStmt(COLD_RELEASE_LEASE, SQL_RELEASE_LEASE).run(credentialId, owner);
		} catch {}
	}

	// ─── Convenience methods for CLI ────────────────────────────────────────

	getOAuth(provider: string): OAuthCredentials | null {
		for (const row of this.#activeRows(provider)) {
			const credential = deserializeCredential(row);
			if (credential?.type === "oauth") {
				const { type: _type, ...oauth } = credential;
				return oauth as OAuthCredentials;
			}
		}
		return null;
	}

	async saveApiKey(provider: string, apiKey: string): Promise<void> {
		await this.replaceAuthCredentials(provider, [{ type: "api_key", key: apiKey }]);
	}

	getApiKey(provider: string): string | null {
		for (const row of this.#activeRows(provider)) {
			const credential = deserializeCredential(row);
			if (credential?.type === "api_key") return credential.key;
		}
		return null;
	}

	listProviders(): string[] {
		if (!this.#hasDb()) return [];
		return [
			...new Set(
				((this.#stmtListActive ??= this.#db!.prepare(SQL_LIST_ACTIVE)).all() as AuthRow[]).map(r => r.provider),
			),
		];
	}

	async deleteProvider(provider: string): Promise<void> {
		await this.deleteAuthCredentials(provider, "deleted by user");
	}

	pollExternalChanges(): boolean {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		if (!this.#db) {
			try {
				if (!this.#hasDb()) return false;
			} catch (err) {
				if (isSqliteBusyError(err)) return false;
				if (isSqliteCorruptionError(err)) return true;
				throw err;
			}
			return true;
		}
		const dataVersion = this.#readDataVersion();
		if (dataVersion === this.#dataVersion) return false;
		this.#acknowledgeLocalAuthChanges();
		this.#dataVersion = dataVersion;
		const authRevision = this.#readAuthRevision();
		if (authRevision === this.#authRevision) return false;
		this.#authRevision = authRevision;
		return true;
	}

	acknowledgeLocalChanges(): void {
		if (this.#closed) throw new RangeError("Cannot use a closed database");
		if (this.#db) this.#acknowledgeLocalAuthChanges();
	}

	#acknowledgeLocalAuthChanges(): void {
		const local = this.#readLocalAuthRevision();
		this.#authRevision += local - this.#localAuthRevision;
		this.#localAuthRevision = local;
	}

	#readDataVersion(): number {
		return (
			(this.#coldStmt(COLD_DATA_VERSION, SQL_DATA_VERSION).get() as { data_version?: number } | null)
				?.data_version ?? 0
		);
	}
	#readAuthRevision(): number {
		return (
			(this.#coldStmt(COLD_AUTH_REVISION, SQL_AUTH_REVISION).get() as { revision?: number } | null)?.revision ?? 0
		);
	}
	#readLocalAuthRevision(): number {
		return (
			(this.#coldStmt(COLD_LOCAL_AUTH_REVISION, SQL_LOCAL_AUTH_REVISION).get() as { revision?: number } | null)
				?.revision ?? 0
		);
	}

	close(): void {
		if (this.#closed) return;
		this.#closed = true;
		this.#finalizeStatements();
		if (this.#db && !this.#borrowConnection) this.#db.close();
		this.#db = undefined;
	}
}

async function ensureDirAsync(dir: string): Promise<void> {
	const exists = await fs
		.stat(dir)
		.then(s => s.isDirectory())
		.catch(() => false);
	if (!exists) await fs.mkdir(dir, { recursive: true, mode: 0o700 });
}

async function chmodQuietAsync(filePath: string, mode: number): Promise<void> {
	try {
		await fs.chmod(filePath, mode);
	} catch {}
}
