import { Database } from "bun:sqlite";
import { afterEach, describe, expect, it, vi } from "bun:test";
import { AuthStorage, SqliteAuthCredentialStore } from "@lina-agent-runtime/ai";
import * as mcpClient from "@lina-agent-runtime/coding-agent/mcp/client";
import { disposeLocalMcpHost } from "@lina-agent-runtime/coding-agent/mcp/host/local";
import { MCPTransportError } from "@lina-agent-runtime/coding-agent/mcp/errors";
import { MCPManager } from "@lina-agent-runtime/coding-agent/mcp/manager";
import * as oauthDiscovery from "@lina-agent-runtime/coding-agent/mcp/oauth-discovery";
import { type MCPStoredOAuthCredential, mcpOAuthCredentialId } from "@lina-agent-runtime/coding-agent/mcp/oauth-flow";
import {
	MCPOAuthCancelledError,
	type McpOAuthFlowRunOptions,
	reauthorizeMcpServer,
	resolveMcpOAuthEndpointsFromServer,
	runMcpOAuthFlow,
} from "@lina-agent-runtime/coding-agent/mcp/oauth-reauth";
import { isRetriableConnectionError, type MCPTool } from "@lina-agent-runtime/coding-agent/mcp/tool-bridge";
import type { MCPAuthChallenge, MCPServerConfig } from "@lina-agent-runtime/coding-agent/mcp/types";
import { TempDir } from "@lina-agent-runtime/utils";

const STEP_UP_CHALLENGE =
	'Bearer error="insufficient_scope", scope="cabinet:write", resource_metadata="https://jug.example/.well-known/oauth-protected-resource/mcp"';
const WRITE_TOKEN = "Bearer read-write";

/**
 * A handshake-era Streamable HTTP server whose one tool refuses any token but
 * {@link WRITE_TOKEN} with HTTP 403 and `challenge`.
 */
function startScopedServer(challenge: string) {
	const seen = { toolCalls: 0 };
	const server = Bun.serve({
		port: 0,
		hostname: "127.0.0.1",
		idleTimeout: 0,
		async fetch(request) {
			if (request.method === "GET") return new Response(null, { status: 405 });
			if (request.method !== "POST") return new Response(null, { status: 200 });
			const message = (await request.json()) as { id?: string | number; method: string };
			if (message.id === undefined) return new Response(null, { status: 202 });
			let result: unknown = {};
			switch (message.method) {
				case "initialize":
					result = {
						protocolVersion: "2025-03-26",
						capabilities: { tools: {} },
						serverInfo: { name: "jug", version: "1.0.0" },
					};
					break;
				case "tools/list":
					result = { tools: [{ name: "save_version", inputSchema: { type: "object" } }] };
					break;
				case "tools/call":
					seen.toolCalls++;
					if (request.headers.get("Authorization") !== WRITE_TOKEN) {
						return new Response(JSON.stringify({ error: "insufficient_scope", detail: "x".repeat(2_000) }), {
							status: 403,
							headers: { "Content-Type": "application/json", "WWW-Authenticate": challenge },
						});
					}
					result = { content: [{ type: "text", text: "saved" }] };
					break;
			}
			return Response.json({ jsonrpc: "2.0", id: message.id, result });
		},
	});
	return { url: `http://127.0.0.1:${server.port}/mcp`, seen, stop: () => server.stop(true) };
}

