import { Database } from "bun:sqlite";
import { afterEach, expect, spyOn, test, vi } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { AuthStorage } from "@lina-agent-runtime/ai/auth-storage";
import * as credentialCipher from "../src/auth/credential-cipher";
import { CredentialCipher } from "../src/auth/credential-cipher";
import { resolveCredentialIdentityKey, SqliteAuthCredentialStore } from "../src/auth/sqlite-credential-store";
import type { OAuthCredential } from "../src/auth/types";

const tempDirs: string[] = [];

afterEach(() => {
	vi.restoreAllMocks();
	while (tempDirs.length > 0) {
		fs.rmSync(tempDirs.pop()!, { recursive: true, force: true });
	}
});

function makeTempDir(): string {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "auth-store-errors-"));
	tempDirs.push(dir);
	return dir;
}

function makeJwt(payload: Record<string, unknown>): string {
	const enc = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
	return `${enc({ alg: "none" })}.${enc(payload)}.sig`;
}

test("item 1: closed store throws RangeError on reads, blocks, leases, and writes", async () => {
	const dir = makeTempDir();
	const store = await SqliteAuthCredentialStore.open(path.join(dir, "a.db"));
	const [row] = await store.upsertAuthCredential("p", { type: "api_key", key: "k1" });
	const id = row!.id;
	store.upsertCredentialBlock({
		credentialId: id,
		providerKey: "p:api_key",
		blockScope: "",
		blockedUntilMs: Date.now() + 3_600_000,
	});
	store.close();

	expect(() => store.listAuthCredentials("p")).toThrow(RangeError);
	expect(() => store.getCredentialBlock(id, "p:api_key", "")).toThrow(RangeError);
	expect(() => store.getCredentialBlockScopes(id, "p:api_key")).toThrow(RangeError);
	expect(() => store.listCredentialBlocks([id])).toThrow(RangeError);
	expect(() => store.getCredentialRefreshLeaseExpiresAt(id)).toThrow(RangeError);
	expect(() => store.getCredentialRefreshLeaseHolder(id)).toThrow(RangeError);
	expect(store.updateAuthCredential(id, { type: "api_key", key: "k2" })).toBeUndefined();
	expect(() =>
		store.tryUpdateAuthCredentialIfMatches(id, JSON.stringify({ key: "k1" }), { type: "api_key", key: "k2" }),
	).toThrow(RangeError);
	expect(await store.deleteAuthCredential(id, "test")).toBe(false);
	expect(await store.deleteAuthCredentials("p", "test")).toBeUndefined();
});

test("item 2: cache methods never throw when a damaged file appears after deferred open", async () => {
	const dir = makeTempDir();
	const dbPath = path.join(dir, "b.db");
	const store = await SqliteAuthCredentialStore.open(dbPath);
	expect(fs.existsSync(dbPath)).toBe(false);
	await Bun.write(dbPath, "this is no database, it is damaged ".repeat(200));

	expect(store.getCache("x")).toBeNull();
	expect(() => store.setCache("x", "1", 9_999_999_999)).not.toThrow();
	expect(() => store.deleteCachePrefix("x")).not.toThrow();
	expect(() => store.cleanExpiredCache()).not.toThrow();
	store.close();
});

test("item 3: #unseal throws and rolls back transaction when an UPDATE fails", async () => {
	const dir = makeTempDir();
	const db = new Database(path.join(dir, "c.db"));
	const cipher = new CredentialCipher(new Uint8Array(32).fill(7));
	const store = new SqliteAuthCredentialStore(db, { cipher, encrypt: true });
	await store.upsertAuthCredential("p", { type: "api_key", key: "k1" });
	await store.upsertAuthCredential("p", { type: "api_key", key: "k2" });
	db.run(
		"CREATE TRIGGER no_write BEFORE UPDATE ON auth_credentials WHEN OLD.id = 2 BEGIN SELECT RAISE(ABORT, 'disk refused'); END",
	);
	await expect(store.unlock({ encrypt: false })).rejects.toThrow("disk refused");
	const sealedCount = (
		db.query("SELECT count(*) AS n FROM auth_credentials WHERE salt IS NOT NULL").get() as {
			n: number;
		}
	).n;
	expect(sealedCount).toBe(2);
	store.close();
});

