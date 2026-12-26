import { afterEach, expect, spyOn, test, vi } from "bun:test";
import { AuthStorage } from "@lina-agent-runtime/ai/auth-storage";
import { logger } from "@lina-agent-runtime/utils";
import { BlockStoreHealth, CredentialBlocks } from "../src/auth/blocks";
import { CredentialPool } from "../src/auth/pool";
import { OAuthRefresher } from "../src/auth/refresh";
import type { AuthCredentialStore } from "../src/auth/store";
import type { AuthCredential, StoredAuthCredential, StoredCredentialBlock } from "../src/auth/types";
import { AccountPolicies } from "../src/auth/select";
import type { UsageReport } from "../src/usage";

afterEach(() => {
	vi.restoreAllMocks();
});

const sqliteErr = (code: "SQLITE_BUSY" | "SQLITE_CORRUPT" | "EIO", message: string): Error & { code?: string } => {
	const err: Error & { code?: string } = new Error(message);
	if (code !== "EIO") err.code = code;
	return err;
};

type FaultKind = "none" | "busy" | "corrupt" | "eio";

function makeMemoryBlockStore(opts: { bulk: boolean }) {
	const rows = new Map<string, number>();
	let fault: FaultKind = "none";
	const keyOf = (id: number, providerKey: string, scope: string) => `${id}|${providerKey}|${scope}`;
	const maybeThrow = () => {
		if (fault === "busy") throw sqliteErr("SQLITE_BUSY", "database is locked");
		if (fault === "corrupt") throw sqliteErr("SQLITE_CORRUPT", "database disk image is malformed");
		if (fault === "eio") throw sqliteErr("EIO", "EIO: disk failure");
	};
	const creds = new Map<number, StoredAuthCredential>();
	const store: AuthCredentialStore = {
		close() {},
		listAuthCredentials(provider?: string) {
			return [...creds.values()].filter(r => provider === undefined || r.provider === provider);
		},
		updateAuthCredential(id, credential) {
			const prev = creds.get(id);
			if (prev) creds.set(id, { ...prev, credential });
		},
		async deleteAuthCredential(id) {
			return creds.delete(id);
		},
		tryDisableAuthCredentialIfMatches(id) {
			return creds.delete(id);
		},
		async replaceAuthCredentials(provider, next) {
			for (const [id, row] of creds) if (row.provider === provider) creds.delete(id);
			const out: StoredAuthCredential[] = [];
			let nextId = Math.max(0, ...creds.keys()) + 1;
			for (const credential of next) {
				const row = { id: nextId++, provider, credential, disabledCause: null };
				creds.set(row.id, row);
				out.push(row);
			}
			return out;
		},
		async upsertAuthCredential(provider, credential) {
			const id = Math.max(0, ...creds.keys()) + 1;
			creds.set(id, { id, provider, credential, disabledCause: null });
			return store.listAuthCredentials(provider);
		},
		async deleteAuthCredentials(provider) {
			for (const [id, row] of creds) if (row.provider === provider) creds.delete(id);
		},
		getCache() {
			return null;
		},
		setCache() {},
		cleanExpiredCache() {},
		getCredentialBlock(id, providerKey, scope) {
			maybeThrow();
			return rows.get(keyOf(id, providerKey, scope));
		},
		upsertCredentialBlock(block: StoredCredentialBlock) {
			maybeThrow();
			const k = keyOf(block.credentialId, block.providerKey, block.blockScope);
			rows.set(k, Math.max(rows.get(k) ?? 0, block.blockedUntilMs));
		},
		deleteCredentialBlock(id, providerKey, scope) {
			maybeThrow();
			rows.delete(keyOf(id, providerKey, scope));
		},
		deleteCredentialBlocks(id) {
			maybeThrow();
			for (const k of rows.keys()) if (k.startsWith(`${id}|`)) rows.delete(k);
		},
		cleanExpiredCredentialBlocks() {},
		listCredentialBlocks(ids) {
			maybeThrow();
			const idSet = new Set(ids);
			const out: StoredCredentialBlock[] = [];
			for (const [k, blockedUntilMs] of rows) {
				const [idStr, providerKey, blockScope] = k.split("|");
				const credentialId = Number(idStr);
				if (idSet.has(credentialId)) {
					out.push({ credentialId, providerKey: providerKey!, blockScope: blockScope!, blockedUntilMs });
				}
			}
			return out;
		},
		...(opts.bulk
			? {
					getCredentialBlockScopes(id: number, providerKey: string) {
						maybeThrow();
						const out = new Map<string, number>();
						for (const [k, v] of rows) {
							const [i, q, s] = k.split("|");
							if (Number(i) === id && q === providerKey) out.set(s!, v);
						}
						return out;
					},
				}
			: {}),
	};
	return {
		store,
		rows,
		creds,
		setFault(next: FaultKind) {
			fault = next;
		},
		deleteRow(id: number, providerKey: string, scope: string) {
			rows.delete(keyOf(id, providerKey, scope));
		},
	};
}

