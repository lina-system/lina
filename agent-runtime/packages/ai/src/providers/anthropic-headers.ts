import { isOfficialAnthropicApiUrl, resolveAnthropicApiVersion } from "@lina-agent-runtime/catalog/compat/anthropic";
import { $env, logger } from "@lina-agent-runtime/utils";
import { NO_AUTH_SENTINEL } from "../auth-retry";
import { getHeaderCaseInsensitive } from "../utils";
import { isFoundryEnabled } from "../utils/foundry";

export type AnthropicHeaderOptions = {
	apiKey: string;
	baseUrl?: string;
	isOAuth?: boolean;
	extraBetas?: string[];
	stream?: boolean;
	modelHeaders?: Record<string, string>;
	isCloudflareAiGateway?: boolean;
	claudeCodeSessionId?: string;
	claudeCodeBetas?: readonly string[];
	allowAnthropicHeaderOverrides?: boolean;
	omitClaudeCodeAppHeaders?: boolean;
};

/** Build a deduplicated comma-separated `anthropic-beta` header value. */
export function buildBetaHeader(baseBetas: readonly string[], extraBetas: readonly string[]): string {
	const seen = new Set<string>();
	const result: string[] = [];
	for (const beta of [...baseBetas, ...extraBetas]) {
		const trimmed = beta.trim();
		if (trimmed && !seen.has(trimmed)) {
			seen.add(trimmed);
			result.push(trimmed);
		}
	}
	return result.join(",");
}

/** Merge an extra beta into caller-supplied `anthropic-beta`, preserving key casing. */
export function mergeAnthropicBetaHeader(callerHeaders: Record<string, string>, beta: string): Record<string, string> {
	for (const key in callerHeaders) {
		if (key.toLowerCase() === "anthropic-beta") {
			return { [key]: buildBetaHeader(normalizeExtraBetas(callerHeaders[key]), [beta]) };
		}
	}
	return { "anthropic-beta": beta };
}

export const midConversationSystemClearAtBeta = "mid-conversation-system-clear-at-2026-08-21";
export const midConversationToolChangesBeta = "mid-conversation-tool-changes-2026-07-01";
export const midConversationOutputConfigBeta = "mid-conversation-output-config-2026-07-01";
export const contextManagementBeta = "context-management-2025-06-27";
export const structuredOutputsBeta = "structured-outputs-2025-12-15";
export const fallbackCreditBeta = "fallback-credit-2026-06-01";
export const promptCachingScopeBeta = "prompt-caching-scope-2026-01-05";
export const extendedCacheTtlBeta = "extended-cache-ttl-2025-04-11";
export const fineGrainedToolStreamingBeta = "fine-grained-tool-streaming-2025-05-14";
export const interleavedThinkingBeta = "interleaved-thinking-2025-05-14";
export const fastModeBeta = "fast-mode-2026-02-01";
export const taskBudgetBeta = "task-budgets-2026-03-13";
export const effortBeta = "effort-2025-11-24";
export const serverSideFallbackBeta = "server-side-fallback-2026-06-01";

const transportHeaders = {
	"Accept-Encoding": "gzip, deflate, br, zstd",
	Connection: "keep-alive",
	"Content-Type": "application/json",
};

const enforcedHeaderKeys = new Set(
	[
		"Accept",
		"Accept-Encoding",
		"Connection",
		"Content-Type",
		"anthropic-version",
		"anthropic-dangerous-direct-browser-access",
		"anthropic-beta",
		"User-Agent",
		"x-app",
		"Authorization",
		"X-Api-Key",
		"X-Claude-Code-Session-Id",
		"x-client-request-id",
		"cf-aig-authorization",
	].map(key => key.toLowerCase()),
);

