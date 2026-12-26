import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import type { FetchImpl } from "@lina-agent-runtime/ai/types";
import {
	__resetProxyCache,
	getProxyForProvider,
	isLocalOrMetadataHost,
	shouldBypassProxy,
} from "@lina-agent-runtime/ai/utils/proxy";
import { transportFetch } from "@lina-agent-runtime/ai/utils/transport-fetch";
import { buildModel } from "@lina-agent-runtime/catalog/build";

const PROXY = "http://127.0.0.1:24560";

type FetchCall = { url: string; proxy: unknown };
function captureFetch(calls: FetchCall[]): FetchImpl {
	return async (input, init) => {
		calls.push({
			url: input instanceof Request ? input.url : String(input),
			proxy: (init as { proxy?: unknown } | undefined)?.proxy,
		});
		return new Response("ok");
	};
}

/** The request transport of `provider` over `fetchImpl`, or over the global fetch. */
function providerFetch(provider: string, fetchImpl?: FetchImpl): FetchImpl {
	const model = buildModel({
		id: "proxy-test",
		name: "Proxy test",
		provider,
		api: "openai-completions",
		baseUrl: "http://configured.invalid",
		input: ["text"],
		contextWindow: 4096,
		maxTokens: 256,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
	});
	return transportFetch(model, fetchImpl);
}

// Bun may hide standard proxy variables from enumeration.
const HIDDEN_PROXY_KEYS = ["HTTP", "HTTPS", "ALL", "NO"].flatMap(prefix => [
	`${prefix}_PROXY`,
	`${prefix.toLowerCase()}_proxy`,
]);

function proxyEnvKeys(): Set<string> {
	const keys = new Set(HIDDEN_PROXY_KEYS);
	for (const key in Bun.env) {
		if (key.startsWith("PI_PROXY")) keys.add(key);
	}
	return keys;
}

// Snapshot + clear every proxy-related env var so each test starts clean and
// leaves nothing behind for later files.
let saved: Record<string, string | undefined>;

beforeEach(() => {
	// The resolver memoizes per provider for the lifetime of the process;
	// earlier files (e.g. openai-responses-sampling-params) drain real
	// providers with no proxy env set, which would otherwise cache
	// `undefined` past the env writes below.
	__resetProxyCache();
	saved = {};
	for (const key of proxyEnvKeys()) {
		saved[key] = Bun.env[key];
		delete Bun.env[key];
	}
});

afterEach(() => {
	__resetProxyCache();
	for (const key of proxyEnvKeys()) delete Bun.env[key];
	for (const key in saved) {
		const value = saved[key];
		if (value !== undefined) Bun.env[key] = value;
	}
});

describe("getProxyForProvider", () => {
	it.each([
		["sakana", { PI_PROXY_SAKANA: PROXY }, PROXY],
		["github-copilot", { PI_PROXY_GITHUB_COPILOT: PROXY }, PROXY],
		["fallback", { PI_PROXY: PROXY }, PROXY],
		["specific", { PI_PROXY: "http://fallback:1", PI_PROXY_SPECIFIC: PROXY }, PROXY],
		["unset", {}, undefined],
	] as const)("resolves the proxy for %s", (provider, env, expected) => {
		Object.assign(Bun.env, env);
		expect(getProxyForProvider(provider)).toBe(expected);
	});
});

describe("getProxyForUrl", () => {
	it("bypasses configured proxies for NO_PROXY targets", async () => {
		Bun.env.PI_PROXY_NO_PROXY_TEST = PROXY;
		Bun.env.NO_PROXY = "api.openai.com";
		const calls: FetchCall[] = [];
		await providerFetch("no-proxy-test", captureFetch(calls))(new URL("wss://api.openai.com/v1/live"));

		expect(calls).toHaveLength(1);
		expect(calls[0].proxy).toBeUndefined();
	});
});

describe("Anthropic inference proxy", () => {
	it.each(["HTTPS_PROXY", "https_proxy", "ALL_PROXY"])("sends CONNECT to %s for the dispatched URL", async key => {
		const model = buildModel({
			id: "proxy-test",
			name: "Proxy test",
			provider: "anthropic",
			api: "anthropic-messages",
			baseUrl: "http://configured.invalid",
			input: ["text"],
			contextWindow: 4096,
			maxTokens: 256,
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		});
		let connectRequest = "";
		const proxy = Bun.listen({
			hostname: "127.0.0.1",
			port: 0,
			socket: {
				data(socket, chunk) {
					connectRequest += chunk.toString();
					if (connectRequest.includes("\r\n\r\n")) {
						socket.end("HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n");
					}
				},
			},
		});
		try {
			Bun.env[key] = `http://127.0.0.1:${proxy.port}`;
			const response = transportFetch(model, undefined)("https://anthropic-proxy.invalid/v1/messages", {
				method: "POST",
				headers: { "content-type": "application/json" },
				body: "{}",
				signal: AbortSignal.timeout(1500),
			});
			await expect(response).rejects.toThrow("407 Proxy Authentication Required");
			expect(connectRequest.split("\r\n", 1)[0]).toBe("CONNECT anthropic-proxy.invalid:443 HTTP/1.1");
		} finally {
			proxy.stop(true);
		}
	});
});

