/**
 * The engine offers no model-provider sign-in, stores no provider token and poses as no other
 * program (#98). The removal is cut at seams and leaves dead branches in upstream's files, so
 * these tests run the real engine and assert what a caller can reach, not what the source says.
 */
import { Database } from "bun:sqlite";
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { AuthStorage } from "../../packages/ai/src/auth-storage";
import { listProvidersWithEnvKey } from "../../packages/ai/src/env-api-key";
import { streamAnthropic } from "../../packages/ai/src/providers/anthropic";
import { getProviderDefinition, PROVIDER_REGISTRY } from "../../packages/ai/src/registry";
import {
	getOAuthProviders,
	registerOAuthProvider,
	unregisterOAuthProvider,
} from "../../packages/ai/src/registry/oauth";
import type { OAuthController } from "../../packages/ai/src/registry/oauth/types";
import type { Context } from "../../packages/ai/src/types";
import { buildModel } from "../../packages/catalog/src/build";
import { commands } from "../../packages/coding-agent/src/cli-commands";
import { RpcClient } from "../../packages/coding-agent/src/modes/rpc/rpc-client";
import { BUILTIN_SLASH_COMMAND_DEFS } from "../../packages/coding-agent/src/slash-commands/builtin-registry";

const CLI = path.join(import.meta.dir, "..", "..", "packages", "coding-agent", "src", "cli.ts");

/** An environment that keeps a spawned engine inside `root` and off the network. */
function isolatedEnv(root: string): Record<string, string> {
	return {
		PATH: process.env.PATH ?? "",
		HOME: root,
		XDG_CONFIG_HOME: path.join(root, "xdg-config"),
		XDG_DATA_HOME: path.join(root, "xdg-data"),
		XDG_CACHE_HOME: path.join(root, "xdg-cache"),
		XDG_STATE_HOME: path.join(root, "xdg-state"),
		PI_CODING_AGENT_DIR: path.join(root, "agent"),
		HTTPS_PROXY: "http://127.0.0.1:9",
		HTTP_PROXY: "http://127.0.0.1:9",
		PI_TEST_RUNTIME: "1",
		CI: "true",
	};
}

const SUBSCRIPTION_ONLY = [
	"antigravity-cli",
	"cursor",
	"devin",
	"factory-droid",
	"github-copilot",
	"gitlab-duo",
	"kiro",
	"openai-codex",
	"xai-oauth",
];

describe("no provider offers a login", () => {
	test("the built registry carries no login or token refresh on any provider", () => {
		expect(PROVIDER_REGISTRY.length).toBeGreaterThan(50);
		const withLogin = PROVIDER_REGISTRY.filter(p => p.login !== undefined || p.refreshToken !== undefined);
		expect(withLogin.map(p => p.id)).toEqual([]);
		expect(getOAuthProviders().map(p => p.id)).toEqual([]);
	});

	test("subscription-only providers are not registered and no env key reaches them", () => {
		const envKeyed = new Set(listProvidersWithEnvKey());
		for (const id of SUBSCRIPTION_ONLY) {
			expect({ id, definition: getProviderDefinition(id), envKey: envKeyed.has(id) }).toEqual({
				id,
				definition: undefined,
				envKey: false,
			});
		}
	});
});

describe("no login or logout command", () => {
	test("the CLI registers no login or auth-broker command, and the slash commands have no /logout", () => {
		const names = commands.map(c => c.name);
		expect(names).toContain("auth");
		expect(names.filter(n => n === "login" || n === "auth-broker")).toEqual([]);
		expect(BUILTIN_SLASH_COMMAND_DEFS.map(c => c.name).filter(n => n === "logout")).toEqual([]);
	});

	test("RPC lists no login provider, and login and logout answer as unknown commands", async () => {
		const root = await fs.mkdtemp(path.join(os.tmpdir(), "lina-no-login-"));
		const agentDir = path.join(root, "agent");
		await fs.mkdir(agentDir, { recursive: true });
		await Bun.write(
			path.join(agentDir, "models.yml"),
			"providers:\n  gateway:\n    baseUrl: http://127.0.0.1:9/v1\n    auth: none\n    api: openai-completions\n    models:\n      - id: gateway-model\n",
		);
		const env = isolatedEnv(root);
		const client = new RpcClient({
			cwd: root,
			provider: "gateway",
			model: "gateway-model",
			env,
			command: ["bun", CLI],
		});
		const opened: string[] = [];
		try {
			await client.start();
			expect(await client.getLoginProviders()).toEqual([]);
			const login = await Promise.race([
				client.login("anthropic", { onOpenUrl: url => void opened.push(url) }).then(
					() => "signed in",
					(err: unknown) => String(err),
				),
				Bun.sleep(15_000).then(() => "no answer"),
			]);
			expect(opened).toEqual([]);
			expect(login).toContain("Unknown command: login");
			const logout = await client.logout("anthropic", 1).then(
				() => "logged out",
				(err: unknown) => String(err),
			);
			expect(logout).toContain("Unknown command: logout");
		} finally {
			await client.stop();
			await fs.rm(root, { recursive: true, force: true });
		}
	}, 60_000);
});