/** Build API-key headers for Anthropic Messages requests (OAuth mode is disabled in LINA). */
export function buildAnthropicHeaders(options: AnthropicHeaderOptions): Record<string, string> {
	const incomingUserAgent = getHeaderCaseInsensitive(options.modelHeaders, "User-Agent");
	const incomingAuthorization = getHeaderCaseInsensitive(options.modelHeaders, "Authorization");
	const incomingApiKey = getHeaderCaseInsensitive(options.modelHeaders, "X-Api-Key");
	const betaHeader = buildBetaHeader(options.claudeCodeBetas ?? [], options.extraBetas ?? []);
	const isCloudflare = options.isCloudflareAiGateway ?? false;
	const modelHeaders: Record<string, string> = {};
	const filtered: string[] = [];
	for (const key in options.modelHeaders) {
		const lower = key.toLowerCase();
		if (enforcedHeaderKeys.has(lower)) {
			if (lower === "user-agent" || (!isCloudflare && (lower === "authorization" || lower === "x-api-key")))
				continue;
			filtered.push(key);
			continue;
		}
		modelHeaders[key] = options.modelHeaders[key]!;
	}
	if (filtered.length > 0) {
		logger.debug("anthropic: ignoring caller-supplied enforced headers", { headers: filtered });
	}
	const base: Record<string, string> = {
		...modelHeaders,
		Accept: options.stream ? "text/event-stream" : "application/json",
		...transportHeaders,
		"anthropic-version": resolveAnthropicApiVersion(options.baseUrl),
		...(incomingUserAgent ? { "User-Agent": incomingUserAgent } : {}),
		...(betaHeader ? { "anthropic-beta": betaHeader } : {}),
	};
	if (isCloudflare) return { ...base, "cf-aig-authorization": `Bearer ${options.apiKey}` };
	if (!isOfficialAnthropicApiUrl(options.baseUrl)) {
		// Omit bogus bearer for keyless (`auth: none`) endpoints; caller Authorization wins.
		const bearer =
			incomingAuthorization ?? (options.apiKey !== NO_AUTH_SENTINEL ? `Bearer ${options.apiKey}` : undefined);
		return {
			...base,
			...(bearer ? { Authorization: bearer } : {}),
			...(incomingApiKey ? { "X-Api-Key": incomingApiKey } : {}),
		};
	}
	return {
		...base,
		...(incomingAuthorization ? { Authorization: incomingAuthorization } : {}),
		"X-Api-Key": incomingApiKey ?? options.apiKey,
	};
}

/** Env-supplied custom headers (`ANTHROPIC_CUSTOM_HEADERS`) for Foundry or non-official hosts. */
export function resolveAnthropicCustomHeadersForBaseUrl(
	baseUrl: string | undefined,
): Record<string, string> | undefined {
	if (!isFoundryEnabled() && isOfficialAnthropicApiUrl(baseUrl)) return undefined;
	const source = $env.ANTHROPIC_CUSTOM_HEADERS?.trim();
	if (!source) return undefined;
	const parsed: Record<string, string> = {};
	for (const token of source.split(/\r?\n|,/)) {
		const entry = token.trim();
		const sep = entry.indexOf(":");
		if (sep <= 0) continue;
		const key = entry.slice(0, sep).trim();
		const value = entry.slice(sep + 1).trim();
		if (key && value) parsed[key] = value;
	}
	return Object.keys(parsed).length > 0 ? parsed : undefined;
}

/** Merge headers case-insensitively; later sources win and preserve their key casing. */
export function mergeHeaders(...headerSources: (Record<string, string> | undefined)[]): Record<string, string> {
	const merged: Record<string, string> = {};
	const keyByLower = new Map<string, string>();
	for (const headers of headerSources) {
		if (!headers) continue;
		for (const [key, value] of Object.entries(headers)) {
			const lower = key.toLowerCase();
			const existing = keyByLower.get(lower);
			if (existing !== undefined && existing !== key) delete merged[existing];
			keyByLower.set(lower, key);
			merged[key] = value;
		}
	}
	return merged;
}

export function normalizeExtraBetas(betas?: string[] | string): string[] {
	if (!betas) return [];
	return (Array.isArray(betas) ? betas : betas.split(",")).map(beta => beta.trim()).filter(Boolean);
}