function makeBlocks(store: AuthCredentialStore, creds: readonly StoredAuthCredential[]) {
	const health = new BlockStoreHealth("test.db");
	const pool = new CredentialPool(store, {
		policies: new AccountPolicies([], undefined),
		blockHealth: health,
		onReset() {},
	});
	pool.replace(
		"p",
		creds.map(c => ({ id: c.id, credential: c.credential })),
	);
	const blocks = new CredentialBlocks({
		store,
		pool,
		health,
		usageCache: { invalidate() {}, invalidateProviderKey() {} } as never,
		strategies: () => undefined,
	});
	return { blocks, health, pool };
}

test("store without getCredentialBlockScopes preserves 60m block on SQLITE_BUSY and SQLITE_CORRUPT", () => {
	for (const kind of ["busy", "corrupt"] as const) {
		const env = makeMemoryBlockStore({ bulk: false });
		const row: StoredAuthCredential = {
			id: 7,
			provider: "p",
			credential: { type: "oauth", access: "a", refresh: "r", expires: Date.now() + 3_600_000 },
			disabledCause: null,
		};
		const { blocks } = makeBlocks(env.store, [row]);
		const t = Date.now();
		const sixty = t + 3_600_000;
		const one = t + 60_000;

		blocks.mark("p", "p:oauth", 0, sixty);
		env.setFault(kind);
		expect(blocks.blockedUntil("p", "p:oauth", 0)).toBe(sixty);
		expect(blocks.isBlocked("p", "p:oauth", 0)).toBe(true);
		blocks.mark("p", "p:oauth", 0, one);
		expect(blocks.blockedUntil("p", "p:oauth", 0)).toBe(sixty);
		env.setFault("none");
		expect(blocks.blockedUntil("p", "p:oauth", 0)).toBe(sixty);
	}
});

test("SQLite-like store with getCredentialBlockScopes refuses to shorten 60m block on SQLITE_BUSY during mark()", () => {
	const env = makeMemoryBlockStore({ bulk: true });
	const row: StoredAuthCredential = {
		id: 7,
		provider: "p",
		credential: { type: "oauth", access: "a", refresh: "r", expires: Date.now() + 3_600_000 },
		disabledCause: null,
	};
	const { blocks } = makeBlocks(env.store, [row]);
	const t = Date.now();
	const sixty = t + 3_600_000;
	const one = t + 60_000;

	blocks.mark("p", "p:oauth", 0, sixty);
	env.setFault("busy");
	expect(blocks.blockedUntil("p", "p:oauth", 0)).toBe(sixty);
	blocks.mark("p", "p:oauth", 0, one);
	expect(blocks.blockedUntil("p", "p:oauth", 0)).toBe(sixty);
	env.setFault("none");
	expect(blocks.blockedUntil("p", "p:oauth", 0)).toBe(sixty);

	// Real external deletion (read succeeds with no row) still supersedes a mirrored local entry.
	const envDel = makeMemoryBlockStore({ bulk: true });
	const delBlocks = makeBlocks(envDel.store, [row]).blocks;
	delBlocks.mark("p", "p:oauth", 0, sixty);
	envDel.deleteRow(7, "p:oauth", "");
	delBlocks.mark("p", "p:oauth", 0, one);
	expect(delBlocks.blockedUntil("p", "p:oauth", 0)).toBe(one);
});

test("blocks.list() throws on non-corruption errors and returns [] after latching corruption", () => {
	const env = makeMemoryBlockStore({ bulk: true });
	const { blocks, health } = makeBlocks(env.store, []);

	env.setFault("busy");
	expect(() => blocks.list([1])).toThrow("database is locked");
	expect(health.damaged).toBe(false);

	env.setFault("eio");
	expect(() => blocks.list([1])).toThrow("EIO: disk failure");
	expect(health.damaged).toBe(false);

	env.setFault("corrupt");
	expect(blocks.list([1])).toEqual([]);
	expect(health.damaged).toBe(true);
});

