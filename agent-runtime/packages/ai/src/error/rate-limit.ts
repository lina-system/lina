import { asRecord } from "@lina-agent-runtime/utils";
import { extractRetryHint } from "@lina-agent-runtime/utils/fetch-retry";

/** Rate limit reason classification and backoff calculation utilities. */
export type RateLimitReason =
	| "QUOTA_EXHAUSTED"
	| "INSUFFICIENT_G1_CREDITS_BALANCE"
	| "RATE_LIMIT_EXCEEDED"
	| "CONCURRENT_LIMIT"
	| "MODEL_CAPACITY_EXHAUSTED"
	| "SERVER_ERROR"
	| "UNKNOWN";

const QUOTA_EXHAUSTED_BACKOFF_MS = 30 * 60 * 1000;
const RATE_LIMIT_EXCEEDED_BACKOFF_MS = 30 * 1000;
const CONCURRENT_LIMIT_BACKOFF_MS = 5 * 1000;
const MODEL_CAPACITY_BASE_MS = 45 * 1000;
const MODEL_CAPACITY_JITTER_MS = 30 * 1000;
const SERVER_ERROR_BACKOFF_MS = 20 * 1000;
const LONG_RATE_LIMIT_DELAY_MS = 5 * 60 * 1000;

const ACCOUNT_RATE_LIMIT_PATTERN =
	/\baccount(?:'s)?\b[^\n]{0,80}\brate.?limit\b|\brate.?limit\b[^\n]{0,80}\baccount\b/i;
const INSUFFICIENT_BALANCE_PATTERN = /insufficient.?balance/i;
const CREDITS_EXHAUSTED_PATTERN =
	/\b(?:exceed\w*|insufficient|not enough)\b[^\n]{0,40}\bcredits?\b|\bcredits?\b[^\n]{0,40}\b(?:exhausted|depleted)\b/i;
// Bound to exact sentence/code so diagnostics like "Failed to fetch usage credits" never rotate credentials.
const ANTHROPIC_CREDITS_REQUIRED_PATTERN = /\busage credits are required\b|\bcredits_required\b/i;
// Trailing `\b` excludes Cursor's USAGE_PRICING_REQUIRED_CHANGEABLE.
const PREPAID_BALANCE_EXHAUSTED_PATTERN =
	/\busage_pricing_required\b|\bprepaid balance\b[^\n]{0,40}\b(?:used up|exhausted|depleted)\b/i;
// Trailing `\b` excludes "spending capacity" (a throttle, not a billing ceiling).
const SPEND_LIMIT_PATTERN = /spend(?:ing)?[\s_-]?(?:limit|cap)\b/i;
const BUDGET_EXCEEDED_PATTERN = /\bbudget(?:[\s_-]+has[\s_-]+been)?[\s_-]+exceeded\b/i;
const SUBSCRIPTION_CAP_PATTERN =
	/\b(?:subscription|plan|membership)\b[^\n]{0,80}\b(?:rate.?limits?|quota|cap)\b|\b(?:rate.?limits?|quota|cap)\b[^\n]{0,80}\b(?:subscription|plan|membership)\b/i;
const TRANSIENT_INTERVAL_RATE_LIMIT_PATTERN = /\bper\s+(?:second|minute)\b/i;
const OPENROUTER_DAILY_FREE_LIMIT_PATTERN = /\bfree[-_ ]models[-_ ]per[-_ ]day\b/i;
const DAILY_QUOTA_CAP_PATTERN = /\b(?:tokens|requests) per day\b|\breached today's\b[^\n]{0,80}\blimit\b/i;
const CLINE_PASS_QUOTA_PATTERN = /clinepass limit|free limit reached on model/i;
const RESOURCE_EXHAUSTED_PATTERN = /resource.?exhausted/gi;
// Require a cap signal near "concurrent" so feature denials ("concurrent invocation is not supported") stay excluded.
const CONCURRENT_LIMIT_PATTERN =
	/\btoo many\s+concurren\w*\s+(?:requests?|invocations?)\b|\bconcurren\w*\b[^\n]{0,60}\b(?:limit|quota|exceed\w*|reach\w*)\b|\b(?:limit|quota|exceed\w*|reach\w*)\b[^\n]{0,60}\bconcurren\w*\b|\bconcurren[a-z]*[-_](?:[a-z]+[_-])*(?:limit|quota|exceed\w*|reach\w*)/i;
// Gate "will reset" on account-specific wording so per-minute "Rate limit will reset in 30 seconds" stays transient.
const ACCOUNT_SCOPED_403_PATTERN =
	/\b(?:overall|account|organization|team|workspace)\b[^\n]{0,40}\b(?:message |request )?rate.?limit\b|\byour\b[^\n]{0,30}\b(?:limit )?will reset\b/i;
// Anchor 上限 on 使用/用量 so CN rate/concurrency caps (速率达到上限, 并发请求数已达上限) never rotate credentials.
const CN_QUOTA_EXHAUSTED_PATTERN =
	/(?:使用|用量).{0,30}?上限|(?:额度|配额)已?(?:用|耗)(?:完|尽)|限额.{0,30}重置|余额不足/;
const CN_TRANSIENT_CAP_PATTERN =
	/速率.{0,30}上限|频率.{0,30}上限|每分钟.{0,30}上限|并发.{0,30}上限|使用.{0,30}(?:速率|频率|每分钟|并发).{0,30}上限/;
const CN_THROTTLE_PATTERN = /速率(?:限制|过快)|频率(?:过高|过快)|过于频繁|稍后[重再]试/;
// DashScope TPM/TPS throttle uses OpenAI billing wording but links `#token-limit`; require both anchor and sentence.
const DASHSCOPE_TOKEN_LIMIT_DOC_PATTERN = /error-code[^()\s]*#token-limit/i;
const DASHSCOPE_TOKEN_LIMIT_MESSAGE_PATTERN =
	/\byou exceeded your current quota, please check your plan and billing details\b/i;
// Subordinate to account-scoped checks in parseRateLimitReason so plan/spend caps referencing TPM keep quota status.
const TPM_RPM_THROTTLE_PATTERN =
	/\b(?:tpm|rpm)\b[^\n]{0,40}\b(?:exhaust\w*|exceed\w*|limit\w*|throttl\w*|reach\w*)\b|\b(?:exhaust\w*|exceed\w*|limit\w*|throttl\w*|reach\w*)\b[^\n]{0,40}\b(?:tpm|rpm)\b|\bRateLimitExceeded\.(?:Endpoint)?(?:TPM|RPM)\w*/i;
const ZERO_ALLOWANCE_PATTERN = /\bx-ratelimit-limit-[a-z0-9-]+:\s*0(?![\d.])/i;
const USAGE_LIMIT_PATTERN =
	/usage.?limit|usage_limit_reached|usage_not_included|limit_reached|quota.?(?:exceeded|reached|insufficient)|额度不足|额度耗尽|resource.?exhausted|(?:daily|weekly) usage quota has been exhausted|insufficient.?(?:balance|quota)|balance.?exhausted|run out of credits|out of credits|out of (?:extra )?usage|spending[- _]?limit|personal-team-blocked|clinepass limit|free limit reached on model|access_terminated_error/i;
const STATUS_402_QUOTA_PATTERN =
	/\b(?:payment(?:\s+is)?[-_.\s]*required|deactivated_workspace|insufficient.?(?:balance|credits?|account.?funds)|requires?\s+more\s+credits|billing[-_.\s]*(?:verification|error|issue)|can only afford|positive\s+credit\s+balance\s+(?:is\s+)?required)\b/i;
const BILLING_ERROR_CODE_PATTERN = /^billing_(?:error|not_configured)$/i;
const BILLING_ERROR_FIELD_PATTERN = /\b(?:type|code|param)=billing_(?:error|not_configured)(?=[\s)]|$)/i;
const OUT_OF_CREDIT_PATTERN = /\bout of credit|\badd (?:more )?credit|\btop ?up\b/i;
// OpenRouter 402 credit reservation frees as active requests settle, so it is transient rather than a billing wall.
const IN_FLIGHT_CREDIT_RESERVATION_PATTERN = /\bin-flight requests\b/i;
// Only wording naming "this model" is model-scoped; pooled caps ("free model rate limit") stay account-wide.
const MODEL_SCOPED_LIMIT_PATTERN = /\blimit for this model\b/i;