test("item 4: sync read before unlock() with encrypt: true never writes plaintext", async () => {
	const dir = makeTempDir();
	const cipher = new CredentialCipher(new Uint8Array(32).fill(11));

	// Case A: no unlocked cipher available yet -> fail closed on sync writes.
	const dbPathA = path.join(dir, "enc-locked.db");
	const deferredA = await SqliteAuthCredentialStore.open(dbPathA, { encrypt: true });
	{
		const seedDb = new Database(dbPathA);
		const seed = new SqliteAuthCredentialStore(seedDb, { cipher, encrypt: true });
		await seed.upsertAuthCredential("p", { type: "api_key", key: "secret-1" });
		seed.close();
	}
	// Trigger #materializeSync() before unlock() with no unlocked cipher: sealed row is unreadable, never silently writable in plaintext.
	expect(deferredA.listAuthCredentials("p")).toEqual([]);
	const expected = JSON.stringify({ key: "secret-1" });
	expect(() => deferredA.updateAuthCredential(1, { type: "api_key", key: "secret-2" })).toThrow("encrypt: true");
	expect(() => deferredA.tryUpdateAuthCredentialIfMatches(1, expected, { type: "api_key", key: "secret-2" })).toThrow(
		"encrypt: true",
	);
	deferredA.close();
	{
		const checkDb = new Database(dbPathA, { readonly: true });
		const row = checkDb.query("SELECT data, salt FROM auth_credentials WHERE id = 1").get() as {
			data: string;
			salt: string | null;
		};
		expect(row.salt).not.toBeNull();
		expect(cipher.open({ data: row.data, salt: row.salt! })).toBe(expected);
		checkDb.close();
	}

	// Case B: real cipher already unlocked in-process -> sync read adopts cipher and writes stay sealed.
	const dbPathB = path.join(dir, "enc-unlocked.db");
	const deferredB = await SqliteAuthCredentialStore.open(dbPathB, { encrypt: true });
	{
		const seedDb = new Database(dbPathB);
		const seed = new SqliteAuthCredentialStore(seedDb, { cipher, encrypt: true });
		await seed.upsertAuthCredential("p", { type: "api_key", key: "secret-1" });
		seed.close();
	}
	spyOn(credentialCipher, "unlockedCredentialCipher").mockReturnValue(cipher);
	expect(deferredB.listAuthCredentials("p")[0]?.credential).toEqual({ type: "api_key", key: "secret-1" });
	expect(deferredB.tryUpdateAuthCredentialIfMatches(1, expected, { type: "api_key", key: "secret-2" })).toBe(true);
	deferredB.updateAuthCredential(1, { type: "api_key", key: "secret-3" });
	deferredB.close();
	{
		const checkDb = new Database(dbPathB, { readonly: true });
		const row = checkDb.query("SELECT data, salt FROM auth_credentials WHERE id = 1").get() as {
			data: string;
			salt: string | null;
		};
		expect(row.salt).not.toBeNull();
		expect(cipher.open({ data: row.data, salt: row.salt! })).toBe(JSON.stringify({ key: "secret-3" }));
		checkDb.close();
	}
});

test("item 4: deferred open recovers a corrupt file just like eager open()", async () => {
	const dir = makeTempDir();
	const dbPath = path.join(dir, "corrupt-deferred.db");
	const store = await SqliteAuthCredentialStore.open(dbPath);
	await Bun.write(dbPath, "corrupt database payload ".repeat(200));
	expect(store.listAuthCredentials("p")).toEqual([]);
	const files = fs.readdirSync(dir);
	expect(files.some(name => name.includes("corrupt"))).toBe(true);
	store.close();
});

test("item 6: extractOAuthCredentialIdentifiers keeps profile email when payload.email is blank", () => {
	const cred: OAuthCredential = {
		type: "oauth",
		access: makeJwt({
			email: "   ",
			"https://api.openai.com/profile": { email: "profile@example.invalid" },
		}),
		refresh: "r1",
		expires: Date.now() + 60_000,
	};
	expect(resolveCredentialIdentityKey("mcp_oauth:test", cred)).toBe("email:profile@example.invalid");
});

test("resets.redeem matches original with no stored account (no_account vs unsupported_provider)", async () => {
	const dir = makeTempDir();
	const storage = await AuthStorage.create(path.join(dir, "resets.db"));
	try {
		for (const [provider, code] of [
			["openai-codex", "no_account"],
			["anthropic", "no_account"],
			["custom-provider", "unsupported_provider"],
		] as const) {
			const res = await storage.resets.redeem({
				target: {
					provider,
					credentialId: 1,
					creditId: "c1",
					accountId: "a1",
					email: "u@example.invalid",
					orgId: "o1",
				},
			});
			expect(res).toEqual({
				provider,
				accountId: "a1",
				email: "u@example.invalid",
				orgId: "o1",
				ok: false,
				code,
			});
		}
	} finally {
		storage.close();
	}
});
