import { afterEach, describe, expect, it } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import type { McpRemoteSpec } from "@lina-agent-runtime/coding-agent/mcp/host/contract";
import { setGeneratedHeader } from "@lina-agent-runtime/coding-agent/mcp/host/header-policy";
import { HttpUpstream } from "@lina-agent-runtime/coding-agent/mcp/host/http-upstream";
import { rejectionOf } from "../helpers/rejection";
import { httpSpec } from "./upstream-support";

const LOCALHOST_CERT = `-----BEGIN CERTIFICATE-----
MIIBjjCCATSgAwIBAgIUDqCmhiK21hvtyURmE/76OrsM3uAwCgYIKoZIzj0EAwIw
FDESMBAGA1UEAwwJbG9jYWxob3N0MB4XDTI2MTEwMjEwNTkxOVoXDTM2MTAzMDEw
NTkxOVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0D
AQcDQgAEqycvffwX7Io1d6iPMUwKxQKMmFNOM0W6y+TCsNEuO98eWw/wo0k77nu2
bP2xZKMnRIb6wbLzV13uKg2ecnx8/6NkMGIwHQYDVR0OBBYEFDaRMfwu47VwcmQv
Svy3fCJ4P1ZhMB8GA1UdIwQYMBaAFDaRMfwu47VwcmQvSvy3fCJ4P1ZhMA8GA1Ud
EwEB/wQFMAMBAf8wDwYDVR0RBAgwBocEfwAAATAKBggqhkjOPQQDAgNIADBFAiBl
xMSDtuVept0Bnxzruqh7mtsMb4X6VWHHWWDYXuS2pQIhAK/itPm9sIZz6Uyhc6gR
mGfVkPweGy4+kmJWjWPweYxl
-----END CERTIFICATE-----`;
const LOCALHOST_KEY = `-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQglg9cMDeqF3Fslium
RxInOHNKJEWlaNl7nE/8jR2bXVShRANCAASrJy99/BfsijV3qI8xTArFAoyYU04z
RbrL5MKw0S473x5bD/CjSTvue7Zs/bFkoydEhvrBsvNXXe4qDZ5yfHz/
-----END PRIVATE KEY-----`;

const servers: Bun.Server<undefined>[] = [];
const raw: Bun.TCPSocketListener[] = [];
const upstreams: HttpUpstream[] = [];

afterEach(async () => {
	for (const upstream of upstreams.splice(0)) await upstream.close();
	for (const server of servers.splice(0)) await server.stop(true);
	for (const listener of raw.splice(0)) listener.stop(true);
});

function serve(
	fetchHandler: (request: Request, server: Bun.Server<undefined>) => Response | Promise<Response>,
): Bun.Server<undefined> {
	const server = Bun.serve({ port: 0, fetch: fetchHandler });
	servers.push(server);
	return server;
}

async function rpcResult(request: Request): Promise<Response> {
	const body: unknown = await request.json();
	const id = body && typeof body === "object" && "id" in body ? body.id : null;
	return Response.json({ jsonrpc: "2.0", id, result: { ok: true } });
}

/**
 * A server that answers `/mcp` with a redirect carrying `head` (Latin-1, sent
 * byte for byte) and `body`, and everything else with a result.
 */
function serveRawRedirect(head: string, body = ""): { port: number; paths: string[] } {
	const paths: string[] = [];
	const listener = Bun.listen({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(socket, chunk) {
				const request = chunk.toString();
				paths.push(request.split(" ")[1]);
				const [status, headers, content] =
					paths.length === 1
						? ["307 Moved", head, body]
						: ["200 OK", "Content-Type: application/json\r\n", '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}'];
				const length = `Content-Length: ${content.length}\r\nConnection: close\r\n\r\n`;
				socket.end(Buffer.from(`HTTP/1.1 ${status}\r\n${headers}${length}${content}`, "latin1"));
			},
		},
	});
	raw.push(listener);
	return { port: listener.port, paths };
}

async function connected(url: string, overrides: Partial<McpRemoteSpec> = {}): Promise<HttpUpstream> {
	const upstream = new HttpUpstream({ ...httpSpec(url), ...overrides }, "legacy");
	upstreams.push(upstream);
	await upstream.connect();
	return upstream;
}

describe("setGeneratedHeader", () => {
	it("replaces an entry whose name differs only in case, so one value is sent", () => {
		const headers: Record<string, string> = { authorization: "Bearer configured", "X-A": "1" };

		setGeneratedHeader(headers, "Authorization", "Bearer generated");

		expect(headers).toEqual({ Authorization: "Bearer generated", "X-A": "1" });
	});
});