const INSUFFICIENT_QUOTA_PATTERN = /\binsufficient_quota\b/i;
const NON_ASCII_PATTERN = /[^\x00-\x7f]/;

function matchesQuotaExhaustedPattern(msg: string, lower: string): boolean {
	return (
		(lower.includes("account") && ACCOUNT_RATE_LIMIT_PATTERN.test(msg)) ||
		(lower.includes("spend") && SPEND_LIMIT_PATTERN.test(msg)) ||
		(lower.includes("budget") && BUDGET_EXCEEDED_PATTERN.test(msg)) ||
		(lower.includes("free") && OPENROUTER_DAILY_FREE_LIMIT_PATTERN.test(msg)) ||
		((lower.includes("per day") || lower.includes("today's")) && DAILY_QUOTA_CAP_PATTERN.test(msg)) ||
		((lower.includes("clinepass") || lower.includes("free limit")) && CLINE_PASS_QUOTA_PATTERN.test(msg)) ||
		(lower.includes("credit") && ANTHROPIC_CREDITS_REQUIRED_PATTERN.test(msg)) ||
		((lower.includes("usage_pricing_required") || lower.includes("prepaid")) &&
			PREPAID_BALANCE_EXHAUSTED_PATTERN.test(msg))
	);
}

function matchesUsageLimitPattern(msg: string, lower: string): boolean {
	return (
		USAGE_LIMIT_PATTERN.test(msg) ||
		(lower.includes("credit") &&
			(ANTHROPIC_CREDITS_REQUIRED_PATTERN.test(msg) || CREDITS_EXHAUSTED_PATTERN.test(msg))) ||
		((lower.includes("usage_pricing_required") || lower.includes("prepaid")) &&
			PREPAID_BALANCE_EXHAUSTED_PATTERN.test(msg)) ||
		(lower.includes("budget") && BUDGET_EXCEEDED_PATTERN.test(msg)) ||
		(lower.includes("spend") && SPEND_LIMIT_PATTERN.test(msg)) ||
		(lower.includes("account") && ACCOUNT_RATE_LIMIT_PATTERN.test(msg)) ||
		(lower.includes("free") && OPENROUTER_DAILY_FREE_LIMIT_PATTERN.test(msg)) ||
		((lower.includes("per day") || lower.includes("today's")) && DAILY_QUOTA_CAP_PATTERN.test(msg)) ||
		(lower.includes("x-ratelimit-limit-") && ZERO_ALLOWANCE_PATTERN.test(msg))
	);
}

