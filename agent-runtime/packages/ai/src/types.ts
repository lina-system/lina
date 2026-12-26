export * from "@lina-agent-runtime/catalog/effort";
export * from "@lina-agent-runtime/catalog/types";

import type {
	DeleteArgs,
	DeleteResult,
	DiagnosticsArgs,
	DiagnosticsResult,
	GrepArgs,
	GrepResult,
	LsArgs,
	LsResult,
	McpResult,
	PiBashExecArgs,
	PiBashExecResult,
	PiEditExecArgs,
	PiEditExecResult,
	PiFindExecArgs,
	PiFindExecResult,
	PiGrepExecArgs,
	PiGrepExecResult,
	PiLsExecArgs,
	PiLsExecResult,
	PiReadExecArgs,
	PiReadExecResult,
	PiWriteExecArgs,
	PiWriteExecResult,
	ReadArgs,
	ReadResult,
	ShellArgs,
	ShellResult,
	WriteArgs,
	WriteResult,
} from "@lina-agent-runtime/catalog/discovery/cursor-proto";
import type { Effort } from "@lina-agent-runtime/catalog/effort";
import type {
	Api,
	FetchImpl,
	KnownApi,
	Model,
	Provider,
	ThinkingBudgets,
	Usage,
} from "@lina-agent-runtime/catalog/types";
import type { Type } from "@lina-agent-runtime/schema";
import type { RichTextPart } from "@lina-agent-runtime/wire";
import type { ApiKey } from "./auth-retry";
import type { OAuthRequestIdentity } from "./auth/types";
import type { AnthropicOptions } from "./providers/anthropic";
import type { AnthropicSlowModeHooks } from "./providers/anthropic-slow-mode";
import type { FallbackParam, MessageCreateParamsStreaming, StopDetails } from "./providers/anthropic-wire";
import type { OpenAICompletionsOptions } from "./providers/openai-completions";
import type { OpenAIResponsesOptions } from "./providers/openai-responses";
import type { ToolEffect } from "./tool-effects";
import type { kStreamingPartialJson } from "./utils/block-symbols";
import type { AssistantMessageEventStream } from "./utils/event-stream";

export type { StopDetails } from "./providers/anthropic-wire";
export type { AssistantMessageEventStream } from "./utils/event-stream";

export type BedrockOptions = StreamOptions;
export type AntigravityCliOptions = StreamOptions;
export type AzureOpenAIResponsesOptions = StreamOptions;
export type CursorOptions = StreamOptions;
export type AppleFoundationModelsOptions = StreamOptions;
export type DevinOptions = StreamOptions;
export type FactoryDroidOptions = StreamOptions;
export type GitLabDuoWorkflowOptions = StreamOptions;
export type GoogleOptions = StreamOptions;
export type GoogleInteractionsOptions = StreamOptions;
export type GoogleVertexOptions = StreamOptions;
export type KiroOptions = StreamOptions;
export type OllamaChatOptions = StreamOptions;
export type OpenAICodexResponsesOptions = StreamOptions;

/**
 * Output-token cap for OpenAI-family endpoints: catalog `maxTokens` often reflects total context
 * rather than an upstream's per-request output limit (e.g. OpenRouter GLM-4.7 on Cerebras).
 */
export const OPENAI_MAX_OUTPUT_TOKENS = 64000;

export interface ApiOptionsMap {
	"anthropic-messages": AnthropicOptions;
	"bedrock-converse-stream": BedrockOptions;
	"openai-completions": OpenAICompletionsOptions;
	"openai-responses": OpenAIResponsesOptions;
	openrouter: OpenAIResponsesOptions | OpenAICompletionsOptions;
	"openai-codex-responses": OpenAICodexResponsesOptions;
	"azure-openai-responses": AzureOpenAIResponsesOptions;
	"google-generative-ai": GoogleOptions;
	"google-interactions": GoogleInteractionsOptions;
	"google-vertex": GoogleVertexOptions;
	"kiro-api": KiroOptions;
	"ollama-chat": OllamaChatOptions;
	"cursor-agent": CursorOptions;
	"factory-droid-agent": FactoryDroidOptions;
	"gitlab-duo-agent": GitLabDuoWorkflowOptions;
	"devin-agent": DevinOptions;
	"antigravity-acp": AntigravityCliOptions;
	"apple-foundation-models": AppleFoundationModelsOptions;
}
// Compile-time exhaustiveness check: fails if ApiOptionsMap misses any KnownApi key.
type _CheckExhaustive =
	ApiOptionsMap extends Record<KnownApi, StreamOptions>
		? Record<KnownApi, StreamOptions> extends ApiOptionsMap
			? true
			: ["ApiOptionsMap is missing some KnownApi values", Exclude<KnownApi, keyof ApiOptionsMap>]
		: ["ApiOptionsMap doesn't extend Record<KnownApi, StreamOptions>"];
true satisfies _CheckExhaustive;
export type OptionsForApi<TApi extends Api> =
	| StreamOptions
	| (TApi extends keyof ApiOptionsMap ? ApiOptionsMap[TApi] : never);

export interface TokenTaskBudget {
	type: "tokens";
	total: number;
	remaining?: number;
}

export type MessageAttribution = "user" | "agent";
export type NativeToolMarker = { type: "computer" };

export type ToolChoice =
	| "auto"
	| "none"
	| "any"
	| "required"
	| { type: "function"; name: string }
	| { type: "function"; function: { name: string } }
	| { type: "tool"; name: string }
	| { type: "computer" };

export type CacheRetention = "none" | "short" | "long";

/**
 * Processing priority / cost hint sent on the wire: verbatim `service_tier` on OpenAI/Codex/OpenRouter,
 * `serviceTier` on Google, `speed: "fast"` on direct Anthropic (`priority`), or fast-lane model id on Devin.
 */
export type ServiceTier = "auto" | "default" | "flex" | "scale" | "priority" | "ultrafast";

/** Provider families that expose an independent service-tier knob. */
export const SERVICE_TIER_FAMILIES = ["openai", "anthropic", "google", "devin"] as const;

