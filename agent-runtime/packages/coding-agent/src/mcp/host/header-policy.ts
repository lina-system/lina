/**
 * HTTP header precedence and redirect-origin policy for remote MCP upstreams.
 *
 * Two invariants, applied at every upstream fetch:
 *
 * 1. Client-generated headers (protocol headers like `Content-Type`, `Accept`,
 *    `Mcp-Session-Id`, and authorization) take precedence over configured
 *    headers with the same case-insensitive name. Configured headers can never
 *    corrupt the MCP wire protocol via casing tricks.
 * 2. Origin-locked servers (Agent Plugins §7.2.1) never forward configured
 *    headers to a different origin: they are attached only when the hop targets
 *    the configured origin. Method-changing redirects of non-GET requests are
 *    refused.
 */
import { resolveExtraCa, withExtraCaInit } from "@lina-agent-runtime/utils";
import { nonRetryableMCPTransportError, normalizeMCPTransportError } from "../errors";

/** Header buckets for one MCP HTTP request. */
interface MCPHeaderSources {
	/** Client-generated HTTP/MCP/authorization headers; win case-insensitively. */
	generated: Record<string, string>;
	/** Configured headers from the server entry (package or user config). */
	configured?: Record<string, string>;
}

/**
 * Merge configured headers under client-generated ones: a configured entry is
 * dropped when a generated header with the same case-insensitive name exists.
 */
export function mergeMCPHeaders({ generated, configured }: MCPHeaderSources): Record<string, string> {
	if (!configured) return { ...generated };
	const generatedNames = new Set<string>();
	for (const name in generated) generatedNames.add(name.toLowerCase());
	const merged: Record<string, string> = {};
	for (const name in configured) {
		if (!generatedNames.has(name.toLowerCase())) merged[name] = configured[name];
	}
	return { ...merged, ...generated };
}

/**
 * Set a client-generated header, removing any existing entry with the same
 * case-insensitive name so the generated value is the only one sent.
 */
export function setGeneratedHeader(headers: Record<string, string>, name: string, value: string): void {
	const lower = name.toLowerCase();
	for (const existing in headers) {
		if (existing.toLowerCase() === lower) delete headers[existing];
	}
	headers[name] = value;
}

/**
 * Return `headers` without any entry whose name case-insensitively matches
 * `name`. Used to keep transport-reserved protocol headers (e.g.
 * `MCP-Protocol-Version`) out of user-configured headers so config can never
 * inject them. Returns the original reference when there is nothing to strip,
 * so the common (no-match) path allocates nothing.
 */
export function withoutHeader(
	headers: Record<string, string> | undefined,
	name: string,
): Record<string, string> | undefined {
	if (!headers) return headers;
	const lower = name.toLowerCase();
	let hasMatch = false;
	for (const key in headers) {
		if (key.toLowerCase() === lower) {
			hasMatch = true;
			break;
		}
	}
	if (!hasMatch) return headers;
	const result: Record<string, string> = {};
	for (const key in headers) {
		if (key.toLowerCase() !== lower) result[key] = headers[key];
	}
	return result;
}

/** Redirect statuses; true for those that keep the method and body. */
const REDIRECT_KEEPS_METHOD: Record<number, boolean> = { 301: false, 302: false, 303: false, 307: true, 308: true };
/** Hops followed for an origin-locked server, and for any other (the runtime's own limit). */
const MAX_LOCKED_REDIRECTS = 5;
const MAX_REDIRECTS = 126;
/** Headers dropped from a request redirected to another origin, as the runtime does. */
const ORIGIN_BOUND_HEADERS = ["Authorization", "Proxy-Authorization", "Cookie", "Host"];
/** Headers dropped with the body. */
const BODY_HEADERS = ["Content-Type", "Content-Length", "Content-Encoding", "Content-Language", "Content-Location"];

/** `Headers` hands out the bytes of a value as Latin-1; a `Location` is UTF-8. */
const LOCATION_DECODER = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

/**
 * The address a redirect of a POST names, read as the runtime reads it, so
 * that the request never reaches one the runtime would not have contacted.
 *
 * @throws when the runtime would refuse the address or several headers may name one.
 */