function matchesBillingCapPattern(msg: string, lower: string): boolean {
	return (
		(lower.includes("credit") &&
			(OUT_OF_CREDIT_PATTERN.test(msg) ||
				CREDITS_EXHAUSTED_PATTERN.test(msg) ||
				ANTHROPIC_CREDITS_REQUIRED_PATTERN.test(msg))) ||
		(lower.includes("top") && OUT_OF_CREDIT_PATTERN.test(msg)) ||
		(lower.includes("balance") && INSUFFICIENT_BALANCE_PATTERN.test(msg)) ||
		((lower.includes("usage_pricing_required") || lower.includes("prepaid")) &&
			PREPAID_BALANCE_EXHAUSTED_PATTERN.test(msg)) ||
		(lower.includes("spend") && SPEND_LIMIT_PATTERN.test(msg)) ||
		(lower.includes("insufficient_quota") && INSUFFICIENT_QUOTA_PATTERN.test(msg)) ||
		(lower.includes("x-ratelimit-limit-") && ZERO_ALLOWANCE_PATTERN.test(msg))
	);
}

function hasModelCapacityTerm(lower: string): boolean {
	return lower.includes("capacity") || lower.includes("overloaded") || lower.includes("529") || lower.includes("503");
}

function hasRateLimitTerm(lower: string): boolean {
	return (
		lower.includes("per minute") ||
		lower.includes("rate limit") ||
		lower.includes("too many requests") ||
		lower.includes("presque")
	);
}

// Includes xAI SuperGrok 403 "run out of credits" / spending-limit so it rotates instead of failing auth.
function hasQuotaExhaustedTerm(lower: string): boolean {
	return (
		lower.includes("exhausted") ||
		lower.includes("quota") ||
		lower.includes("usage limit") ||
		lower.includes("run out of credits") ||
		lower.includes("out of credits") ||
		lower.includes("spending-limit") ||
		lower.includes("spending limit") ||
		lower.includes("access_terminated_error")
	);
}