describe("header policy of a remote MCP upstream", () => {
	it("trusts a CA loaded after startup, for direct requests and for origin-locked redirects", async () => {
		const originalCa = Bun.env.NODE_EXTRA_CA_CERTS;
		const dir = await fs.mkdtemp(path.join(os.tmpdir(), "omp-mcp-ca-"));
		const caFile = path.join(dir, "ca.pem");
		const server = Bun.serve({
			port: 0,
			hostname: "127.0.0.1",
			tls: { cert: LOCALHOST_CERT, key: LOCALHOST_KEY },
			async fetch(request) {
				if (new URL(request.url).pathname === "/redirect") {
					return new Response(null, { status: 307, headers: { Location: "/mcp" } });
				}
				return rpcResult(request);
			},
		});
		try {
			delete Bun.env.NODE_EXTRA_CA_CERTS;
			const direct = await connected(`https://127.0.0.1:${server.port}/mcp`);
			expect(await rejectionOf(direct.request("tools/list"))).toMatchObject({ transport: "http", stage: "send" });

			await Bun.write(caFile, LOCALHOST_CERT);
			Bun.env.NODE_EXTRA_CA_CERTS = caFile;
			expect(await direct.request<unknown>("tools/list")).toEqual({ ok: true });

			const locked = await connected(`https://127.0.0.1:${server.port}/redirect`, { headerPolicy: "origin-locked" });
			expect(await locked.request<unknown>("tools/list")).toEqual({ ok: true });
		} finally {
			await server.stop(true);
			if (originalCa === undefined) delete Bun.env.NODE_EXTRA_CA_CERTS;
			else Bun.env.NODE_EXTRA_CA_CERTS = originalCa;
			await fs.rm(dir, { recursive: true, force: true });
		}
	});

	it("keeps the protocol's own headers when configured ones collide with them by casing", async () => {
		const received = Promise.withResolvers<Headers>();
		const server = serve(async request => {
			received.resolve(request.headers);
			return rpcResult(request);
		});
		const upstream = await connected(`http://127.0.0.1:${server.port}/mcp`, {
			headers: { "content-type": "text/plain", "x-tenant": "t" },
		});

		await upstream.request("tools/list");

		const headers = await received.promise;
		expect(headers.get("content-type")).toBe("application/json");
		expect(headers.get("x-tenant")).toBe("t");
	});

	it("follows a same-origin redirect with the configured headers when origin-locked", async () => {
		const received = Promise.withResolvers<Headers>();
		const server = serve(async (request, self) => {
			if (new URL(request.url).pathname === "/mcp") {
				return new Response(null, { status: 307, headers: { Location: `http://127.0.0.1:${self.port}/mcp2` } });
			}
			received.resolve(request.headers);
			return rpcResult(request);
		});
		const upstream = await connected(`http://127.0.0.1:${server.port}/mcp`, {
			headers: { "X-Tenant": "t" },
			headerPolicy: "origin-locked",
		});

		expect(await upstream.request<unknown>("tools/list")).toEqual({ ok: true });
		expect((await received.promise).get("x-tenant")).toBe("t");
	});

	it("drops the configured headers on a cross-origin redirect when origin-locked, keeping the protocol's own", async () => {
		const received = Promise.withResolvers<Headers>();
		const target = serve(async request => {
			received.resolve(request.headers);
			return rpcResult(request);
		});
		const origin = serve(
			async () => new Response(null, { status: 307, headers: { Location: `http://127.0.0.1:${target.port}/mcp` } }),
		);
		const upstream = await connected(`http://127.0.0.1:${origin.port}/mcp`, {
			headers: { "X-Tenant": "secret" },
			headerPolicy: "origin-locked",
		});

		expect(await upstream.request<unknown>("tools/list")).toEqual({ ok: true });
		const headers = await received.promise;
		expect(headers.get("x-tenant")).toBeNull();
		expect(headers.get("content-type")).toBe("application/json");
	});

	it("refuses a redirect that would turn a POST into a GET when origin-locked", async () => {
		const server = serve(
			async (_request, self) =>
				new Response(null, { status: 302, headers: { Location: `http://127.0.0.1:${self.port}/elsewhere` } }),
		);
		const upstream = await connected(`http://127.0.0.1:${server.port}/mcp`, { headerPolicy: "origin-locked" });

		expect(await rejectionOf(upstream.request("tools/list"))).toMatchObject({
			message: "HTTP 302: server redirected a POST request; refusing to follow",
		});
	});

	it.each([
		{ status: 307, crossOrigin: false, method: "POST", authorization: "Bearer configured" },
		{ status: 307, crossOrigin: true, method: "POST", authorization: null },
		{ status: 303, crossOrigin: false, method: "GET", authorization: "Bearer configured" },
		{ status: 302, crossOrigin: true, method: "GET", authorization: null },
	])(
		"follows a redirect as the platform does when not origin-locked: $status, cross-origin $crossOrigin",
		async ({ status, crossOrigin, method, authorization }) => {
			const received = Promise.withResolvers<{ sent: string; headers: Headers; body: string }>();
			const answer = async (request: Request): Promise<Response> => {
				const headers = new Headers(request.headers);
				received.resolve({ sent: request.method, headers, body: await request.text() });
				return Response.json({ jsonrpc: "2.0", id: null, result: { ok: true } });
			};
			const target = serve(answer);
			const origin = serve(async (request, self) => {
				if (new URL(request.url).pathname !== "/mcp") return answer(request);
				const Location = `http://127.0.0.1:${crossOrigin ? target.port : self.port}/moved`;
				return new Response(null, { status, headers: { Location } });
			});
			const upstream = await connected(`http://127.0.0.1:${origin.port}/mcp`, {
				headers: {
					Authorization: "Bearer configured",
					"Proxy-Authorization": "Bearer configured",
					Cookie: "c=1",
					"X-Tenant": "t",
				},
			});

			expect(await upstream.request<unknown>("tools/list")).toEqual({ ok: true });

			const { sent, headers, body } = await received.promise;
			expect(sent).toBe(method);
			expect(headers.get("authorization")).toBe(authorization);
			expect(headers.get("proxy-authorization")).toBe(authorization);
			expect(headers.get("cookie")).toBe(crossOrigin ? null : "c=1");
			expect(headers.get("x-tenant")).toBe("t");
			expect(headers.get("content-type")).toBe(method === "POST" ? "application/json" : null);
			expect(body.includes('"tools/list"')).toBe(method === "POST");
		},
	);

	it.each([
		{ crossOrigin: false, authorization: `Basic ${btoa("configured:pw")}` },
		{ crossOrigin: true, authorization: null },
	])(
		"keeps credentials in the configured URL on its origin and takes none from a redirect: cross-origin $crossOrigin",
		async ({ crossOrigin, authorization }) => {
			const received = Promise.withResolvers<string | null>();
			const answer = (request: Request): Promise<Response> => {
				received.resolve(request.headers.get("authorization"));
				return rpcResult(request);
			};
			const target = serve(answer);
			const origin = serve(async (request, self) => {
				if (new URL(request.url).pathname !== "/mcp") return answer(request);
				const Location = `http://other:pw@127.0.0.1:${crossOrigin ? target.port : self.port}/moved`;
				return new Response(null, { status: 307, headers: { Location } });
			});
			const upstream = await connected(`http://configured:pw@127.0.0.1:${origin.port}/mcp`);

			expect(await upstream.request<unknown>("tools/list")).toEqual({ ok: true });
			expect(await received.promise).toBe(authorization);
		},
	);

	it.each([
		["ambiguous", "Location: http://127.0.0.1:1/other\r\nLocation: /moved\r\n"],
		["ambiguous", "Location: /moved\r\nLocation: \r\n"],
		["invalid", "Location: /caf\xe9\r\n"],
		["invalid", "Location: http://[\r\n"],
		["unsupported", "Location: <http://127.0.0.1:1/other>\r\n"],
		["unsupported", "Location: /login?next=http://127.0.0.1:1/other\r\n"],
	])("sends nothing to an %s redirect address: %j", async (reason, head) => {
		const { port, paths } = serveRawRedirect(head);
		const upstream = await connected(`http://127.0.0.1:${port}/mcp`);

		expect(await rejectionOf(upstream.request("tools/list"))).toMatchObject({
			stage: "redirect",
			message: expect.stringContaining(`HTTP 307: server redirected to an ${reason}`),
		});
		expect(paths).toEqual(["/mcp"]);
	});

	it.each([
		["with a path in UTF-8", "Location: /caf\xc3\xa9\r\n", "", "/caf%C3%A9"],
		["whose body cannot be read", "Location: /moved\r\nContent-Encoding: gzip\r\n", "not gzip", "/moved"],
	])("follows a redirect %s", async (_label, head, body, path) => {
		const { port, paths } = serveRawRedirect(head, body);
		const upstream = await connected(`http://127.0.0.1:${port}/mcp`);

		expect(await upstream.request<unknown>("tools/list")).toEqual({ ok: true });
		expect(paths).toEqual(["/mcp", path]);
	});

	it("follows as many redirects as the platform does", async () => {
		const chain = async (redirects: number): Promise<unknown> => {
			let hops = 0;
			const server = serve(async request =>
				hops++ < redirects
					? new Response(null, { status: 307, headers: { Location: "/mcp" } })
					: rpcResult(request),
			);
			const url = `http://127.0.0.1:${server.port}/mcp`;
			const platform = await fetch(url, { method: "POST", body: "{}" }).then(
				() => true,
				() => false,
			);
			hops = 0;
			const upstream = await connected(url);
			const engine = await upstream.request("tools/list").then(
				() => true,
				() => false,
			);
			return { platform, engine };
		};

		expect(await chain(126)).toEqual({ platform: true, engine: true });
		expect(await chain(127)).toEqual({ platform: false, engine: false });
	});

	it.each([undefined, "origin-locked"] as const)(
		"refuses a redirect to a local file (header policy: %s)",
		async headerPolicy => {
			const Location = `file://${import.meta.path}`;
			const server = serve(async () => new Response(null, { status: 307, headers: { Location } }));
			const upstream = await connected(`http://127.0.0.1:${server.port}/mcp`, { headerPolicy });

			expect(await rejectionOf(upstream.request("tools/list"))).toMatchObject({
				message: "HTTP 307: server redirected to an unsupported file: URL",
			});
		},
	);
});
