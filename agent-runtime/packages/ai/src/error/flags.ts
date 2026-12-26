import { THINKING_EFFORTS } from "@lina-agent-runtime/catalog/effort";
import { isUnexpectedSocketCloseMessage } from "@lina-agent-runtime/utils/fetch-retry";
import type { Api, AssistantMessage, Usage } from "../types";
import { AwsCredentialsError } from "./aws";
import {
	AnthropicConnectionError,
	AnthropicConnectionTimeoutError,
	ProviderHttpError,
	STREAM_ENVELOPE_ERROR_PREFIX,
} from "./classes";
import {
	is402BillingCapBody,
	isAccountScopedCapText,
	isDashScopeTokenLimitText,
	isOpaqueStatusBody,
	isUsageLimitStatus,
	matchesUsageLimitText,
	parseJsonBody,
	parseRateLimitReason,
} from "./rate-limit";

export const Flag = {
	Class: 0x1000,
	ThinkingLoop: 0x0001_0000,
	Transient: 0x0002_0000,
	Timeout: 0x0004_0000,
	UsageLimit: 0x0008_0000,
	StaleResponsesItem: 0x0010_0000,
	MalformedFunctionCall: 0x0020_0000,
	ProviderFinishError: 0x0040_0000,
	EmptyResponse: 0x0000_2000,
	ContentBlocked: 0x0000_8000,
	/** Account-scoped provider policy denial that may succeed with another credential. */
	AccountPolicy: 0x0000_4000,
	ContextOverflow: 0x0080_0000,
	AuthFailed: 0x0100_0000,
	SilentAbort: 0x0200_0000,
	UserInterrupt: 0x0400_0000,
	Abort: 0x0800_0000,
	/** Strict-tool rejection (400): grammar too large, schema too complex, or structured outputs unsupported. */
	Grammar: 0x1000_0000,
	/** Anthropic model/account does not support fast mode / the `speed` parameter. */
	FastModeUnsupported: 0x2000_0000,
	/** OAuth refresh failed definitively — the stored grant is dead, re-login required. */
	OAuthExpiry: 0x4000_0000,
	/** Low bit above HTTP status codes (100-599): endpoint rejected `cache_control` with a 400. */
	CacheControlUnsupported: 0x0000_0800,
	/** Low bit above HTTP status codes (100-599): transport already exhausted its retry budget. */
	RetriesExhausted: 0x0000_0400,
	/** HTTP 413 byte/media rejection — token compaction cannot shrink bytes or media budgets (#9235). */
	PayloadRejected: 0x8000_0000,
} as const;

export type Flag = (typeof Flag)[keyof typeof Flag];

const KIND_MASK =
	Flag.ThinkingLoop |
	Flag.Transient |
	Flag.Timeout |
	Flag.UsageLimit |
	Flag.StaleResponsesItem |
	Flag.MalformedFunctionCall |
	Flag.ProviderFinishError |
	Flag.EmptyResponse |
	Flag.ContentBlocked |
	Flag.AccountPolicy |
	Flag.ContextOverflow |
	Flag.AuthFailed |
	Flag.PayloadRejected |
	Flag.SilentAbort |
	Flag.UserInterrupt |
	Flag.Abort |
	Flag.Grammar |
	Flag.FastModeUnsupported |
	Flag.CacheControlUnsupported |
	Flag.RetriesExhausted |
	Flag.OAuthExpiry;

const RETRIABLE_KINDS =
	Flag.Transient |
	Flag.UsageLimit |
	Flag.ThinkingLoop |
	Flag.StaleResponsesItem |
	Flag.ProviderFinishError |
	Flag.EmptyResponse;

const CONTEXT_OVERFLOW_EVIDENCE_PATTERNS = [
	/prompt is too long/i, // Anthropic
	/input is too long for requested model/i, // Amazon Bedrock
	/exceeds the context window/i, // OpenAI (Completions & Responses API)
	/input token count.*exceeds the maximum/i, // Google (Gemini)
	/maximum prompt length is \d+/i, // xAI (Grok)
	/reduce the length of the messages/i, // Groq
	/maximum context length is \d+ tokens/i, // OpenRouter
	/exceeds the available context size/i, // llama.cpp
	/\bprompt\s*\(\s*\d+\s+tokens\s*\)\s*\+\s*max\s+tokens\s*\(\s*\d+\s*\)\s+exceeds\s+the\s+context\s*\(\s*\d+\s*\)/i, // Strata
	/\bprompt\s*\(\s*\d+\s+tokens\s*\)\s+leaves\s+no\s+room\s+to\s+answer\s+in\s+the\s+context\s*\(\s*\d+\s*\)/i, // Strata
	/requested tokens?.*exceed.*context (window|length|size)/i,
	/context (window|length|size).*(exceeded|overflow|too small)/i,
	/(prompt|input).*(too long|too large).*(context|n_ctx)/i,
	/requested tokens?.*(exceeds?|greater than).*(n_ctx|context)/i,
	/greater than the context length/i, // LM Studio
	/context window exceeds limit/i, // MiniMax
	/exceeded model token limit/i, // Kimi For Coding
	/context[_ ]length[_ ]exceeded/i,
	/too many tokens/i,
	/token limit exceeded/i,
	/request_too_large[^\n]*\btokens?\b/i,
	/\btokens?\b[^\n]*request_too_large/i,
	/model_context_window_exceeded/i, // z.ai
	/prompt filled the context window/i, // Ollama
	/exceeds the limit of \d+ tokens?\b/i,
	/chat history exceeds the \d+-message limit/i,
] as const;
// Also matches media budgets, so excluded from token-context evidence that vetoes PayloadRejected (#9235).
const GENERIC_LIMIT_OVERFLOW_PATTERN = /exceeds the limit of \d+/i;
const OVERFLOW_PATTERNS = [...CONTEXT_OVERFLOW_EVIDENCE_PATTERNS, GENERIC_LIMIT_OVERFLOW_PATTERN];
const CONTEXT_OVERFLOW_CODE_PATTERN =
	/^(?:context_length_exceeded|context_window_exceeded|model_context_window_exceeded)$/;

function hasTokenContextOverflowEvidence(text: string): boolean {
	return CONTEXT_OVERFLOW_EVIDENCE_PATTERNS.some(p => p.test(text));
}

function hasCauseTokenContextOverflowEvidence(error: unknown): boolean {
	const seen = new Set<object>();
	let link: unknown = error;
	while (link !== undefined && link !== null) {
		if (typeof link !== "object") return typeof link === "string" && hasTokenContextOverflowEvidence(link);
		if (seen.has(link)) break;
		seen.add(link);
		if ("message" in link && typeof link.message === "string" && hasTokenContextOverflowEvidence(link.message)) {
			return true;
		}
		if ("code" in link && typeof link.code === "string" && CONTEXT_OVERFLOW_CODE_PATTERN.test(link.code)) return true;
		if (!("cause" in link)) break;
		link = link.cause;
	}
	return false;
}