function hasServerErrorTerm(lower: string): boolean {
	return lower.includes("500") || lower.includes("internal error") || lower.includes("internal server error");
}

function hasDailyQuotaToken(combined: string): boolean {
	return combined.includes("perday") || combined.includes("daily") || combined.includes("per_day");
}

function hasShortWindowQuotaToken(combined: string): boolean {
	return (
		combined.includes("perminute") ||
		combined.includes("per_minute") ||
		combined.includes("persecond") ||
		combined.includes("per_second") ||
		combined.includes("per100seconds") ||
		combined.includes("per_100_seconds")
	);
}

const GOOGLE_RPC_ERROR_INFO_TYPE = "type.googleapis.com/google.rpc.ErrorInfo";
const GOOGLE_RPC_QUOTA_FAILURE_TYPE = "type.googleapis.com/google.rpc.QuotaFailure";
const GOOGLE_RPC_RETRY_INFO_TYPE = "type.googleapis.com/google.rpc.RetryInfo";

function matchesSubscriptionCapText(errorMessage: string, lower: string): boolean {
	return (
		(lower.includes("subscription") || lower.includes("plan") || lower.includes("membership")) &&
		SUBSCRIPTION_CAP_PATTERN.test(errorMessage) &&
		!TRANSIENT_INTERVAL_RATE_LIMIT_PATTERN.test(errorMessage)
	);
}

function isCnQuotaExhausted(errorMessage: string): boolean {
	return (
		NON_ASCII_PATTERN.test(errorMessage) &&
		CN_QUOTA_EXHAUSTED_PATTERN.test(errorMessage) &&
		!CN_TRANSIENT_CAP_PATTERN.test(errorMessage)
	);
}

function isQuotaExhaustedReason(reason: RateLimitReason): boolean {
	return reason === "QUOTA_EXHAUSTED" || reason === "INSUFFICIENT_G1_CREDITS_BALANCE";
}

/** Whether an error message reports a daily quota cap (resets at the day boundary, not within minutes). */
export function isDailyQuotaCapText(errorMessage: string): boolean {
	return DAILY_QUOTA_CAP_PATTERN.test(errorMessage);
}

/** True for DashScope/Bailian's documented OpenAI-compatible TPM/TPS throttle. */
export function isDashScopeTokenLimitText(errorMessage: string): boolean {
	return (
		errorMessage.includes("#") &&
		DASHSCOPE_TOKEN_LIMIT_DOC_PATTERN.test(errorMessage) &&
		DASHSCOPE_TOKEN_LIMIT_MESSAGE_PATTERN.test(errorMessage)
	);
}

/** Actionable suffix for a 429 whose `x-ratelimit-limit-*` header reported a zero allowance. */
export function formatZeroAllowanceNotice(header: string): string {
	return `(${header}: 0 — this plan grants no allowance for the model; switch models or upgrade the plan)`;
}

/** Parse an embedded JSON object from an error message. */
export function parseJsonBody(errorMessage: string): Record<string, unknown> | undefined {
	const start = errorMessage.indexOf("{");
	const end = errorMessage.lastIndexOf("}");
	if (start < 0 || end < start) return undefined;
	try {
		return asRecord(JSON.parse(errorMessage.slice(start, end + 1))) ?? undefined;
	} catch {
		return undefined;
	}
}

