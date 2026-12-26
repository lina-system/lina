import { Database } from "bun:sqlite";
import { afterEach, expect, spyOn, test, vi } from "bun:test";
import * as fsSync from "node:fs";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import * as cipherMod from "@lina-agent-runtime/ai/auth/credential-cipher";
import { AuthStorage, SqliteAuthCredentialStore } from "@lina-agent-runtime/ai/auth-storage";
import { openSqliteDatabase, tryAcquireFileLock } from "@lina-agent-runtime/utils";
import { removeWithRetries } from "../../utils/src/temp";

const tempDirs: string[] = [];

afterEach(async () => {
	vi.restoreAllMocks();
	while (tempDirs.length > 0) {
		await removeWithRetries(tempDirs.pop()!);
	}
});

async function makeTempDir(): Promise<string> {
	const dir = await fs.mkdtemp(path.join(os.tmpdir(), "pi-ai-lazy-auth-"));
	tempDirs.push(dir);
	return dir;
}

test("AuthStorage.create defers SQLite creation until first write", async () => {
	const dir = await makeTempDir();
	const dbPath = path.join(dir, "nested", "agent.db");

	const storage = await AuthStorage.create(dbPath);
	storage.keys.setRuntime("lina-0", "runtime-secret");
	expect(await storage.keys.get("lina-0")).toBe("runtime-secret");
	await storage.credentials.reload();
	expect(storage.credentials.list()).toEqual([]);
	expect(storage.credentials.get("missing")).toBeUndefined();
	expect(storage.credentials.getOAuth("missing")).toBeUndefined();
	expect(storage.usage.history()).toEqual([]);
	expect(await storage.resets.list()).toEqual([]);
	expect(fsSync.existsSync(dbPath)).toBe(false);
	expect(fsSync.existsSync(path.dirname(dbPath))).toBe(false);

	// Empty replace on an absent DB must stay a no-op without creating a file.
	await storage.credentials.set("jina", []);
	expect(fsSync.existsSync(dbPath)).toBe(false);

	// Refused provider OAuth writes must fail without materializing the DB file.
	await expect(
		storage.credentials.set("anthropic", { type: "oauth", access: "a", refresh: "r", expires: Date.now() + 60_000 }),
	).rejects.toThrow("Provider sign-in tokens cannot be stored (anthropic)");
	expect(fsSync.existsSync(dbPath)).toBe(false);

	// First real write creates the DB and persists across reopen.
	await storage.credentials.set("jina", { type: "api_key", key: "stored-secret" });
	expect(fsSync.existsSync(dbPath)).toBe(true);
	storage.close();

	const reopened = await SqliteAuthCredentialStore.open(dbPath);
	try {
		expect(reopened.getApiKey("jina")).toBe("stored-secret");
	} finally {
		reopened.close();
	}
});

test("lazy SqliteAuthCredentialStore reads return empty and observe external creation", async () => {
	const dir = await makeTempDir();
	const dbPath = path.join(dir, "agent.db");

	const reader = await SqliteAuthCredentialStore.open(dbPath);
	const writer = await SqliteAuthCredentialStore.open(dbPath);
	try {
		expect(reader.getApiKey("jina")).toBeNull();
		expect(reader.getOAuth("mcp_oauth:srv")).toBeNull();
		expect(reader.listProviders()).toEqual([]);
		expect(reader.pollExternalChanges()).toBe(false);
		expect(fsSync.existsSync(dbPath)).toBe(false);

		await writer.saveApiKey("jina", "external-secret");
		expect(reader.pollExternalChanges()).toBe(true);
		expect(reader.getApiKey("jina")).toBe("external-secret");
	} finally {
		reader.close();
		writer.close();
	}
});

test("a synchronous read retries when the database appears while another process recovers it", async () => {
	const dbPath = path.join(await makeTempDir(), "agent.db");
	const reader = await SqliteAuthCredentialStore.open(dbPath);
	const writer = await SqliteAuthCredentialStore.open(dbPath);
	try {
		await writer.saveApiKey("jina", "external-secret");
		const pause = spyOn(Bun, "sleepSync").mockImplementation(() => {});
		spyOn(Database.prototype, "run").mockImplementationOnce(() => {
			throw Object.assign(new Error("database is locked"), { code: "SQLITE_BUSY_RECOVERY" });
		});
		expect(reader.getApiKey("jina")).toBe("external-secret");
		expect(pause).toHaveBeenCalledTimes(1);
	} finally {
		reader.close();
		writer.close();
	}
});

test("a store opened by its first write stops opening when its signal is aborted", async () => {
	const dbPath = path.join(await makeTempDir(), "agent.db");
	const stop = new AbortController();
	const store = await SqliteAuthCredentialStore.open(dbPath, { signal: stop.signal });
	try {
		stop.abort();
		await expect(store.saveApiKey("jina", "secret")).rejects.toMatchObject({ name: "AbortError" });
		expect(fsSync.existsSync(dbPath)).toBe(false);
	} finally {
		store.close();
	}
});