const OVERFLOW_NO_BODY_PATTERN = /\b4(00|13)\s*(status code)?\s*\(no body\)/i;
// Bare `413 (no body)` is intentionally dual-flagged so maintenance arbitrates against local headroom (#9235).
const PAYLOAD_REJECTION_PATTERNS = [
	/\b413\s*(?:status code\s*)?\(no body\)/i,
	/\b413\b[^.\n]{0,120}\b(?:request|payload|entity|body)\b[^.\n]{0,60}\b(?:exceed|too large|limit)/i,
	/request_too_large/i,
	/(?:payload|entity) too large/i,
	/request exceeds the maximum (?:size|number of bytes)/i,
	/\bmessage size \(\d+ bytes\) exceeds [\d.]+\s*MB limit/i, // Vertex AI 30 MB cap
] as const;

function matchesPayloadRejectionText(text: string): boolean {
	return PAYLOAD_REJECTION_PATTERNS.some(p => p.test(text)) && !hasTokenContextOverflowEvidence(text);
}

const TIMEOUT_PATTERN = /\b(?:operation\s+)?timed?\s*out\b|\btimeout\b|\bstream stall(?:ed|s|ing)?\b/i;
const TRANSIENT_ENVELOPE_PATTERN = /anthropic stream envelope error:/i;
const TRANSIENT_ENVELOPE_TRUNCATION_PATTERN = /before message_(?:start|delta|stop)/i;
export const STREAM_READ_ERROR_PATTERN = /stream[_ -]?read[_ -]?error/i;
export const PYTHON_HTTP2_STREAM_RESET_PATTERN = /<StreamReset stream_id:\d+, error_code:(?:2|7), remote_reset:True>/;
export const PYTHON_HTTP_INCOMPLETE_CHUNK_PATTERN =
	/peer closed connection without sending complete message body \(incomplete chunked read\)/;
export const CODEX_HTTP_BODY_READ_ERROR_PATTERN = /\btransport error reading codex response body\b/i;
const RESPONSES_REQUEST_BODY_READ_TIMEOUT_PATTERN = /\btimed out reading request body\b/i;

/** Exact HTTP request-body-read timeout diagnostic. */
export function isRequestBodyReadTimeout(status: number | undefined, message: string | undefined): boolean {
	return status === 408 && RESPONSES_REQUEST_BODY_READ_TIMEOUT_PATTERN.test(message ?? "");
}

/** Exact pre-output Responses 408 that needs a changed-request recovery path. */
export function isResponsesRequestBodyReadTimeout(message: {
	api?: Api;
	errorStatus?: number;
	errorMessage?: string;
	requestBodyReadTimeoutFullReplay?: boolean;
}): boolean {
	return (
		message.api === "openai-responses" &&
		message.requestBodyReadTimeoutFullReplay === true &&
		isRequestBodyReadTimeout(message.errorStatus, message.errorMessage)
	);
}

/** Codex code for the native turn lane refusing a mid-response `response.steer`. */
export const CODEX_NATIVE_LANE_STEER_REJECTED_CODE = "unsupported_native_inflight_message";

/** A Codex turn dropped by the native turn lane due to `response.steer`; safe to replay without steering. */
export function isCodexSteerRejection(message: { api?: Api; errorMessage?: string }): boolean {
	return (
		message.api === "openai-codex-responses" &&
		message.errorMessage?.includes(`code=${CODEX_NATIVE_LANE_STEER_REJECTED_CODE}`) === true
	);
}

/** Transport-failure wording marking an error transient (incl. undici, Go `net.ErrClosed`, and `networkFailureMessage`). */
export const TRANSIENT_TRANSPORT_PATTERN =
	/\b(?:no[_ -]?capacity|(?:high|peak)[ _-]?demand|(?:at|over|insufficient)[ _-]?capacity|capacity[ _-]?(?:exceeded|exhausted)|peak[ _-]?load)\b|overloaded|provider.?returned.?error|rate.?limit|too many requests|auth-gateway\s+5\d{2}(?=[:\s]|$)|\b(?:429|500|502|503|504)\b|service.?unavailable|temporar(?:y|ily)[ _-]?unavailable|server.?error|internal.?error|retry your request|network.?error|connection.?error|connection.?refused|unable.?to.?connect\.\s*is the computer able to access the url\?|other side closed|use of closed network connection|fetch failed|upstream.?connect|upstream.?request.?failed|reset before headers|socket hang up|timed? out|timeout|terminated|retry delay|stream stall|no error details in response|HTTP2(?:StreamReset|RefusedStream|EnhanceYourCalm)|nghttp2_(?:internal_error|refused_stream)|stream closed with error code nghttp2_(?:internal_error|refused_stream)|\bE(?:PROTO|TIMEOUT|TIMEDOUT|NOTFOUND|NETUNREACH|HOSTUNREACH|AI_AGAIN|CONNABORTED|CONNREFUSED|CONNRESET|PIPE)\b|\bUND_ERR_(?:BODY_TIMEOUT|CLOSED|CONNECT_TIMEOUT|HEADERS_TIMEOUT|SOCKET)\b|\bFailedToOpenSocket\b|no internet connection|couldn.?t reach|couldn.?t connect to|tls certificate verification failed|tls handshake (?:failed|timed? ?out|error)|malformed.?function.?call/i;
const AUTH_FAILURE_PATTERN =
	/\b(?:401|403|unauthorized|forbidden|authentication|auth[_ ]?unavailable|no auth available|(?:invalid|no)[_ ]?api[_ ]?key)\b/i;
const MALFORMED_FUNCTION_CALL_PATTERN =
	/\b(?:malformed[_. ]?(?:function[_. ]?call|response)|unexpected[_. ]?tool[_. ]?call)\b/i;
const PROVIDER_FINISH_ERROR_PATTERN = /\bProvider (?:returned error finish_reason|finish_reason:\s*error)\b/i;
const EMPTY_RESPONSE_PATTERN = /\bthought-only response without final output\b/i;
// Narrow to Gemini's finish reason so unrelated image API "malformed response" errors stay terminal.
const MALFORMED_RESPONSE_FINISH_PATTERN = /\bfinish reason:\s*MALFORMED_RESPONSE\b/i;
const CONTENT_FILTER_PATTERN = /\b(?:incomplete:\s*)?content_filter\b/i;
const ACCOUNT_POLICY_PATTERN = /\bcyber_policy\b|trusted access for cyber/i;
const PLAN_REQUIRED_PATTERN = /\brequires an active Google AI\b[^\n]{0,60}\bsubscription\b/i;
export const ANTHROPIC_ACCOUNT_POLICY_PATTERN =
	/\b(?:oauth_not_allowed_for_organization|permission_error)\b|\bOAuth authentication is currently not allowed for this organization\b/i;