/** One of {@link SERVICE_TIER_FAMILIES}. */
export type ServiceTierFamily = (typeof SERVICE_TIER_FAMILIES)[number];

/** Per-family service-tier selection so switching models only consults that family's knob. */
export type ServiceTierByFamily = Partial<Record<ServiceTierFamily, ServiceTier>>;

const SERVICE_TIERS = new Set<string>(["auto", "default", "flex", "scale", "priority", "ultrafast"]);
const LEGACY_SERVICE_TIER_MAP: Record<string, ServiceTierByFamily> = {
	priority: { openai: "priority", anthropic: "priority", google: "priority" },
	"openai-only": { openai: "priority" },
	"claude-only": { anthropic: "priority" },
	auto: { openai: "auto" },
	default: { openai: "default" },
	flex: { openai: "flex" },
	scale: { openai: "scale" },
};

type ServiceTierModel = Pick<Model, "provider" | "api" | "identity"> &
	Partial<Pick<Model, "serviceTiers" | "priorityLane">>;
// Kept in TS (not KDL) because callers pass bare provider strings or slim JSONL-rebuilt models with no compat record.

function isOpenAIServiceTierApi(api: Api | undefined): boolean {
	return api === "openai-completions" || api === "openai-responses" || api === "openai-codex-responses";
}

function excludesInferredOpenAIServiceTier(provider: Provider | undefined): boolean {
	// Fireworks has its own priority-only control; GitHub Copilot rejects OpenAI's `service_tier` field.
	return provider === "fireworks" || provider === "github-copilot";
}

function isOpenAIServiceTierModel(model: ServiceTierModel): boolean {
	return (
		!excludesInferredOpenAIServiceTier(model.provider) &&
		isOpenAIServiceTierApi(model.api) &&
		model.identity.class === "openai"
	);
}

/** Classify a model into its service-tier family, or `undefined` if it has no priority control. */
export function serviceTierFamily(model: ServiceTierModel): ServiceTierFamily | undefined {
	if (model.api === "devin-agent") return model.priorityLane ? "devin" : undefined;
	const provider = model.provider;
	if (provider === "openrouter") {
		if (model.identity.class === "anthropic") return "anthropic";
		if (model.identity.class === "gemini") return "google";
		if (model.identity.class === "openai") return "openai";
		return undefined;
	}
	if (provider === "openai" || provider === "openai-codex") return "openai";
	if (model.api === "anthropic-messages") return "anthropic";
	if (provider === "google" || provider === "google-vertex") return "google";
	if (isOpenAIServiceTierModel(model)) return "openai";
	return undefined;
}

/** Return the configured service tier for `model`'s family, or `undefined`. */
export function resolveModelServiceTier(
	tiers: ServiceTierByFamily | null | undefined,
	model: ServiceTierModel,
): ServiceTier | undefined {
	if (!tiers) return undefined;
	const family = serviceTierFamily(model);
	return family ? tiers[family] : undefined;
}

/**
 * Whether `serviceTier` should be sent as the provider's wire field. `auto` is omitted (implicit default, and
 * Codex rejects explicit `auto`). On Codex, `ultrafast` requires advertised support, while `priority`/`scale`
 * are dropped only when a non-empty `serviceTiers` list omits them.
 */
export function shouldSendServiceTier(
	serviceTier: ServiceTier | null | undefined,
	target: Provider | ServiceTierModel | undefined,
): boolean {
	if (!serviceTier || serviceTier === "auto") return false;
	const provider = typeof target === "string" ? target : target?.provider;
	if (
		typeof target !== "string" &&
		target?.api === "openai-codex-responses" &&
		serviceTier !== "flex" &&
		serviceTier !== "default"
	) {
		const advertised = target.serviceTiers;
		if (serviceTier === "ultrafast") return advertised?.includes(serviceTier) === true;
		if (advertised !== undefined && advertised.length > 0) return advertised.includes(serviceTier);
	}
	if (serviceTier === "ultrafast") {
		if (typeof target === "string") return provider === "openai" || provider === "openai-codex";
		if (provider === "openai") return true;
		return (
			target !== undefined && isOpenAIServiceTierModel(target) && target.serviceTiers?.includes(serviceTier) === true
		);
	}
	if (provider === "openai" || provider === "openai-codex") return true;
	if (provider === "openrouter") {
		return serviceTier === "flex" || serviceTier === "scale" || serviceTier === "priority";
	}
	if (typeof target !== "string" && target && isOpenAIServiceTierModel(target)) return true;
	if (provider === "google") return serviceTier === "flex" || serviceTier === "priority";
	// Vertex realizes only priority (via header); flex has no documented control.
	if (provider === "google-vertex" || provider === "fireworks") return serviceTier === "priority";
	return false;
}

/** Per-account support map for `serviceTier`, or `undefined` when discovery recorded no per-account tier lists. */
export function serviceTierOffersByAccount(
	model: ServiceTierModel & Pick<Model, "accountAccess">,
	serviceTier: ServiceTier | null | undefined,
): Record<string, boolean> | undefined {
	const accountAccess = model.accountAccess;
	if (!serviceTier || !accountAccess) return undefined;
	let reported = false;
	const offers: Record<string, boolean> = {};
	for (const accountKey in accountAccess) {
		const access = accountAccess[accountKey]!;
		reported ||= access.serviceTiers !== undefined;
		offers[accountKey] = shouldSendServiceTier(serviceTier, {
			provider: model.provider,
			api: model.api,
			identity: model.identity,
			serviceTiers: access.serviceTiers,
		});
	}
	return reported ? offers : undefined;
}

/** True when `priority` is actually realized on the wire for `model` (excludes Bedrock/Vertex and OpenRouter Claude). */
export function realizesPriorityServiceTier(
	serviceTier: ServiceTier | null | undefined,
	model: ServiceTierModel,
): boolean {
	if (serviceTier !== "priority") return false;
	if (model.provider === "anthropic") return true;
	if (model.api === "devin-agent") return model.priorityLane !== undefined;
	if (model.provider === "openrouter") {
		const family = serviceTierFamily(model);
		return family === "openai" || family === "google";
	}
	if (model.api === "anthropic-messages") return false;
	return shouldSendServiceTier(serviceTier, model);
}

