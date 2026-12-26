import { afterEach, expect, spyOn, test, vi } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { logger, postmortem } from "@lina-agent-runtime/utils";
import { BlockStoreHealth, CredentialBlocks } from "../src/auth/blocks";
import { CredentialPool, type StoredCredential } from "../src/auth/pool";
import { OAuthRefresher } from "../src/auth/refresh";
import { AccountPolicies } from "../src/auth/select";
import { serializeCredential, SqliteAuthCredentialStore } from "../src/auth/sqlite-credential-store";
import type { AuthCredentialStore } from "../src/auth/store";
import type { AuthCredential, OAuthCredential } from "../src/auth/types";
import { UsageCache, UsageService } from "../src/auth/usage";
import * as AIError from "../src/error";
import type { UsageLogger, UsageReport } from "../src/usage";

const tempDirs: string[] = [];

afterEach(() => {
	vi.restoreAllMocks();
	while (tempDirs.length > 0) {
		fs.rmSync(tempDirs.pop()!, { recursive: true, force: true });
	}
});

const PROVIDER = "mcp_oauth:takeover-test";

async function createSqliteHarness(
	wrap: (store: SqliteAuthCredentialStore) => AuthCredentialStore = store => store,
	provider = PROVIDER,
) {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "auth-refresh-takeover-"));
	tempDirs.push(dir);
	const real = await SqliteAuthCredentialStore.open(path.join(dir, "auth.db"));
	const now = Date.now();
	const spent: OAuthCredential = {
		type: "oauth",
		access: "a-old",
		refresh: "r-old",
		expires: now - 1_000,
		accountId: "acct",
		email: "x@example.invalid",
	};
	const [row] = await real.upsertAuthCredential(provider, spent);
	if (!row) throw new Error("failed to insert test credential");
	const store = wrap(real);
	const health = new BlockStoreHealth("auth.db");
	const events: string[] = [];
	const pool = new CredentialPool(store, {
		policies: new AccountPolicies([], undefined),
		blockHealth: health,
		onReset() {},
	});
	pool.onDisabled(event => {
		events.push(event.disabledCause);
	});
	pool.replace(provider, [{ id: row.id, credential: row.credential }]);
	const blocks = new CredentialBlocks({
		store,
		pool,
		health,
		usageCache: { invalidate() {}, invalidateProviderKey() {} } as never,
		strategies: () => undefined,
	});
	return { real, store, pool, blocks, row, spent, events, now };
}

test("item 1: takeover of stalled refresher on real SQLite hands back lease, keeps login alive, and waits for stalled save", async () => {
	const h = await createSqliteHarness();
	try {
		const nextCred: OAuthCredential = {
			...h.spent,
			access: "a-new",
			refresh: "r-new",
			expires: h.now + 3_600_000,
		};
		const expectedData = serializeCredential(PROVIDER, h.row.credential)!.data;
		// Peer A acquired the lease earlier and stalled past its TTL before saving.
		expect(h.real.tryAcquireCredentialRefreshLease(h.row.id, "peer-a", h.now - 1_000)).toBe(true);

		const bad = new AIError.OAuthError("invalid_grant: refresh token was already used", {
			kind: "token-refresh",
			provider: PROVIDER,
		});
		expect(AIError.isDefinitiveOAuthFailure(bad)).toBe(true);

		let calls = 0;
		const refresher = new OAuthRefresher({
			store: h.store,
			pool: h.pool,
			blocks: h.blocks,
			override: async () => {
				calls += 1;
				throw bad;
			},
			overrideMints: true,
		});

		await expect(refresher.refresh(PROVIDER, h.row.credential as OAuthCredential, h.row.id)).rejects.toThrow(
			"waits for a stalled refresher",
		);
		expect(calls).toBe(1);
		expect(h.real.listAuthCredentials(PROVIDER)).toHaveLength(1);
		expect(h.events).toHaveLength(0);
		expect(h.real.getCredentialRefreshLeaseHolder?.(h.row.id)?.owner).toBe("peer-a");

		// A second refresh attempt while r-old is remembered waits for peer A to save r-new instead of replaying r-old.
		const saveTimer = setTimeout(() => {
			const ttl = Date.now() + 15_000;
			const held =
				h.real.renewCredentialRefreshLease(h.row.id, "peer-a", ttl) ||
				h.real.tryAcquireCredentialRefreshLease(h.row.id, "peer-a", ttl);
			expect(held).toBe(true);
			expect(
				h.real.tryUpdateAuthCredentialIfMatches(h.row.id, expectedData, nextCred, {
					owner: "peer-a",
					nowMs: Date.now(),
				}),
			).toBe(true);
		}, 120);
		try {
			const adopted = await refresher.refresh(PROVIDER, h.row.credential as OAuthCredential, h.row.id);
			expect(adopted.access).toBe("a-new");
			expect(adopted.refresh).toBe("r-new");
			expect(calls).toBe(1);
		} finally {
			clearTimeout(saveTimer);
		}
	} finally {
		h.real.close();
	}
});

