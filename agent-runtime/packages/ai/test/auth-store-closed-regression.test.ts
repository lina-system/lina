import { afterEach, expect, spyOn, test, vi } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import * as credentialCipher from "../src/auth/credential-cipher";
import { CredentialCipher } from "../src/auth/credential-cipher";
import { SqliteAuthCredentialStore } from "../src/auth/sqlite-credential-store";
import type { AuthCredential } from "../src/auth/types";

const tempDirs: string[] = [];

afterEach(() => {
	vi.restoreAllMocks();
	while (tempDirs.length > 0) {
		fs.rmSync(tempDirs.pop()!, { recursive: true, force: true });
	}
});

function makeTempDir(): string {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "auth-store-closed-"));
	tempDirs.push(dir);
	return dir;
}

const apiKey = (key: string): AuthCredential => ({ type: "api_key", key });
const futureSec = () => Math.floor(Date.now() / 1000) + 3_600;
const futureMs = () => Date.now() + 3_600_000;
const holder = () => ({ owner: "peer", expiresAtMs: futureMs() });

async function makeMaterializedClosedStore(dir: string): Promise<{
	store: SqliteAuthCredentialStore;
	dbPath: string;
	backupPath: string;
	id: number;
}> {
	const dbPath = path.join(dir, "materialized.db");
	const backupPath = path.join(dir, "backup.db");
	const backup = await SqliteAuthCredentialStore.open(backupPath);
	await backup.saveApiKey("p", "backup-key");
	backup.close();

	const store = await SqliteAuthCredentialStore.open(dbPath);
	const [row] = await store.upsertAuthCredential("p", apiKey("k1"));
	const id = row!.id;
	store.setCache("cache-k", "cache-v", futureSec());
	store.upsertCredentialBlock({
		credentialId: id,
		providerKey: "p:api_key",
		blockScope: "shared",
		blockedUntilMs: futureMs(),
	});
	store.tryAcquireCredentialRefreshLease(id, "owner-1", futureMs());
	store.close();
	return { store, dbPath, backupPath, id };
}

test("closed-after-materialized: quiet methods match original", async () => {
	const { store, backupPath, id } = await makeMaterializedClosedStore(makeTempDir());

	expect(await store.prepareForRead()).toBeUndefined();
	expect(await store.deleteAuthCredential(id, "test")).toBe(false);
	expect(await store.deleteAuthCredentials("p", "test")).toBeUndefined();
	expect(await store.deleteProvider("p")).toBeUndefined();
	expect(store.updateAuthCredential(id, apiKey("k2"))).toBeUndefined();
	expect(store.getCache("cache-k")).toBeNull();
	expect(store.setCache("cache-k", "v2", futureSec())).toBeUndefined();
	expect(store.deleteCachePrefix("cache-")).toBeUndefined();
	expect(store.cleanExpiredCache()).toBeUndefined();
	expect(store.releaseCredentialRefreshLease(id, "owner-1")).toBeUndefined();
	expect(store.salvageQuarantinedCredentials(backupPath)).toBe(0);
	expect(store.listCredentialBlocks([])).toEqual([]);
	expect(store.close()).toBeUndefined();
});