/**
 * Premium-request weight (1 or 0) for above-standard tiers. Pass `served: true` for provider-echoed
 * tiers so missing discovery metadata on historical rows still counts.
 */
export function getPremiumServiceTierRequests(
	serviceTier: ServiceTier | null | undefined,
	model: ServiceTierModel,
	options?: { served?: boolean },
): number {
	const provider = model.provider;
	if (serviceTier === "ultrafast") {
		if (provider !== "openai" && provider !== "openai-codex") return 0;
		return options?.served === true || shouldSendServiceTier("ultrafast", model) ? 1 : 0;
	}
	if (serviceTier !== "priority") return 0;
	// A served tier proves wire realization, so skip the requested-tier gate.
	if (!options?.served && !realizesPriorityServiceTier(serviceTier, model)) return 0;
	return provider === "openai" ||
		provider === "openai-codex" ||
		provider === "anthropic" ||
		provider === "google" ||
		provider === "google-vertex"
		? 1
		: 0;
}

/** Parse a provider-reported `service_tier` echo into a known tier, or `undefined`. */
export function parseServiceTier(value: unknown): ServiceTier | undefined {
	return typeof value === "string" && SERVICE_TIERS.has(value) ? (value as ServiceTier) : undefined;
}

/** Coerce a persisted family map or legacy scalar service-tier value into a {@link ServiceTierByFamily}. */
export function coerceServiceTierByFamily(value: unknown): ServiceTierByFamily | undefined {
	if (value === null || value === undefined) return undefined;
	if (typeof value === "object") {
		const src = value as Record<string, unknown>;
		const out: ServiceTierByFamily = {};
		for (const family of SERVICE_TIER_FAMILIES) {
			const tier = parseServiceTier(src[family]);
			if (tier !== undefined) out[family] = tier;
		}
		return Object.keys(out).length > 0 ? out : undefined;
	}
	if (typeof value === "string" && Object.hasOwn(LEGACY_SERVICE_TIER_MAP, value)) {
		return { ...LEGACY_SERVICE_TIER_MAP[value] };
	}
	return undefined;
}

export interface ProviderSessionState {
	close(): void;
	/** Release one routing session after its final request, preserving shared provider fallbacks. */
	releaseSession?(sessionId: string): void;
}

export interface ProviderResponseMetadata {
	status: number;
	headers: Record<string, string>;
	requestId?: string | null;
	metadata?: Record<string, unknown>;
}

export interface RawSseEvent {
	event: string | null;
	data: string;
	raw: string[];
}

/** Lifecycle fields shared by every Codex compaction implementation. */
export interface CodexCompactionContext {
	operationId: string;
	trigger: "manual" | "auto";
	reason: "user_requested" | "context_limit" | "model_downshift" | "comp_hash_changed";
	phase: "standalone_turn" | "pre_turn" | "mid_turn";
	strategy: "memento" | "prefix_compaction";
}

/** Canonical nested metadata serialized into the Codex turn envelope. */
export interface CodexCompactionMetadata {
	trigger: "manual" | "auto";
	reason: "user_requested" | "context_limit" | "model_downshift" | "comp_hash_changed";
	implementation: "responses" | "responses_compaction_v2" | "responses_compact";
	phase: "standalone_turn" | "pre_turn" | "mid_turn";
	strategy: "memento" | "prefix_compaction";
}

/** Dispatch context combining canonical metadata with its local operation identity. */
export interface CodexCompactionRequestContext extends CodexCompactionMetadata {
	operationId: string;
}

/** On-demand compaction request (`compact-2026-09-04` beta). */
export interface AnthropicCompactionRequest {
	instructions?: string;
	/** Replayed summaries' file metadata due before this time (ms) ends the request. */
	filesDueBefore?: number;
}

/** OpenAI's GPT-5.6+ explicit prompt-cache controls. */
export interface OpenAIPromptCacheOptions {
	mode: "implicit" | "explicit";
	/** `12h` (Responses only) bills writes at 2.5× input vs 1.25× for `30m`. */
	ttl?: "30m" | "12h";
	breakpoint?: "message-boundaries" | "none";
}

export type OpenAIResponseInclude =
	| "file_search_call.results"
	| "web_search_call.results"
	| "web_search_call.action.sources"
	| "message.input_image.image_url"
	| "computer_call_output.output.image_url"
	| "code_interpreter_call.outputs"
	| "reasoning.encrypted_content"
	| "message.output_text.logprobs";

/** Why a replay-safe retry discarded an attempt; see {@link StreamOptions.onDiscardedAttempt}. */
export type DiscardedAttemptReason = "empty-completion" | "provider-error";

/** Providers whose configured headers include this key receive a fresh id on each HTTP request. */
export const REQUEST_ID_HEADER = "x-lina-request";

/** One HTTP request of a message that another request replaced. */
export type PriorRequest = Pick<
	AssistantMessage,
	| "sentRequestId"
	| "model"
	| "usage"
	| "stopReason"
	| "timestamp"
	| "duration"
	| "responseModel"
	| "errorStatus"
	| "errorCode"
	| "errorId"
	| "gatewayStatus"
	| "gatewayCode"
>;