test("BlockStoreHealth corruption warning includes repair hint (sqlite3 .recover, delete, in-memory backoff)", () => {
	const errorSpy = spyOn(logger, "error").mockImplementation(() => {});
	const health = new BlockStoreHealth("agent.db");

	expect(health.handle(sqliteErr("SQLITE_CORRUPT", "database disk image is malformed"))).toBe(true);
	expect(errorSpy).toHaveBeenCalledTimes(1);
	const message = String(errorSpy.mock.calls[0]?.[0] ?? "");
	expect(message).toContain("In-memory backoff still applies");
	expect(message).toContain("sqlite3 <path> '.recover'");
	expect(message).toContain("delete it to recreate on next login");
});

test("OAuthRefresher.refreshStored surfaces lease renewal error when tryUpdateAuthCredentialIfMatches is absent", async () => {
	const env = makeMemoryBlockStore({ bulk: true });
	const now = Date.now();
	const cred: AuthCredential = {
		type: "oauth",
		access: "old-access",
		refresh: "old-refresh",
		expires: now - 1000,
	};
	env.creds.set(1, { id: 1, provider: "mcp_oauth:test", credential: cred, disabledCause: null });
	let acquired = false;
	const leasedStore: AuthCredentialStore = {
		...env.store,
		tryAcquireCredentialRefreshLease: () => (acquired ? false : (acquired = true)),
		getCredentialRefreshLeaseExpiresAt: () => undefined,
		releaseCredentialRefreshLease: () => {},
		renewCredentialRefreshLease: () => false,
	};
	const { blocks, pool } = makeBlocks(leasedStore, [
		{ id: 1, provider: "mcp_oauth:test", credential: cred, disabledCause: null },
	]);
	const refresher = new OAuthRefresher({ store: leasedStore, pool, blocks });
	await expect(
		refresher.refreshStored("mcp_oauth:test", {
			credentialFromRow: r => r as typeof cred,
			refreshSkewMs: 0,
			refreshTimeoutMs: 10_000,
			refresh: async () => {
				// Return immediately after the renewal task triggers ownership loss.
				await Bun.sleep(5_200);
				return { access: "new-access", refresh: "new-refresh", expires: Date.now() + 3_600_000 };
			},
		}),
	).rejects.toThrow("OAuth refresh ownership was lost");
}, 10_000);

test("rotate() account-policy branch does not forward request baseUrl to blocked-sibling usage probe", async () => {
	const env = makeMemoryBlockStore({ bulk: true });
	const now = Date.now();
	const creds: AuthCredential[] = [
		{ type: "oauth", access: "tok-1", refresh: "ref-1", expires: now + 3_600_000, accountId: "a1" },
		{ type: "oauth", access: "tok-2", refresh: "ref-2", expires: now + 3_600_000, accountId: "a2" },
	];
	const seenBaseUrls: Array<string | undefined> = [];
	const store: AuthCredentialStore = {
		...env.store,
		getCredentialBlockReconcileAfter: () => 0,
	};
	const storage = new AuthStorage(store, {
		rankingStrategyResolver: p =>
			p === "anthropic"
				? {
						windowDefaults: { primaryMs: 1000, secondaryMs: 1000 },
						findWindowLimits: () => ({}),
						healsGlobalBlocks: true,
						healableBlockScopes: (r: UsageReport) => [{ blockScope: "", limits: r.limits }],
					}
				: undefined,
		usageProviderResolver: p =>
			p === "anthropic"
				? {
						id: "anthropic",
						fetchUsage: async params => {
							seenBaseUrls.push(params.baseUrl);
							return { provider: "anthropic", fetchedAt: Date.now(), limits: [] };
						},
					}
				: undefined,
	});
	try {
		await storage.credentials.set("anthropic", creds);
		const rows = env.store.listAuthCredentials("anthropic");
		storage.blocks.upsert({
			credentialId: rows[1]!.id,
			providerKey: "anthropic:oauth",
			blockScope: "",
			blockedUntilMs: now + 600_000,
		});
		const policyErr = Object.assign(new Error("permission_error: account denied"), { status: 403 });
		await storage.limits.rotate("anthropic", "s1", {
			credentialId: rows[0]!.id,
			error: policyErr,
			baseUrl: "https://custom-proxy.example",
			waitForSibling: false,
		});
		expect(seenBaseUrls.length).toBeGreaterThan(0);
		expect(seenBaseUrls.every(u => u === undefined)).toBe(true);
	} finally {
		storage.close();
	}
});