describe("MCP tool call refused with 403 insufficient_scope", () => {
	const noop = () => {};
	const noCtx = {} as Parameters<MCPTool["execute"]>[3];
	let cleanup: (() => Promise<void>) | undefined;

	afterEach(async () => {
		await cleanup?.();
		cleanup = undefined;
		await disposeLocalMcpHost();
	});

	/** Connect with a read-only token; `authorize` answers each challenge with the config to reconnect with. */
	async function connect(
		authorize: (current: MCPServerConfig) => MCPServerConfig | undefined,
		challenge = STEP_UP_CHALLENGE,
	) {
		const workDir = TempDir.createSync("@omp-mcp-step-up-");
		const remote = startScopedServer(challenge);
		const manager = new MCPManager(workDir.path());
		cleanup = async () => {
			await manager.disconnectAll();
			await remote.stop();
			await workDir.remove();
		};
		const config: MCPServerConfig = {
			type: "http",
			url: remote.url,
			timeout: 5_000,
			headers: { Authorization: "Bearer read-only" },
		};
		const challenges: MCPAuthChallenge[] = [];
		manager.setAuthHandler(async (_name, received) => {
			challenges.push(received);
			return authorize(config);
		});
		await manager.connectServers({ jug: config }, {});
		await manager.waitForStartup(0);
		const tool = manager.getTools().find(candidate => candidate.mcpServerName === "jug");
		if (!tool) throw new Error("jug tool not registered");
		return { tool, remote, challenges };
	}

	// MCP step-up (RFC 6750 §3.1, #20340): one retry only after consent.
	it.each([
		["new grant works", STEP_UP_CHALLENGE, WRITE_TOKEN, 1, 2, "saved"],
		["authorization declined", STEP_UP_CHALLENGE, undefined, 1, 1, "HTTP 403"],
		["new grant still lacks scope", STEP_UP_CHALLENGE, "Bearer read-only", 1, 2, "insufficient_scope"],
		["different 403 challenge", 'Bearer error="invalid_token"', undefined, 0, 1, "HTTP 403"],
	] as const)(
		"%s",
		async (_name, challenge, authorization, prompts, calls, text) => {
			const { tool, remote, challenges } = await connect(
				current =>
					authorization
						? {
								...current,
								headers: { Authorization: authorization },
							}
						: undefined,
				challenge,
			);
			const result = await tool.execute("save", {}, noop, noCtx);
			expect(challenges).toEqual(prompts ? [{ wwwAuthenticate: [challenge] }] : []);
			expect(remote.seen.toolCalls).toBe(calls);
			if (authorization === WRITE_TOKEN) {
				expect(result.details?.isError).toBeFalsy();
				expect(result.content).toEqual([{ type: "text", text }]);
			} else {
				expect(result.details?.isError).toBe(true);
				expect(JSON.stringify(result.content)).toContain(text);
			}
		},
		20_000,
	);
});

describe("sign-in after a refused connection", () => {
	const authorization_url = "https://auth.example.com/authorize";
	const token_url = "https://auth.example.com/token";
	const metadata = "https://jug.example/.well-known/oauth-protected-resource";
	const HINTS = {
		"WWW-Authenticate": `Bearer scope="mcp:write", resource_metadata="${metadata}"`,
		"Mcp-Auth-Server": "https://auth.example.com/",
	};
	let stop: (() => Promise<void>) | undefined;

	afterEach(async () => {
		await stop?.();
		stop = undefined;
		await disposeLocalMcpHost();
	});

	/** A server that refuses every POST and publishes no metadata. */
	function refusing(body: string, status = 401, headers: Record<string, string> = {}): MCPServerConfig {
		const server = Bun.serve({
			port: 0,
			hostname: "127.0.0.1",
			fetch: request =>
				request.method === "POST" ? new Response(body, { status, headers }) : new Response(null, { status: 404 }),
		});
		stop = () => server.stop(true);
		return { type: "http", url: `http://127.0.0.1:${server.port}/mcp`, timeout: 5_000 };
	}

	async function refusal(config: MCPServerConfig): Promise<Error> {
		return mcpClient.connectToServer("jug", config).then(
			() => {
				throw new Error("connected");
			},
			(error: Error) => error,
		);
	}

	it.each([
		[
			"addresses under authorization",
			JSON.stringify({ authorization: { authorization_url, token_url, scope: "mcp:read" } }),
			"mcp:read",
		],
		[
			"addresses after a quoted name",
			`Missing "token": ${JSON.stringify({ authorization_url, token_url })}`,
			undefined,
		],
		[
			"a scope named like a secret",
			JSON.stringify({ authorization_url, token_url, scope: "token:read" }),
			"token:read",
		],
	])("finds %s", async (_label, body, scopes) => {
		const authStorage = new AuthStorage(new SqliteAuthCredentialStore(new Database(":memory:")));
		try {
			const found = await resolveMcpOAuthEndpointsFromServer(refusing(body), { authStorage });
			expect(found).toMatchObject({ authorizationUrl: authorization_url, tokenUrl: token_url });
			expect(found.scopes).toBe(scopes);
		} finally {
			authStorage.close();
		}
	});

	it("reads every hint of the challenge behind a masked answer", async () => {
		const config = refusing("Missing 'Authorization':", 401, HINTS);
		expect(oauthDiscovery.analyzeAuthError(await refusal(config))).toMatchObject({
			requiresAuth: true,
			authType: "apikey",
			scopes: "mcp:write",
			resourceMetadataUrl: metadata,
			authServerUrl: "https://auth.example.com/",
		});
	});

	it("knows an expired session and an auth failure that only the server's own words name", async () => {
		expect(isRetriableConnectionError(await refusal(refusing(`Invalid "token": session expired`)))).toBe(true);
		await stop?.();
		const rpc = { jsonrpc: "2.0", id: 1, error: { code: -32_000, message: `Invalid "token": unauthorized` } };
		const refused = await refusal(refusing(JSON.stringify(rpc), 400));
		expect(refused.message).not.toContain("unauthorized");
		expect(oauthDiscovery.analyzeAuthError(refused).requiresAuth).toBe(true);
	});

	it("masks a secret in an address that it refuses to open", async () => {
		const flow = runMcpOAuthFlow({
			authUrl: "/authorize?token=s3cret-b",
			tokenUrl: token_url,
		} as McpOAuthFlowRunOptions);
		await expect(flow).rejects.toThrow("/authorize?token=[redacted]");
	});
});