test("item 1: leaving a taken-over lease without saving hands the lease back to the stalled holder", async () => {
	const h = await createSqliteHarness();
	try {
		expect(h.real.tryAcquireCredentialRefreshLease(h.row.id, "peer-a", h.now - 1_000)).toBe(true);
		const refresher = new OAuthRefresher({
			store: h.store,
			pool: h.pool,
			blocks: h.blocks,
			override: async () => {
				throw new Error("503 temporary outage");
			},
			overrideMints: true,
		});
		await expect(refresher.refresh(PROVIDER, h.row.credential as OAuthCredential, h.row.id)).rejects.toThrow("503");
		expect(h.real.getCredentialRefreshLeaseHolder?.(h.row.id)?.owner).toBe("peer-a");
	} finally {
		h.real.close();
	}
});

test("item 1: definitive invalid_grant without a stalled prior holder still disables the login", async () => {
	const h = await createSqliteHarness();
	try {
		const bad = new AIError.OAuthError("invalid_grant: revoked", {
			kind: "token-refresh",
			provider: PROVIDER,
		});
		const refresher = new OAuthRefresher({
			store: h.store,
			pool: h.pool,
			blocks: h.blocks,
			override: async () => {
				throw bad;
			},
			overrideMints: true,
		});
		await expect(refresher.refresh(PROVIDER, h.row.credential as OAuthCredential, h.row.id)).rejects.toThrow(
			"no longer exists",
		);
		expect(h.real.listAuthCredentials(PROVIDER)).toHaveLength(0);
		expect(h.events).toHaveLength(1);
	} finally {
		h.real.close();
	}
});

test("item 2: save refused under our own live lease gives up in 1 try and logs verbatim", async () => {
	const warnSpy = spyOn(logger, "warn").mockImplementation(() => {});
	let saveTries = 0;
	const h = await createSqliteHarness(
		real =>
			new Proxy(real, {
				get(target, prop) {
					if (prop === "tryUpdateAuthCredentialIfMatches") {
						return () => {
							saveTries += 1;
							return false;
						};
					}
					const value = Reflect.get(target, prop, target);
					return typeof value === "function" ? value.bind(target) : value;
				},
			}),
	);
	try {
		const refresher = new OAuthRefresher({
			store: h.store,
			pool: h.pool,
			blocks: h.blocks,
			override: async () => ({ access: "a-new", refresh: "r-new", expires: h.now + 3_600_000 }),
			overrideMints: true,
		});
		const startedAt = Date.now();
		await expect(refresher.refresh(PROVIDER, h.row.credential as OAuthCredential, h.row.id)).rejects.toThrow(
			"did not produce a usable credential",
		);
		expect(saveTries).toBe(1);
		expect(Date.now() - startedAt).toBeLessThan(1_000);
		expect(
			warnSpy.mock.calls.some(call => call[0] === "OAuth exchanged token save refused under our own live lease"),
		).toBe(true);
		expect(
			warnSpy.mock.calls.some(
				call => call[0] === "OAuth refresh lost its compare-and-set; exchanged token not saved",
			),
		).toBe(true);
	} finally {
		h.real.close();
	}
});

test("item 3: save window expiry while store stays busy throws ConfigurationError 'store stayed busy'", async () => {
	const realNow = Date.now;
	let clock = realNow();
	let busyCalls = 0;
	spyOn(Date, "now").mockImplementation(() => clock);
	const h = await createSqliteHarness(
		real =>
			new Proxy(real, {
				get(target, prop) {
					if (prop === "tryUpdateAuthCredentialIfMatches") {
						return () => {
							busyCalls += 1;
							// Advance past the 60s save deadline after the first busy failure.
							clock += 61_000;
							const err = Object.assign(new Error("database is locked"), { code: "SQLITE_BUSY" });
							throw err;
						};
					}
					const value = Reflect.get(target, prop, target);
					return typeof value === "function" ? value.bind(target) : value;
				},
			}),
	);
	try {
		const refresher = new OAuthRefresher({
			store: h.store,
			pool: h.pool,
			blocks: h.blocks,
			override: async () => ({ access: "a-new", refresh: "r-new", expires: clock + 3_600_000 }),
			overrideMints: true,
		});
		let caught: unknown;
		try {
			await refresher.refresh(PROVIDER, h.row.credential as OAuthCredential, h.row.id);
		} catch (error) {
			caught = error;
		}
		expect(busyCalls).toBe(1);
		expect(caught).toBeInstanceOf(AIError.ConfigurationError);
		expect((caught as Error).message).toBe("OAuth exchanged token could not be saved: store stayed busy");
	} finally {
		h.real.close();
	}
});