export interface StreamOptions {
	temperature?: number;
	topP?: number;
	topK?: number;
	minP?: number;
	presencePenalty?: number;
	repetitionPenalty?: number;
	/** Stop sequences (Responses API has no `stop` field and drops it). */
	stopSequences?: string[];
	frequencyPenalty?: number;
	maxTokens?: number;
	signal?: AbortSignal;
	/** Shared chat-completions HTTP attempt budget; disables extra outer replays when set. */
	maxHttpAttempts?: number;
	apiKey?: string;
	/** @internal Stored credential row serving this request, when known. */
	credentialId?: number;
	/** @internal Non-secret identity of the bearer serving this attempt; never persisted in history. */
	oauthIdentity?: OAuthRequestIdentity;
	cacheRetention?: CacheRetention;
	/** Preserved-thinking behavior when a signed block no longer matches its prefix (default `"drop_block"`). */
	anthropicPrefixMismatchBehavior?: "drop_block" | "error";
	/** Anthropic Messages only: omit other models' reasoning that would replay as text. */
	omitDemotedReasoning?: boolean;
	anthropicCompaction?: AnthropicCompactionRequest;
	/** Attribute Anthropic Messages requests via `anthropic-user-profile-id`. */
	userProfileId?: string;
	headers?: Record<string, string>;
	initiatorOverride?: MessageAttribution;
	/** Cap on server-requested retry wait (ms); 0 disables the cap (default 60000). */
	maxRetryDelayMs?: number;
	metadata?: Record<string, unknown>;
	/** Provider-owned request config bag; generic transports ignore it. */
	providerOptions?: Readonly<Record<string, unknown>>;
	include?: OpenAIResponseInclude[];
	loopGuard?: {
		enabled?: boolean;
		checkAssistantContent?: boolean;
		exactOnly?: boolean;
		toolCallReminder?: boolean;
	};
	/** Advisory token budget (`output_config.task_budget` with `task-budgets-2026-03-13` beta). */
	taskBudget?: TokenTaskBudget;
	sessionId?: string;
	/** Prompt-cache affinity key; falls back to `sessionId` when omitted. */
	promptCacheKey?: string;
	promptCache?: OpenAIPromptCacheOptions;
	/** Server-side turn chaining (`previous_response_id` / message threads); `false` sends full requests. */
	statefulResponses?: boolean;
	/** Store runs server-side on supporting hosts (`compat.storeResponses`) for drop recovery. */
	storeResponses?: boolean;
	/** Request Daybreak Blue cyber access program on Codex when eligible. */
	codexAccessPrograms?: boolean;
	/** Disable native reasoning when an external scratchpad is supplied. */
	forceReasoningOff?: boolean;
	providerSessionState?: Map<string, ProviderSessionState>;
	/** @internal Registry-scoped models.db for persistent unknown-model thinking probes. */
	thinkingCapabilityDbPath?: string;
	/** Parent session for side-request cache-prefix affinity without mutating parent controls. */
	parentSessionId?: string;
	/** Lower effort only where carried per-message without breaking the cached prefix. */
	minimizeEffort?: boolean;
	liveSteering?: LiveSteering;
	codexCompaction?: CodexCompactionRequestContext;
	/** Per-provider concurrent request cap shared across local OMP processes. */
	maxInFlightRequests?: Record<string, number>;
	/** Called after acquiring the provider slot, before dispatch; throwing refuses that attempt. */
	beforeDispatch?: () => void;
	/** @internal Keep the in-flight permit until a provider's bounded terminal drain finishes. */
	waitForTerminalDrain?: boolean;
	/** Inspect or replace provider payloads before sending; return `undefined` to keep unchanged. */
	onPayload?: (
		payload: unknown,
		model?: Model<Api>,
		signal?: AbortSignal,
	) => unknown | undefined | Promise<unknown | undefined>;
	/** Response metadata callback (standard Responses WS fires once per handshake, not per generation). */
	onResponse?: (response: ProviderResponseMetadata, model?: Model<Api>, signal?: AbortSignal) => void | Promise<void>;
	/** Diagnostic-only SSE observer (and synthetic Codex WS frames); providers ignore callback failures. */
	onSseEvent?: (event: RawSseEvent, model?: Model<Api>) => void;
	/** First-event watchdog override (ms); `0` disables both SDK-request and iterator layers (default 900s). */
	streamFirstEventTimeoutMs?: number;
	/** Max idle gap between streamed events (ms); `0` disables (default 900s). */
	streamIdleTimeoutMs?: number;
	/** Cap on Codex SSE pre-response attempts including initial request; `<1`/non-finite clamp to 1. */
	codexSseMaxAttempts?: number;
	providerRetryWait?: (delayMs: number, signal?: AbortSignal) => Promise<void>;
	/** Called for each billed/content attempt discarded by a replay-safe retry (not bare 429/5xx). */
	onDiscardedAttempt?: (message: AssistantMessage, reason: DiscardedAttemptReason) => void;
	/** Accept a normal stop with no text/tool call as success instead of retrying. */
	acceptEmptyResponse?: boolean;
	/** Custom `fetch` override; standard Responses defaults to HTTP/SSE when set unless WS is forced. */
	fetch?: FetchImpl;
	cwd?: string;
	execHandlers?: CursorExecHandlers;
	fallbackCreditRedemption?: AnthropicFallbackCreditHandle;
	anthropicSlowMode?: AnthropicSlowModeHooks;
	/** Keep first-party Anthropic OAuth 1h caches warm via `cache_touch` renewals. */
	anthropicCacheKeepalive?: boolean;
	/** Anthropic Messages only: non-streaming `max_tokens: 0` cache refresh; other providers ignore it. */
	prewarm?: boolean;
}

/** Caller-owned queue of user steering pulled mid-stream; see {@link StreamOptions.liveSteering}. */
export interface LiveSteering {
	wait(signal: AbortSignal): Promise<void>;
	claim(signal: AbortSignal): Promise<LiveSteerClaim | undefined>;
}

/** Steering claimed from a {@link LiveSteering} source; settle exactly once. */
export interface LiveSteerClaim {
	readonly messages: readonly UserMessage[];
	accept(): void;
	reject(): void;
}