test("rotate() hard auth failure reloads pool and resyncs provider from listAuthCredentials(provider)", async () => {
	const env = makeMemoryBlockStore({ bulk: true });
	let fullListCalls = 0;
	let providerListCalls = 0;
	const store: AuthCredentialStore = {
		...env.store,
		listAuthCredentials(provider?: string) {
			if (provider === undefined) fullListCalls += 1;
			else if (provider === "openai") providerListCalls += 1;
			return env.store.listAuthCredentials(provider);
		},
	};
	const storage = new AuthStorage(store);
	try {
		await storage.credentials.set("openai", [
			{ type: "api_key", key: "sk-1" },
			{ type: "api_key", key: "sk-2" },
		]);
		const rows = env.store.listAuthCredentials("openai");
		// Simulate external replacement before hard auth rotation triggers reload() + #resync(provider).
		env.creds.set(rows[0]!.id, {
			id: rows[0]!.id,
			provider: "openai",
			credential: { type: "api_key", key: "sk-replaced" },
			disabledCause: null,
		});
		const callsBeforeFull = fullListCalls;
		const callsBeforeProvider = providerListCalls;
		const res = await storage.limits.rotate("openai", "s1", {
			credentialId: rows[0]!.id,
			error: Object.assign(new Error("401 Unauthorized"), { status: 401 }),
			waitForSibling: false,
		});
		expect(res.switched).toBe(true);
		expect(fullListCalls).toBeGreaterThan(callsBeforeFull);
		expect(providerListCalls).toBeGreaterThan(callsBeforeProvider);
		expect(storage.credentials.list("openai")[0]?.credential).toEqual({ type: "api_key", key: "sk-replaced" });
	} finally {
		storage.close();
	}
});

test("selectApiKey without a ranking strategy skips a key with a model-scoped block", async () => {
	const env = makeMemoryBlockStore({ bulk: true });
	const storage = new AuthStorage(env.store);
	try {
		await storage.credentials.set("custom-no-strategy", [
			{ type: "api_key", key: "sk-1" },
			{ type: "api_key", key: "sk-2" },
		]);
		const rows = env.store.listAuthCredentials("custom-no-strategy");
		storage.blocks.upsert({
			credentialId: rows[0]!.id,
			providerKey: "custom-no-strategy:api_key",
			blockScope: "model-policy:m-1",
			blockedUntilMs: Date.now() + 3_600_000,
		});
		storage.blocks.upsert({
			credentialId: rows[1]!.id,
			providerKey: "custom-no-strategy:api_key",
			blockScope: "model-limit:m-2",
			blockedUntilMs: Date.now() + 3_600_000,
		});
		expect((await storage.keys.getWithCredential("custom-no-strategy", "s-a", { modelId: "m-1" }))?.apiKey).toBe(
			"sk-2",
		);
		expect((await storage.keys.getWithCredential("custom-no-strategy", "s-b", { modelId: "m-2" }))?.apiKey).toBe(
			"sk-1",
		);
	} finally {
		storage.close();
	}
});

test("OAuth refresh failure logs verbatim preflight debug and tryOAuth warn messages", async () => {
	const debugSpy = spyOn(logger, "debug").mockImplementation(() => {});
	const warnSpy = spyOn(logger, "warn").mockImplementation(() => {});
	const env = makeMemoryBlockStore({ bulk: true });
	const now = Date.now();
	const storage = new AuthStorage(env.store, {
		refreshOAuthCredential: async () => {
			throw new Error("503 temporary outage");
		},
	});
	try {
		await storage.credentials.set("anthropic", [
			{ type: "oauth", access: "expired", refresh: "ref-1", expires: now - 1000, accountId: "a1" },
		]);
		await storage.keys.get("anthropic", "s-log");
		expect(
			debugSpy.mock.calls.some(
				call =>
					call[0] === "OAuth preflight refresh failed" &&
					(call[1] as { isDefinitiveFailure?: boolean })?.isDefinitiveFailure === false,
			),
		).toBe(true);

		const rows = env.store.listAuthCredentials("anthropic");
		const res = await storage.oauth.accessAll("anthropic");
		expect(res[0]?.ok).toBe(false);
		expect(rows.length).toBe(1);
		expect(
			warnSpy.mock.calls.some(
				call =>
					call[0] === "OAuth token refresh failed" &&
					(call[1] as { isDefinitiveFailure?: boolean })?.isDefinitiveFailure === false,
			),
		).toBe(true);
	} finally {
		storage.close();
	}
});