test("item 4: shutdown drain armed right before exchange stops without calling provider refresh", async () => {
	const h = await createSqliteHarness();
	try {
		let registerCalls = 0;
		const origRegister = postmortem.register.bind(postmortem);
		spyOn(postmortem, "register").mockImplementation((id, callback, options) => {
			if (id === "oauth-refresh") {
				registerCalls += 1;
				// Simulate exit beginning by the time #armShutdownDrain runs inside #refreshStored before exchange.
				// JS evaluates the #refreshStored argument before #track registers the drain on entry.
				void callback(postmortem.Reason.EXIT);
				return () => {};
			}
			return origRegister(id, callback, options);
		});
		let exchangeCalls = 0;
		const refresher = new OAuthRefresher({
			store: h.store,
			pool: h.pool,
			blocks: h.blocks,
		});
		await expect(
			refresher.refreshStored(PROVIDER, {
				credentialId: h.row.id,
				credentialFromRow: row => (row.type === "oauth" ? row : undefined),
				refresh: async () => {
					exchangeCalls += 1;
					return { access: "a-new", refresh: "r-new", expires: h.now + 3_600_000 };
				},
			}),
		).rejects.toThrow("OAuth refresh stopped before token exchange");
		expect(registerCalls).toBe(1);
		expect(exchangeCalls).toBe(0);
	} finally {
		h.real.close();
	}
});

test("item 6: pool.reload() is atomic when validateFor throws for a later provider", async () => {
	const rows: Array<{ id: number; provider: string; credential: AuthCredential; disabledCause: null }> = [
		{ id: 1, provider: "p1", credential: { type: "api_key", key: "old-1" }, disabledCause: null },
	];
	const store: AuthCredentialStore = {
		close() {},
		listAuthCredentials(provider?: string) {
			return rows.filter(r => provider === undefined || r.provider === provider);
		},
		updateAuthCredential() {},
		async deleteAuthCredential() {
			return false;
		},
		tryDisableAuthCredentialIfMatches() {
			return false;
		},
		async replaceAuthCredentials() {
			return [];
		},
		async upsertAuthCredential() {
			return [];
		},
		async deleteAuthCredentials() {},
		getCache() {
			return null;
		},
		setCache() {},
		cleanExpiredCache() {},
	};
	let shouldThrow = false;
	const policies = {
		validateFor(provider: string) {
			if (shouldThrow && provider === "p2") {
				throw new AIError.ValidationError("invalid p2 credentials");
			}
		},
	} as unknown as AccountPolicies;
	const pool = new CredentialPool(store, {
		policies,
		blockHealth: new BlockStoreHealth("mem.db"),
		onReset() {},
	});
	await pool.reload();
	expect(pool.entries("p1").map((e: StoredCredential) => e.credential)).toEqual([{ type: "api_key", key: "old-1" }]);

	rows.splice(
		0,
		rows.length,
		{ id: 1, provider: "p1", credential: { type: "api_key", key: "new-1" }, disabledCause: null },
		{ id: 2, provider: "p2", credential: { type: "api_key", key: "bad-2" }, disabledCause: null },
	);
	shouldThrow = true;
	await expect(pool.reload()).rejects.toThrow("invalid p2 credentials");
	// p1 must keep its previous entry rather than becoming half-new.
	expect(pool.entries("p1").map((e: StoredCredential) => e.credential)).toEqual([{ type: "api_key", key: "old-1" }]);
});

test("item 7: OAuthRefresher.close() throws closeStore error when nothing is in flight", async () => {
	const h = await createSqliteHarness();
	try {
		const refresher = new OAuthRefresher({
			store: h.store,
			pool: h.pool,
			blocks: h.blocks,
		});
		expect(() =>
			refresher.close(() => {
				throw new Error("close boom");
			}),
		).toThrow("close boom");
	} finally {
		h.real.close();
	}
});