/** Whether an error message represents an Anthropic account-scoped permission/policy denial. */
export function isAnthropicAccountPolicyText(text: string, provider?: string, statusArg?: number): boolean {
	if (provider !== undefined && provider !== "anthropic") return false;
	const statusCandidate = statusArg ?? (text ? status({ message: text }) : undefined);
	if (statusCandidate !== undefined && statusCandidate !== 403) return false;
	return ANTHROPIC_ACCOUNT_POLICY_PATTERN.test(text);
}

const IMMUTABLE_LATEST_THINKING_PATTERN =
	/messages\.\d+\.content\.\d+.*\b(?:thinking|redacted_thinking)\b.*\blatest assistant message cannot be modified\b/is;

/** Anthropic 400 rejecting a replayed latest assistant turn whose signed thinking blocks no longer verify. */
export function isImmutableLatestThinkingText(text: string): boolean {
	return IMMUTABLE_LATEST_THINKING_PATTERN.test(text);
}

const COMPACTION_CONTENT_MISMATCH_PATTERN = /\bcompaction_content_mismatch\b/i;

/** Anthropic 400 rejecting replayed signed content as modified; never retry, rotate, fallback, or compact (#15377). */
export function isSignedContentRejection(
	api: Api | undefined,
	message: { readonly errorStatus?: number; readonly errorId?: number; readonly errorMessage?: string },
): boolean {
	if (api !== "anthropic-messages") return false;
	const text = message.errorMessage ?? "";
	if (message.errorStatus !== 400 && message.errorId !== 400 && !text.startsWith("400 ")) return false;
	return IMMUTABLE_LATEST_THINKING_PATTERN.test(text) || COMPACTION_CONTENT_MISMATCH_PATTERN.test(text);
}

const CODEX_CHATGPT_ACCOUNT_MODEL_POLICY_PATTERN =
	/\bThe ['"]([^'"\r\n]+)['"] model is not supported when using Codex with a ChatGPT account\./i;
const CODEX_CHATGPT_ACCOUNT_MODEL_MAX_LENGTH = 256;
const CURSOR_PLAN_POLICY_MARKER_PATTERN = /\bERROR_RATE_LIMITED_CHANGEABLE\b/i;
const CURSOR_PLAN_POLICY_PATTERN = /\bNamed models unavailable\b|\bModel unavailable on\b|\bFree plans can only use\b/i;
const AGY_UNKNOWN_MODEL = /^Unknown model ID: (\S+)$/;
const PER_USER_QUOTA_MODEL_DENIAL_PATTERN = /\bModel (\S+) is not supported for per-user quota requests\b/;
const STALE_RESPONSE_ITEM_PATTERNS = [/\bItem with id ['"][^'"]+['"] not found\.?/i, /previous[ _]?response/i] as const;
const STALE_RESPONSE_ITEM_DETAIL_PATTERN = /not[ _]?found|invalid|expired|stale|zero[ _-]?data[ _-]?retention/i;
/** Deterministic llama.cpp/Ollama tool-call JSON parse 500; callers strip {@link Flag.Transient}. */
export const LLAMA_CPP_TOOL_CALL_PARSE_PATTERN =
	/failed to parse tool call arguments as json|\[json\.exception\.parse_error\.101\]/i;
