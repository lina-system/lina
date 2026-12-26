/** Local transport diagnosis for a rejected `fetch` across Bun, Node/undici, and flattened errors. */

/** Transport-level failure families that get their own user-visible wording. */
export type NetworkFailureKind = "offline" | "unreachable" | "refused" | "tls";

/** Classified local transport failure plus extracted details for formatting. */
export interface NetworkFailure {
	kind: NetworkFailureKind;
	code: string | undefined;
	detail: string | undefined;
	host: string | undefined;
}

const MAX_CAUSE_DEPTH = 8;
const MAX_AGGREGATE_BRANCH = 4;
const MAX_LINKS = 16;
const MAX_DETAIL_LENGTH = 120;
const UNKNOWN_HOST = "the API host";

const OFFLINE_CODE_PATTERN = /^(?:ETIMEOUT|EAI_AGAIN|ENETUNREACH|EHOSTUNREACH)$/i;
const OFFLINE_TEXT_PATTERN = /\b(?:ETIMEOUT|EAI_AGAIN|ENETUNREACH|EHOSTUNREACH)\b/i;
const UNREACHABLE_CODE_PATTERN = /^(?:ENOTFOUND|FailedToOpenSocket)$/i;
const UNREACHABLE_TEXT_PATTERN = /\b(?:ENOTFOUND|FailedToOpenSocket|getaddrinfo)\b/i;
const REFUSED_CODE_PATTERN = /^(?:ECONNREFUSED|ConnectionRefused)$/i;
const REFUSED_TEXT_PATTERN = /\bECONNREFUSED\b|\bConnectionRefused\b|\bUnable to connect\b/i;
const TLS_CODE_PATTERN =
	/^(?:CERT_|SELF_SIGNED|UNABLE_TO_GET_ISSUER_CERT|UNABLE_TO_VERIFY|DEPTH_ZERO_SELF_SIGNED_CERT|ERR_TLS_CERT)/i;
const TLS_TEXT_PATTERN =
	/unable to verify|certificate verif(?:y|ication)|self[- ]signed certificate|\bCERT_[A-Z_]+\b|\bSELF_SIGNED[A-Z_]*\b|\bUNABLE_TO_GET_ISSUER_CERT[A-Z_]*\b|\bUNABLE_TO_VERIFY_LEAF_SIGNATURE\b/i;

const HOST_PATTERNS = [
	/\bgetaddrinfo\s+[A-Z_]+\s+([^\s,)]+)/i,
	/\b(?:connect|connection to)\s+[A-Z_]+\s+([^\s,)]+?)(?::\d+)?(?=[\s,)]|$)/i,
	/\b((?:[a-z0-9-]+\.)+[a-z]{2,})\b/i,
] as const;
const GETADDRINFO_DETAIL_PATTERN = /\bgetaddrinfo\s+[A-Z_]+/i;
const ERRNO_DETAIL_PATTERN = /\b(?:ETIMEOUT|ENOTFOUND|EAI_AGAIN|ENETUNREACH|EHOSTUNREACH|FailedToOpenSocket)\b/i;

function kindOf(code: string | undefined, message: string | undefined): NetworkFailureKind | undefined {
	// TLS before refused (certs look like failed connects); offline before unreachable (`getaddrinfo ETIMEOUT`).
	if (code !== undefined && TLS_CODE_PATTERN.test(code)) return "tls";
	if (message !== undefined && TLS_TEXT_PATTERN.test(message)) return "tls";
	if (code !== undefined && REFUSED_CODE_PATTERN.test(code)) return "refused";
	if (message !== undefined && REFUSED_TEXT_PATTERN.test(message)) return "refused";
	if (code !== undefined && OFFLINE_CODE_PATTERN.test(code)) return "offline";
	if (message !== undefined && OFFLINE_TEXT_PATTERN.test(message)) return "offline";
	if (code !== undefined && UNREACHABLE_CODE_PATTERN.test(code)) return "unreachable";
	if (message !== undefined && UNREACHABLE_TEXT_PATTERN.test(message)) return "unreachable";
	return undefined;
}