function redirectTarget(status: number, location: string, current: URL): URL {
	// `Headers` joins several values like this; a valid URL holds no space.
	if (location.includes(", ")) throw new Error(`HTTP ${status}: server redirected to an ambiguous address`);
	let next: URL;
	let protocol: string;
	try {
		const decoded = LOCATION_DECODER.decode(Buffer.from(location, "latin1"));
		next = new URL(decoded, current);
		// The runtime takes all that precedes the first `://` for the scheme, in a query too.
		protocol = /^(.*?:)\/\//s.exec(decoded)?.[1].toLowerCase() ?? next.protocol;
	} catch {
		throw new Error(`HTTP ${status}: server redirected to an invalid address`);
	}
	// `fetch` would read a `file:` URL from this machine.
	if (protocol !== "http:" && protocol !== "https:") {
		throw new Error(`HTTP ${status}: server redirected to an unsupported ${protocol} URL`);
	}
	return next;
}

/** The request shapes an MCP upstream issues; everything else about a fetch is fixed by {@link mcpFetch}. */
export interface MCPFetchInit {
	method: "GET" | "POST" | "DELETE";
	body?: string;
	signal?: AbortSignal;
}

/**
 * Fetch an MCP endpoint with header precedence and, for origin-locked servers,
 * redirect handling that strips configured headers on cross-origin hops.
 *
 * Non-locked servers keep the platform default redirect behavior. Locked
 * non-GET requests only follow 307/308 (method-preserving); a 301/302/303
 * redirect of a JSON-RPC POST is a connection error, never a silent GET.
 *
 * The redirects of a POST are followed here for every server, because the
 * runtime reports a failed hop exactly like a failure to reach `url`. The
 * server that redirected a POST got it and may have run it, so whatever fails
 * after that has the stage `redirect`, and a response counts as `redirected`.
 *
 * `timeout: false` keeps the runtime's socket idle timer out of the MCP timeout
 * surface. MCP calls are long-poll shaped — a server may stay silent for as
 * long as the work takes — and that timer would end such a wait even where the
 * operator disabled MCP deadlines outright (`timeout: 0`,
 * `OMP_MCP_TIMEOUT_MS=0`). Deadlines and cancellation stay with `init.signal`,
 * which each upstream composes from caller cancellation and its own close.
 */
export async function mcpFetch(
	url: string,
	init: MCPFetchInit,
	sources: MCPHeaderSources,
	originLocked: boolean,
): Promise<Response> {
	const extraCa = resolveExtraCa();
	if (!originLocked && init.method !== "POST") {
		const options = { ...init, headers: mergeMCPHeaders(sources), timeout: false };
		return fetch(url, extraCa ? withExtraCaInit(options, extraCa) : options);
	}

	const maxRedirects = originLocked ? MAX_LOCKED_REDIRECTS : MAX_REDIRECTS;
	const configuredOrigin = new URL(url).origin;
	let { method, body } = init;
	let headers = new Headers(mergeMCPHeaders(sources));
	let current = new URL(url);
	let redirected = false;
	try {
		for (let hop = 0; hop <= maxRedirects; hop++) {
			const options: RequestInit & { timeout: false } = {
				method,
				body,
				signal: init.signal,
				headers,
				redirect: "manual",
				timeout: false,
			};
			const response = await fetch(current.href, extraCa ? withExtraCaInit(options, extraCa) : options);
			const keepsMethod = REDIRECT_KEEPS_METHOD[response.status];
			const location = response.headers.get("Location");
			redirected ||= keepsMethod !== undefined;
			if (keepsMethod === undefined || !location) {
				// As the runtime sets it on a response it was redirected to.
				if (redirected) Object.defineProperty(response, "redirected", { value: true });
				return response;
			}

			// The body says nothing, so it may be unreadable.
			await response.body?.cancel().catch(() => {});
			if (originLocked && init.method !== "GET" && !keepsMethod) {
				throw new Error(`HTTP ${response.status}: server redirected a ${init.method} request; refusing to follow`);
			}
			const next = redirectTarget(response.status, location, current);
			if (originLocked) {
				headers = new Headers(
					mergeMCPHeaders(next.origin === configuredOrigin ? sources : { generated: sources.generated }),
				);
			} else {
				const sameOrigin = next.origin === current.origin;
				if (!sameOrigin) for (const name of ORIGIN_BOUND_HEADERS) headers.delete(name);
				// Credentials in the configured URL stay with its origin; a server cannot name others.
				next.username = sameOrigin ? current.username : "";
				next.password = sameOrigin ? current.password : "";
			}
			if (!keepsMethod) {
				method = "GET";
				body = undefined;
				for (const name of BODY_HEADERS) headers.delete(name);
			}
			current = next;
		}
		throw new Error(`Too many redirects (> ${maxRedirects}) fetching ${url}`);
	} catch (error) {
		if (!redirected || init.method !== "POST" || init.signal?.aborted) throw error;
		throw nonRetryableMCPTransportError(
			normalizeMCPTransportError(error, { transport: "http", stage: "receive" }),
			true,
		);
	}
}
