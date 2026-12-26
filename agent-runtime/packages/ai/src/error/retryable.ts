import { isRetryableError, isUnexpectedSocketCloseMessage } from "@lina-agent-runtime/utils";
import { getHeadersFromError, getShouldRetryFromHeaders } from "../utils/retry-after";
import {
	ALIYUN_MM_GATEWAY_PATTERN,
	CODEX_HTTP_BODY_READ_ERROR_PATTERN,
	isRetryableStreamEnvelopeError,
	isTransientStreamDropError,
	isTransientStreamParseError,
	isUsageLimit,
	status,
	TRANSIENT_TRANSPORT_PATTERN,
} from "./flags";

/** Pure predicate over a status code already in hand: 408, 429, or any 5xx. */
export function isTransientStatus(status: number | undefined): boolean {
	return status !== undefined && (status === 408 || status === 429 || status >= 500);
}

// Provider-stream transient phrasings outside TRANSIENT_TRANSPORT_PATTERN (TLS record corruption, H2 peer resets, code 1302).
const PROVIDER_TRANSIENT_EXTRA_PATTERN = /bad record mac|stream error.*received from peer|1302/i;

function isTransientTransportMessage(message: string): boolean {
	return message.includes("tls: bad record mac") || message.includes("type=server_error");
}

/**
 * Whether a provider stream error should retry against the same credential.
 * Account usage limits stay in credential rotation; non-408/429 4xx are terminal (except flaky Aliyun MM 400s);
 * an `x-should-retry` header overrides status and text heuristics.
 */
export function isProviderRetryableError(error: unknown): boolean {
	if (!(error instanceof Error)) return false;
	if (isUsageLimit(error)) return false;
	const verdict = getShouldRetryFromHeaders(getHeadersFromError(error));
	if (verdict !== undefined) return verdict;
	const httpStatus = status(error);
	if (httpStatus !== undefined && httpStatus >= 400 && httpStatus < 500 && httpStatus !== 408 && httpStatus !== 429) {
		return ALIYUN_MM_GATEWAY_PATTERN.test(error.message);
	}
	const msg = error.message.toLowerCase();
	if (
		isUnexpectedSocketCloseMessage(msg) ||
		isTransientTransportMessage(msg) ||
		TRANSIENT_TRANSPORT_PATTERN.test(msg) ||
		CODEX_HTTP_BODY_READ_ERROR_PATTERN.test(msg) ||
		PROVIDER_TRANSIENT_EXTRA_PATTERN.test(msg) ||
		isTransientStreamParseError(error) ||
		isTransientStreamDropError(error) ||
		isRetryableStreamEnvelopeError(error)
	) {
		return true;
	}
	return isRetryableError(error);
}