describe("no provider token is stored", () => {
	test("the store refuses a provider OAuth token; an MCP OAuth row stores", async () => {
		const storage = await AuthStorage.create(":memory:");
		try {
			const oauth = {
				type: "oauth" as const,
				access: "sk-ant-oat01-x",
				refresh: "r",
				expires: Date.now() + 3_600_000,
			};
			await expect(storage.credentials.set("anthropic", oauth)).rejects.toThrow();
			expect(storage.credentials.list("anthropic")).toEqual([]);

			const mcp = "mcp_oauth:https://mcp.example.test/";
			await storage.credentials.set(mcp, { ...oauth, access: "mcp-access" });
			expect(storage.credentials.list(mcp).map(row => row.credential)).toMatchObject([{ access: "mcp-access" }]);
		} finally {
			storage.close();
		}
	});

	// The store still takes API-key rows, so each engine entry point that could hand it a provider
	// API key is cut where it starts. Built-in API-key logins are gone with the registry's logins above.
	// Every place that asks the user for a provider key or sign-in (the setup wizard's sign-in scene,
	// the model hub's login row, /login and its dialog, RPC get_login_providers and login) lists
	// getOAuthProviders() and runs AuthStorage.oauth.login. Neither may offer or prompt for any provider,
	// an extension's included: its login would store the key it returns.
	test("no provider, built-in or from an extension, is listed for sign-in or prompts for a key", async () => {
		const extension = "lina-extension-provider";
		registerOAuthProvider({ id: extension, name: "Extension provider", login: async () => "sk-extension" });
		const storage = await AuthStorage.create(":memory:");
		try {
			expect(getOAuthProviders().map(p => p.id)).toEqual([]);
			const asked: string[] = [];
			const ctrl = {
				onAuth: () => void asked.push("auth"),
				onProgress: () => {},
				onPrompt: async () => {
					asked.push("prompt");
					return "sk-typed";
				},
				onManualCodeInput: async () => {
					asked.push("code");
					return "";
				},
				signal: AbortSignal.timeout(10_000),
			} as unknown as OAuthController;
			const signedIn: string[] = [];
			for (const id of [...PROVIDER_REGISTRY.map(p => p.id), extension]) {
				const outcome = await storage.oauth.login(id, ctrl).then(
					() => "signed in",
					() => "refused",
				);
				if (outcome !== "refused" || storage.credentials.list(id).length > 0) signedIn.push(id);
			}
			expect({ signedIn, asked }).toEqual({ signedIn: [], asked: [] });
		} finally {
			unregisterOAuthProvider(extension);
			storage.close();
		}
	});

	test("`omp auth import` writes no provider API key", async () => {
		const root = await fs.mkdtemp(path.join(os.tmpdir(), "lina-no-key-"));
		try {
			const env = isolatedEnv(root);
			const file = path.join(root, "credentials.json");
			await Bun.write(
				file,
				JSON.stringify({
					version: 1,
					credentials: [{ provider: "openai", credential: { type: "api_key", key: "sk-import" } }],
				}),
			);
			const imported = Bun.spawnSync(["bun", CLI, "auth", "import", file], {
				cwd: root,
				env,
				stdout: "pipe",
				stderr: "pipe",
			});
			expect(imported.exitCode).not.toBe(0);

			const providers: string[] = [];
			for await (const db of new Bun.Glob("**/agent.db").scan({ cwd: root, absolute: true, dot: true })) {
				const conn = new Database(db, { readonly: true });
				try {
					const table = conn.query("SELECT name FROM sqlite_master WHERE name = 'auth_credentials'").get();
					if (table)
						for (const row of conn.query<{ provider: string }, []>("SELECT provider FROM auth_credentials").all())
							providers.push(row.provider);
				} finally {
					conn.close();
				}
			}
			expect(providers).toEqual([]);
		} finally {
			await fs.rm(root, { recursive: true, force: true });
		}
	}, 60_000);
});

describe("no Claude Code imitation on the request path", () => {
	const model = buildModel({
		id: "claude-sonnet-4-5",
		name: "Claude Sonnet 4.5",
		api: "anthropic-messages",
		provider: "anthropic",
		baseUrl: "https://api.anthropic.com",
		reasoning: true,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 200_000,
		maxTokens: 8_192,
	});
	const context: Context = { messages: [{ role: "user", content: "Hi", timestamp: 1 }] };

	async function sentHeaders(options: { isOAuth?: boolean }): Promise<Headers> {
		let headers = new Headers();
		const fetchMock = (async (_input: string | URL | Request, init?: RequestInit) => {
			headers = new Headers(init?.headers);
			return new Response(
				JSON.stringify({ type: "error", error: { type: "invalid_request_error", message: "x" } }),
				{
					status: 400,
					headers: { "Content-Type": "application/json" },
				},
			);
		}) as typeof fetch;
		await streamAnthropic(model, context, { apiKey: "sk-ant-oat01-test", fetch: fetchMock, ...options }).result();
		return headers;
	}

	for (const options of [{}, { isOAuth: true }]) {
		test(`an OAuth-shaped key${options.isOAuth ? " on a model marked OAuth" : ""} sends no Claude Code headers`, async () => {
			const headers = await sentHeaders(options);
			const names = [...headers.keys()];
			expect(names.length).toBeGreaterThan(0);
			expect(names.filter(n => n.startsWith("x-claude-code-") || n === "x-app")).toEqual([]);
			expect(headers.get("anthropic-beta") ?? "").not.toContain("claude-code");
			expect(headers.get("user-agent") ?? "").not.toMatch(/^claude-cli\//);
			expect(headers.get("anthropic-dangerous-direct-browser-access")).toBeNull();
		});
	}
});