// Fireworks decode-time logits NaN arrives as 400 invalid_request_error before output; replay succeeds.
const GENERATION_NAN_PATTERN = /floating[ _-]?point nan\b.*\bdetected in generation/is;
/** Flaky Aliyun DashScope multimodal gateway 400s on valid inline images; replay succeeds. */
export const ALIYUN_MM_GATEWAY_PATTERN = /provided url does not appear to be valid|download multimodal file timed out/i;
const GRAMMAR_TOO_LARGE_PATTERN = /compiled grammar/i;
const GRAMMAR_TOO_LARGE_DETAIL_PATTERN = /too large/i;
const SCHEMA_TOO_COMPLEX_PATTERN = /schema/i;
const SCHEMA_TOO_COMPLEX_DETAIL_PATTERN = /too complex/i;
const SCHEMA_COMPILE_PATTERN = /compil/i;
const INVALID_REQUEST_PATTERN = /invalid_request_error/i;
const STRUCTURED_OUTPUTS_PATTERN = /structured[_ -]?outputs?/i;
const FEATURE_NOT_SUPPORTED_PATTERN = /not (?:supported|available|enabled)|unsupported|does(?: not|n'?t) support/i;
// GCP org policy denial on Vertex AI (`disallowed feature structured_outputs`).
const VERTEX_STRUCTURED_OUTPUTS_POLICY_PATTERN = /\bdisallowed feature\s+structured[_ -]?outputs?\b/i;
const ANTHROPIC_STRICT_FIELD_PATTERN = /\btools\.\d+\.custom\.strict\b/i;
const EXTRA_INPUTS_NOT_PERMITTED_PATTERN = /extra inputs? (?:are|is) not permitted/i;
const STRICT_TOOL_SCHEMA_REJECTION_PATTERN = /invalid schema for function|invalid tool parameters schema/i;
const FAST_MODE_SPEED_PARAM_PATTERN = /\bspeed\b/i;
const FAST_MODE_NOT_SUPPORTED_PATTERN = /not support/i;
const FAST_MODE_RATE_LIMIT_PATTERN = /rate_limit_error/i;
const FAST_MODE_ENTITLEMENT_PATTERN = /fast mode/i;
// Broad bare-field match: distinguishing field vs nested option (`ttl`/`scope`) from prose is undecidable; the retry ladder decides.
const CACHE_CONTROL_FIELD_PATTERN = /\bcache_control\b/i;
const CACHE_CONTROL_REJECTION_PATTERN =
	/\bunexpected\b|\bunrecognized\b|\bnot permitted\b|\bnot allowed\b|\bnot recognized\b|\bnot supported\b|\bunsupported\b|\binvalid[_ ]field\b|\bextra (?:inputs?|fields?)\b/i;
// Catches snake_cased codes/validators (`unknown_parameter`, `unrecognized_keys`, protojson `Cannot find field`); `value`/`request` excluded to avoid false positives.
const CACHE_CONTROL_MEMBER_REFUSAL_PATTERN =
	/\b(?:un(?:known|permitted|supported|recognized|expected)|invalid|bad|not (?:an? )?(?:known|valid|accepted|supported|permitted|allowed|recognized))[_ -](?:field|name|param(?:eter)?|argument|key|propert(?:y|ies)|attribute|member|option|input)s?\b/i;
const CACHE_CONTROL_EMPTY_TEXT_PATTERN =
	/empty text block|text content block.*non-(?:empty|whitespace)|text.{0,40}must (?:be non-empty|not be empty)/i;
const OAUTH_DEFINITIVE_FAILURE_PATTERN =
	/invalid_grant|invalid_token|unauthorized_client|\brevoked\b|refresh[\s_]?token.*expired/i;
const OAUTH_TRANSIENT_FAILURE_PATTERN =
	/timeout|network|fetch failed|EPROTO|tls handshake (?:failed|timed? ?out|error)|ECONN(?:REFUSED|RESET)|ETIMEDOUT|ETIMEOUT|ENOTFOUND|ENETUNREACH|EHOSTUNREACH|FailedToOpenSocket|EAI_AGAIN|socket hang up|\b(?:408|425|429|5\d{2})\b|rate.?limit|too many requests|temporar|unavailable|forbidden|permission_denied|cloudflare|captcha/i;
const OAUTH_HTTP_AUTH_PATTERN = /\b401\b/;
const CLINE_PASS_SURFACE_GATE_PATTERN = /only available via cline product surfaces/i;
const OPENCODE_FREE_TIER_GATE_PATTERN = /\bfree tier can only be used from within OpenCode\b/i;
const CLIENT_ACCESS_DISABLED_PATTERN = /\bhas turned off [^\n]{0,60}\baccess for this sign-in\b/i;
const GITHUB_COPILOT_POLICY_DENIAL_PATTERN = /GitHub Copilot access denied \(HTTP 403\)/;
const STREAM_PARSE_TRUNCATION_PATTERN =
	/unterminated string|unexpected end of json input|unexpected end of data|unexpected eof|end of file|eof while parsing|truncated/i;
const STREAM_PARSE_DIAGNOSTIC_PATTERN =
	/(?:json parse error:\s*(?:unterminated string|unexpected end of json input|unexpected end of data|unexpected eof|end of file|eof while parsing|truncated)|json\.parse:\s*(?:unterminated string|unexpected end of data)|unexpected end of json input|unexpected eof|eof while parsing)/i;
const STREAM_EVENT_ORDER_PATTERN = /stream event order|before message_start/i;
const STREAM_DROP_PATTERN =
	/stream disconnected before completion|(?:stream|websocket) closed before response\.completed|stream (?:was )?interrupted|stream ended before (?:terminal (?:chunk|completion event)|message_(?:start|delta|stop))|socket disconnected before secure tls connection/i;

const ERROR_KIND_LABELS: readonly [Flag, string][] = [
	[Flag.ThinkingLoop, "thinking-loop"],
	[Flag.Transient, "transient"],
	[Flag.Timeout, "timeout"],
	[Flag.UsageLimit, "usage-limit"],
	[Flag.StaleResponsesItem, "stale-responses-item"],
	[Flag.MalformedFunctionCall, "malformed-function-call"],
	[Flag.ProviderFinishError, "provider-finish-error"],
	[Flag.EmptyResponse, "empty-response"],
	[Flag.ContentBlocked, "content-blocked"],
	[Flag.AccountPolicy, "account-policy"],
	[Flag.ContextOverflow, "context-overflow"],
	[Flag.PayloadRejected, "payload-rejected"],
	[Flag.AuthFailed, "auth-failed"],
	[Flag.SilentAbort, "silent-abort"],
	[Flag.UserInterrupt, "user-interrupt"],
	[Flag.Abort, "abort"],
	[Flag.RetriesExhausted, "retries-exhausted"],
];

const STATUS_MESSAGE_PATTERNS = [
	/\bstatus(?:_code)?[:=]\s*(\d{3})\b/i,
	/\bstatus\s+(\d{3})\b/i,
	/\bHTTP\s+(\d{3})\b/i,
	/\b(?:error|failed)\s*[:=]?\s*(\d{3})\b/i,
	/(?:^|\s)(\d{3})\s+(?:[A-Z][a-z]+(?:\s+[A-Z][a-z]+)*)/,
] as const;

function isCursorPlanPolicyText(text: string): boolean {
	return CURSOR_PLAN_POLICY_MARKER_PATTERN.test(text) && CURSOR_PLAN_POLICY_PATTERN.test(text);
}

function normalizeCodexChatGPTAccountPolicyModel(modelId: string | undefined): string | undefined {
	if (typeof modelId !== "string") return undefined;
	const separator = modelId.lastIndexOf("/");
	const bareModelId = (separator === -1 ? modelId : modelId.slice(separator + 1)).trim().toLowerCase();
	if (!bareModelId || bareModelId.length > CODEX_CHATGPT_ACCOUNT_MODEL_MAX_LENGTH || bareModelId.includes("\0")) {
		return undefined;
	}
	return bareModelId;
}

function codexChatGPTAccountPolicyModelFromText(text: string): string | undefined {
	const modelId = CODEX_CHATGPT_ACCOUNT_MODEL_POLICY_PATTERN.exec(text)?.[1]?.trim();
	return normalizeCodexChatGPTAccountPolicyModel(modelId) === undefined ? undefined : modelId;
}

function isCodexChatGPTAccountPolicyText(
	text: string,
	provider: string | undefined,
	modelId: string | undefined,
): boolean {
	if (provider !== "openai-codex") return false;
	const deniedIdentity = normalizeCodexChatGPTAccountPolicyModel(codexChatGPTAccountPolicyModelFromText(text));
	return deniedIdentity !== undefined && deniedIdentity === normalizeCodexChatGPTAccountPolicyModel(modelId);
}

function matchesStrictToolsRejection(message: string, errorStatus: number | undefined): boolean {
	if (errorStatus !== 400) return false;
	if (ANTHROPIC_STRICT_FIELD_PATTERN.test(message) && EXTRA_INPUTS_NOT_PERMITTED_PATTERN.test(message)) return true;
	if (STRUCTURED_OUTPUTS_PATTERN.test(message) && FEATURE_NOT_SUPPORTED_PATTERN.test(message)) return true;
	if (VERTEX_STRUCTURED_OUTPUTS_POLICY_PATTERN.test(message) || STRICT_TOOL_SCHEMA_REJECTION_PATTERN.test(message)) {
		return true;
	}
	if (!INVALID_REQUEST_PATTERN.test(message)) return false;
	return (
		(GRAMMAR_TOO_LARGE_PATTERN.test(message) && GRAMMAR_TOO_LARGE_DETAIL_PATTERN.test(message)) ||
		(SCHEMA_TOO_COMPLEX_PATTERN.test(message) &&
			SCHEMA_TOO_COMPLEX_DETAIL_PATTERN.test(message) &&
			SCHEMA_COMPILE_PATTERN.test(message))
	);
}

function matchesFastModeUnsupported(message: string, errorStatus: number | undefined): boolean {
	if (errorStatus === 400) {
		return (
			INVALID_REQUEST_PATTERN.test(message) &&
			FAST_MODE_SPEED_PARAM_PATTERN.test(message) &&
			FAST_MODE_NOT_SUPPORTED_PATTERN.test(message)
		);
	}
	return (
		errorStatus === 429 && FAST_MODE_RATE_LIMIT_PATTERN.test(message) && FAST_MODE_ENTITLEMENT_PATTERN.test(message)
	);
}

function matchesCacheControlRejection(message: string, errorStatus: number | undefined): boolean {
	return (
		errorStatus === 400 &&
		CACHE_CONTROL_FIELD_PATTERN.test(message) &&
		!CACHE_CONTROL_EMPTY_TEXT_PATTERN.test(message) &&
		(CACHE_CONTROL_REJECTION_PATTERN.test(message) || CACHE_CONTROL_MEMBER_REFUSAL_PATTERN.test(message))
	);
}

/** Whether an OAuth refresh error message means the grant is definitively dead. */
export function isOAuthExpiry(errorMessage: string): boolean {
	if (OAUTH_DEFINITIVE_FAILURE_PATTERN.test(errorMessage)) return true;
	return OAUTH_HTTP_AUTH_PATTERN.test(errorMessage) && !OAUTH_TRANSIENT_FAILURE_PATTERN.test(errorMessage);
}

export function create(...flags: number[]): number {
	let bits = 0;
	for (const f of flags) bits |= f;
	return bits | Flag.Class;
}

export function is(id: number | undefined, flag: Flag): boolean {
	return ((id ?? 0) & flag) !== 0;
}

export function retriable(id: number | undefined, opts?: { replayUnsafe?: boolean }): boolean {
	if (is(id, Flag.ContentBlocked) || is(id, Flag.PayloadRejected) || is(id, Flag.RetriesExhausted)) return false;
	if (opts?.replayUnsafe) return false;
	return is(id, Flag.MalformedFunctionCall) || ((id ?? 0) & RETRIABLE_KINDS) !== 0;
}

function isClassified(id: number | undefined): boolean {
	return ((id ?? 0) & Flag.Class) !== 0;
}

/** `id` with `flag` set; a raw-status id becomes a classified one carrying only `flag`. */
export function addFlag(id: number | undefined, flag: Flag): number {
	return isClassified(id) ? (id ?? 0) | flag : create(flag);
}

function statusFromId(id: number | undefined): number | undefined {
	return id && !isClassified(id) ? id : undefined;
}

function isValidHttpStatus(value: unknown): value is number {
	return typeof value === "number" && value >= 100 && value <= 599;
}

export function status(error: unknown): number | undefined {
	return statusInternal(error, 0);
}

function statusInternal(error: unknown, depth: number): number | undefined {
	if (depth > 2 || error === undefined || error === null) return undefined;
	if (typeof error === "object") {
		const errObj = error as Record<string, unknown>;
		for (const candidate of [
			errObj.status,
			errObj.statusCode,
			errObj.errorStatus,
			typeof errObj.response === "object" && errObj.response !== null
				? (errObj.response as Record<string, unknown>).status
				: undefined,
		]) {
			if (isValidHttpStatus(candidate)) return candidate;
		}
		if ("cause" in errObj) {
			const nested = statusInternal(errObj.cause, depth + 1);
			if (nested !== undefined) return nested;
		}
	}
	if (error instanceof Error || (typeof error === "object" && error !== null && "message" in error)) {
		const message = (error as { message: unknown }).message;
		if (typeof message === "string") {
			for (const pattern of STATUS_MESSAGE_PATTERNS) {
				const match = pattern.exec(message);
				if (match) {
					const code = parseInt(match[1], 10);
					if (isValidHttpStatus(code)) return code;
				}
			}
		}
	}
	return undefined;
}

export function isStreamReadErrorText(text: string): boolean {
	return STREAM_READ_ERROR_PATTERN.test(text);
}

/** Persisted-text form of {@link isStreamEnvelopeError} matching the prefix tag. */
export function isStreamEnvelopeErrorText(text: string): boolean {
	return text.includes(STREAM_ENVELOPE_ERROR_PREFIX);
}

/** Persisted-text form of a truncated Anthropic stream envelope (`before message_start|delta|stop`). */
export function isStreamEnvelopeTruncationText(text: string): boolean {
	return TRANSIENT_ENVELOPE_PATTERN.test(text) && TRANSIENT_ENVELOPE_TRUNCATION_PATTERN.test(text);
}

function isTransientErrorText(text: string): boolean {
	return (
		isUnexpectedSocketCloseMessage(text) ||
		isStreamReadErrorText(text) ||
		PYTHON_HTTP2_STREAM_RESET_PATTERN.test(text) ||
		PYTHON_HTTP_INCOMPLETE_CHUNK_PATTERN.test(text) ||
		isStreamEnvelopeTruncationText(text) ||
		TRANSIENT_TRANSPORT_PATTERN.test(text)
	);
}

function isStaleResponsesText(text: string): boolean {
	return (
		STALE_RESPONSE_ITEM_PATTERNS[0].test(text) ||
		(STALE_RESPONSE_ITEM_PATTERNS[1].test(text) && STALE_RESPONSE_ITEM_DETAIL_PATTERN.test(text))
	);
}

function matchesOverflowText(text: string): boolean {
	return OVERFLOW_PATTERNS.some(p => p.test(text)) || OVERFLOW_NO_BODY_PATTERN.test(text);
}

function isTerminalClientErrorStatus(status: number | undefined): boolean {
	return status !== undefined && status >= 400 && status < 500 && status !== 408 && status !== 429;
}

function classifyText(
	errorMessage: string | undefined,
	errorStatus: number | undefined,
	priorTokenOverflowEvidence = false,
	api?: Api,
	provider?: string,
	modelId?: string,
): number {
	let kinds = 0;
	if (errorMessage) {
		const statusClean = errorStatus ? errorStatus : (status({ message: errorMessage }) ?? undefined);
		// A 429/402 is a throughput or quota cap even when worded like token excess (e.g. Bedrock).
		if (matchesOverflowText(errorMessage) && !isUsageLimitStatus(statusClean)) kinds |= Flag.ContextOverflow;
		if (matchesPayloadRejectionText(errorMessage)) kinds |= Flag.PayloadRejected;
		if (MALFORMED_FUNCTION_CALL_PATTERN.test(errorMessage)) kinds |= Flag.MalformedFunctionCall;
		if (PROVIDER_FINISH_ERROR_PATTERN.test(errorMessage)) kinds |= Flag.ProviderFinishError;
		if (EMPTY_RESPONSE_PATTERN.test(errorMessage)) kinds |= Flag.EmptyResponse | Flag.Transient;
		if (MALFORMED_RESPONSE_FINISH_PATTERN.test(errorMessage)) kinds |= Flag.Transient;
		if (CONTENT_FILTER_PATTERN.test(errorMessage)) kinds |= Flag.ContentBlocked;
		if (
			ACCOUNT_POLICY_PATTERN.test(errorMessage) ||
			isCodexChatGPTAccountPolicyText(errorMessage, provider, modelId) ||
			(provider === "cursor" && isCursorPlanPolicyText(errorMessage))
		) {
			kinds |= Flag.AccountPolicy | Flag.ContentBlocked;
		}
		if (
			isAnthropicAccountPolicyText(errorMessage, provider, statusClean) ||
			PLAN_REQUIRED_PATTERN.test(errorMessage)
		) {
			kinds |= Flag.AccountPolicy;
		}
		if (AUTH_FAILURE_PATTERN.test(errorMessage)) kinds |= Flag.AuthFailed;

		const isOpaque = isOpaqueStatusBody(errorMessage);
		const isLimitStatus = isUsageLimitStatus(statusClean);
		const reason = parseRateLimitReason(errorMessage);
		// Non-402 concurrency caps are shed-and-backoff; exclude them so generic `quota exceeded` never burns siblings.
		const concurrencyExcluded = reason === "CONCURRENT_LIMIT" && statusClean !== 402;
		if (
			!concurrencyExcluded &&
			((statusClean === 402 && is402BillingCapBody(errorMessage)) ||
				matchesUsageLimitText(errorMessage) ||
				((statusClean === 403 || statusClean === undefined) && isAccountScopedCapText(errorMessage)) ||
				(isLimitStatus && (isOpaque || reason === "QUOTA_EXHAUSTED")))
		) {
			kinds |= Flag.UsageLimit;
		}
		// Terminal 4xx governs nested/riding transport phrases so deterministic failures stay terminal.
		if (!isTerminalClientErrorStatus(statusClean)) {
			if (TIMEOUT_PATTERN.test(errorMessage)) kinds |= Flag.Transient | Flag.Timeout;
			else if (isTransientErrorText(errorMessage)) kinds |= Flag.Transient;
			if (
				isTransientStreamParseError(errorMessage) ||
				isTransientStreamDropError(errorMessage) ||
				CODEX_HTTP_BODY_READ_ERROR_PATTERN.test(errorMessage)
			) {
				kinds |= Flag.Transient;
			}
		}
		if (reason === "CONCURRENT_LIMIT") kinds |= Flag.Transient;
		if ((api === "openai-responses" || api === "openai-codex-responses") && isStaleResponsesText(errorMessage)) {
			kinds |= Flag.StaleResponsesItem;
		}
		if (isCodexSteerRejection({ api, errorMessage })) kinds |= Flag.Transient;
		if (
			statusClean === 400 &&
			(GENERATION_NAN_PATTERN.test(errorMessage) || ALIYUN_MM_GATEWAY_PATTERN.test(errorMessage))
		) {
			kinds |= Flag.Transient;
		}
		if (matchesStrictToolsRejection(errorMessage, statusClean)) kinds |= Flag.Grammar;
		if (matchesFastModeUnsupported(errorMessage, statusClean)) kinds |= Flag.FastModeUnsupported;
		if (matchesCacheControlRejection(errorMessage, statusClean)) kinds |= Flag.CacheControlUnsupported;
	}
	const statusEvidence = errorStatus ?? (errorMessage ? status({ message: errorMessage }) : undefined);
	if (
		statusEvidence === 413 &&
		!priorTokenOverflowEvidence &&
		!(errorMessage && hasTokenContextOverflowEvidence(errorMessage))
	) {
		kinds |= Flag.PayloadRejected;
	}
	if (statusEvidence === 402 && (errorMessage === undefined || isOpaqueStatusBody(errorMessage))) {
		kinds |= Flag.UsageLimit;
	}
	if (kinds !== 0) return create(kinds);
	if (statusEvidence === 401 || statusEvidence === 403) return create(Flag.AuthFailed);
	return statusEvidence ?? 0;
}

export function classify(error: unknown, api?: Api): number {
	let kinds = 0;
	const seen = new Set<object>();
	const causeTokenEvidence = hasCauseTokenContextOverflowEvidence(error);
	let link: unknown = error;
	// Carry outer terminal 4xx down the cause chain so statusless wrapped causes stay terminal; track outermost status separately for 429 overflow-code veto.
	let governingTerminalStatus: number | undefined;
	let governingStatus: number | undefined;
	while (link !== undefined && link !== null) {
		if (typeof link === "object") {
			if (seen.has(link)) break;
			seen.add(link);
			if ("errorId" in link && typeof (link as { errorId: unknown }).errorId === "number") {
				kinds |= (link as { errorId: number }).errorId & KIND_MASK;
			}
			if ("code" in link && typeof link.code === "string") {
				if (ACCOUNT_POLICY_PATTERN.test(link.code)) kinds |= Flag.AccountPolicy | Flag.ContentBlocked;
				else if (ANTHROPIC_ACCOUNT_POLICY_PATTERN.test(link.code)) kinds |= Flag.AccountPolicy;
				if (CONTEXT_OVERFLOW_CODE_PATTERN.test(link.code) && !isUsageLimitStatus(status(link) ?? governingStatus)) {
					kinds |= Flag.ContextOverflow;
				}
			}
		}

		if (link instanceof AwsCredentialsError) {
			kinds |= Flag.AuthFailed;
		} else if (link instanceof AnthropicConnectionTimeoutError) {
			kinds |= Flag.Timeout | Flag.Transient;
		} else if (
			link instanceof AnthropicConnectionError ||
			(typeof link === "object" &&
				"name" in link &&
				(link as { name: string }).name === "CodexWebSocketTransportError") ||
			(link instanceof Error &&
				link.name === "CodexProviderStreamError" &&
				"retryable" in link &&
				(link as { retryable: unknown }).retryable === true)
		) {
			kinds |= Flag.Transient;
		} else if (link instanceof ProviderHttpError) {
			let linkKinds = 0;
			const { status: codeStatus, code } = link;
			if (
				code === "usage_limit_reached" ||
				(code === "insufficient_quota" && !isDashScopeTokenLimitText(link.message)) ||
				(codeStatus === 402 &&
					(is402BillingCapBody(link.message) ||
						(code !== undefined && !isOpaqueStatusBody(code) && is402BillingCapBody(code))))
			) {
				linkKinds |= Flag.UsageLimit;
			}
			if (code === "overloaded_error" || code === "rate_limit_error") linkKinds |= Flag.Transient;
			if (
				code === "oauth_not_allowed_for_organization" ||
				code === "permission_error" ||
				(codeStatus === 403 && ANTHROPIC_ACCOUNT_POLICY_PATTERN.test(link.message))
			) {
				linkKinds |= Flag.AccountPolicy;
			}
			if (
				(codeStatus === 401 || codeStatus === 403) &&
				!(codeStatus === 403 && parseRateLimitReason(link.message) === "CONCURRENT_LIMIT")
			) {
				linkKinds |= Flag.AuthFailed;
			} else if (codeStatus === 429) {
				if ((linkKinds & Flag.UsageLimit) === 0) linkKinds |= Flag.Transient;
			} else if (codeStatus >= 500) {
				linkKinds |= Flag.Transient;
			}
			kinds |= linkKinds;
		}

		const linkMessage =
			link instanceof Error
				? link.message
				: typeof link === "string"
					? link
					: typeof link === "object"
						? "message" in link && typeof link.message === "string"
							? link.message
							: "errorMessage" in link && typeof link.errorMessage === "string"
								? link.errorMessage
								: undefined
						: undefined;
		const linkStatus = status(link);
		kinds |= classifyText(linkMessage, linkStatus ?? governingTerminalStatus, causeTokenEvidence, api) & KIND_MASK;
		if (isTerminalClientErrorStatus(linkStatus)) governingTerminalStatus = linkStatus;
		if (governingStatus === undefined) governingStatus = linkStatus;
		link = typeof link === "object" && "cause" in link ? (link as { cause: unknown }).cause : undefined;
	}

	return kinds !== 0 ? create(kinds) : (status(error) ?? 0);
}

/** Public accessor for {@link Flag.UsageLimit}. */
export function isUsageLimit(error: unknown, api?: Api): boolean {
	return is(classify(error, api), Flag.UsageLimit);
}

/** Whether an upstream rejection is an account-scoped policy denial worth retrying with a sibling credential. */
export function isAccountPolicyError(error: unknown, api?: Api): boolean {
	return is(classify(error, api), Flag.AccountPolicy);
}

function findTextMatch<T>(error: unknown, match: (text: string) => T | undefined, depth = 0): T | undefined {
	if (depth > 6) return undefined;
	if (typeof error === "string") return match(error);
	if (!error || typeof error !== "object") return undefined;
	const rec = error as { errorMessage?: unknown; message?: unknown; cause?: unknown };
	if (typeof rec.errorMessage === "string") {
		const hit = match(rec.errorMessage);
		if (hit !== undefined) return hit;
	}
	if (typeof rec.message === "string") {
		const hit = match(rec.message);
		if (hit !== undefined) return hit;
	}
	return rec.cause !== undefined ? findTextMatch(rec.cause, match, depth + 1) : undefined;
}

function codexChatGPTAccountPolicyModel(error: unknown): string | undefined {
	return findTextMatch(error, codexChatGPTAccountPolicyModelFromText);
}

function antigravityCliUnknownModelId(error: unknown): string | undefined {
	return findTextMatch(error, text => AGY_UNKNOWN_MODEL.exec(text.trim())?.[1]);
}

function perUserQuotaDeniedModelId(error: unknown): string | undefined {
	return findTextMatch(error, text => PER_USER_QUOTA_MODEL_DENIAL_PATTERN.exec(text)?.[1]);
}

function isCursorPlanAccountPolicyError(error: unknown, provider: string): boolean {
	return provider === "cursor" && findTextMatch(error, t => (isCursorPlanPolicyText(t) ? true : undefined)) === true;
}

function isCodexChatGPTAccountPolicyError(error: unknown, provider: string, modelId: string | undefined): boolean {
	const deniedIdentity = normalizeCodexChatGPTAccountPolicyModel(codexChatGPTAccountPolicyModel(error));
	return (
		provider === "openai-codex" &&
		deniedIdentity !== undefined &&
		deniedIdentity === normalizeCodexChatGPTAccountPolicyModel(modelId)
	);
}

function anthropicModelNotFoundId(error: unknown, depth = 0): string | undefined {
	if (depth > 6 || !error || typeof error !== "object") return undefined;
	const message =
		"errorMessage" in error && typeof error.errorMessage === "string"
			? error.errorMessage
			: "message" in error && typeof error.message === "string"
				? error.message
				: undefined;
	if (status(error) === 404 && message !== undefined) {
		const body = parseJsonBody(message);
		if (body?.type === "error") {
			const detail = body.error;
			if (
				detail &&
				typeof detail === "object" &&
				"type" in detail &&
				detail.type === "not_found_error" &&
				"message" in detail &&
				typeof detail.message === "string" &&
				detail.message.startsWith("model: ")
			) {
				return detail.message.slice("model: ".length);
			}
		}
	}
	return "cause" in error ? anthropicModelNotFoundId(error.cause, depth + 1) : undefined;
}

function isAnthropicModelNotFoundError(error: unknown, provider: string, modelId: string | undefined): boolean {
	return (
		provider === "anthropic" &&
		typeof modelId === "string" &&
		modelId.length > 0 &&
		anthropicModelNotFoundId(error) === modelId
	);
}

function isAntigravityCliUnknownModelError(error: unknown, provider: string, modelId: string | undefined): boolean {
	if (provider !== "antigravity-cli" || !modelId) return false;
	const denied = antigravityCliUnknownModelId(error);
	if (denied === undefined || !denied.startsWith(modelId)) return false;
	const suffix = denied.slice(modelId.length);
	return suffix === "" || THINKING_EFFORTS.some(effort => suffix === `-${effort}`);
}

/** Flags for a rejection denying this credential only the requested model, or 0. */
export function modelEntitlementDenialKinds(error: unknown, provider: string, modelId: string | undefined): number {
	if (isCodexChatGPTAccountPolicyError(error, provider, modelId) || isCursorPlanAccountPolicyError(error, provider)) {
		return Flag.AccountPolicy | Flag.ContentBlocked;
	}
	return isAnthropicModelNotFoundError(error, provider, modelId) ||
		isAntigravityCliUnknownModelError(error, provider, modelId) ||
		(!!modelId && perUserQuotaDeniedModelId(error) === modelId)
		? Flag.AccountPolicy
		: 0;
}

/** Whether a rejection denies this credential only the requested model; see {@link modelEntitlementDenialKinds}. */
export function isModelEntitlementDenial(error: unknown, provider: string, modelId: string | undefined): boolean {
	return modelEntitlementDenialKinds(error, provider, modelId) !== 0;
}

/** Whether a model-entitlement denial names a model other than the requested one (must not alter credential state). */
export function isMismatchedModelEntitlementDenial(
	error: unknown,
	provider: string,
	modelId: string | undefined,
): boolean {
	const namesModel =
		codexChatGPTAccountPolicyModel(error) !== undefined ||
		anthropicModelNotFoundId(error) !== undefined ||
		(provider === "antigravity-cli" && antigravityCliUnknownModelId(error) !== undefined) ||
		perUserQuotaDeniedModelId(error) !== undefined;
	return namesModel && !isModelEntitlementDenial(error, provider, modelId);
}

/** Accessor for {@link Flag.Grammar}. */
export function isGrammarError(error: unknown): boolean {
	return is(classify(error), Flag.Grammar);
}

/** Accessor for {@link Flag.FastModeUnsupported}. */
export function isFastModeUnsupported(error: unknown): boolean {
	return is(classify(error), Flag.FastModeUnsupported);
}

/** Accessor for {@link Flag.CacheControlUnsupported}; requires classified bit since flag lives in low-bit lane. */
export function isCacheControlUnsupported(error: unknown): boolean {
	const id = classify(error);
	return isClassified(id) && is(id, Flag.CacheControlUnsupported);
}

/** Cline per-model surface-gate 403; sibling keys fail identically so never rotate or fail auth. */
export function isClinePassSurfaceGateMessage(errorMessage: string | undefined): boolean {
	return errorMessage !== undefined && CLINE_PASS_SURFACE_GATE_PATTERN.test(errorMessage);
}

/** OpenCode Zen free-tier 403 (#12306); key stays valid for paid models so never rotate or block. */
export function isOpenCodeFreeTierGateMessage(errorMessage: string | undefined): boolean {
	return errorMessage !== undefined && OPENCODE_FREE_TIER_GATE_PATTERN.test(errorMessage);
}

/** Whether `errorMessage` reports a client-wide provider shutoff where refreshing/rotating cannot help. */
export function isClientAccessDisabledMessage(errorMessage: string | undefined): boolean {
	return errorMessage !== undefined && CLIENT_ACCESS_DISABLED_PATTERN.test(errorMessage);
}

/** GitHub Copilot 403s are plan/org denials on a valid token, never a revoked credential (#11275). */
export function isGitHubCopilotPolicyDenial(
	provider: string | undefined,
	status: number | undefined,
	errorMessage: string | undefined,
): boolean {
	if (provider !== "github-copilot") return false;
	return status === 403 || (errorMessage !== undefined && GITHUB_COPILOT_POLICY_DENIAL_PATTERN.test(errorMessage));
}

export function classifyMessage(message: {
	api?: Api;
	provider?: string;
	model?: string;
	errorId?: number;
	errorMessage?: string;
	errorClassificationMessage?: string;
	errorStatus?: number;
}): number {
	const existingId = message.errorId;
	const currentStatus = message.errorStatus ?? statusFromId(existingId);
	const existingOverflowOnly =
		existingId !== undefined && is(existingId, Flag.ContextOverflow) && !is(existingId, Flag.PayloadRejected);
	const classificationMessage = message.errorClassificationMessage ?? message.errorMessage;
	const textId = classifyText(
		classificationMessage,
		currentStatus,
		existingOverflowOnly,
		message.api,
		message.provider,
		message.model,
	);

	let kinds = ((existingId ?? 0) | textId) & KIND_MASK;
	// Drop stale status-inferred PayloadRejected when finalized text proves token overflow (#9235).
	if (
		currentStatus === 413 &&
		classificationMessage &&
		hasTokenContextOverflowEvidence(classificationMessage) &&
		!(textId & Flag.PayloadRejected)
	) {
		kinds &= ~Flag.PayloadRejected;
	}
	// Deterministic llama.cpp tool-call JSON parse 500 reproduces on replay; strip Transient.
	if (classificationMessage && LLAMA_CPP_TOOL_CALL_PARSE_PATTERN.test(classificationMessage)) {
		kinds &= ~Flag.Transient;
	}
	const id = kinds !== 0 ? create(kinds) : (statusFromId(textId) ?? statusFromId(existingId) ?? currentStatus ?? 0);
	message.errorId = id;
	return id;
}

export function attach<E extends object>(error: E, id: number): E {
	Object.defineProperty(error, "errorId", { value: id, enumerable: false, configurable: true });
	return error;
}

/** Overflow-classification evidence, including errors received before token usage is available. */
export interface ContextOverflowMessage extends Pick<
	AssistantMessage,
	"errorId" | "errorStatus" | "stopReason" | "errorMessage"
> {
	readonly usage?: Pick<Usage, "input" | "cacheRead" | "cacheWrite" | "contextTokens">;
}

/** Provider-reported usage proves context-window excess; prefers `contextTokens` when present (#9235). */
export function isUsageBackedContextOverflow(message: ContextOverflowMessage, contextWindow?: number): boolean {
	const usage = message.usage;
	if (!contextWindow || !usage) return false;
	return (usage.contextTokens ?? usage.input + usage.cacheRead + usage.cacheWrite) > contextWindow;
}

/** Classify overflow from error flags, available token usage, or provider error text. */
export function isContextOverflow(message: ContextOverflowMessage, contextWindow?: number): boolean {
	if (is(message.errorId, Flag.ContextOverflow) || isUsageBackedContextOverflow(message, contextWindow)) return true;
	if (message.stopReason !== "error" || !message.errorMessage || !matchesOverflowText(message.errorMessage)) {
		return false;
	}
	const errorStatus =
		message.errorStatus ?? statusFromId(message.errorId) ?? status({ message: message.errorMessage });
	return !isUsageLimitStatus(errorStatus);
}

/** HTTP 413 byte/media rejection (#9235); callers with local headroom should skip compaction. */
export function isPayloadRejection(message: AssistantMessage): boolean {
	if (is(message.errorId, Flag.PayloadRejected)) return true;
	return message.stopReason === "error" && !!message.errorMessage && matchesPayloadRejectionText(message.errorMessage);
}

/** Dual-flagged 413 (PayloadRejected + ContextOverflow) without usage-backed token excess (#9235). */
export function isTextAmbiguousContextOverflow(
	errorId: number,
	message: ContextOverflowMessage | undefined,
	contextWindow?: number,
): boolean {
	const overflowFlagged =
		is(errorId, Flag.ContextOverflow) || (message !== undefined && isContextOverflow(message, contextWindow));
	if (!overflowFlagged || !is(errorId, Flag.PayloadRejected)) return false;
	return !(message !== undefined && isUsageBackedContextOverflow(message, contextWindow));
}

export function stringify(id: number | undefined): string {
	if (!id) return "none";
	if (!isClassified(id)) return `status:${id}`;
	const labels = ERROR_KIND_LABELS.filter(([kind]) => is(id, kind)).map(([, label]) => label);
	return labels.length > 0 ? labels.join("|") : `classified:0x${id.toString(16)}`;
}

/** Transient mid-JSON truncation; persisted strings use the stricter diagnostic pattern. */
export function isTransientStreamParseError(error: unknown): boolean {
	if (typeof error === "string") return STREAM_PARSE_DIAGNOSTIC_PATTERN.test(error);
	return error instanceof Error && STREAM_PARSE_TRUNCATION_PATTERN.test(error.message);
}

/** Transport-level stream drop before a terminal event (#11805). */
export function isTransientStreamDropError(error: unknown): boolean {
	if (typeof error === "string") return STREAM_DROP_PATTERN.test(error);
	return error instanceof Error && STREAM_DROP_PATTERN.test(error.message);
}

/** Any malformed stream-envelope error (prefix-tagged or out-of-order events). */
export function isStreamEnvelopeError(error: unknown): boolean {
	return (
		error instanceof Error &&
		(error.message.includes(STREAM_ENVELOPE_ERROR_PREFIX) || STREAM_EVENT_ORDER_PATTERN.test(error.message))
	);
}

/** Stream-envelope errors safe to retry against the provider (event ordering only). */
export function isRetryableStreamEnvelopeError(error: unknown): boolean {
	return error instanceof Error && STREAM_EVENT_ORDER_PATTERN.test(error.message);
}