/** Unified options with reasoning passed to `streamSimple()` and `completeSimple()`. */
export interface SimpleStreamOptions extends Omit<StreamOptions, "apiKey"> {
	/** Static bearer or {@link ApiKeyResolver}; resolved before per-provider dispatch. */
	apiKey?: ApiKey;
	reasoning?: Effort;
	/** Force-disable reasoning even when supported; takes precedence over `reasoning`. */
	disableReasoning?: boolean;
	/** Omit human-readable thinking summaries while still reasoning internally. */
	hideThinkingSummary?: boolean;
	/** Emit between-tool progress updates instead of reasoning summaries where supported (`hideThinkingSummary` wins). */
	thinkingProgressUpdates?: boolean;
	textVerbosity?: "low" | "medium" | "high";
	thinkingBudgets?: ThinkingBudgets;
	cursorExecHandlers?: CursorExecHandlers;
	cursorOnToolResult?: CursorToolResultHandler;
	cursorExternalToolExecutor?: boolean;
	guardrailIdentifier?: string;
	guardrailVersion?: string;
	guardrailTrace?: "enabled" | "disabled" | "enabled_full";
	/** Bedrock invocation-log tags merged per key over model `requestMetadata` (these win). */
	requestMetadata?: Record<string, string>;
	toolChoice?: ToolChoice;
	serviceTier?: ServiceTier;
	kimiApiFormat?: "openai" | "anthropic";
	syntheticApiFormat?: "openai" | "anthropic";
	/** Accepted for config/API compatibility; has no effect (WebSocket transport removed). */
	preferWebsockets?: boolean;
	/** OpenRouter routing-variant suffix (`nitro`, `floor`, `online`, `exacto`); skipped if id already has `:`. */
	openrouterVariant?: string;
	/** Direct Gemini/Vertex context-cache resource name; ignored elsewhere. */
	cachedContent?: string;
	/** Opt-in Anthropic `server-side-fallback-2026-06-01` chain. */
	fallbacks?: FallbackParam[];
	/** Factory Droid only: omit refusal fallbacks and reject responses served by another model. */
	disableServerSideFallback?: boolean;
}

export type StreamFunction<TApi extends Api> = (
	model: Model<TApi>,
	context: Context,
	options: OptionsForApi<TApi>,
) => AssistantMessageEventStream;

/** Responses API assistant message phase. */
export type AssistantMessagePhase = "commentary" | "final_answer" | "partial_answer";

export interface TextSignatureV1 {
	v: 1;
	id: string;
	phase?: AssistantMessagePhase;
}

export interface TextContent {
	type: "text";
	text: string;
	textSignature?: string; // legacy id string or TextSignatureV1 JSON
}

export interface ThinkingContent {
	type: "thinking";
	thinking: string;
	thinkingSignature?: string;
	itemId?: string;
	/** `true` = summary, `false` = raw reasoning wire field (only `false` replays natively across hosts), unset = unknown. */
	summary?: boolean;
	/** `true` = narration returned as a signed thinking block; replay as thinking, display as answer text. */
	narration?: boolean;
	/** Duration (ms) from `thinking_start` to `thinking_end`; display-only, never sent to a provider. */
	duration?: number;
}

export interface RedactedThinkingContent {
	type: "redactedThinking";
	data: string;
}

/** Anthropic server-side-fallback boundary marker; non-Anthropic hops strip it. */
export interface AnthropicFallbackContent {
	type: "fallback";
	from: { model: string };
	to: { model: string };
}

/** Verbatim Anthropic web/tool-search block retained for same-provider replay. */
export interface AnthropicServerToolContent {
	type: "anthropicServerTool";
	block:
		| {
				type: "server_tool_use";
				id: string;
				name: "web_search" | "tool_search_tool_regex" | "tool_search_tool_bm25";
				input?: Record<string, unknown> | null;
				[key: string]: unknown;
		  }
		| {
				type: "web_search_tool_result" | "tool_search_tool_result";
				tool_use_id: string;
				content: unknown;
				[key: string]: unknown;
		  };
}

/** Provider-native uploaded file reference for image reuse without retransmitting bytes. */
export interface ProviderFileReference {
	provider: "openai" | "anthropic" | "google";
	id?: string;
	uri?: string;
	expiresAt?: number;
}

export interface ImageContent {
	type: "image";
	data: string; // base64
	mimeType: string;
	/** OpenAI-only resolution hint (`"original"` preserves snapcompact frame glyphs). */
	detail?: "auto" | "low" | "high" | "original";
	providerFile?: ProviderFileReference;
	/** Optional https mirror serving identical bytes to `data`; must stay byte-stable across turns for prefix caching. */
	url?: string;
}

export type ComputerAction =
	| {
			type: "click";
			button: "left" | "right" | "wheel" | "back" | "forward";
			x: number;
			y: number;
			keys?: string[] | null;
	  }
	| { type: "double_click"; x: number; y: number; keys: string[] | null }
	| { type: "drag"; path: Array<{ x: number; y: number }>; keys?: string[] | null }
	| { type: "keypress"; keys: string[] }
	| { type: "move"; x: number; y: number; keys?: string[] | null }
	| { type: "screenshot" }
	| { type: "scroll"; x: number; y: number; scroll_x: number; scroll_y: number; keys?: string[] | null }
	| { type: "type"; text: string }
	| { type: "wait" };

export interface ComputerSafetyCheck {
	id: string;
	code?: string | null;
	message?: string | null;
}

export interface ComputerToolCallMetadata {
	type: "computer";
	providerItemId: string;
	actions: ComputerAction[];
	pendingSafetyChecks: ComputerSafetyCheck[];
}

export type ToolCallProviderMetadata = ComputerToolCallMetadata;

export type ComputerScreenshotRef =
	| { type: "computer_screenshot"; image_url: string; file_id?: never }
	| { type: "computer_screenshot"; file_id: string; image_url?: never };

export interface ComputerToolResultMetadata {
	type: "computer";
	screenshot: ComputerScreenshotRef;
	acknowledgedSafetyChecks: ComputerSafetyCheck[];
}

export type ToolResultProviderMetadata = ComputerToolResultMetadata;

export interface ToolCall {
	type: "toolCall";
	id: string;
	name: string;
	arguments: Record<string, unknown>;
	[kStreamingPartialJson]?: string;
	thoughtSignature?: string;
	intent?: string;
	/** Verbatim in-band syntax block for owned `ptc_*` calls; absent for native calls. */
	rawBlock?: string;
	/** Original wire name when invoked as an OpenAI custom tool (e.g. `apply_patch`). */
	customWireName?: string;
	namespace?: string;
	providerMetadata?: ToolCallProviderMetadata;
}

