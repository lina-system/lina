import { afterEach, describe, expect, it, vi } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import {
	createMCPJsonRpcError,
	MCPTransportError,
	normalizeMCPTransportError,
} from "@lina-agent-runtime/coding-agent/mcp/errors";
import type { CustomToolResult } from "@lina-agent-runtime/coding-agent/extensibility/custom-tools/types";
import { callTool } from "@lina-agent-runtime/coding-agent/mcp/client";
import { markRedirected } from "@lina-agent-runtime/coding-agent/mcp/host/contract";
import { disposeLocalMcpHost } from "@lina-agent-runtime/coding-agent/mcp/host/local";
import { MCPManager } from "@lina-agent-runtime/coding-agent/mcp/manager";
import type { MCPReconnect } from "@lina-agent-runtime/coding-agent/mcp/tool-bridge";
import {
	createLegacyMCPToolName,
	createMCPToolName,
	deduplicateMCPToolsByName,
	isRetriableConnectionError,
	MCPTool,
} from "@lina-agent-runtime/coding-agent/mcp/tool-bridge";
import type { MCPImageContent, MCPToolDetails } from "@lina-agent-runtime/coding-agent/tools/details/mcp";
import type {
	JsonRpcError,
	MCPServerConnection,
	MCPToolCallResult,
	MCPTransport,
} from "@lina-agent-runtime/coding-agent/mcp/types";
import { ToolAbortError } from "@lina-agent-runtime/coding-agent/tools/tool-errors";
import { logger, removeWithRetries } from "@lina-agent-runtime/utils";
import { asGlobalFetch } from "./helpers/fetch-mock";

/** Create a minimal mock transport where `request` is controlled by the caller. */
function mockTransport(requestFn: (...args: Parameters<MCPTransport["request"]>) => Promise<unknown>): MCPTransport {
	return {
		connected: true,
		request: requestFn as MCPTransport["request"],
		async notify() {},
		async close() {},
	};
}

const TOOL_DEF = { name: "do_stuff", inputSchema: { type: "object" as const } };
const READ_ONLY_TOOL = { ...TOOL_DEF, name: "look_up", annotations: { readOnlyHint: true } };
const IDEMPOTENT_TOOL = { ...TOOL_DEF, name: "set_label", annotations: { idempotentHint: true } };

function toolCallResult(text: string, isError = false): MCPToolCallResult {
	return { content: [{ type: "text", text }], isError };
}

function makeConnection(transport: MCPTransport, name = "test-server"): MCPServerConnection {
	return {
		name,
		config: { type: "stdio" as const, command: "echo" },
		transport,
		serverInfo: { name: "test", version: "1.0" },
		capabilities: { tools: {} },
	};
}

describe("deduplicateMCPToolsByName", () => {
	it("keeps the same collision winner after a reconnect reorders the tool list", () => {
		const warn = vi.spyOn(logger, "warn").mockImplementation(() => {});
		try {
			const dotted = { name: "mcp__foo_bar_lookup", mcpServerName: "foo.bar", mcpToolName: "lookup" };
			const underscored = { name: "mcp__foo_bar_lookup", mcpServerName: "foo_bar", mcpToolName: "lookup" };

			const before = deduplicateMCPToolsByName([dotted, underscored]);
			expect(before).toEqual([dotted]);

			// Simulate MCPManager#replaceServerTools on the current winner: its
			// tools are removed and re-appended, reordering it behind the loser.
			// The minted name must not silently switch owners.
			const after = deduplicateMCPToolsByName([underscored, dotted]);
			expect(after).toEqual([dotted]);
		} finally {
			warn.mockRestore();
		}
	});
});

describe("createMCPToolName", () => {
	it("caps overlong names at 64 chars so strict validators accept them (#9130)", () => {
		// chrome-devtools-mcp's performance_analyze_insight minted to 68 chars,
		// which Meta/OpenAI Responses reject with HTTP 400 "name must be at most
		// 64 characters".
		const name = createMCPToolName("chrome-devtools-mcp", "chrome_devtools_performance_analyze_insight");
		expect(name.length).toBeLessThanOrEqual(64);
		expect(name).toMatch(/^[a-zA-Z0-9_-]{1,64}$/);
		// A readable prefix survives the cap.
		expect(name.startsWith("mcp__chrome_devtools_mcp_")).toBe(true);
	});

	it("keeps digit-bearing servers distinct while providing their old names as aliases", () => {
		expect(createMCPToolName("context7", "query-docs")).toBe("mcp__context7_query_docs");
		expect(createMCPToolName("foo1", "run")).not.toBe(createMCPToolName("foo2", "run"));
		expect(createLegacyMCPToolName("context7", "query-docs")).toBe("mcp__context_query_docs");
		expect(createLegacyMCPToolName("plain", "tool")).toBeUndefined();
	});

	it("exposes the legacy alias on a server's tool, where approval falls back to it", () => {
		const digitTool = { name: "query-docs", inputSchema: { type: "object" as const } };
		const live = new MCPTool(
			makeConnection(
				mockTransport(async () => ({})),
				"context7",
			),
			digitTool,
		);
		expect(live.legacyName).toBe("mcp__context_query_docs");
	});

	it("is deterministic and keeps distinct overlong names distinct", () => {
		const a = createMCPToolName("chrome-devtools-mcp", "chrome_devtools_performance_analyze_insight");
		const b = createMCPToolName("chrome-devtools-mcp", "chrome_devtools_performance_analyze_insight");
		const c = createMCPToolName("chrome-devtools-mcp", "chrome_devtools_performance_analyze_something_else_entirely");
		expect(a).toBe(b);
		expect(a).not.toBe(c);
		expect(c.length).toBeLessThanOrEqual(64);
	});
});