describe("proxy bypass rules", () => {
	const local = [
		"localhost",
		"app.localhost",
		"127.5.5.5",
		"10.1.2.3",
		"192.168.1.1",
		"172.16.0.1",
		"172.31.255.255",
		"169.254.169.254",
		"169.254.170.2",
		"metadata.google.internal",
		"::1",
		"fd00:ec2::254",
		"fe80::1",
	];
	const publicHosts = ["api.sakana.ai", "172.15.0.1", "172.32.0.1", "11.0.0.1"];
	const hosts = [...local.map(host => [host, true] as const), ...publicHosts.map(host => [host, false] as const)];
	it.each(hosts)("classifies host %s bypass=%s", (host, bypass) => {
		const hostname = host.includes(":") ? `[${host}]` : host;
		expect(isLocalOrMetadataHost(host)).toBe(bypass);
		expect(shouldBypassProxy(new URL(`https://${hostname}/`))).toBe(bypass);
	});

	it.each([
		["api.sakana.ai", "https://api.sakana.ai/v1", true],
		["api.sakana.ai", "https://api.openai.com/v1", false],
		[".sakana.ai", "https://api.sakana.ai/v1", true],
		[".sakana.ai", "https://sakana.ai/v1", true],
		["sakana.ai", "https://api.sakana.ai/v1", true],
		["*", "https://api.openai.com/v1", true],
		["api.sakana.ai:8080", "https://api.sakana.ai/v1", false],
		["api.sakana.ai:8080", "http://api.sakana.ai:8080/v1", true],
		["api.sakana.ai:443", "wss://api.sakana.ai/v1", true],
	] as const)("applies NO_PROXY=%s to %s", (rule, url, bypass) => {
		Bun.env.NO_PROXY = rule;
		expect(shouldBypassProxy(new URL(url))).toBe(bypass);
	});
});

describe("wrapFetchForProxy", () => {
	it.each([
		["https://api.sakana.ai/v1/responses", "sakana", PROXY],
		["http://127.0.0.1:11434/api/chat", "sakana", undefined],
		["https://api.openai.com/v1", "openai", undefined],
		["not a url", "sakana", undefined],
	] as const)("forwards %s for %s", async (url, provider, proxy) => {
		Bun.env.PI_PROXY_SAKANA = PROXY;
		const calls: FetchCall[] = [];
		await providerFetch(provider, captureFetch(calls))(url);
		expect(calls).toEqual([{ url, proxy }]);
	});
});

describe("installGlobalProxyFetch", () => {
	let calls: FetchCall[];

	beforeEach(() => {
		calls = [];
	});

	it("keeps a caller-supplied proxy so PI_PROXY_<PROVIDER> still wins", async () => {
		Bun.env.PI_PROXY = PROXY;
		Bun.env.PI_PROXY_GLOBAL_PREC = "http://127.0.0.1:24561";
		// The inner transport resolves PI_PROXY and must not replace what the outer one chose.
		const fallback = providerFetch("fallback", captureFetch(calls));
		await providerFetch("global-prec", (input, init) => fallback(input, init))(
			"https://api.anthropic.com/v1/messages",
		);
		expect(calls[0].proxy).toBe("http://127.0.0.1:24561");
	});

	it("bypasses loopback targets so local model servers stay direct", async () => {
		Bun.env.PI_PROXY = PROXY;
		await providerFetch("local", captureFetch(calls))("http://127.0.0.1:11434/api/chat");
		expect(calls[0].proxy).toBeUndefined();
	});

	it.skipIf(process.platform === "win32")(
		"reaches a Unix-socket service instead of sending it to PI_PROXY",
		async () => {
			const socket = path.join(os.tmpdir(), `omp-proxy-${process.pid}.sock`);
			const connections = new Set<net.Socket>();
			const server = net.createServer(connection => {
				connections.add(connection);
				connection.once("close", () => connections.delete(connection));
				connection.end("HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nlocal broker");
			});
			const listening = Promise.withResolvers<void>();
			server.once("error", listening.reject);
			server.listen(socket, listening.resolve);
			await listening.promise;

			try {
				Bun.env.PI_PROXY = PROXY;
				const response = await providerFetch("unix-socket")("http://blob-broker.local/info", {
					unix: socket,
					signal: AbortSignal.timeout(1_500),
				} as BunFetchRequestInit);
				expect(await response.text()).toBe("local broker");
			} finally {
				for (const connection of connections) connection.destroy();
				const closed = Promise.withResolvers<void>();
				server.close(error => {
					if (error) closed.reject(error);
					else closed.resolve();
				});
				await closed.promise;
			}
		},
	);
});