export type StopReason = "stop" | "length" | "toolUse" | "error" | "aborted";

export interface OpenAIResponsesHistoryPayload {
	type: "openaiResponsesHistory";
	provider?: string;
	dt?: boolean;
	items: Array<Record<string, unknown>>;
	/** Permanently omit earlier encrypted reasoning after the server rejected a replayed blob. */
	encryptedReasoningFloor?: boolean;
}

/** Anthropic `output_config.effort` level. */
export type AnthropicOutputEffort = "low" | "medium" | "high" | "xhigh" | "max";

/** One `tool_addition`/`tool_removal` block of an Anthropic mid-conversation system message. */
export interface AnthropicToolChange {
	type: "tool_addition" | "tool_removal";
	name: string;
}

/** Anthropic-only controls attached to a mid-conversation system message. */
export interface AnthropicMessagePayload {
	type: "anthropicMessage";
	clearAt?: "never" | "next_user_message";
	effort?: AnthropicOutputEffort;
	toolChanges?: AnthropicToolChange[];
}

/** Recorded Anthropic request controls so later turns replay a byte-identical prefix. */
export interface AnthropicRequestControls {
	/** Producing turn's index in `context.messages`; mismatched index invalidates replay. */
	messageIndex: number;
	tools?: {
		declared: string[];
		deferred: string[];
		active: string[];
	};
	effort?: { topLevel: AnthropicOutputEffort | null; tail: AnthropicOutputEffort | null };
}

/** Anthropic on-demand compaction summary (`compact-2026-09-04` beta) replayed verbatim by the producing provider. */
export interface AnthropicCompactionPayload {
	type: "anthropicCompaction";
	provider: string;
	content: string;
	signature?: string;
	toolChanges?: Record<string, unknown>[];
	encryptedContent?: string;
	/** `<files>` metadata kept out of the signed block and replayed after the retained tail. */
	filesText?: string;
	/** Earlier summaries' file metadata replayed at their original positions inside the retained tail. */
	retainedFiles?: AnthropicCompactionFiles[];
	/** Absent on legacy summaries whose thinking was signed with metadata after the first retained turn. */
	exactTail?: true;
}

/** File metadata replayed at a fixed point of a natively compacted conversation. */
export interface AnthropicCompactionFiles {
	text: string;
	after: number;
}

/** Cursor server-store records replayed verbatim while `wireRoute` and `digest` still match. */
export interface CursorHistoryPayload {
	type: "cursorHistory";
	wireRoute: string;
	digest: string;
	records: string[];
}

/** Gemini `candidates[0].content` replayed verbatim by Factory Droid while `digest` still matches. */
export interface GeminiNativeContentPayload {
	type: "geminiNativeContent";
	digest: string;
	content: { role?: string; parts: Record<string, unknown>[]; [key: string]: unknown };
}

/** Row counts of an agy conversation store at a turn end for rewind-based replay. */
export interface AntigravityCliCheckpoint {
	steps: number;
	generations: number;
	executions: number;
}

/** Antigravity CLI step marker for rewinding agy's conversation to the newest matching turn end. */
export interface AntigravityCliPayload {
	type: "antigravityCli";
	conversationId: string;
	digest: string;
	checkpoint?: AntigravityCliCheckpoint;
}

export type ProviderPayload =
	| OpenAIResponsesHistoryPayload
	| AnthropicMessagePayload
	| AnthropicCompactionPayload
	| CursorHistoryPayload
	| GeminiNativeContentPayload
	| AntigravityCliPayload;

export interface ProviderInputTransformation {
	type: string;
	path?: string;
	reason?: string;
	[key: string]: unknown;
}

export interface UserMessage {
	role: "user";
	content: string | (TextContent | ImageContent)[];
	richText?: readonly RichTextPart[];
	parentIrc?: { from: string; body: string };
	synthetic?: boolean;
	steering?: boolean;
	duringLiveCall?: true;
	/** Display-only: delivered mid-response via `response.steer`. */
	liveSteered?: boolean;
	historyRewriteAt?: number;
	attribution?: MessageAttribution;
	providerPayload?: ProviderPayload;
	timestamp: number;
}

export interface DeveloperMessage {
	role: "developer";
	content: string | (TextContent | ImageContent)[];
	attribution?: MessageAttribution;
	synthetic?: boolean;
	userInitiated?: boolean;
	providerPayload?: ProviderPayload;
	timestamp: number;
}

export type AssistantRetryRecoveryKind = "credential" | "model" | "wait" | "plain";

export type AssistantRetryRecovery =
	| {
			kind: "auto-retry";
			status: "recovered";
			attempt: number;
			recoveredAt: string;
			recovery: AssistantRetryRecoveryKind;
			note: string;
			supersededBy?: {
				timestamp: number;
				responseId?: string;
				provider: string;
				model: string;
			};
	  }
	| {
			kind: "auto-retry";
			status: "superseded";
			attempt: number;
			recovery: AssistantRetryRecoveryKind;
			note: string;
	  };

export interface ContextSnapshot {
	promptTokens: number;
	nonMessageTokens: number;
	toolSchemaTokens?: number;
	historyRewriteTokensRemoved?: number;
	/** Rejects pre-compaction anchors whose epoch predates the current snapshot. */
	compactionEpoch?: number;
	lastMessageTimestamp?: number;
}