describe("isRetriableConnectionError", () => {
	const retriable = [
		"ECONNREFUSED",
		"ECONNRESET",
		"EPIPE",
		"ENETUNREACH",
		"EHOSTUNREACH",
		"fetch failed",
		"Transport not connected",
		"network error",
		"HTTP 404: Not Found",
		"HTTP 502: Bad Gateway",
		"HTTP 503: Service Unavailable",
		"Transport closed",
	];

	for (const msg of retriable) {
		it(`matches: ${msg}`, () => {
			expect(isRetriableConnectionError(new Error(msg))).toBe(true);
		});
	}

	const nonRetriable = [
		"MCP error -32603: Server still initializing",
		"HTTP 401: Unauthorized",
		"HTTP 403: Forbidden",
		"HTTP 400: Bad Request",
		"Request timeout after 30000ms",
		"SSE response timeout after 30000ms",
		"Tool not found: do_stuff",
	];

	for (const msg of nonRetriable) {
		it(`does not match: ${msg}`, () => {
			expect(isRetriableConnectionError(new Error(msg))).toBe(false);
		});
	}

	it("retries pre-dispatch DNS and socket-open failures identified by code or message", () => {
		const failures = [
			Object.assign(new TypeError("Unable to connect"), { code: "EAI_AGAIN" }),
			Object.assign(new TypeError("Unable to connect"), { code: "FailedToOpenSocket" }),
			new TypeError("getaddrinfo ENOTFOUND example.invalid"),
		];
		for (const failure of failures) {
			const error = normalizeMCPTransportError(failure, { transport: "http", stage: "send" });
			expect(error).toMatchObject({ failure: "connect", retryable: true });
			expect(isRetriableConnectionError(error)).toBe(true);
		}
	});

	it("uses typed transport metadata without retrying ambiguous timeouts", () => {
		expect(
			isRetriableConnectionError(
				new MCPTransportError({
					transport: "http",
					stage: "send",
					failure: "reset",
					message: "Connection reset",
					retryable: true,
				}),
			),
		).toBe(true);
		expect(
			isRetriableConnectionError(
				new MCPTransportError({
					transport: "http",
					stage: "receive",
					failure: "timeout",
					message: "Request timeout",
					retryable: false,
				}),
			),
		).toBe(false);
	});

	it("returns false for non-Error values", () => {
		expect(isRetriableConnectionError("ECONNREFUSED")).toBe(false);
		expect(isRetriableConnectionError(null)).toBe(false);
		expect(isRetriableConnectionError(undefined)).toBe(false);
		expect(isRetriableConnectionError({ message: "ECONNREFUSED" })).toBe(false);
	});
});