function parseGoogleRpcRateLimitReason(errorMessage: string, lowerWithStatus?: string): RateLimitReason | undefined {
	if (!errorMessage.includes("{")) return undefined;
	if (
		lowerWithStatus !== undefined &&
		!lowerWithStatus.includes("resource_exhausted") &&
		!errorMessage.includes("\\u")
	) {
		return undefined;
	}
	const error = asRecord(parseJsonBody(errorMessage)?.error);
	if (typeof error?.status !== "string" || error.status.trim().toUpperCase() !== "RESOURCE_EXHAUSTED") {
		return undefined;
	}
	if (!Array.isArray(error.details)) return undefined;

	// 1. ErrorInfo: terminal quota/capacity wins immediately; hold generic RATE_LIMIT_EXCEEDED until QuotaFailure.
	let sawGenericRateLimitInfo = false;
	for (const value of error.details) {
		const detail = asRecord(value);
		if (detail?.["@type"] !== GOOGLE_RPC_ERROR_INFO_TYPE || typeof detail.reason !== "string") continue;
		const reason = detail.reason.trim().toUpperCase();
		if (reason === "MODEL_CAPACITY_EXHAUSTED" || reason === "MODEL_CAPACITY_EXCEEDED")
			return "MODEL_CAPACITY_EXHAUSTED";
		if (reason === "QUOTA_EXHAUSTED" || reason === "INSUFFICIENT_G1_CREDITS_BALANCE") return reason;
		if (reason === "RATE_LIMIT_EXCEEDED") sawGenericRateLimitInfo = true;
	}

	// 2. QuotaFailure: scan all violations so any daily cap or zero quotaValue dominates short windows.
	let sawShortWindowViolation = false;
	for (const value of error.details) {
		const detail = asRecord(value);
		if (detail?.["@type"] !== GOOGLE_RPC_QUOTA_FAILURE_TYPE || !Array.isArray(detail.violations)) continue;
		for (const v of detail.violations) {
			const violation = asRecord(v);
			const qv = violation?.quotaValue;
			if ((typeof qv === "string" || typeof qv === "number") && /^\s*0+(?:\.0+)?\s*$/.test(String(qv))) {
				return "QUOTA_EXHAUSTED";
			}
			const combined = `${typeof violation?.quotaId === "string" ? violation.quotaId.toLowerCase() : ""} ${typeof violation?.quotaMetric === "string" ? violation.quotaMetric.toLowerCase() : ""}`;
			if (hasDailyQuotaToken(combined)) return "QUOTA_EXHAUSTED";
			if (hasShortWindowQuotaToken(combined)) sawShortWindowViolation = true;
		}
	}
	if (sawShortWindowViolation || sawGenericRateLimitInfo) {
		const retryDelayMs = extractRetryHint(undefined, errorMessage);
		return retryDelayMs !== undefined && retryDelayMs >= LONG_RATE_LIMIT_DELAY_MS
			? "QUOTA_EXHAUSTED"
			: "RATE_LIMIT_EXCEEDED";
	}

	// 3. Standalone RetryInfo when neither ErrorInfo nor QuotaFailure decided.
	for (const value of error.details) {
		if (asRecord(value)?.["@type"] !== GOOGLE_RPC_RETRY_INFO_TYPE) continue;
		const retryDelayMs = extractRetryHint(undefined, errorMessage);
		if (retryDelayMs !== undefined) {
			return retryDelayMs >= LONG_RATE_LIMIT_DELAY_MS ? "QUOTA_EXHAUSTED" : "RATE_LIMIT_EXCEEDED";
		}
	}
	return undefined;
}

function parseRateLimitReasonCore(errorMessage: string, lowerWithStatus: string): RateLimitReason {
	const lower = lowerWithStatus.includes("resource")
		? lowerWithStatus.replace(RESOURCE_EXHAUSTED_PATTERN, "")
		: lowerWithStatus;
	const hasResourceExhaustedStatus = lower !== lowerWithStatus;

	if (
		(lowerWithStatus.includes("x-ratelimit-limit-") && ZERO_ALLOWANCE_PATTERN.test(errorMessage)) ||
		isCnQuotaExhausted(errorMessage)
	) {
		return "QUOTA_EXHAUSTED";
	}
	if (isDashScopeTokenLimitText(errorMessage)) return "RATE_LIMIT_EXCEEDED";
	if (lowerWithStatus.includes("concurren") && CONCURRENT_LIMIT_PATTERN.test(errorMessage)) return "CONCURRENT_LIMIT";
	if (hasModelCapacityTerm(lower)) return "MODEL_CAPACITY_EXHAUSTED";
	if (
		matchesQuotaExhaustedPattern(errorMessage, lowerWithStatus) ||
		matchesSubscriptionCapText(errorMessage, lowerWithStatus)
	) {
		return "QUOTA_EXHAUSTED";
	}
	if (
		hasRateLimitTerm(lower) ||
		((lowerWithStatus.includes("tpm") || lowerWithStatus.includes("rpm")) &&
			TPM_RPM_THROTTLE_PATTERN.test(errorMessage))
	) {
		return "RATE_LIMIT_EXCEEDED";
	}
	if (
		hasQuotaExhaustedTerm(lower) ||
		(lowerWithStatus.includes("balance") && INSUFFICIENT_BALANCE_PATTERN.test(errorMessage)) ||
		(lowerWithStatus.includes("credit") && CREDITS_EXHAUSTED_PATTERN.test(errorMessage))
	) {
		return "QUOTA_EXHAUSTED";
	}
	if (hasServerErrorTerm(lower)) return "SERVER_ERROR";
	return hasResourceExhaustedStatus ? "MODEL_CAPACITY_EXHAUSTED" : "UNKNOWN";
}