export interface AssistantMessage {
	role: "assistant";
	content: (
		| TextContent
		| ThinkingContent
		| RedactedThinkingContent
		| AnthropicFallbackContent
		| AnthropicServerToolContent
		| ImageContent
		| ToolCall
	)[];
	api: Api;
	provider: Provider;
	model: string;
	credentialId?: number;
	contextSnapshot?: ContextSnapshot;
	retryRecovery?: AssistantRetryRecovery;
	responseId?: string;
	requestId?: string;
	/** Upstream provider an aggregator routed to (distinct from configured gateway `provider`). */
	upstreamProvider?: string;
	/** Concrete serving model (from router or signed thinking block), compared against requested `model`. */
	upstreamModel?: string;
	/** Model id echoed by the response itself; never defaulted to requested `model`. */
	responseModel?: string;
	serviceTier?: ServiceTier;
	/** Visible output tokens removed by a history rewrite (subtracted from `usage.output` on replay). */
	elidedOutputTokens?: number;
	usage: Usage;
	stopReason: StopReason;
	stopDetails?: StopDetails | null;
	errorMessage?: string;
	/** Stable classification text when `errorMessage` includes display-only diagnostics. */
	errorClassificationMessage?: string;
	requestBodyReadTimeoutFullReplay?: boolean;
	toolCallAbortMessages?: Record<string, string>;
	errorStatus?: number;
	errorCode?: string;
	/** Relay-reported upstream status/code for record keeping only; retries read `errorStatus`/`errorCode`. */
	gatewayStatus?: number;
	gatewayCode?: string;
	/** Per-request id sent via {@link REQUEST_ID_HEADER} (distinct from provider `requestId`). */
	sentRequestId?: string;
	/** Earlier requests replaced by this attempt, oldest first. */
	priorRequests?: PriorRequest[];
	errorId?: number;
	/** True when the failure is a per-model quota limit (`AIError.markModelScopedLimit`). */
	errorModelScoped?: boolean;
	/** True when the agent loop ended the turn itself without a provider failure. */
	errorFromAgentLoop?: boolean;
	disabledFeatures?: string[];
	inputTransformations?: ProviderInputTransformation[];
	requestControls?: AnthropicRequestControls;
	providerPayload?: ProviderPayload;
	fallbackCreditHandle?: AnthropicFallbackCreditHandle;
	demotedReasoningBlocks?: number;
	timestamp: number;
	duration?: number;
	ttft?: number;
	/** Local wall-clock finish time (ms since epoch) stamped at `message_end`. */
	completedAt?: number;
}

export interface ToolResultMessage<TDetails = unknown> {
	role: "toolResult";
	toolCallId: string;
	toolName: string;
	content: (TextContent | ImageContent)[];
	details?: TDetails;
	isError: boolean;
	attribution?: MessageAttribution;
	prunedAt?: number;
	providerMetadata?: ToolResultProviderMetadata;
	/** Tool-declared empty/consumed result safe for compaction to elide; never set with `isError`. */
	useless?: boolean;
	/** Tool-declared poll with nothing to wait for; loop guard still counts it; never set with `isError`. */
	noop?: boolean;
	timestamp: number;
}

export type Message = UserMessage | DeveloperMessage | AssistantMessage | ToolResultMessage;

/** Yield every image block of user, developer, and toolResult messages, in order. */
export function* messageImageBlocks(messages: readonly Message[]): Generator<ImageContent> {
	for (const message of messages) {
		if (message.role !== "user" && message.role !== "developer" && message.role !== "toolResult") continue;
		if (!Array.isArray(message.content)) continue;
		for (const block of message.content) {
			if (block.type === "image") yield block;
		}
	}
}

export type CursorExecHandlerResult<T> = { result: T; toolResult?: ToolResultMessage } | T | ToolResultMessage;

/** Optional rewrite of a Cursor exec-channel tool result; returning `undefined` keeps the original. */
export type CursorToolResultHandler = (
	result: ToolResultMessage,
) => ToolResultMessage | undefined | Promise<ToolResultMessage | undefined>;

export interface CursorExecPairing {
	toolCallId: string;
	toolName: string;
}

export interface CursorMcpCall {
	name: string;
	providerIdentifier: string;
	toolName: string;
	toolCallId: string;
	args: Record<string, unknown>;
	rawArgs: Record<string, Uint8Array>;
	/** Permission probe only: MUST NOT execute the tool (server sends real call separately after approval). */
	approvalOnly?: boolean;
}

export interface CursorTodoSnapshotItem {
	content: string;
	status: "pending" | "in_progress" | "completed" | "abandoned";
}

export interface CursorTodoSnapshot {
	todos: CursorTodoSnapshotItem[];
	merged: boolean;
}

/**
 * Settle a completed native todo call (even failed ones so cards stop animating). Leave local state
 * untouched when `snapshot` is `null`; reuse `toolCallId` so the visible block resolves; always return
 * a `ToolResultMessage` so `buildSessionContext` keeps the block paired.
 */
export type CursorTodoSyncHandler = (
	snapshot: CursorTodoSnapshot | null,
	toolCallId: string,
	error: string | null,
	origin?: "read" | "update",
) => ToolResultMessage;

export interface CursorShellStreamCallbacks {
	onStdout(data: string): void;
	onStderr(data: string): void;
}

/** Modern Pi exec frame plus the dispatcher-minted `toolCallId` (wire variant omits it). */
export interface CursorPiCall<TArgs> {
	args: TArgs;
	toolCallId: string;
}

export interface CursorMcpResource {
	uri: string;
	name?: string;
	description?: string;
	mimeType?: string;
	server: string;
}

/** Resource read content; `downloadPath` replaces `text`/`blob` when the frame requests a download. */
export interface CursorMcpResourceContent {
	uri: string;
	name?: string;
	description?: string;
	mimeType?: string;
	text?: string;
	blob?: Uint8Array;
	downloadPath?: string;
}

export interface CursorExecFrameContext {
	/** True when materializing a native StrReplace/Write under the edit's own call id. */
	editMaterialization?: boolean;
	signal?: AbortSignal;
}