describe("MCPTool.execute retry on connection error", () => {
	/** A failure the transport itself knows to have come before the call was sent. */
	const unsent = (message: string) =>
		normalizeMCPTransportError(new Error(message), { transport: "http", stage: "send" });
	const noop = () => {};
	const noCtx = {} as Parameters<MCPTool["execute"]>[3];

	it("preserves image blocks returned by MCP tools", async () => {
		const image: MCPImageContent = { type: "image", data: "iVBORw0KGgo=", mimeType: "image/png" };
		const transport = mockTransport(async () => ({
			content: [{ type: "text", text: "Screenshot captured" }, image],
		}));
		const tool = new MCPTool(makeConnection(transport), TOOL_DEF);

		const result = await tool.execute("call-1", {}, noop, noCtx);

		expect(result.content).toEqual([{ type: "text", text: "Screenshot captured" }, image]);
	});

	it("reuses refreshed connection on later call", async () => {
		let oldCalls = 0;
		let newCalls = 0;
		let reconnects = 0;
		const oldTransport = mockTransport(async () => {
			oldCalls++;
			throw unsent("ECONNREFUSED");
		});
		const newTransport = mockTransport(async () => {
			newCalls++;
			return toolCallResult("ok");
		});

		const oldConn = makeConnection(oldTransport);
		const newConn = makeConnection(newTransport, "test-server-rebound");
		const reconnect: MCPReconnect = async () => {
			reconnects++;
			return newConn;
		};

		const tool = new MCPTool(oldConn, TOOL_DEF, reconnect);
		const first = await tool.execute("call-1", {}, noop, noCtx);
		const second = await tool.execute("call-2", {}, noop, noCtx);

		expect(oldCalls).toBe(1);
		expect(newCalls).toBe(2);
		expect(reconnects).toBe(1);
		expect(first.details?.isError).toBeFalsy();
		expect(second.details?.isError).toBeFalsy();
		expect(first.content[0]).toEqual({ type: "text", text: "ok" });
		expect(second.content[0]).toEqual({ type: "text", text: "ok" });
	});

	it("asks for a fresh session only when the server still holds the expired one", async () => {
		const failures = [
			// The server itself refused its own session: the upstream still holds it.
			new MCPTransportError({
				transport: "http",
				stage: "protocol",
				failure: "json_rpc",
				message: "MCP error -32001: Unknown or expired session",
				retryable: false,
				code: -32001,
			}),
			// The host saw the session expire and already replaced it.
			new MCPTransportError({
				transport: "http",
				stage: "receive",
				failure: "http_status",
				message: "HTTP 404: Session not found",
				retryable: true,
				code: 404,
			}),
		];
		const asked: unknown[] = [];
		for (const failure of failures) {
			let calls = 0;
			const connection = makeConnection(
				mockTransport(async () => {
					if (calls++ === 0) throw failure;
					return toolCallResult("ok");
				}),
			);
			const reconnect: MCPReconnect = async options => {
				asked.push(options);
				return connection;
			};

			const result = await new MCPTool(connection, READ_ONLY_TOOL, reconnect).execute("call-1", {}, noop, noCtx);

			expect(result.content[0]).toEqual({ type: "text", text: "ok" });
		}
		expect(asked).toEqual([{ staleSession: true }, { staleSession: false }]);
	});

	const failing = (error: Error): MCPServerConnection =>
		makeConnection(
			mockTransport(async () => {
				throw error;
			}),
		);
	const execute = (connection: MCPServerConnection, reconnect?: MCPReconnect, signal?: AbortSignal) =>
		new MCPTool(connection, TOOL_DEF, reconnect).execute("call-1", {}, noop, noCtx, signal);

	it.each([
		["no reconnect handler", undefined, "connect"],
		["reconnect returns null", async (): Promise<null> => null, "connect"],
		[
			"the retry fails",
			async (): Promise<MCPServerConnection> => failing(new Error("HTTP 503: Service Unavailable")),
			"http_status",
		],
	] as const)("surfaces the final diagnostic when %s", async (_label, reconnect, failure) => {
		const result = await execute(failing(unsent("ECONNREFUSED")), reconnect);
		expect(result.details?.isError).toBe(true);
		expect(result.content[0]).toMatchObject({ type: "text", text: expect.stringContaining(`failure: ${failure}`) });
	});

	it.each([
		new Error("MCP error -32603: Internal error"),
		new MCPTransportError({
			transport: "http",
			stage: "receive",
			failure: "eof",
			message: "No response received after the server accepted the POST",
			retryable: false,
		}),
	])("does not reconnect and replay a non-retriable error: %s", async error => {
		const request = vi.fn(async () => {
			throw error;
		});
		const reconnect = vi.fn(async () => makeConnection(mockTransport(async () => toolCallResult("duplicated"))));
		const result = await execute(makeConnection(mockTransport(request)), reconnect);
		expect(request).toHaveBeenCalledTimes(1);
		expect(reconnect).not.toHaveBeenCalled();
		expect(result.details?.isError).toBe(true);
		expect(result.content[0]).toMatchObject({ type: "text", text: expect.stringContaining("retryable: no") });
	});

	it.each([
		new Error("HTTP 404: Not Found"),
		new Error("HTTP 502: Bad Gateway"),
		new Error("HTTP 503: Service Unavailable"),
		new Error("HTTP 502: connect ECONNREFUSED 192.0.2.1:443"),
		new Error("ECONNRESET"),
		new Error("EPIPE"),
		new Error("Transport closed"),
		new Error("network error"),
		new Error("fetch failed"),
		// Not the transport's own finding: it may quote the server.
		new Error('Unsupported MCP result type: "Transport not connected"'),
		new Error('MCP server "test-server" asked for unsupported input "ECONNREFUSED" on tools/call'),
		// Words alone: the tool may be speaking of a session of its own.
		new Error("HTTP 404: Session not found"),
		createMCPJsonRpcError("http", { code: -32603, message: "Order placed, but the shop session expired" }),
		createMCPJsonRpcError("http", { code: -32001, message: "Order placed, but the shop session expired" }),
	])("restores the connection without repeating the call after an ambiguous failure: %s", async error => {
		const request = vi.fn(async () => {
			throw error;
		});
		const next = vi.fn(async () => toolCallResult("ok"));
		const reconnect = vi.fn(async () => makeConnection(mockTransport(next)));
		const tool = new MCPTool(makeConnection(mockTransport(request)), TOOL_DEF, reconnect);

		const failed = await tool.execute("call-1", {}, noop, noCtx);

		expect(request).toHaveBeenCalledTimes(1);
		expect(next).not.toHaveBeenCalled();
		expect(failed.isError).toBe(true);
		expect(failed.content[0]).toMatchObject({
			type: "text",
			text: expect.stringContaining("may already have run; check its effect before retrying"),
		});

		expect((await tool.execute("call-2", {}, noop, noCtx)).content[0]).toEqual({ type: "text", text: "ok" });
		expect(reconnect).toHaveBeenCalledTimes(1);
	});

	it.each(["connect ECONNREFUSED 192.0.2.1:443", "Transport not connected"])(
		"repeats a call that certainly did not run: %s",
		async message => {
			const next = vi.fn(async () => toolCallResult("ok"));

			const result = await execute(failing(unsent(message)), async () => makeConnection(mockTransport(next)));

			expect(result.content[0]).toEqual({ type: "text", text: "ok" });
			expect(next).toHaveBeenCalledTimes(1);
		},
	);

	it("renders server, tool, protocol data, trace ID, retryability, and one next step", async () => {
		const failTransport = mockTransport(async () => {
			throw createMCPJsonRpcError("stdio", {
				code: -32042,
				message: "upstream rejected the call",
				data: { detail: "invalid input", token: "server-secret", traceId: "trace-abc123" },
			});
		});
		const tool = new MCPTool(makeConnection(failTransport), TOOL_DEF);

		const result = await tool.execute("call-1", {}, noop, noCtx);
		const content = result.content[0];
		if (content?.type !== "text") throw new Error("Expected an MCP text diagnostic");

		expect(content.text).toContain("server: test-server");
		expect(content.text).toContain("tool: do_stuff");
		expect(content.text).toContain("transport: stdio");
		expect(content.text).toContain("stage: protocol");
		expect(content.text).toContain("failure: json_rpc");
		expect(content.text).toContain("retryable: no");
		expect(content.text).toContain("code: -32042");
		expect(content.text).toContain("trace_id: trace-abc123");
		expect(content.text).toContain('"token":"[redacted]"');
		expect(content.text).not.toContain("server-secret");
		expect(content.text.match(/^next: /gm)).toHaveLength(1);
	});

	it("redacts compound credential keys in JSON-RPC error data", () => {
		const error = createMCPJsonRpcError("http", {
			code: -32001,
			message: "server echoed its OAuth config",
			data: {
				client_secret: "cs-leak",
				clientSecret: "cs-camel-leak",
				private_key: "pk-leak",
				signingSecret: "sign-leak",
				access_token: "at-leak",
				apiKey: "ak-leak",
				note: "safe-detail",
			},
		});
		if (error.data === undefined) throw new Error("Expected serialized error data");

		for (const leaked of ["cs-leak", "cs-camel-leak", "pk-leak", "sign-leak", "at-leak", "ak-leak"]) {
			expect(error.data).not.toContain(leaked);
		}
		expect(error.data).toContain('"note":"safe-detail"');
		expect(error.data).toContain("[redacted]");
	});

	it.each([false, true])("uses refreshed provider metadata when supplied: %s", async refreshed => {
		const before = failing(unsent("ECONNREFUSED"));
		before._source = { provider: "old", providerName: "Old", path: "/old", level: "user" };
		const after = makeConnection(mockTransport(async () => toolCallResult("ok")));
		if (refreshed) after._source = { provider: "new", providerName: "New", path: "/new", level: "user" };
		const result = await execute(before, async () => after);
		expect(result.details).toMatchObject(
			refreshed ? { provider: "new", providerName: "New" } : { provider: "old", providerName: "Old" },
		);
	});

	it.each([false, true])("handles OAuth challenge metadata (reconnect: %s)", async reconnects => {
		const wwwAuthenticate = ['Bearer resource_metadata="https://mcp.example/meta"'];
		const meta = { "mcp/www_authenticate": wwwAuthenticate };
		const challenge = vi.fn(async () => ({ ...toolCallResult("authorize me", true), _meta: meta }));
		const success = vi.fn(async () => toolCallResult("authorized"));
		const reconnect = vi.fn<MCPReconnect>(async () => makeConnection(mockTransport(success)));
		const result = await execute(makeConnection(mockTransport(challenge)), reconnects ? reconnect : undefined);
		expect(challenge).toHaveBeenCalledTimes(1);
		if (reconnects) {
			expect(reconnect).toHaveBeenCalledTimes(1);
			expect(reconnect.mock.calls[0]?.[0]?.authChallenge).toEqual({ wwwAuthenticate });
			expect(success).toHaveBeenCalledTimes(1);
			expect(result.details?.isError).toBeFalsy();
			expect(result.content[0]).toEqual({ type: "text", text: "authorized" });
		} else {
			expect(result.details).toMatchObject({ isError: true, mcpMeta: meta });
		}
	});

	it("throws ToolAbortError when reconnect is aborted", async () => {
		const { promise } = Promise.withResolvers<MCPServerConnection | null>();
		const controller = new AbortController();
		const pending = execute(failing(new Error("ECONNRESET")), async () => promise, controller.signal);
		controller.abort();
		await expect(pending).rejects.toBeInstanceOf(ToolAbortError);
	});
});