test("UsageService.reports() copies shared in-flight array before appending block reports", async () => {
	const cacheRows = new Map<string, string>();
	const store: AuthCredentialStore = {
		close() {},
		listAuthCredentials() {
			return [];
		},
		updateAuthCredential() {},
		async deleteAuthCredential() {
			return false;
		},
		tryDisableAuthCredentialIfMatches() {
			return false;
		},
		async replaceAuthCredentials() {
			return [];
		},
		async upsertAuthCredential() {
			return [];
		},
		async deleteAuthCredentials() {},
		getCache(key) {
			return cacheRows.get(key) ?? null;
		},
		setCache(key, value) {
			cacheRows.set(key, value);
		},
		cleanExpiredCache() {},
	};
	const health = new BlockStoreHealth("mem.db");
	const pool = new CredentialPool(store, {
		policies: new AccountPolicies([], undefined),
		blockHealth: health,
		onReset() {},
	});
	const now = Date.now();
	pool.replace("a", [{ id: 1, credential: { type: "api_key", key: "ka" } }]);
	pool.replace("b", [{ id: 2, credential: { type: "oauth", access: "ab", refresh: "rb", expires: now + 3_600_000 } }]);
	const cache = new UsageCache(store, pool, () => undefined);
	const blocks = new CredentialBlocks({
		store,
		pool,
		health,
		usageCache: cache,
		strategies: () => undefined,
	});
	blocks.mark("b", "b:oauth", 0, now + 3_600_000);
	const refresher = new OAuthRefresher({ store, pool, blocks });
	const gate = Promise.withResolvers<UsageReport>();
	const service = new UsageService({
		store,
		pool,
		overrides: {
			runtimeKey: () => undefined,
			configKey: () => undefined,
			resolve: async (key: string) => key,
		} as never,
		refresher,
		cache,
		blocks,
		affinity: {} as never,
		strategies: () => undefined,
		usageProviders: p =>
			p === "a"
				? {
						id: "a",
						fetchUsage: async () => gate.promise,
					}
				: undefined,
		fetch,
		requestTimeoutMs: 5_000,
		requestKey: async () => undefined,
		logger: { debug() {}, warn() {} },
	});
	const pFiltered = service.reports({ provider: "a" });
	const pAll = service.reports();
	gate.resolve({ provider: "a", fetchedAt: now, limits: [] });
	const [filtered, all] = await Promise.all([pFiltered, pAll]);
	expect(filtered?.map(r => r.provider)).toEqual(["a"]);
	expect(all?.map(r => r.provider).sort()).toEqual(["a", "b"]);
});

test("UsageService.#collectRequests logs verbatim debug message when requestKey fails", async () => {
	const debugCalls: Array<[string, Record<string, unknown> | undefined]> = [];
	const usageLogger: UsageLogger = {
		debug(message, meta) {
			debugCalls.push([message, meta]);
		},
		warn() {},
	};
	const store: AuthCredentialStore = {
		close() {},
		listAuthCredentials() {
			return [];
		},
		updateAuthCredential() {},
		async deleteAuthCredential() {
			return false;
		},
		tryDisableAuthCredentialIfMatches() {
			return false;
		},
		async replaceAuthCredentials() {
			return [];
		},
		async upsertAuthCredential() {
			return [];
		},
		async deleteAuthCredentials() {},
		getCache() {
			return null;
		},
		setCache() {},
		cleanExpiredCache() {},
	};
	const health = new BlockStoreHealth("mem.db");
	const pool = new CredentialPool(store, {
		policies: new AccountPolicies([], undefined),
		blockHealth: health,
		onReset() {},
	});
	pool.replace("reqkey-prov", [{ id: 1, credential: { type: "api_key", key: "k" } }]);
	const cache = new UsageCache(store, pool, () => undefined);
	const blocks = new CredentialBlocks({
		store,
		pool,
		health,
		usageCache: cache,
		strategies: () => undefined,
	});
	const refresher = new OAuthRefresher({ store, pool, blocks });
	const service = new UsageService({
		store,
		pool,
		overrides: {
			runtimeKey: () => undefined,
			configKey: () => undefined,
			resolve: async (key: string) => key,
		} as never,
		refresher,
		cache,
		blocks,
		affinity: {} as never,
		strategies: () => undefined,
		usageProviders: p =>
			p === "reqkey-prov"
				? {
						id: "reqkey-prov",
						usesRequestKey: true,
						fetchUsage: async () => null,
					}
				: undefined,
		fetch,
		requestTimeoutMs: 5_000,
		requestKey: async () => {
			throw new Error("key resolution boom");
		},
		logger: usageLogger,
	});
	const res = await service.reports({ provider: "reqkey-prov" });
	expect(res).toEqual([]);
	expect(debugCalls).toContainEqual(["Usage request key resolution failed", { provider: "reqkey-prov" }]);
});