test("closed-after-materialized: throwing methods match original", async () => {
	const { store, id } = await makeMaterializedClosedStore(makeTempDir());
	const expected = JSON.stringify({ key: "k1" });

	await expect(store.unlock()).rejects.toThrow(RangeError);
	await expect(store.rekey(new Uint8Array(32).fill(5))).rejects.toThrow(RangeError);
	expect(() => store.listAuthCredentials("p")).toThrow(RangeError);
	expect(() => store.listAllAuthCredentials("p")).toThrow(RangeError);
	await expect(store.listDisabledCredentials("p")).rejects.toThrow(RangeError);
	await expect(store.replaceAuthCredentials("p", [])).rejects.toThrow(RangeError);
	await expect(store.replaceAuthCredentials("p", [apiKey("k2")])).rejects.toThrow(RangeError);
	await expect(store.upsertAuthCredential("p", apiKey("k2"))).rejects.toThrow(RangeError);
	await expect(
		store.upsertAuthCredential("anthropic", { type: "oauth", access: "a", refresh: "r", expires: futureMs() }),
	).rejects.toThrow(RangeError);
	expect(() => store.tryUpdateAuthCredentialIfMatches(id, expected, apiKey("k2"))).toThrow(RangeError);
	expect(() => store.tryDisableAuthCredentialIfMatches(id, expected, "test")).toThrow(RangeError);
	expect(() => store.getCredentialBlock(id, "p:api_key", "shared")).toThrow(RangeError);
	expect(() => store.getCredentialBlockScopes(id, "p:api_key")).toThrow(RangeError);
	expect(() => store.getCredentialBlockReconcileAfter(id, "p:api_key", "shared")).toThrow(RangeError);
	expect(() =>
		store.upsertCredentialBlock({
			credentialId: id,
			providerKey: "p:api_key",
			blockScope: "shared",
			blockedUntilMs: futureMs(),
		}),
	).toThrow(RangeError);
	expect(() => store.deleteCredentialBlock(id, "p:api_key", "shared")).toThrow(RangeError);
	expect(() => store.deleteCredentialBlocks(id)).toThrow(RangeError);
	expect(() => store.cleanExpiredCredentialBlocks(Date.now())).toThrow(RangeError);
	expect(() => store.listCredentialBlocks([id])).toThrow(RangeError);
	expect(() => store.tryAcquireCredentialRefreshLease(id, "owner-2", futureMs())).toThrow(RangeError);
	expect(() => store.getCredentialRefreshLeaseExpiresAt(id)).toThrow(RangeError);
	expect(() => store.renewCredentialRefreshLease(id, "owner-1", futureMs())).toThrow(RangeError);
	expect(() => store.getCredentialRefreshLeaseHolder(id)).toThrow(RangeError);
	expect(() => store.handBackCredentialRefreshLease(id, "owner-1", holder())).toThrow(RangeError);
	expect(() => store.getOAuth("mcp_oauth:test")).toThrow(RangeError);
	await expect(store.saveApiKey("p", "k2")).rejects.toThrow(RangeError);
	expect(() => store.getApiKey("p")).toThrow(RangeError);
	expect(() => store.listProviders()).toThrow(RangeError);
	expect(() => store.pollExternalChanges()).toThrow(RangeError);
	expect(() => store.acknowledgeLocalChanges()).toThrow(RangeError);
});