function hostFromTexts(texts: readonly string[]): string | undefined {
	for (const pattern of HOST_PATTERNS) {
		for (const text of texts) {
			const host = pattern.exec(text)?.[1];
			if (host) return host;
		}
	}
	return undefined;
}

function detailOf(kind: NetworkFailureKind, code: string | undefined, message: string | undefined): string | undefined {
	if (kind === "refused") return undefined;
	if (kind === "tls" && code !== undefined) return code;
	const pattern = kind === "tls" ? TLS_TEXT_PATTERN : GETADDRINFO_DETAIL_PATTERN;
	const matched = message === undefined ? undefined : pattern.exec(message)?.[0];
	if (matched !== undefined) return matched.replace(/\s+/g, " ").trim().slice(0, MAX_DETAIL_LENGTH);
	if (kind === "tls") return undefined;
	// Preserve errno so the rendered message still matches TRANSIENT_TRANSPORT_PATTERN.
	return code ?? (message === undefined ? undefined : ERRNO_DETAIL_PATTERN.exec(message)?.[0]);
}

/** Walk `cause`/`errors` (bounded, cycle-safe) for the outermost local transport failure, or `undefined`. */
export function classifyNetworkCause(err: unknown): NetworkFailure | undefined {
	const seen = new Set<object>();
	const queue: { value: unknown; depth: number }[] = [{ value: err, depth: 0 }];
	const texts: string[] = [];
	let links = 0;

	while (links < MAX_LINKS) {
		const link = queue.shift();
		if (link === undefined) break;
		links++;
		const { value, depth } = link;

		let code: string | undefined;
		let message: string | undefined;
		const isObject = typeof value === "object" && value !== null;
		if (typeof value === "string") {
			message = value;
		} else if (isObject) {
			if (seen.has(value)) continue;
			seen.add(value);
			if ("code" in value && typeof value.code === "string") code = value.code;
			if ("message" in value && typeof value.message === "string") message = value.message;
		} else {
			continue;
		}
		if (message !== undefined) texts.push(message);

		const kind = kindOf(code, message);
		if (kind !== undefined) {
			return { kind, code, detail: detailOf(kind, code, message), host: hostFromTexts(texts) };
		}
		if (!isObject || depth >= MAX_CAUSE_DEPTH) continue;
		if ("cause" in value) queue.push({ value: value.cause, depth: depth + 1 });
		if ("errors" in value && Array.isArray(value.errors)) {
			for (const nested of value.errors.slice(0, MAX_AGGREGATE_BRANCH)) {
				queue.push({ value: nested, depth: depth + 1 });
			}
		}
	}
	return undefined;
}

/** User-visible sentence for a network failure, or `undefined`; `requestUrl` wins over parsed host. */
export function networkFailureMessage(err: unknown, requestUrl?: string): string | undefined {
	const failure = classifyNetworkCause(err);
	if (failure === undefined) return undefined;
	let urlHost: string | undefined;
	if (typeof requestUrl === "string" && requestUrl.length > 0) {
		try {
			const { host } = new URL(requestUrl);
			if (host.length > 0) urlHost = host;
		} catch {
			urlHost = undefined;
		}
	}
	const host = urlHost ?? failure.host ?? UNKNOWN_HOST;
	const detail = failure.detail === undefined ? "" : ` (${failure.detail})`;
	switch (failure.kind) {
		case "offline":
			return `No internet connection: couldn't reach ${host}${detail}. Check your network or proxy and try again.`;
		case "unreachable":
			return `Couldn't reach ${host}${detail}. Check the URL, your network, or proxy.`;
		case "refused":
			return `Couldn't connect to ${host} (connection refused). Check that the server is running and reachable.`;
		case "tls":
			return `TLS certificate verification failed for ${host}${detail}. If you're behind a TLS-inspecting proxy, its CA may need to be trusted.`;
	}
}

/** Re-describe a rejected `fetch` with {@link networkFailureMessage}, keeping the original as `cause`. */
export function networkFailureError(err: unknown, requestUrl?: string): unknown {
	const message = networkFailureMessage(err, requestUrl);
	return message === undefined ? err : new Error(message, { cause: err });
}
