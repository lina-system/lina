/**
 * In-band provider failures: upstream 429/5xx payloads arriving inside HTTP 200
 * or mid-stream SSE frames. Statuses are taken only from error `status`/`code`
 * fields or {@link RETRYABLE_STATUS_BY_CODE} (never prose) and restricted to
 * 429/5xx so 401/403 wording cannot enter the auth-retry lane.
 */
import { ProviderHttpError } from "./classes";
import { attach, create, Flag } from "./flags";
import { ProviderResponseError } from "./provider";
import { isOpaqueStatusBody } from "./rate-limit";

const MAX_IN_BAND_DETAIL_CHARS = 4096;
// Informative prose prevents a synthesized 429 message from triggering opaque-429 credential rotation.
const IN_BAND_DETAIL_PLACEHOLDER = "Provider returned an in-band provider error";

const RETRYABLE_STATUS_BY_CODE: Record<string, number> = {
	rate_limit_error: 429,
	rate_limit_exceeded: 429,
	rate_limit: 429,
	rate_limit_reached: 429,
	rate_limited: 429,
	ratelimit: 429,
	too_many_requests: 429,
	request_throttled: 429,
	throttled: 429,
	throttling: 429,
	throttling_error: 429,
	throttling_exception: 429,
	throttling_allocation_quota: 429,
	request_limit_exceeded: 429,
	retry_later: 429,
	overloaded_error: 503,
	server_overloaded: 503,
	model_overloaded: 503,
	overloaded: 503,
	service_unavailable: 503,
	server_busy: 503,
	high_demand: 503,
	capacity_exceeded: 503,
};

const IN_BAND_RETRYABLE_TEXT_PATTERN =
	/\brate.?limit|too many requests|too\s+many\s+concurren|service.{0,20}unavailable|temporarily\s+unavailable|server.?error|internal.?error|overloaded|capacity|throttl|retry\s+(?:your\s+)?request|please\s+retry/i;
// Leading proxy status token only, with word boundary so IDs like `chatcmpl-500321` cannot fabricate a status.
const LEADING_STATUS_PATTERN = /^\s*(?:HTTP[/.]\d(?:\.\d)?\s+)?([45]\d{2})(?:\b|$)/i;
const NON_RETRYABLE_CODE_PATTERN =
	/insufficient.?quota|usage.?limit|quota.?(?:exceeded|reached|insufficient)|invalid_request|content_filter|context_length|context_window|billing|balance/i;
const IN_BAND_FLAGS = create(Flag.Transient);

function normalizeCodeToken(value: unknown): string | undefined {
	if (typeof value === "number" && Number.isFinite(value)) return String(value);
	if (typeof value !== "string") return undefined;
	const collapsed = value
		.trim()
		.replace(/([a-z0-9])([A-Z])/g, "$1_$2")
		.toLowerCase()
		.replace(/[-.\s]+/g, "_")
		.replace(/_+/g, "_");
	return collapsed.length > 0 ? collapsed : undefined;
}

function readInBandDetail(value: unknown): string | undefined {
	if (typeof value !== "string") return undefined;
	// Flatten multi-line SSE data and HTML proxy bodies so synthesized messages carry no markup or framing.
	const flattened = value
		.replace(/<[^>]*>/g, " ")
		.replace(/[\u0000-\u001f\u007f]+/g, " ")
		.replace(/\s+/g, " ")
		.trim();
	if (flattened.length === 0) return undefined;
	return flattened.length > MAX_IN_BAND_DETAIL_CHARS ? flattened.slice(0, MAX_IN_BAND_DETAIL_CHARS) : flattened;
}

function readStatusField(value: unknown): number | undefined {
	if (typeof value === "number" && Number.isInteger(value) && value >= 100 && value <= 599) return value;
	if (typeof value === "string" && /^\d{3}$/.test(value.trim())) {
		const parsed = Number(value.trim());
		return Number.isInteger(parsed) && parsed >= 100 && parsed <= 599 ? parsed : undefined;
	}
	return undefined;
}

function isRetryableStatus(status: number | undefined): status is number {
	return status === 429 || (status !== undefined && status >= 500 && status <= 599);
}

function readLeadingStatus(text: string | undefined): number | undefined {
	if (text === undefined) return undefined;
	const match = LEADING_STATUS_PATTERN.exec(text);
	return match?.[1] ? Number(match[1]) : undefined;
}