export interface CursorExecHandlers {
	read?: (args: ReadArgs, frame?: CursorExecFrameContext) => Promise<CursorExecHandlerResult<ReadResult>>;
	ls?: (args: LsArgs) => Promise<CursorExecHandlerResult<LsResult>>;
	grep?: (args: GrepArgs) => Promise<CursorExecHandlerResult<GrepResult>>;
	write?: (args: WriteArgs, frame?: CursorExecFrameContext) => Promise<CursorExecHandlerResult<WriteResult>>;
	delete?: (args: DeleteArgs, frame?: CursorExecFrameContext) => Promise<CursorExecHandlerResult<DeleteResult>>;
	shell?: (args: ShellArgs) => Promise<CursorExecHandlerResult<ShellResult>>;
	shellStream?: (
		args: ShellArgs,
		callbacks: CursorShellStreamCallbacks,
	) => Promise<CursorExecHandlerResult<ShellResult>>;
	diagnostics?: (args: DiagnosticsArgs) => Promise<CursorExecHandlerResult<DiagnosticsResult>>;
	mcp?: (call: CursorMcpCall) => Promise<CursorExecHandlerResult<McpResult>>;
	/** Definite allow returns `true`; pending prompts return `false` (no "ask later" reply in frame). */
	mcpApprovalPreflight?: (call: CursorMcpCall) => Promise<boolean>;
	/** Orders local MCP calls via {@link effectWaitsFor}; `undefined` skips; default `"exec"`, throwing `"write"`. */
	mcpEffect?: (call: CursorMcpCall) => ToolEffect | undefined;
	piRead?: (call: CursorPiCall<PiReadExecArgs>) => Promise<CursorExecHandlerResult<PiReadExecResult>>;
	piBash?: (call: CursorPiCall<PiBashExecArgs>) => Promise<CursorExecHandlerResult<PiBashExecResult>>;
	piEdit?: (call: CursorPiCall<PiEditExecArgs>) => Promise<CursorExecHandlerResult<PiEditExecResult>>;
	piWrite?: (call: CursorPiCall<PiWriteExecArgs>) => Promise<CursorExecHandlerResult<PiWriteExecResult>>;
	piGrep?: (call: CursorPiCall<PiGrepExecArgs>) => Promise<CursorExecHandlerResult<PiGrepExecResult>>;
	piFind?: (call: CursorPiCall<PiFindExecArgs>) => Promise<CursorExecHandlerResult<PiFindExecResult>>;
	piLs?: (call: CursorPiCall<PiLsExecArgs>) => Promise<CursorExecHandlerResult<PiLsExecResult>>;
	listMcpResources?: (args: { server?: string }) => Promise<CursorMcpResource[]>;
	/** `null` maps to `not_found`; throwing maps to `error`. */
	readMcpResource?: (
		args: {
			server: string;
			uri: string;
			downloadPath?: string;
		},
		frame?: CursorExecFrameContext,
	) => Promise<CursorMcpResourceContent | null>;
	todoSync?: CursorTodoSyncHandler;
	/** Settles a failed/refused native StrReplace or Write that had no materializing write. */
	editSettled?: (result: ToolResultMessage) => void;
	onToolResult?: CursorToolResultHandler;
}

/** Plain JSON Schema document used by extension-authored tools (legacy TypeBox emits this). */
export type TJsonSchema = Record<string, unknown>;
export type TSchema = Type | TJsonSchema;
export type Static<S> = S extends Type ? S["infer"] : S extends { static: infer T } ? T : unknown;

export interface ToolCallExample<TArgs = Record<string, unknown>> {
	caption?: string;
	call: TArgs;
}
export interface ToolCompareExample<TArgs = Record<string, unknown>> {
	caption?: string;
	bad: TArgs;
	good: TArgs;
}
export interface ToolNoteExample {
	caption: string;
	note?: string;
}
export type ToolExample<TArgs = Record<string, unknown>> =
	| ToolCallExample<TArgs>
	| ToolCompareExample<TArgs>
	| ToolNoteExample;

export interface Tool<TParameters extends TSchema = TSchema> {
	name: string;
	description: string;
	parameters: TParameters;
	strict?: boolean;
	/** Withhold this Anthropic tool until a `tool_addition` message references it. */
	deferLoading?: boolean;
	customFormat?: { syntax: "lark" | "regex"; definition: string };
	customWireName?: string;
	native?: NativeToolMarker;
	/** Author `call`/`bad`/`good` without `i`; renderer injects placeholder `i` when intent tracing is enabled. */
	examples?: readonly ToolExample[];
}

export interface Context {
	systemPrompt?: string[];
	messages: Message[];
	tools?: Tool[];
	/** Declared tools not currently in `tools`; read only by the Anthropic provider. */
	inactiveTools?: Tool[];
}

export type AssistantMessageEvent =
	| { type: "start"; contentIndex?: undefined; partial: AssistantMessage }
	| { type: "text_start"; contentIndex: number; partial: AssistantMessage }
	| { type: "text_delta"; contentIndex: number; delta: string; partial: AssistantMessage }
	| { type: "text_end"; contentIndex: number; content: string; partial: AssistantMessage }
	| { type: "thinking_start"; contentIndex: number; partial: AssistantMessage }
	| { type: "thinking_delta"; contentIndex: number; delta: string; partial: AssistantMessage }
	| { type: "thinking_end"; contentIndex: number; content: string; partial: AssistantMessage }
	| { type: "image_end"; contentIndex: number; content: ImageContent; partial: AssistantMessage }
	| { type: "toolcall_start"; contentIndex: number; partial: AssistantMessage }
	| { type: "toolcall_delta"; contentIndex: number; delta: string; partial: AssistantMessage }
	| { type: "toolcall_end"; contentIndex: number; toolCall: ToolCall; partial: AssistantMessage }
	| {
			type: "done";
			contentIndex?: undefined;
			reason: Extract<StopReason, "stop" | "length" | "toolUse">;
			message: AssistantMessage;
	  }
	| {
			type: "error";
			contentIndex?: undefined;
			reason: Extract<StopReason, "aborted" | "error">;
			error: AssistantMessage;
	  };

export interface AnthropicFallbackCreditHandle {
	token: string;
	prefillClaim?: boolean | null;
	params: MessageCreateParamsStreaming;
	betas?: readonly string[];
	betaHeader?: string;
	expiresAt: number;
	refusedContent?: AssistantMessage["content"];
	demotedReasoningBlocks?: number;
}