test("closed-while-deferred: every public method matches original without creating db file", async () => {
	const dir = makeTempDir();
	const backupPath = path.join(dir, "backup.db");
	const backup = await SqliteAuthCredentialStore.open(backupPath);
	await backup.saveApiKey("p", "backup-key");
	backup.close();

	const dbPath = path.join(dir, "deferred-closed.db");
	const store = await SqliteAuthCredentialStore.open(dbPath);
	expect(fs.existsSync(dbPath)).toBe(false);
	store.close();

	const expected = JSON.stringify({ key: "k1" });
	// Quiet methods
	expect(await store.prepareForRead()).toBeUndefined();
	expect(await store.deleteAuthCredential(1, "test")).toBe(false);
	expect(await store.deleteAuthCredentials("p", "test")).toBeUndefined();
	expect(await store.deleteProvider("p")).toBeUndefined();
	expect(store.updateAuthCredential(1, apiKey("k2"))).toBeUndefined();
	expect(store.getCache("k")).toBeNull();
	expect(store.setCache("k", "v", futureSec())).toBeUndefined();
	expect(store.deleteCachePrefix("k")).toBeUndefined();
	expect(store.cleanExpiredCache()).toBeUndefined();
	expect(store.releaseCredentialRefreshLease(1, "owner-1")).toBeUndefined();
	expect(store.salvageQuarantinedCredentials(backupPath)).toBe(0);
	expect(store.listCredentialBlocks([])).toEqual([]);
	expect(store.close()).toBeUndefined();

	// Throwing methods
	await expect(store.unlock()).rejects.toThrow(RangeError);
	await expect(store.rekey(new Uint8Array(32).fill(5))).rejects.toThrow(RangeError);
	expect(() => store.listAuthCredentials("p")).toThrow(RangeError);
	expect(() => store.listAllAuthCredentials("p")).toThrow(RangeError);
	await expect(store.listDisabledCredentials("p")).rejects.toThrow(RangeError);
	await expect(store.replaceAuthCredentials("p", [])).rejects.toThrow(RangeError);
	await expect(store.replaceAuthCredentials("p", [apiKey("k2")])).rejects.toThrow(RangeError);
	await expect(store.upsertAuthCredential("p", apiKey("k2"))).rejects.toThrow(RangeError);
	expect(() => store.tryUpdateAuthCredentialIfMatches(1, expected, apiKey("k2"))).toThrow(RangeError);
	expect(() => store.tryDisableAuthCredentialIfMatches(1, expected, "test")).toThrow(RangeError);
	expect(() => store.getCredentialBlock(1, "p:api_key", "shared")).toThrow(RangeError);
	expect(() => store.getCredentialBlockScopes(1, "p:api_key")).toThrow(RangeError);
	expect(() => store.getCredentialBlockReconcileAfter(1, "p:api_key", "shared")).toThrow(RangeError);
	expect(() =>
		store.upsertCredentialBlock({
			credentialId: 1,
			providerKey: "p:api_key",
			blockScope: "shared",
			blockedUntilMs: futureMs(),
		}),
	).toThrow(RangeError);
	expect(() => store.deleteCredentialBlock(1, "p:api_key", "shared")).toThrow(RangeError);
	expect(() => store.deleteCredentialBlocks(1)).toThrow(RangeError);
	expect(() => store.cleanExpiredCredentialBlocks(Date.now())).toThrow(RangeError);
	expect(() => store.listCredentialBlocks([1])).toThrow(RangeError);
	expect(() => store.tryAcquireCredentialRefreshLease(1, "owner-2", futureMs())).toThrow(RangeError);
	expect(() => store.getCredentialRefreshLeaseExpiresAt(1)).toThrow(RangeError);
	expect(() => store.renewCredentialRefreshLease(1, "owner-1", futureMs())).toThrow(RangeError);
	expect(() => store.getCredentialRefreshLeaseHolder(1)).toThrow(RangeError);
	expect(() => store.handBackCredentialRefreshLease(1, "owner-1", holder())).toThrow(RangeError);
	expect(() => store.getOAuth("mcp_oauth:test")).toThrow(RangeError);
	await expect(store.saveApiKey("p", "k2")).rejects.toThrow(RangeError);
	expect(() => store.getApiKey("p")).toThrow(RangeError);
	expect(() => store.listProviders()).toThrow(RangeError);
	expect(() => store.pollExternalChanges()).toThrow(RangeError);
	expect(() => store.acknowledgeLocalChanges()).toThrow(RangeError);

	expect(fs.existsSync(dbPath)).toBe(false);
});