interface InBandSignal {
	status?: number;
	code?: string;
	detail?: string;
}

function readInBandSignal(frame: unknown): InBandSignal | undefined {
	if (typeof frame !== "object" || frame === null || Array.isArray(frame)) return undefined;
	const root = frame as Record<string, unknown>;
	const nested = root.error ?? (root.response as Record<string, unknown> | undefined)?.error;
	// Azure-compatible gateways double-wrap (`{ error: { error: ... } }`); cap unwrap depth at 2.
	let error: Record<string, unknown> | undefined;
	if (typeof nested === "object" && nested !== null) {
		error = nested as Record<string, unknown>;
		for (let depth = 0; depth < 2; depth++) {
			const inner = error.error;
			if (typeof inner !== "object" || inner === null) break;
			error = inner as Record<string, unknown>;
		}
	}
	const code = normalizeCodeToken(error?.code ?? root.code) ?? normalizeCodeToken(error?.type ?? root.type);
	if (code !== undefined && NON_RETRYABLE_CODE_PATTERN.test(code)) return undefined;
	const retryableCode = code !== undefined && IN_BAND_RETRYABLE_TEXT_PATTERN.test(code);
	// A bare `type` appears on every Responses event, so require an error/status/code/message or retryable code.
	if (
		!retryableCode &&
		nested === undefined &&
		root.status === undefined &&
		root.code === undefined &&
		root.message === undefined
	) {
		return undefined;
	}
	const detail =
		readInBandDetail(error?.message) ??
		readInBandDetail(root.message) ??
		(typeof nested === "string" ? readInBandDetail(nested) : undefined);
	const holder = error ?? root;
	const reported = holder === root ? [root.status, root.code] : [holder.status, holder.code, root.status, root.code];
	const status =
		reported.map(readStatusField).find(isRetryableStatus) ??
		(code !== undefined && Object.hasOwn(RETRYABLE_STATUS_BY_CODE, code)
			? readStatusField(RETRYABLE_STATUS_BY_CODE[code])
			: undefined);
	if (status !== undefined) return { status, code, detail };
	// Without a reported status, require throttle wording in the message so generic Azure `server_error` keeps its format.
	if (detail === undefined || !IN_BAND_RETRYABLE_TEXT_PATTERN.test(detail)) return undefined;
	return { code, detail };
}

function formatInBandMessage(status: number, detail: string | undefined, code: string | undefined): string {
	const body = detail ?? IN_BAND_DETAIL_PLACEHOLDER;
	const suffix =
		code !== undefined && !/^\d+$/.test(code) && !body.toLowerCase().includes(code.toLowerCase()) ? ` (${code})` : "";
	let message = readLeadingStatus(body) === status ? body : `${status} ${body}`;
	if (isOpaqueStatusBody(message)) message = `${status} ${IN_BAND_DETAIL_PLACEHOLDER}`;
	return `${message}${suffix}`;
}

/** Build a classified transient error for a retryable in-band SSE payload, or `undefined` to fall through. */
export function createInBandProviderError(frame: unknown): Error | undefined {
	const signal = readInBandSignal(frame);
	if (!signal) return undefined;
	const { status, code, detail } = signal;
	if (isRetryableStatus(status)) {
		return attach(new ProviderHttpError(formatInBandMessage(status, detail, code), status, { code }), IN_BAND_FLAGS);
	}
	if (detail === undefined && code === undefined) return undefined;
	return attach(
		new ProviderResponseError(`${detail ?? IN_BAND_DETAIL_PLACEHOLDER}${code ? ` (${code})` : ""}`, {
			kind: "runtime",
		}),
		IN_BAND_FLAGS,
	);
}

/** Build a classified transient error for a non-JSON SSE throttle line or HTML proxy page, or `undefined`. */
export function createInBandProviderErrorFromText(text: string): Error | undefined {
	const detail = readInBandDetail(text);
	if (detail === undefined || !IN_BAND_RETRYABLE_TEXT_PATTERN.test(detail)) return undefined;
	const status = readLeadingStatus(detail);
	if (isRetryableStatus(status)) {
		return attach(new ProviderHttpError(formatInBandMessage(status, detail, undefined), status), IN_BAND_FLAGS);
	}
	return attach(new ProviderResponseError(detail, { kind: "runtime" }), IN_BAND_FLAGS);
}