test("a synchronous read does not set up a database that another opener is still creating", async () => {
	const dbPath = path.join(await makeTempDir(), "agent.db");
	const reader = await SqliteAuthCredentialStore.open(dbPath);
	const started = Promise.withResolvers<void>();
	const finish = Promise.withResolvers<void>();
	const creating = openSqliteDatabase(dbPath, async db => {
		db.run("PRAGMA user_version = 0");
		started.resolve();
		await finish.promise;
		return db.query("SELECT name FROM sqlite_master").all();
	});
	try {
		await started.promise;
		expect(reader.listProviders()).toEqual([]);
		expect(reader.pollExternalChanges()).toBe(false);
		reader.setCache("key", "value", 4_000_000_000);
		finish.resolve();
		expect(await creating).toEqual([]);
		expect(reader.pollExternalChanges()).toBe(true);
	} finally {
		finish.resolve();
		reader.close();
	}
});

test("a removal waits for an opener that is still at work and then takes effect", async () => {
	const dbPath = path.join(await makeTempDir(), "agent.db");
	const removers = [
		await SqliteAuthCredentialStore.open(dbPath),
		await SqliteAuthCredentialStore.open(dbPath),
	] as const;
	const writer = await SqliteAuthCredentialStore.open(dbPath);
	try {
		await writer.replaceAuthCredentials("one", [{ type: "api_key", key: "synthetic-one" }]);
		await writer.replaceAuthCredentials("two", [{ type: "api_key", key: "synthetic-two" }]);
		const opener = tryAcquireFileLock(`${dbPath}.init`);
		expect(opener).toBeDefined();
		const removals = [removers[0].deleteProvider("one"), removers[1].replaceAuthCredentials("two", [])];
		opener?.release();
		await Promise.all(removals);
		expect(writer.listProviders()).toEqual([]);
	} finally {
		for (const store of [...removers, writer]) store.close();
	}
});

test("unlock without a choice keeps the encryption the unopened store asked for", async () => {
	const dbPath = path.join(await makeTempDir(), "agent.db");
	const store = await SqliteAuthCredentialStore.open(dbPath, { encrypt: true });
	try {
		const load = spyOn(cipherMod, "loadCredentialCipher").mockResolvedValue(undefined);
		await store.unlock({ encrypt: undefined });
		expect(load).toHaveBeenCalledWith({ create: true });
	} finally {
		store.close();
	}
});

test("unlock of an unopened store keeps the signal it was opened with", async () => {
	const dbPath = path.join(await makeTempDir(), "agent.db");
	const stop = new AbortController();
	const store = await SqliteAuthCredentialStore.open(dbPath, { signal: stop.signal });
	try {
		stop.abort();
		await expect(store.unlock()).rejects.toMatchObject({ name: "AbortError" });
		expect(fsSync.existsSync(dbPath)).toBe(false);
	} finally {
		store.close();
	}
});

test("write after close on unopened deferred store throws RangeError", async () => {
	const dir = await makeTempDir();
	const dbPath = path.join(dir, "closed.db");

	const store = await SqliteAuthCredentialStore.open(dbPath);
	store.close();

	await expect(store.upsertAuthCredential("jina", { type: "api_key", key: "k" })).rejects.toThrow(
		new RangeError("Cannot use a closed database"),
	);
	await expect(store.replaceAuthCredentials("jina", [])).rejects.toThrow(
		new RangeError("Cannot use a closed database"),
	);
	expect(() => store.setCache("k", "v", Math.floor(Date.now() / 1000) + 60)).not.toThrow();
	expect(fsSync.existsSync(dbPath)).toBe(false);
});

test("deferred store recovers corrupt external DB and unlocks sealed external rows on reload", async () => {
	const dir = await makeTempDir();
	const corruptPath = path.join(dir, "corrupt.db");
	const corruptAuth = await AuthStorage.create(corruptPath);
	try {
		await fs.writeFile(corruptPath, "not a sqlite database");
		expect(await corruptAuth.credentials.poll()).toBe(true);
		expect(corruptAuth.credentials.list()).toEqual([]);
		await corruptAuth.credentials.set("jina", { type: "api_key", key: "after-recovery" });
		expect(corruptAuth.credentials.get("jina")).toEqual({ type: "api_key", key: "after-recovery" });
	} finally {
		corruptAuth.close();
	}

	const sealedPath = path.join(dir, "sealed.db");
	const cipher = new cipherMod.CredentialCipher(new Uint8Array(32).fill(9));
	spyOn(cipherMod, "loadCredentialCipher").mockResolvedValue(cipher);
	spyOn(cipherMod, "unlockedCredentialCipher").mockReturnValue(undefined);
	const sealedAuth = await AuthStorage.create(sealedPath, { sourceLabel: "sealed-test" });
	const writer = await SqliteAuthCredentialStore.open(sealedPath);
	try {
		await writer.unlock({ encrypt: true });
		await writer.saveApiKey("jina", "sealed-secret");
		expect(await sealedAuth.credentials.poll()).toBe(true);
		expect(sealedAuth.credentials.get("jina")).toEqual({ type: "api_key", key: "sealed-secret" });
	} finally {
		sealedAuth.close();
		writer.close();
	}
});