/** Classify a rate-limit error message; bare `resource_exhausted` maps to transient `MODEL_CAPACITY_EXHAUSTED`. */
export function parseRateLimitReason(errorMessage: string): RateLimitReason {
	const lowerWithStatus = errorMessage.toLowerCase();
	if (errorMessage.includes("{")) {
		const structuredReason = parseGoogleRpcRateLimitReason(errorMessage, lowerWithStatus);
		if (structuredReason !== undefined) return structuredReason;
	}
	return parseRateLimitReasonCore(errorMessage, lowerWithStatus);
}

/** Backoff delay in ms for a rate limit reason; `MODEL_CAPACITY_EXHAUSTED` adds jitter. */
export function calculateRateLimitBackoffMs(reason: RateLimitReason): number {
	switch (reason) {
		case "RATE_LIMIT_EXCEEDED":
			return RATE_LIMIT_EXCEEDED_BACKOFF_MS;
		case "CONCURRENT_LIMIT":
			return CONCURRENT_LIMIT_BACKOFF_MS;
		case "MODEL_CAPACITY_EXHAUSTED":
			return MODEL_CAPACITY_BASE_MS + Math.random() * MODEL_CAPACITY_JITTER_MS;
		case "SERVER_ERROR":
			return SERVER_ERROR_BACKOFF_MS;
		default:
			return QUOTA_EXHAUSTED_BACKOFF_MS;
	}
}

/** Status codes that represent an account-local usage cap absent richer body classification. */
export function isUsageLimitStatus(status: number | undefined): boolean {
	return status === 429 || status === 402;
}

export function is402BillingCapBody(message: string | undefined, knownReason?: RateLimitReason): boolean {
	if (message === undefined || isOpaqueStatusBody(message)) return true;
	if (BILLING_ERROR_CODE_PATTERN.test(message) || BILLING_ERROR_FIELD_PATTERN.test(message)) return true;
	if (message.includes("{")) {
		const body = parseJsonBody(message);
		const error = asRecord(body?.error) ?? body;
		if (
			(typeof error?.type === "string" && BILLING_ERROR_CODE_PATTERN.test(error.type)) ||
			(typeof error?.code === "string" && BILLING_ERROR_CODE_PATTERN.test(error.code)) ||
			(typeof error?.param === "string" && BILLING_ERROR_CODE_PATTERN.test(error.param))
		) {
			return true;
		}
	}
	if (STATUS_402_QUOTA_PATTERN.test(message)) return true;
	const reason = knownReason ?? parseRateLimitReason(message);
	return isQuotaExhaustedReason(reason) || reason === "CONCURRENT_LIMIT";
}

/** Whether a usage-limit refusal is a billing cap (waiting never clears it) rather than a time window. */
export function isBillingCapUsageLimit(status: number | undefined, message: string | undefined): boolean {
	if (message === undefined) return false;
	const lower = message.toLowerCase();
	const reason = parseRateLimitReason(message);
	if (reason === "CONCURRENT_LIMIT" && status !== 402) return false;
	if (isDashScopeTokenLimitText(message) || IN_FLIGHT_CREDIT_RESERVATION_PATTERN.test(message)) return false;
	if (status === 402) return is402BillingCapBody(message, reason);
	return reason === "INSUFFICIENT_G1_CREDITS_BALANCE" || matchesBillingCapPattern(message, lower);
}

