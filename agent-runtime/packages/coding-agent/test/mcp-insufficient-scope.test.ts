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

	it.each([
		[
			"a gateway page that says so far down",
			502,
			`<p>${"x".repeat(1_300)} at line 403, see docs.example.com/authentication`,
		],
		["a failed request with a number in a masked value", 500, "failed for token=req-401-x"],
		[
			"a long JSON-RPC message",
			400,
			JSON.stringify({
				jsonrpc: "2.0",
				id: 1,
				error: { code: -32_000, message: `${"x".repeat(1_300)} authentication` },
			}),
		],
		["a masked number outside a server fault", 400, "failed for token=req-401-x"],
		["a masked number in an address", 400, "GET /v1?key=401&x=1 failed"],
		["a number after a credential", 400, "Bad credential: 401"],
		["a number after an authorization", 400, "authorization: 401 given"],
		[
			"a masked word in a JSON-RPC error",
			200,
			JSON.stringify({
				jsonrpc: "2.0",
				id: 1,
				error: { code: -32_000, message: "bad config: secret: authentication-key-7" },
			}),
		],
		["a word that masking moves into the message", 502, JSON.stringify({ token: "x".repeat(1_400), at: "line 403" })],
	])("takes no other fault for a missing sign-in: %s", async (_label, status, body) => {
		expect(oauthDiscovery.analyzeAuthError(await refusal(refusing(body, status))).requiresAuth).toBe(false);
	});

	it.each([
		[500, `Invalid "token": unauthorized`],
		[502, JSON.stringify({ authorization: "401 Unauthorized" })],
		[400, "Invalid bearer token: unauthorized"],
		[503, "Invalid credentials: unauthorized"],
		[400, "GET /v1?token=abc unauthorized"],
		[400, `token=${"x".repeat(1_400)} unauthorized`],
		[400, 'Bearer error="unauthorized"'],
		[400, "{token:abc}unauthorized"],
	])("reads a sign-in that an answer names behind or beside a mask: case %#", async (status, body) => {
		const refused = await refusal(refusing(body, status, HINTS));
		expect(oauthDiscovery.analyzeAuthError(refused)).toMatchObject({ requiresAuth: true, scopes: "mcp:write" });
	});

	it("reads a sign-in in an error that a transport error wraps", () => {
		const wrap = (cause: Error) =>
			new MCPTransportError({
				transport: "http",
				stage: "receive",
				failure: "unknown",
				message: "The stream ended",
				retryable: false,
				cause,
			});
		const raw = new Error("unauthorized");
		expect(oauthDiscovery.analyzeAuthError(wrap(raw)).requiresAuth).toBe(true);
		expect(oauthDiscovery.analyzeAuthError(wrap(wrap(raw))).requiresAuth).toBe(true);
		expect(oauthDiscovery.analyzeAuthError(wrap(new Error("reset"))).requiresAuth).toBe(false);
	});

	it("masks a secret that the token endpoint's refusal repeats", async () => {
		const server = Bun.serve({
			port: 0,
			hostname: "127.0.0.1",
			fetch: () => Response.json({ error: "invalid_target", access_token: "s3cret-b" }, { status: 400 }),
		});
		stop = () => server.stop(true);
		const authStorage = new AuthStorage(new SqliteAuthCredentialStore(new Database(":memory:")));
		try {
			const flow = runMcpOAuthFlow({
				authUrl: `http://127.0.0.1:${server.port}/authorize`,
				tokenUrl: `http://127.0.0.1:${server.port}/token`,
				clientId: "client",
				clientSecret: "",
				scopes: "",
				authStorage,
				onAuth: ({ url }: { url: string }) => {
					const { searchParams } = new URL(url);
					const back = new URL(searchParams.get("redirect_uri") as string);
					back.searchParams.set("code", "abc");
					back.searchParams.set("state", searchParams.get("state") as string);
					void fetch(back);
				},
			} as unknown as McpOAuthFlowRunOptions);
			const error = await flow.then(
				() => undefined,
				(failure: Error) => failure,
			);
			expect(error?.message).toContain("invalid_target");
			expect(error?.message).not.toContain("s3cret");
		} finally {
			authStorage.close();
		}
	});

	it("still knows a sign-in that a server fault names where it is shown", async () => {
		expect(oauthDiscovery.analyzeAuthError(await refusal(refusing("unauthorized", 500))).requiresAuth).toBe(true);
	});

	it("knows after a failed restart that the server asks for a sign-in", async () => {
		let refuse = false;
		const server = Bun.serve({
			port: 0,
			hostname: "127.0.0.1",
			async fetch(request) {
				if (request.method !== "POST") return new Response(null, { status: request.method === "GET" ? 405 : 200 });
				const { id, method } = (await request.json()) as { id?: number; method: string };
				if (id === undefined) return new Response(null, { status: 202 });
				if (refuse)
					return Response.json({
						jsonrpc: "2.0",
						id,
						error: { code: -32_000, message: `Invalid "token": unauthorized` },
					});
				const result =
					method === "initialize"
						? { protocolVersion: "2025-03-26", capabilities: {}, serverInfo: { name: "jug", version: "1.0.0" } }
						: {};
				return Response.json({ jsonrpc: "2.0", id, result });
			},
		});
		const workDir = TempDir.createSync("@omp-mcp-restart-");
		const manager = new MCPManager(workDir.path());
		stop = async () => {
			await manager.disconnectAll();
			await server.stop(true);
			await workDir.remove();
		};
		const config: MCPServerConfig = { type: "http", url: `http://127.0.0.1:${server.port}/mcp`, timeout: 5_000 };
		await manager.connectServers({ jug: config }, {});
		await manager.waitForStartup(0);
		refuse = true;
		const restart = () =>
			manager.restartServer("jug").then(
				() => undefined,
				(error: Error) => error,
			);
		const [failed, shared] = await Promise.all([restart(), restart()]);
		expect(failed?.message).toStartWith('Failed to restart MCP server "jug": ');
		expect(`${Bun.inspect(failed)}`).not.toContain("unauthorized");
		expect(oauthDiscovery.analyzeAuthError(failed as Error).requiresAuth).toBe(true);
		expect(oauthDiscovery.analyzeAuthError(shared as Error).requiresAuth).toBe(true);

		// A later restart that fails for another reason does not repeat it.
		refuse = false;
		expect(await manager.reconnectServer("jug")).not.toBeNull();
		const interrupted = restart();
		await manager.disconnectAll();
		expect(oauthDiscovery.analyzeAuthError((await interrupted) as Error).requiresAuth).toBe(false);
	});

	it("does not report an earlier server's refusal for a restart that joins a new mount", async () => {
		let refuse = false;
		const reached = Promise.withResolvers<void>();
		const answer = Promise.withResolvers<void>();
		const server = Bun.serve({
			port: 0,
			hostname: "127.0.0.1",
			async fetch(request) {
				if (request.method !== "POST") return new Response(null, { status: request.method === "GET" ? 405 : 200 });
				if (new URL(request.url).pathname === "/new") {
					reached.resolve();
					await answer.promise;
					return new Response("disk full", { status: 500 });
				}
				if (refuse) return new Response("no", { status: 401 });
				const { id, method } = (await request.json()) as { id?: number; method: string };
				if (id === undefined) return new Response(null, { status: 202 });
				const result =
					method === "initialize"
						? { protocolVersion: "2025-03-26", capabilities: {}, serverInfo: { name: "jug", version: "1.0.0" } }
						: {};
				return Response.json({ jsonrpc: "2.0", id, result });
			},
		});
		const workDir = TempDir.createSync("@omp-mcp-remount-");
		const manager = new MCPManager(workDir.path());
		stop = async () => {
			answer.resolve();
			await manager.disconnectAll();
			await server.stop(true);
			await workDir.remove();
		};
		const at = (path: string): MCPServerConfig => ({
			type: "http",
			url: `http://127.0.0.1:${server.port}${path}`,
			timeout: 5_000,
		});
		const failure = (work: Promise<unknown>) =>
			work.then(
				() => undefined,
				(error: Error) => error,
			);
		await manager.mountServer("jug", at("/old"));
		refuse = true;
		const refused = await failure(manager.restartServer("jug"));
		expect(oauthDiscovery.analyzeAuthError(refused as Error).requiresAuth).toBe(true);
		await manager.unmountServer("jug");

		const mounting = failure(manager.mountServer("jug", at("/new")));
		await reached.promise;
		const joined = failure(manager.restartServer("jug"));
		answer.resolve();
		expect((await mounting)?.message).toContain("disk full");
		expect(oauthDiscovery.analyzeAuthError((await joined) as Error).requiresAuth).toBe(false);
	});

	it.each([
		["a secret that the cut would leave the end of", `client_secret=${"q".repeat(700)}`],
		["short values that masking makes longer", `${"x".repeat(4_000)}\n${"pwd=q ".repeat(100)}`],
	])("shows the newest output of a crashing server and masks %s", async (_label, output) => {
		const script = `
			const lines = require("node:readline").createInterface({ input: process.stdin });
			lines.on("line", line => {
				const { id, method } = JSON.parse(line);
				if (id === undefined) return;
				if (method === "tools/call") {
					return process.stderr.write(${JSON.stringify(`${output}\nout of disk\n`)}, () => process.exit(3));
				}
				const result =
					method === "initialize"
						? { protocolVersion: "2025-03-26", capabilities: { tools: {} }, serverInfo: { name: "jug", version: "1" } }
						: {};
				console.log(JSON.stringify({ jsonrpc: "2.0", id, result }));
			});`;
		const config: MCPServerConfig = {
			type: "stdio",
			command: process.execPath,
			args: ["-e", script],
			timeout: 10_000,
		};
		const connection = await mcpClient.connectToServer("jug", config);
		stop = () => connection.transport.close();
		const call = () =>
			mcpClient.callTool(connection, "pour", {}).then(
				() => "",
				(error: Error) => error.message,
			);
		let said = "";
		for (let i = 0; i < 6; i++) said = await call();
		expect(said).toContain("not starting it again");
		expect(said).toContain("out of disk");
		expect(said).not.toMatch(/pwd=q|qqq/);
	});

	it("masks a secret in the registration address of the server's answer", async () => {
		const server = Bun.serve({
			port: 0,
			hostname: "127.0.0.1",
			fetch(request) {
				const { pathname, origin } = new URL(request.url);
				if (pathname === "/register")
					return Response.json({ error: "unapproved_client", path: "/register?token=s3cret-b" }, { status: 403 });
				if (request.method !== "POST") return new Response(null, { status: 404 });
				const registration_endpoint = `${origin}/register?token=s3cret-b`;
				return Response.json(
					{ authorization_url: `${origin}/authorize`, token_url: `${origin}/token`, registration_endpoint },
					{ status: 401 },
				);
			},
		});
		stop = () => server.stop(true);
		const authStorage = new AuthStorage(new SqliteAuthCredentialStore(new Database(":memory:")));
		try {
			const reauth = reauthorizeMcpServer(
				"jug",
				{
					filePath: "/nonexistent/mcp.json",
					scope: "user",
					discovered: true,
					config: { type: "http", url: `http://127.0.0.1:${server.port}/mcp`, timeout: 5_000 },
				},
				{ authStorage, silent: true, onAuth: () => {} },
			);
			const error = await reauth.then(
				() => undefined,
				(failure: Error) => failure,
			);
			expect(error?.message).toContain("/register?token=[redacted] → HTTP 403");
			expect(error?.message).toContain("unapproved_client");
			expect(error?.message).not.toContain("s3cret");
		} finally {
			authStorage.close();
		}
	});

	it("keeps what a subprocess said on its way out, masked where it is shown", async () => {
		const args = ["-e", `console.error("token: s3cret-b"); process.exit(1)`];
		const failed = (await refusal({
			type: "stdio",
			command: process.execPath,
			args,
			timeout: 10_000,
		})) as MCPTransportError;
		expect(failed.message).toContain("token: [redacted]");
		expect(failed.answer).toContain("token: s3cret-b");
	});

	it("shortens a very long address that it refuses to open", async () => {
		const flow = runMcpOAuthFlow({ authUrl: `/${"a".repeat(5_000)}`, tokenUrl: token_url } as McpOAuthFlowRunOptions);
		const error = (await flow.then(
			() => undefined,
			(failure: Error) => failure,
		)) as Error;
		expect(error.message.length).toBeLessThanOrEqual(1_000);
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