test("open unwritten deferred: read and no-op methods match original without creating db file", async () => {
	const dir = makeTempDir();
	const dbPath = path.join(dir, "never-written.db");
	const store = await SqliteAuthCredentialStore.open(dbPath);
	const expected = JSON.stringify({ key: "k1" });

	try {
		expect(await store.prepareForRead()).toBeUndefined();
		expect(store.listAuthCredentials("p")).toEqual([]);
		expect(store.listAllAuthCredentials("p")).toEqual([]);
		expect(await store.listDisabledCredentials("p")).toEqual([]);
		expect(await store.replaceAuthCredentials("p", [])).toEqual([]);
		expect(store.updateAuthCredential(1, apiKey("k2"))).toBeUndefined();
		expect(store.tryUpdateAuthCredentialIfMatches(1, expected, apiKey("k2"))).toBe(false);
		expect(store.tryDisableAuthCredentialIfMatches(1, expected, "test")).toBe(false);
		expect(await store.deleteAuthCredential(1, "test")).toBe(false);
		expect(await store.deleteAuthCredentials("p", "test")).toBeUndefined();
		expect(await store.deleteProvider("p")).toBeUndefined();
		expect(store.getCache("k")).toBeNull();
		expect(store.deleteCachePrefix("k")).toBeUndefined();
		expect(store.cleanExpiredCache()).toBeUndefined();
		expect(store.getCredentialBlock(1, "p:api_key", "shared")).toBeUndefined();
		expect(store.getCredentialBlockScopes(1, "p:api_key").size).toBe(0);
		expect(store.getCredentialBlockReconcileAfter(1, "p:api_key", "shared")).toBeUndefined();
		expect(store.deleteCredentialBlock(1, "p:api_key", "shared")).toBeUndefined();
		expect(store.deleteCredentialBlocks(1)).toBeUndefined();
		expect(store.cleanExpiredCredentialBlocks(Date.now())).toBeUndefined();
		expect(store.listCredentialBlocks([1])).toEqual([]);
		expect(store.getCredentialRefreshLeaseExpiresAt(1)).toBeUndefined();
		expect(store.renewCredentialRefreshLease(1, "owner-1", futureMs())).toBe(false);
		expect(store.getCredentialRefreshLeaseHolder(1)).toBeUndefined();
		expect(store.handBackCredentialRefreshLease(1, "owner-1", holder())).toBe(false);
		expect(store.releaseCredentialRefreshLease(1, "owner-1")).toBeUndefined();
		expect(store.getOAuth("mcp_oauth:test")).toBeNull();
		expect(store.getApiKey("p")).toBeNull();
		expect(store.listProviders()).toEqual([]);
		expect(store.pollExternalChanges()).toBe(false);
		expect(store.acknowledgeLocalChanges()).toBeUndefined();
		expect(store.salvageQuarantinedCredentials(path.join(dir, "missing.db"))).toBe(0);
		expect(fs.existsSync(dbPath)).toBe(false);
	} finally {
		store.close();
	}
});

test("open unwritten deferred: mutating and unlock/rekey methods materialize cleanly", async () => {
	const dir = makeTempDir();
	const key = new Uint8Array(32).fill(9);
	const cipher = new CredentialCipher(key);
	spyOn(credentialCipher, "loadCredentialCipher").mockResolvedValue(cipher);
	spyOn(credentialCipher, "readCredentialMasterKey").mockResolvedValue(null);
	spyOn(credentialCipher, "storeCredentialMasterKey").mockResolvedValue(cipher);
	const cases = [
		async (s: SqliteAuthCredentialStore) => {
			await s.unlock();
		},
		async (s: SqliteAuthCredentialStore) => {
			expect(await s.rekey(key)).toBe(0);
		},
		async (s: SqliteAuthCredentialStore) => {
			const rows = await s.upsertAuthCredential("p", apiKey("k1"));
			expect(rows.length).toBe(1);
		},
		async (s: SqliteAuthCredentialStore) => {
			await s.saveApiKey("p", "k1");
			expect(s.getApiKey("p")).toBe("k1");
		},
		async (s: SqliteAuthCredentialStore) => {
			s.setCache("k", "v", futureSec());
			expect(s.getCache("k")).toBe("v");
		},
		async (s: SqliteAuthCredentialStore) => {
			s.upsertCredentialBlock({
				credentialId: 1,
				providerKey: "p:api_key",
				blockScope: "shared",
				blockedUntilMs: futureMs(),
			});
			expect(s.getCredentialBlock(1, "p:api_key", "shared")).toBeDefined();
		},
		async (s: SqliteAuthCredentialStore) => {
			expect(s.tryAcquireCredentialRefreshLease(1, "owner-1", futureMs())).toBe(true);
			expect(s.getCredentialRefreshLeaseHolder(1)?.owner).toBe("owner-1");
		},
	];
	for (let i = 0; i < cases.length; i++) {
		const dbPath = path.join(dir, `materialize-${i}.db`);
		const store = await SqliteAuthCredentialStore.open(dbPath);
		try {
			expect(fs.existsSync(dbPath)).toBe(false);
			await cases[i]!(store);
			expect(fs.existsSync(dbPath)).toBe(true);
		} finally {
			store.close();
		}
	}
});