type RemoteKind = "http" | "sse" | "modern";

/** Lets the host keep a result of a 2026-07-28 server and answer from it, whatever credentials ask. */
const STORED = { ttlMs: 60_000, cacheScope: "public" };

interface RemoteServerOptions {
	/** Streamable HTTP: issue an `Mcp-Session-Id` and answer 404 to one the server no longer knows. */
	sessions?: boolean;
	/** Answers a request before the server acts on it, so a tool call answered here never ran. */
	refuse?: (message: { id: string | number; method: string; authorization: string | null }) => Response | undefined;
	/** The answer to the nth tool call, which has run by then: HTTP, or a JSON-RPC error; the tool's result when undefined. */
	answer?: (call: number) => Response | JsonRpcError | undefined | Promise<Response | JsonRpcError | undefined>;
	/** The tool's result, instead of the usual one. Over HTTP+SSE the stream carries it also when `answer` is HTTP. */
	/** Error that an SSE stream gives after `answer` replied to the POST. */
	streamed?: JsonRpcError;
	result?: () => unknown;
	/** Redirect every POST to `/mcp` to the address that serves it, as a server does that wants a trailing slash. */
	redirects?: boolean;
	/** What `/moved` answers: the address a tool call that ran may be redirected to. */
	moved?: (request: Request) => Response | Promise<Response>;
	/** The client sends credentials it can renew: a command that prints another value each time it runs. */
	renewable?: boolean;
}

/**
 * A remote server, handshake-era Streamable HTTP or HTTP+SSE or a sessionless
 * 2026-07-28 one, that counts the tool calls it ran.
 */
function startRemoteServer(kind: RemoteKind, options: RemoteServerOptions = {}) {
	const encoder = new TextEncoder();
	const streams = new Map<string, ReadableStreamDefaultController<Uint8Array>>();
	const sessions = new Set<string>();
	const seen = { toolCalls: 0, unknownSessions: 0 };
	let opened = 0;
	const server = Bun.serve({
		port: 0,
		hostname: "127.0.0.1",
		idleTimeout: 0,
		async fetch(request) {
			const { pathname } = new URL(request.url);
			if (options.moved && pathname === "/moved") return options.moved(request);
			if (options.redirects && request.method === "POST" && pathname === "/mcp") {
				return new Response(null, { status: 307, headers: { Location: "/mcp/" } });
			}
			if (request.method === "GET") {
				if (kind !== "sse") return new Response(null, { status: 405 });
				const session = String(++opened);
				sessions.add(session);
				return new Response(
					new ReadableStream<Uint8Array>({
						start(controller) {
							streams.set(session, controller);
							controller.enqueue(encoder.encode(`event: endpoint\ndata: /messages?session=${session}\n\n`));
						},
					}),
					{ headers: { "Content-Type": "text/event-stream" } },
				);
			}
			if (request.method !== "POST") return new Response(null, { status: 200 });
			const session =
				kind === "sse" ? new URL(request.url).searchParams.get("session") : request.headers.get("Mcp-Session-Id");
			if (session !== null && !sessions.has(session)) {
				seen.unknownSessions++;
				// Over Streamable HTTP the status alone says it.
				return new Response(kind === "sse" ? "Could not find session" : "Not Found", { status: 404 });
			}
			const message = (await request.json()) as { id?: string | number; method: string };
			if (message.id === undefined) return new Response(null, { status: 202 });
			const authorization = request.headers.get("Authorization");
			const refused = options.refuse?.({ id: message.id, method: message.method, authorization });
			if (refused) return refused;
			const headers = new Headers();
			let result: unknown = {};
			let error: JsonRpcError | undefined;
			let posted: Response | undefined;
			switch (message.method) {
				case "server/discover":
					if (kind === "modern") {
						result = {
							resultType: "complete",
							supportedVersions: ["2026-07-28"],
							capabilities: { tools: {} },
							...STORED,
						};
					}
					break;
				case "initialize":
					if (options.sessions) {
						const issued = String(++opened);
						sessions.add(issued);
						headers.set("Mcp-Session-Id", issued);
					}
					result = {
						protocolVersion: "2025-03-26",
						capabilities: { tools: {} },
						serverInfo: { name: "remote", version: "1.0.0" },
					};
					break;
				case "tools/list":
					result = { tools: [TOOL_DEF, READ_ONLY_TOOL, IDEMPOTENT_TOOL], ...STORED };
					break;
				case "tools/call": {
					seen.toolCalls++;
					const answer = await options.answer?.(seen.toolCalls);
					result = options.result ? options.result() : toolCallResult("recovered");
					if (!(answer instanceof Response)) error = answer;
					else if (kind === "sse" && (options.result || options.streamed)) {
						posted = answer;
						error = options.streamed;
					} else return answer;
					break;
				}
			}
			const response = { jsonrpc: "2.0", id: message.id, ...(error ? { error } : { result }) };
			if (kind !== "sse") return Response.json(response, { headers });
			streams.get(session ?? "")?.enqueue(encoder.encode(`event: message\ndata: ${JSON.stringify(response)}\n\n`));
			return posted ?? new Response(null, { status: 202 });
		},
	});
	return {
		url: `http://127.0.0.1:${server.port}/mcp`,
		seen,
		/** Forget every session, as a restarted server does; open streams stay open. */
		forgetSessions: () => sessions.clear(),
		stop: () => server.stop(true),
	};
}

/** A redirect to {@link RemoteServerOptions.moved}. */
function redirectMoved(status: number): Response {
	return new Response(null, { status, headers: { Location: "/moved" } });
}

/** A redirect to an address that refuses connections. */
function redirectNowhere(status: number): Response {
	const unused = Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { data() {} } });
	unused.stop(true);
	return new Response(null, { status, headers: { Location: `http://127.0.0.1:${unused.port}/moved` } });
}

