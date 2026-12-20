import type { FetchImpl } from "@lina-agent-runtime/ai";
import type { ReaderHeader, ReaderResponse } from "@lina-agent-runtime/natives";
import { AbortError } from "@lina-agent-runtime/utils/abortable";
import { HttpSession } from "../../http-session";
import { buildBrowserNavigationHeaders } from "./browser-headers";
import { SEARCH_HARD_TIMEOUT_MS } from "./utils";

/** HTML plus the response status and final URL after redirects. */
export interface LoadedHtmlPage {
	html: string;
	status: number;
	url: string;
}

/** Optional navigation hooks retained as metadata for search providers. */
export interface BrowseHooks {
	homeUrl?: string;
	ready?: { selector: string; timeoutMs: number };
	afterNavigation?: (page: never, signal: AbortSignal) => Promise<void>;
	shouldFallback?: (page: LoadedHtmlPage) => boolean;
	attempts?: number;
	retryDelayMs?: number;
}

interface BrowserFallbackOptions extends BrowseHooks {
	shouldFallback: (page: LoadedHtmlPage) => boolean;
}

/** Controls a browser-profiled fetch and its optional headless-browser fallback. */
export interface BrowserFetchOptions {
	fetch?: FetchImpl;
	signal: AbortSignal;
	timeoutMs?: number;
	randomizeHeaders?: boolean;
	referer?: string;
	init?: Omit<RequestInit, "headers" | "signal">;
	headers?: Readonly<Record<string, string>>;
	browser?: BrowserFallbackOptions;
}

function htmlPage(response: ReaderResponse, signal: AbortSignal): LoadedHtmlPage {
	if (response.status === 0) {
		if (signal.aborted) throw new AbortError(signal);
		throw new Error(response.error);
	}
	return {
		html: new TextDecoder().decode(response.body),
		status: response.status,
		url: response.url,
	};
}

/** Fetch with a fresh browser profile. */
export async function browserFetch(url: string, options: BrowserFetchOptions): Promise<LoadedHtmlPage> {
	const { signal, timeoutMs } = options;
	const profile: Record<string, string> = {
		...buildBrowserNavigationHeaders({ randomized: options.randomizeHeaders }),
		...(options.referer ? { Referer: options.referer, "Sec-Fetch-Site": "same-origin" } : {}),
		...options.headers,
	};
	const headers: ReaderHeader[] = [];
	for (const name in profile) {
		const value = profile[name];
		if (value !== undefined) headers.push({ name, value });
	}
	const fetchImpl = options.fetch ?? fetch;
	const http = new HttpSession(
		options.init ? (input, init) => fetchImpl(input, { ...options.init, ...init }) : fetchImpl,
	);
	const response = await http.request({
		url,
		headers,
		signal,
		timeoutMs: timeoutMs ?? SEARCH_HARD_TIMEOUT_MS,
		method: options.init?.method,
		body: options.init?.body ?? undefined,
	});

	return htmlPage(response, signal);
}