describe("step-up reauthorization scopes", () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it.each([
		["discovery", new Error("HTTP 401: Unauthorized"), "cabinet:read offline_access cabinet:write"],
		[
			"the server's own answer",
			new MCPTransportError({
				transport: "http",
				stage: "receive",
				failure: "http_status",
				code: 401,
				retryable: false,
				message: `HTTP 401: ${JSON.stringify({
					scope: "token:read",
					authorization_url: "https://auth.jug.example/authorize",
					token_url: "https://auth.jug.example/token",
				})}`,
			}),
			"cabinet:read offline_access token:read cabinet:write",
		],
	])("requests the granted, advertised and challenged scopes together: from %s", async (_from, refusal, scopes) => {
		const serverUrl = "https://jug.example/mcp";
		const authStorage = new AuthStorage(new SqliteAuthCredentialStore(new Database(":memory:")));
		try {
			const granted: MCPStoredOAuthCredential = {
				type: "oauth",
				access: "read-only",
				refresh: "refresh",
				expires: Date.now() + 3_600_000,
				scope: "cabinet:read offline_access",
			};
			await authStorage.credentials.set(mcpOAuthCredentialId(serverUrl), granted);
			vi.spyOn(mcpClient, "connectToServer").mockRejectedValue(refusal);
			// Protected-resource metadata advertises only the baseline scope.
			vi.spyOn(oauthDiscovery, "discoverOAuthEndpoints").mockResolvedValue({
				authorizationUrl: "https://auth.jug.example/authorize",
				tokenUrl: "https://auth.jug.example/token",
				scopes: "cabinet:read",
			});
			const controller = new AbortController();
			let authorizeUrl: URL | undefined;

			const reauth = reauthorizeMcpServer(
				"jug",
				{
					filePath: "/nonexistent/mcp.json",
					scope: "user",
					discovered: true,
					config: { type: "http", url: serverUrl, oauth: { clientId: "public-client", callbackPort: 38475 } },
				},
				{
					authStorage,
					authChallenge: { wwwAuthenticate: [STEP_UP_CHALLENGE] },
					silent: true,
					signal: controller.signal,
					onAuth: info => {
						authorizeUrl = new URL(info.url);
						controller.abort();
					},
				},
			);

			await expect(reauth).rejects.toBeInstanceOf(MCPOAuthCancelledError);
			expect(authorizeUrl?.searchParams.get("scope")).toBe(scopes);
		} finally {
			authStorage.close();
		}
	});
});