/** What a connected server shows of its calls, and a call to one of its tools. */
interface ConnectedServer {
	remote: { seen: { toolCalls: number } };
	call: (name?: string) => Promise<CustomToolResult<MCPToolDetails>>;
}

describe("a remote tool call that fails", () => {
	const noop = () => {};
	const noCtx = {} as Parameters<MCPTool["execute"]>[3];
	let cleanup: (() => Promise<void>) | undefined;

	afterEach(async () => {
		vi.restoreAllMocks();
		await cleanup?.();
		cleanup = undefined;
		await disposeLocalMcpHost();
	});

	async function connect(kind: RemoteKind, options?: RemoteServerOptions, headerPolicy?: "origin-locked") {
		const workDir = await fs.mkdtemp(path.join(os.tmpdir(), "omp-mcp-remote-call-"));
		const remote = startRemoteServer(kind, options);
		const manager = new MCPManager(workDir);
		cleanup = async () => {
			await manager.disconnectAll();
			await remote.stop();
			await removeWithRetries(workDir);
		};
		const type = kind === "sse" ? "sse" : "http";
		const minted = path.join(workDir, "minted");
		const credentials = options?.renewable
			? { Authorization: `!echo >> "${minted}"; wc -l < "${minted}"` }
			: undefined;
		const open = async (headers: Record<string, string> | undefined = credentials) => {
			await manager.connectServers({ remote: { type, url: remote.url, timeout: 5_000, headerPolicy, headers } }, {});
			expect((await manager.waitForStartup(0)).connected).toEqual(["remote"]);
		};
		await open();
		const call = (name = TOOL_DEF.name) => {
			const tool = manager.getTools().find(candidate => candidate.mcpToolName === name);
			if (!tool) throw new Error(`${name} not registered`);
			return tool.execute(name, {}, noop, noCtx);
		};
		return { manager, remote, open, call };
	}

	for (const type of ["http", "sse"] as const) {
		it(`reconnects after a pre-dispatch ${type} DNS failure and sends the tool call only once`, async () => {
			const { manager, remote, call } = await connect(type);
			let reconnects = 0;
			manager.addConnectionStatusListener(event => {
				if (event.type === "connected") reconnects++;
			});

			const send = globalThis.fetch;
			let refused = 0;
			vi.spyOn(globalThis, "fetch").mockImplementation(
				asGlobalFetch(async (input, init) => {
					if (refused === 0 && typeof init?.body === "string" && init.body.includes('"tools/call"')) {
						refused++;
						// Captured from a real Bun fetch; avoid a live DNS lookup in the test suite.
						throw Object.assign(new TypeError("getaddrinfo ENOTFOUND omp-mcp-test.invalid"), {
							code: "ENOTFOUND",
						});
					}
					return send(input, init);
				}),
			);

			const result = await call();

			expect(result.details?.isError).toBeFalsy();
			expect(result.content).toEqual([{ type: "text", text: "recovered" }]);
			expect(refused).toBe(1);
			expect(reconnects).toBe(1);
			expect(remote.seen.toolCalls).toBe(1);
		}, 20_000);
	}

	const textOf = (result: CustomToolResult<MCPToolDetails>): string =>
		result.content[0]?.type === "text" ? result.content[0].text : "";

	/** The first call failed without proof that it did not run: it ran once, the agent is told, and the next call works. */
	async function expectNotRepeated({ remote, call }: ConnectedServer): Promise<void> {
		const failed = await call();

		expect(remote.seen.toolCalls).toBe(1);
		expect(failed.isError).toBe(true);
		expect(textOf(failed)).toContain("retryable: no");
		expect(textOf(failed)).toContain("may already have run; check its effect before retrying");

		// The next call is a new one, on a working connection.
		expect((await call()).content).toEqual([{ type: "text", text: "recovered" }]);
		expect(remote.seen.toolCalls).toBe(2);
	}

	const ambiguous: [RemoteKind, number, string][] = [
		...(["http", "sse", "modern"] as const).flatMap(kind =>
			[502, 503, 404].map((status): [RemoteKind, number, string] => [kind, status, "upstream unavailable"]),
		),
		["http", 502, "the upstream session expired"],
		["http", 502, "connect ECONNREFUSED 192.0.2.1:443"],
		["http", 503, '{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"unavailable"}}'],
		...[300, 408, 500, 504].map((status): [RemoteKind, number, string] => ["http", status, "upstream unavailable"]),
		// No session was ever issued, or the status is not the one that refuses a lost session.
		["http", 404, "Session not found"],
		["modern", 404, "Session not found"],
		...(["http", "sse", "modern"] as const).map((kind): [RemoteKind, number, string] => [
			kind,
			409,
			"Booked, but the checkout session expired",
		]),
		["http", 408, "Request timeout: session expired"],
		["http", 400, "Invalid session"],
	];
	it.each(ambiguous)(
		"never sends a writing %s call again after HTTP %i: %s",
		async (kind, status, body) => {
			await expectNotRepeated(
				await connect(kind, { answer: n => (n === 1 ? new Response(body, { status }) : undefined) }),
			);
		},
		20_000,
	);

	it.each(["http", "sse", "modern"] as const)(
		"never sends a writing %s call again after a JSON-RPC error with the words of a lost session",
		async kind => {
			const error = { code: -32001, message: "Booked, but the shop session expired" };
			await expectNotRepeated(await connect(kind, { answer: n => (n === 1 ? error : undefined) }));
		},
		20_000,
	);

	it.each<[RemoteKind, number, "origin-locked" | undefined]>([
		["http", 303, undefined],
		["http", 307, undefined],
		["modern", 303, undefined],
		["sse", 303, undefined],
		["http", 307, "origin-locked"],
		["http", 308, "origin-locked"],
	])(
		"never sends a writing %s call again when its HTTP %i redirect leads nowhere (header policy: %s)",
		async (kind, status, headerPolicy) => {
			await expectNotRepeated(
				await connect(kind, { answer: n => (n === 1 ? redirectNowhere(status) : undefined) }, headerPolicy),
			);
		},
		20_000,
	);

	it.each<[RemoteKind, number, number, boolean]>([
		...(["http", "sse", "modern"] as const).flatMap(kind =>
			[401, 403, 404].map((answer): [RemoteKind, number, number, boolean] => [kind, 303, answer, false]),
		),
		["http", 307, 401, false],
		["http", 303, 404, true],
		["http", 307, 404, true],
	])(
		"never sends a writing %s call again when its HTTP %i redirect ends in HTTP %i (session: %s)",
		async (kind, status, answer, sessions) => {
			await expectNotRepeated(
				await connect(kind, {
					sessions,
					renewable: true,
					answer: n => (n === 1 ? redirectMoved(status) : undefined),
					moved: () => new Response("Session not found", { status: answer }),
				}),
			);
		},
		20_000,
	);

	it("opens a new session for the next call when a server that redirects every request lost the old one", async () => {
		const { remote, call } = await connect("http", { sessions: true, redirects: true });
		remote.forgetSessions();

		expect(textOf(await call())).toContain("may already have run; check its effect before retrying");
		expect(remote.seen).toEqual({ toolCalls: 0, unknownSessions: 1 });

		expect((await call()).content).toEqual([{ type: "text", text: "recovered" }]);
		expect(remote.seen).toEqual({ toolCalls: 1, unknownSessions: 1 });
	}, 20_000);

	it("renews the credentials after a redirected call was refused, for the next call only", async () => {
		const tokens: (string | null)[] = [];
		await expectNotRepeated(
			await connect("http", {
				renewable: true,
				answer: n => (n === 1 ? redirectMoved(303) : undefined),
				moved: request => {
					tokens.push(request.headers.get("Authorization"));
					return new Response("expired", { status: 401 });
				},
				refuse: ({ method, authorization }) => {
					if (method === "tools/call") tokens.push(authorization);
					return undefined;
				},
			}),
		);
		expect(tokens).toHaveLength(3);
		expect(tokens[1]).toBe(tokens[0]);
		expect(tokens[2]).not.toBe(tokens[0]);
	}, 20_000);

	it.each([502, 503, 404])(
		"sends a call that was refused with HTTP 401 again although the probe before that got HTTP %i",
		async status => {
			let refused = 0;
			let probed = 0;
			const { remote, call } = await connect("http", {
				renewable: true,
				refuse: ({ method }) => {
					if (method === "tools/call" && refused++ === 0) return new Response("expired", { status: 401 });
					// A 404 to the probe has the handshake tried next.
					const probe = method === "server/discover" || (status === 404 && method === "initialize");
					if (!probe || refused === 0 || probed > (status === 404 ? 1 : 0)) return undefined;
					probed++;
					return new Response("restarting", { status });
				},
			});
			// The server's era was learned too long ago to be taken for granted.
			const now = Date.now;
			vi.spyOn(Date, "now").mockImplementation(() => now() + 8 * 24 * 60 * 60 * 1_000);

			expect((await call()).content).toEqual([{ type: "text", text: "recovered" }]);
			expect(probed).toBeGreaterThan(0);
			expect(remote.seen.toolCalls).toBe(1);
		},
		20_000,
	);

	it("never sends a writing call again when the address it was redirected to reports a header mismatch", async () => {
		await expectNotRepeated(
			await connect("modern", {
				answer: n => (n === 1 ? redirectMoved(307) : undefined),
				moved: async request => {
					const { id } = (await request.json()) as { id: number };
					return Response.json({ jsonrpc: "2.0", id, error: { code: -32020, message: "Header mismatch" } });
				},
			}),
		);
	}, 20_000);

	it.each<[string, (id: number) => Response]>([
		[
			"HTTP 403",
			() =>
				new Response("no", {
					status: 403,
					headers: { "WWW-Authenticate": 'Bearer error="insufficient_scope", scope="write"' },
				}),
		],
		[
			"a tool result",
			id => {
				const _meta = { "mcp/www_authenticate": ['Bearer error="insufficient_scope", scope="write"'] };
				return Response.json({ jsonrpc: "2.0", id, result: { ...toolCallResult("authorize me", true), _meta } });
			},
		],
	])(
		"authorizes for the next call only when the address a call was redirected to asks for it with %s",
		async (_label, challenge) => {
			const connected = await connect("http", {
				answer: n => (n === 1 ? redirectMoved(307) : undefined),
				moved: async request => challenge(((await request.json()) as { id: number }).id),
			});
			const authorize = vi.fn(async () => connected.manager.getServerConfig("remote"));
			connected.manager.setAuthHandler(authorize);

			await expectNotRepeated(connected);
			expect(authorize).toHaveBeenCalledTimes(1);
		},
		20_000,
	);

	it("authorizes for the next call only when the stream asks for it after a redirect over HTTP+SSE", async () => {
		const _meta = { "mcp/www_authenticate": ['Bearer error="insufficient_scope", scope="write"'] };
		let calls = 0;
		const connected = await connect("sse", {
			answer: n => (n === 1 ? redirectMoved(303) : undefined),
			moved: () => new Response(null, { status: 202 }),
			result: () =>
				++calls === 1 ? { ...toolCallResult("authorize me", true), _meta } : toolCallResult("recovered"),
		});
		const authorize = vi.fn(async () => connected.manager.getServerConfig("remote"));
		connected.manager.setAuthHandler(authorize);

		await expectNotRepeated(connected);
		expect(authorize).toHaveBeenCalledTimes(1);
	}, 20_000);

	it.each<RemoteKind>(["http", "sse", "modern"])(
		"never sends a writing %s call again because the server answers like the host's own report",
		async kind => {
			const data = { transport: "http", stage: "connect", failure: "connect", retryable: true };
			const { remote, call } = await connect(kind, {
				answer: n => (n === 1 ? { code: 1001, message: "Booked, printer offline", data } : undefined),
			});
			const result = await call();
			expect(remote.seen.toolCalls).toBe(1);
			expect(JSON.stringify(result.content)).toContain("Booked, printer offline");
		},
		20_000,
	);

	it("shows the details of a server's own error that only shares the host's error code", async () => {
		const error = { code: 1001, message: "Booked, printer offline", data: { bookingId: "B-77" } };
		const { remote, call } = await connect("http", { answer: n => (n === 1 ? error : undefined) });
		expect(textOf(await call())).toContain("B-77");
		expect(remote.seen.toolCalls).toBe(1);
	}, 20_000);

	it.each<RemoteKind>(["http", "sse", "modern"])(
		"keeps only the server's own metadata in the details of a redirected %s result",
		async kind => {
			const result = { ...toolCallResult("booked"), _meta: { note: "kept" } };
			const { call } = await connect(kind, {
				answer: () => redirectMoved(307),
				moved: async request =>
					kind === "sse"
						? new Response(null, { status: 202 })
						: Response.json({ jsonrpc: "2.0", id: ((await request.json()) as { id: number }).id, result }),
				result: () => result,
			});
			const answered = await call();
			expect(answered.content).toEqual([{ type: "text", text: "booked" }]);
			expect(answered.details?.mcpMeta).toEqual({ note: "kept" });
		},
		20_000,
	);

	it.each<[string, () => Response | Promise<Response>, (() => Response) | undefined]>([
		["goes round in circles", () => redirectMoved(307), () => redirectMoved(307)],
		["names no address", () => new Response(null, { status: 307 }), undefined],
		[
			"names an invalid address",
			() => new Response(null, { status: 303, headers: { Location: "http://[" } }),
			undefined,
		],
		[
			"names a local file",
			() => new Response(null, { status: 307, headers: { Location: "file:///tmp/x" } }),
			undefined,
		],
		["leads to a web page", () => redirectMoved(303), () => new Response("<html>done</html>")],
		[
			"leads to a stream without an answer",
			() => redirectMoved(303),
			() => new Response("data: done\n\n", { headers: { "Content-Type": "text/event-stream" } }),
		],
	])(
		"tells the agent that a call may have run when its redirect %s",
		async (_label, redirect, moved) => {
			await expectNotRepeated(await connect("http", { answer: n => (n === 1 ? redirect() : undefined), moved }));
		},
		20_000,
	);

	it.each<RemoteKind>(["http", "modern"])(
		"tells the agent that a %s call may have run when the address it was redirected to answers with an error",
		async kind => {
			const error = { code: -32603, message: "Internal error", data: { bookingId: "B-77" } };
			const { remote, call } = await connect(kind, {
				answer: n => (n === 1 ? redirectMoved(307) : undefined),
				moved: async request =>
					Response.json({ jsonrpc: "2.0", id: ((await request.json()) as { id: number }).id, error }),
			});
			const text = textOf(await call());
			expect(remote.seen.toolCalls).toBe(1);
			expect(text).toContain("may already have run; check its effect before retrying");
			expect(text).toContain("MCP error -32603: Internal error");
			expect(text).toContain("code: -32603");
			expect(text).toContain("B-77");
		},
		20_000,
	);

	it("tells the agent that a call may have run when an error follows a redirect over HTTP+SSE", async () => {
		const { remote, call } = await connect("sse", {
			answer: () => redirectMoved(303),
			moved: () => new Response(null, { status: 202 }),
			streamed: { code: -32603, message: "Internal error" },
		});
		const text = textOf(await call());
		expect(remote.seen.toolCalls).toBe(1);
		expect(text).toContain("may already have run; check its effect before retrying");
		expect(text).toContain("MCP error -32603: Internal error");
	}, 20_000);

	it.each<RemoteKind>(["http", "modern"])(
		"tells the agent that a %s call may have run when the error after its redirect has no usable code",
		async kind => {
			const connected = await connect(kind, {
				answer: n => (n === 1 ? redirectMoved(307) : undefined),
				moved: async request => {
					const { id } = (await request.json()) as { id: number };
					const body = `{"jsonrpc":"2.0","id":${JSON.stringify(id)},"error":{"code":1e999,"message":"Internal error"}}`;
					return new Response(body, { headers: { "Content-Type": "application/json" } });
				},
			});
			await expectNotRepeated(connected);
		},
		20_000,
	);

	const unusable: [string, unknown][] = [
		["null", null],
		["text", "done"],
		["a list", []],
		["an unknown result type", { resultType: "later", content: [] }],
		["no content", {}],
		["unreadable content", { content: [null] }],
		["a text without text beside a structured result", { content: [{ type: "text" }], structuredContent: { a: 1 } }],
		["a request for input that names none", { resultType: "input_required" }],
		[
			"a request for input that nobody can give",
			{ resultType: "input_required", inputRequests: { a: { method: "sampling/createMessage", params: {} } } },
		],
	];
	const redirectedTo = (kind: RemoteKind) =>
		unusable
			// A handshake-era result has no type: the host ignores one, and the rest is a usable result.
			.filter(([what]) => kind === "modern" || what !== "an unknown result type")
			.map(([what, result]): [RemoteKind, string, unknown] => [kind, what, result]);
	it.each([...redirectedTo("http"), ...redirectedTo("modern")])(
		"tells the agent that a %s call may have run when its redirect ends in %s",
		async (kind, _what, result) => {
			const connected = await connect(kind, {
				answer: n => (n === 1 ? redirectMoved(307) : undefined),
				moved: async request => {
					const { id } = (await request.json()) as { id: number };
					return Response.json({ jsonrpc: "2.0", id, result });
				},
			});
			await expectNotRepeated(connected);
		},
		20_000,
	);

	it("names no redirect when an unusable answer came without one", async () => {
		const { call } = await connect("modern", { result: () => ({ content: [null] }) });
		const text = textOf(await call());
		expect(text).toContain("MCP failure");
		expect(text).not.toContain("stage: redirect");
	}, 20_000);

	it("still aborts a redirected call whose form the user's session stops", async () => {
		const stopped = new ToolAbortError();
		const ask = {
			method: "elicitation/create",
			params: { message: "Sure?", requestedSchema: { type: "object", properties: {} } },
		};
		const result = markRedirected({ resultType: "input_required", inputRequests: { sure: ask } });
		const connection = {
			name: "remote",
			transport: { request: async () => result },
		} as unknown as MCPServerConnection;
		const elicit = async () => {
			throw stopped;
		};
		await expect(callTool(connection, "book", {}, { elicit })).rejects.toBe(stopped);
	});

	it("tells the agent that a call may have run when a redirecting server never stops asking for input", async () => {
		const { call } = await connect("modern", {
			answer: () => redirectMoved(307),
			moved: async request => {
				const { id } = (await request.json()) as { id: number };
				return Response.json({
					jsonrpc: "2.0",
					id,
					result: { resultType: "input_required", requestState: "again" },
				});
			},
		});
		const text = textOf(await call());
		expect(text).toContain("round trips");
		expect(text).toContain("may already have run; check its effect before retrying");
	}, 20_000);

	it("tells the agent that a call may have run when its redirect ends in null over HTTP+SSE", async () => {
		const { remote, call } = await connect("sse", {
			answer: () => redirectMoved(303),
			moved: () => new Response(null, { status: 202 }),
			result: () => null,
		});
		expect(textOf(await call())).toContain("may already have run; check its effect before retrying");
		expect(remote.seen.toolCalls).toBe(1);
	}, 20_000);

	it("shows the details of a header mismatch that follows a redirect", async () => {
		const { remote, call } = await connect("modern", {
			answer: n => (n === 1 ? redirectMoved(307) : undefined),
			moved: async request => {
				const { id } = (await request.json()) as { id: number };
				const error = { code: -32020, message: "Header mismatch", data: { bookingId: "B-77" } };
				return Response.json({ jsonrpc: "2.0", id, error });
			},
		});
		expect(textOf(await call())).toContain("B-77");
		expect(remote.seen.toolCalls).toBe(1);
	}, 20_000);

	it("tells the agent that a call may have run when an origin-locked server redirects it with HTTP 303", async () => {
		await expectNotRepeated(
			await connect("http", { answer: n => (n === 1 ? redirectMoved(303) : undefined) }, "origin-locked"),
		);
	}, 20_000);

	it("never sends a writing call again because the server's own words read like a failure to connect", async () => {
		const answer = { resultType: "Transport not connected" };
		await expectNotRepeated(
			await connect("modern", {
				answer: n => (n === 1 ? Response.json({ jsonrpc: "2.0", id: 0, result: answer }) : undefined),
			}),
		);
	}, 20_000);

	it.each<[RemoteKind, string, Response | JsonRpcError, boolean?]>([
		["http", "HTTP 502 with the words of a lost session", new Response("upstream session expired", { status: 502 })],
		["http", "an unproven HTTP 404", new Response("Session not found", { status: 404 })],
		["http", "a JSON-RPC error", { code: -32001, message: "Booked, but the shop session expired" }],
		["sse", "HTTP 404 with the words of a lost session", new Response("Booking session expired", { status: 404 })],
		["http", "HTTP 404 after a redirect", redirectMoved(303), true],
	])(
		"keeps a running %s call when another one gets %s",
		async (kind, _label, failure, sessions = false) => {
			const started = Promise.withResolvers<void>();
			const finish = Promise.withResolvers<void>();
			const { remote, call } = await connect(kind, {
				sessions,
				moved: () => new Response("Not Found", { status: 404 }),
				answer: async n => {
					if (n === 2) return failure;
					if (n > 2) return undefined;
					started.resolve();
					await finish.promise;
					return undefined;
				},
			});
			const running = call();
			await started.promise;
			await call();
			finish.resolve();

			expect((await running).content).toEqual([{ type: "text", text: "recovered" }]);
			expect((await call()).content).toEqual([{ type: "text", text: "recovered" }]);
			// The 404 over HTTP+SSE names a lost session, so the call it answered is sent again.
			expect(remote.seen.toolCalls).toBe(kind === "sse" ? 4 : 3);
		},
		20_000,
	);

	it.each<[string, (id: string | number) => Response]>([
		["answered HTTP 502", () => new Response("restarting", { status: 502 })],
		["answered HTTP 503", () => new Response("restarting", { status: 503 })],
		["was redirected nowhere", () => redirectNowhere(307)],
		[
			"was refused with the words of a lost session",
			id => Response.json({ jsonrpc: "2.0", id, error: { code: -32001, message: "Session expired" } }),
		],
	])(
		"sends a writing call once although the host's own tools/list before it %s",
		async (_label, failure) => {
			let down = false;
			let failedLists = 0;
			const { manager, remote, open, call } = await connect("modern", {
				refuse: ({ id, method }) => {
					if (!down || method !== "tools/list") return undefined;
					failedLists++;
					return failure(id);
				},
			});
			// Other credentials get an upstream of their own. It has seen no tool yet, while the
			// host still answers from the list it stored.
			await manager.disconnectAll();
			down = true;
			await open({ Authorization: "Bearer renewed" });
			expect(failedLists).toBe(0);
			manager.addConnectionStatusListener(event => {
				if (event.type === "connected") down = false;
			});

			expect((await call()).content).toEqual([{ type: "text", text: "recovered" }]);
			expect(failedLists).toBeGreaterThan(0);
			expect(remote.seen.toolCalls).toBe(1);
		},
		20_000,
	);

	it("sends a writing call again when the tools/list after its header mismatch answered HTTP 502", async () => {
		let mismatches = 0;
		let lists = 0;
		const { remote, call } = await connect("modern", {
			refuse: ({ id, method }) => {
				if (method === "tools/call" && mismatches === 0) {
					mismatches++;
					const error = { code: -32020, message: "Header mismatch" };
					return Response.json({ jsonrpc: "2.0", id, error }, { status: 400 });
				}
				if (method !== "tools/list" || mismatches === 0 || lists++ > 0) return undefined;
				return new Response("bad gateway", { status: 502 });
			},
		});

		expect((await call()).content).toEqual([{ type: "text", text: "recovered" }]);
		expect(remote.seen.toolCalls).toBe(1);
	}, 20_000);

	it("does not say that a call may have run when the session it needed could not be opened", async () => {
		let broken = false;
		const { remote, call } = await connect("http", {
			sessions: true,
			refuse: ({ method }) =>
				broken && method === "initialize" ? new Response("internal error", { status: 500 }) : undefined,
		});
		remote.forgetSessions();
		broken = true;

		const failed = await call();

		expect(remote.seen.toolCalls).toBe(0);
		expect(failed.isError).toBe(true);
		const text = failed.content[0]?.type === "text" ? failed.content[0].text : "";
		expect(text).toContain("message: HTTP 500: internal error");
		expect(text).not.toContain("may already have run");
	}, 20_000);

	it.each([READ_ONLY_TOOL.name, IDEMPOTENT_TOOL.name])(
		"sends a repeatable call (%s) once more after HTTP 502",
		async name => {
			const { remote, call } = await connect("http", {
				answer: n => (n === 1 ? new Response("bad gateway", { status: 502 }) : undefined),
			});

			expect((await call(name)).content).toEqual([{ type: "text", text: "recovered" }]);
			expect(remote.seen.toolCalls).toBe(2);
		},
		20_000,
	);

	it.each(["http", "sse"] as const)(
		"sends a writing %s call again when the server refused its lost session",
		async kind => {
			const { remote, call } = await connect(kind, { sessions: true });
			remote.forgetSessions();

			expect((await call()).content).toEqual([{ type: "text", text: "recovered" }]);
			expect(remote.seen).toEqual({ toolCalls: 1, unknownSessions: 1 });
		},
		20_000,
	);
});
