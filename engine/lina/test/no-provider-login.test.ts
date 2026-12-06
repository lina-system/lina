/**
 * The engine offers no model-provider sign-in, stores no provider token and poses as no other
 * program (#98). The removal is cut at seams and leaves dead branches in upstream's files, so
 * these tests run the real engine and assert what a caller can reach, not what the source says.
 */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { AuthStorage } from "../../packages/ai/src/auth-storage";
import { streamAnthropic } from "../../packages/ai/src/providers/anthropic";
import { getProviderDefinition, PROVIDER_REGISTRY } from "../../packages/ai/src/registry";
import { getOAuthProviders } from "../../packages/ai/src/registry/oauth";
import type { Context } from "../../packages/ai/src/types";
import { buildModel } from "../../packages/catalog/src/build";
import { providerEntry } from "../../packages/catalog/src/compat/providers";
import { getBundledModels } from "../../packages/catalog/src/models";
import { commands } from "../../packages/coding-agent/src/cli-commands";
import { RpcClient } from "../../packages/coding-agent/src/modes/rpc/rpc-client";
import { BUILTIN_SESSION_SLASH_COMMANDS } from "../../packages/coding-agent/src/slash-commands/builtin-session";

const CLI = path.join(import.meta.dir, "..", "..", "packages", "coding-agent", "src", "cli.ts");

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

	test("subscription-only providers are not registered", () => {
		for (const id of SUBSCRIPTION_ONLY) {
			expect({ id, definition: getProviderDefinition(id) }).toEqual({ id, definition: undefined });
			expect({ id, entry: providerEntry(id) }).toEqual({ id, entry: undefined });
			expect({ id, models: getBundledModels(id).length }).toEqual({ id, models: 0 });
		}
	});
});

describe("no login or logout command", () => {
	test("the CLI registers no login or auth-broker command, and the slash commands have no /logout", () => {
		const names = commands.map(c => c.name);
		expect(names).toContain("auth");
		expect(names.filter(n => n === "login" || n === "auth-broker")).toEqual([]);
		expect(BUILTIN_SESSION_SLASH_COMMANDS.map(c => c.name).filter(n => n === "logout")).toEqual([]);
	});

	test("RPC login and logout answer as unknown commands", async () => {
		const root = await fs.mkdtemp(path.join(os.tmpdir(), "lina-no-login-"));
		const agentDir = path.join(root, "agent");
		await fs.mkdir(agentDir, { recursive: true });
		await Bun.write(
			path.join(agentDir, "models.yml"),
			"providers:\n  gateway:\n    baseUrl: http://127.0.0.1:9/v1\n    auth: none\n    api: openai-completions\n    models:\n      - id: gateway-model\n",
		);
		const env = {
			PATH: process.env.PATH ?? "",
			HOME: root,
			XDG_CONFIG_HOME: path.join(root, "xdg-config"),
			XDG_DATA_HOME: path.join(root, "xdg-data"),
			XDG_CACHE_HOME: path.join(root, "xdg-cache"),
			PI_CODING_AGENT_DIR: agentDir,
			HTTPS_PROXY: "http://127.0.0.1:9",
			HTTP_PROXY: "http://127.0.0.1:9",
			PI_TEST_RUNTIME: "1",
			CI: "true",
		};
		const client = new RpcClient({ cwd: root, provider: "gateway", model: "gateway-model", env, command: ["bun", CLI] });
		const opened: string[] = [];
		try {
			await client.start();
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
	test("AuthStorage refuses a provider OAuth token and a provider API key; an MCP OAuth row stores", async () => {
		const storage = await AuthStorage.create(":memory:");
		try {
			const oauth = { type: "oauth" as const, access: "sk-ant-oat01-x", refresh: "r", expires: Date.now() + 3_600_000 };
			await expect(storage.credentials.set("anthropic", oauth)).rejects.toThrow();
			await expect(storage.credentials.set("openai", { type: "api_key", key: "sk-x" })).rejects.toThrow();
			expect(storage.credentials.list("anthropic")).toEqual([]);
			expect(storage.credentials.list("openai")).toEqual([]);

			const mcp = "mcp_oauth:https://mcp.example.test/";
			await storage.credentials.set(mcp, { ...oauth, access: "mcp-access" });
			expect(storage.credentials.list(mcp).map(row => row.credential)).toMatchObject([{ access: "mcp-access" }]);
		} finally {
			storage.close();
		}
	});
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
			return new Response(JSON.stringify({ type: "error", error: { type: "invalid_request_error", message: "x" } }), {
				status: 400,
				headers: { "Content-Type": "application/json" },
			});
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
