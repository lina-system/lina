import { afterEach, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { AuthStorage, SqliteAuthCredentialStore } from "@lina-agent-runtime/ai/auth-storage";
import { defaultRankingStrategy } from "@lina-agent-runtime/ai/usage/registry";
import { removeWithRetries } from "../../utils/src/temp";

const tempDirs: string[] = [];

afterEach(async () => {
	while (tempDirs.length > 0) {
		await removeWithRetries(tempDirs.pop()!);
	}
});

async function openStorage(configValueResolver: (config: string) => Promise<string | undefined>) {
	const dir = await fs.mkdtemp(path.join(os.tmpdir(), "pi-ai-rotate-affinity-"));
	tempDirs.push(dir);
	const store = await SqliteAuthCredentialStore.open(path.join(dir, "agent.db"));
	const storage = new AuthStorage(store, { configValueResolver });
	return { store, storage };
}

test("unresolvable login API key keeps session affinity and blocks the login row on rotate and markReached", async () => {
	const { store, storage } = await openStorage(async () => undefined);
	try {
		await storage.credentials.set("openai", [
			{ type: "api_key", key: "missing-static" },
			{ type: "api_key", key: "missing-login", source: "login" },
		]);
		const rows = store.listAuthCredentials("openai");
		const staticRow = rows.find(r => r.credential.type === "api_key" && r.credential.source !== "login")!;
		const loginRow = rows.find(r => r.credential.type === "api_key" && r.credential.source === "login")!;

		expect(await storage.keys.getWithCredential("openai", "sess-1")).toBeUndefined();
		expect(storage.sessions.sticky?.("openai", "sess-1")?.credentialId).toBe(loginRow.id);

		await storage.limits.markReached("openai", "sess-1", {
			modelScoped: true,
			modelId: "claude-opus-4-6",
		});
		const afterMark = storage.blocks.list([staticRow.id, loginRow.id]);
		expect(afterMark.map(b => ({ id: b.credentialId, scope: b.blockScope }))).toEqual([
			{ id: loginRow.id, scope: "model-limit:claude-opus-4-6" },
		]);

		await storage.limits.rotate("openai", "sess-1", {
			error: Object.assign(new Error("401 Unauthorized"), { status: 401 }),
			waitForSibling: false,
		});
		const afterRotate = storage.blocks.list([staticRow.id, loginRow.id]);
		expect(afterRotate.some(b => b.credentialId === loginRow.id && b.blockScope === "auth")).toBe(true);
		expect(afterRotate.some(b => b.credentialId === staticRow.id)).toBe(false);
	} finally {
		storage.close();
	}
});

test("unresolvable login API key does not fall through to config fallback or stored non-login keys", async () => {
	const { store, storage } = await openStorage(async cfg => (cfg === "cfg:fallback" ? "sk-fallback" : undefined));
	try {
		await storage.credentials.set("openai", [
			{ type: "api_key", key: "missing-static" },
			{ type: "api_key", key: "missing-login", source: "login" },
		]);
		storage.keys.setConfig("openai", "cfg:fallback", { fallback: true });
		const loginRow = store
			.listAuthCredentials("openai")
			.find(r => r.credential.type === "api_key" && r.credential.source === "login")!;

		expect(await storage.keys.getWithCredential("openai", "sess-2")).toBeUndefined();
		expect(storage.sessions.sticky?.("openai", "sess-2")?.credentialId).toBe(loginRow.id);

		// Clearing config fallback must still resolve to undefined and stay pinned to the login row.
		storage.keys.clearConfig();
		expect(await storage.keys.get("openai", "sess-2")).toBeUndefined();
		expect(storage.sessions.sticky?.("openai", "sess-2")?.credentialId).toBe(loginRow.id);
	} finally {
		storage.close();
	}
});

test("forceRefresh clearing oauth-refresh-failure on a blocked pin does not promote it ahead of an unblocked sibling", async () => {
	const dir = await fs.mkdtemp(path.join(os.tmpdir(), "pi-ai-rotate-affinity-"));
	tempDirs.push(dir);
	const store = await SqliteAuthCredentialStore.open(path.join(dir, "agent.db"));
	const storage = new AuthStorage(store, {
		rankingStrategyResolver: provider =>
			provider === "mcp_oauth:alpha" ? defaultRankingStrategy("anthropic") : undefined,
		refreshOAuthCredential: async (_provider, _credId, cred) => ({
			...cred,
			access: "tok-refreshed-1",
			refresh: "ref-refreshed-1",
			expires: Date.now() + 3_600_000,
		}),
		refreshOAuthCredentialMints: true,
	});
	try {
		const now = Date.now();
		await storage.credentials.set("mcp_oauth:alpha", [
			{
				type: "oauth",
				access: "tok-1",
				refresh: "ref-1",
				expires: now + 3_600_000,
				accountId: "acc-1",
				email: "a1@example.com",
			},
			{
				type: "oauth",
				access: "tok-2",
				refresh: "ref-2",
				expires: now + 3_600_000,
				accountId: "acc-2",
				email: "a2@example.com",
			},
		]);
		const [cred1, cred2] = store.listAuthCredentials("mcp_oauth:alpha");
		storage.sessions.pin("mcp_oauth:alpha", "sess-1", cred1!.id, { restoredAtMs: now });
		storage.blocks.upsert({
			credentialId: cred1!.id,
			providerKey: "mcp_oauth:alpha:oauth",
			blockScope: "oauth-refresh-failure",
			blockedUntilMs: now + 300_000,
		});

		const resolved = await storage.keys.getWithCredential("mcp_oauth:alpha", "sess-1", {
			forceRefresh: true,
			refreshReason: "usage-probe",
		});
		expect(resolved?.credentialId).toBe(cred2!.id);
	} finally {
		storage.close();
	}
});