/** Whether a failure should burn one credential and rotate to a sibling account. */
export function isUsageLimitOutcome(status: number | undefined, message: string | undefined): boolean {
	if (!message) return isUsageLimitStatus(status);
	const lower = message.toLowerCase();
	if (message.includes("{")) {
		const structuredReason = parseGoogleRpcRateLimitReason(message, lower);
		if (structuredReason !== undefined) return isQuotaExhaustedReason(structuredReason);
	}
	const reason = parseRateLimitReasonCore(message, lower);
	if (reason === "CONCURRENT_LIMIT" && status !== 402) return false;
	if (
		!isDashScopeTokenLimitText(message) &&
		!(
			(lower.includes("tpm") || lower.includes("rpm")) &&
			TPM_RPM_THROTTLE_PATTERN.test(message) &&
			reason === "RATE_LIMIT_EXCEEDED"
		) &&
		(matchesUsageLimitPattern(message, lower) ||
			isCnQuotaExhausted(message) ||
			matchesSubscriptionCapText(message, lower))
	) {
		return true;
	}
	// Devin/Codeium Connect deliver account-scoped caps on 403 or statusless trailers.
	if ((status === 403 || status === undefined) && isAccountScopedCapText(message)) return true;
	if (status === 402 && is402BillingCapBody(message, reason)) return true;
	if (!isUsageLimitStatus(status)) return false;
	if (isOpaqueStatusBody(message)) return true;
	return isQuotaExhaustedReason(reason);
}

/** True when a 429/402 body carries no signal beyond the status/HTTP framing itself (conservative rotate). */
export function isOpaqueStatusBody(message: string): boolean {
	const cleaned = message
		.replace(/^\S+ request failed:/, "")
		.replace(/\b(?:429|402)\b/g, "")
		.replace(/\b(?:http|https|status|error|code|response|message)\b/gi, "")
		.replace(/\(?\bno body\b\)?/gi, "");
	// Only recognized Latin words or CN phrases count as informative; unknown scripts stay opaque and rotate.
	return (
		!/[a-z\d]{3,}/i.test(cleaned) &&
		(!NON_ASCII_PATTERN.test(cleaned) ||
			(!CN_QUOTA_EXHAUSTED_PATTERN.test(cleaned) &&
				!CN_TRANSIENT_CAP_PATTERN.test(cleaned) &&
				!CN_THROTTLE_PATTERN.test(cleaned)))
	);
}

/** Internal text matcher for usage/quota-limit phrasing; external callers should use `isUsageLimit`. */
export function matchesUsageLimitText(errorMessage: string): boolean {
	const lower = errorMessage.toLowerCase();
	if (errorMessage.includes("{")) {
		const structuredReason = parseGoogleRpcRateLimitReason(errorMessage, lower);
		if (structuredReason !== undefined) return isQuotaExhaustedReason(structuredReason);
	}
	if (isDashScopeTokenLimitText(errorMessage)) return false;
	// Rolling TPM/RPM windows self-heal unless an earlier account-scoped arm already yielded QUOTA_EXHAUSTED.
	if (
		(lower.includes("tpm") || lower.includes("rpm")) &&
		TPM_RPM_THROTTLE_PATTERN.test(errorMessage) &&
		parseRateLimitReasonCore(errorMessage, lower) === "RATE_LIMIT_EXCEEDED"
	) {
		return false;
	}
	return (
		matchesUsageLimitPattern(errorMessage, lower) ||
		isCnQuotaExhausted(errorMessage) ||
		matchesSubscriptionCapText(errorMessage, lower)
	);
}

/** Account-scoped cap phrasing delivered on a 403 or statusless Connect trailer. */
export function isAccountScopedCapText(message: string): boolean {
	return ACCOUNT_SCOPED_403_PATTERN.test(message);
}

/** Whether a usage-limit refusal's text names only the requested model (e.g. Devin per-model limit). */
export function isModelScopedLimitText(message: string): boolean {
	return MODEL_SCOPED_LIMIT_PATTERN.test(message);
}

/** Mark `error` as a per-model usage limit so credential bookkeeping blocks only that model. */
export function markModelScopedLimit<E extends object>(error: E): E {
	Object.defineProperty(error, "errorModelScoped", { value: true, enumerable: false, configurable: true });
	return error;
}

/** Whether `failure` is a usage limit scoped to its model; see {@link markModelScopedLimit}. */
export function isModelScopedLimit(failure: unknown): boolean {
	return (
		typeof failure === "object" &&
		failure !== null &&
		"errorModelScoped" in failure &&
		failure.errorModelScoped === true
	);
}

/** A concurrency cap on a non-402 status is shed-and-backoff, not credential-rotatable. */
export function isConcurrencyCapExclusion(status: number | undefined, message: string | undefined): boolean {
	return message !== undefined && parseRateLimitReason(message) === "CONCURRENT_LIMIT" && status !== 402;
}
