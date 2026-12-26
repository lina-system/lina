/**
 * Closed compat-axis vocabulary: every KDL cascade directive, its resolved
 * camelCase key, value shape, and (for wire axes) applicable compat records.
 * Single source of truth shared by `scripts/compat-compiler` and `./resolve`.
 */
import { isRecord } from "@lina-agent-runtime/utils/type-guards";
import type { Effort } from "../effort";
import { MODEL_KINDS, SAMPLING_PARAMETER_NAMES, type ThinkingControlMode } from "../types";
import { FACTORY_DROID_UPSTREAMS } from "../wire/factory-droid";

export type AxisShape = "scalar" | "array" | "object";
export type AxisSet = "wire" | "thinking" | "catalog";
export type CompatRecordName =
	| "openai"
	| "openai-responses"
	| "anthropic"
	| "bedrock"
	| "devin"
	| "google"
	| "request"
	| "ollama";

export interface AxisDef {
	key: string;
	set: AxisSet;
	shape: AxisShape;
	/** Wire axes only: records this key exists on. */
	records?: readonly CompatRecordName[];
	/** Closed value vocabulary for scalars / arrays (strings, and booleans on flag axes). */
	values?: readonly (string | boolean)[];
	/**
	 * Object axes only: payload child names are literal wire JSON keys copied
	 * verbatim (`extra-body`). Default object payloads author kebab-case names
	 * that compile to camelCase resolved keys.
	 */
	verbatimKeys?: true;
	/** Array axes only: a bare directive assigns an empty list (an explicit "none"). */
	emptyArray?: true;
}

const OAI = ["openai", "openai-responses"] as const;
const REQ = ["request"] as const;
const O = ["openai"] as const;
const R = ["openai-responses"] as const;
const A = ["anthropic"] as const;
const B = ["bedrock"] as const;
const D = ["devin"] as const;
const G = ["google"] as const;
const BOOL = [true, false] as const;
const EFFORTS = ["minimal", "low", "medium", "high", "xhigh", "max"] as const;
/** Effort tiers accepted by taxonomy collapse/override vocabulary (`Effort` ∪ `"off"`). */
export const EFFORT_TIERS: readonly string[] = [...EFFORTS, "off"];

/**
 * How hard agent prompts push subagent delegation for a model lineage
 * (`delegation-bias` axis). `eager` actively pushes fan-out. `balanced`, the
 * unassigned default, neither pushes nor restricts fan-out beyond a light
 * nudge to explore unfamiliar code with a scout. `restrained` keeps fan-out
 * for genuinely parallel slices but forbids reflexive scouts and single-agent
 * babysitting. `gated` forbids subagents unless the user or a skill asks.
 */
export const DELEGATION_BIASES = ["eager", "balanced", "restrained", "gated"] as const;
const THINKING_MODES = [
	"effort",
	"budget",
	"google-level",
	"anthropic-adaptive",
	"anthropic-budget-effort",
] as const satisfies readonly ThinkingControlMode[];

export const isEffortTier = (value: string): value is Effort | "off" => EFFORT_TIERS.includes(value);
export const isThinkingMode = (value: string): value is ThinkingControlMode =>
	(THINKING_MODES as readonly string[]).includes(value);

const wire = (
	key: string,
	records: readonly CompatRecordName[],
	shape: AxisShape = "scalar",
	values?: readonly (string | boolean)[],
	extra?: Pick<AxisDef, "verbatimKeys" | "emptyArray">,
): AxisDef => ({ key, set: "wire", shape, records, values, ...extra });

const cat = (
	key: string,
	shape: AxisShape = "scalar",
	values?: readonly (string | boolean)[],
	extra?: Pick<AxisDef, "emptyArray">,
): AxisDef => ({ key, set: "catalog", shape, values, ...extra });

const think = (
	key: string,
	shape: AxisShape = "scalar",
	values?: readonly (string | boolean)[],
	extra?: Pick<AxisDef, "emptyArray">,
): AxisDef => ({ key, set: "thinking", shape, values, ...extra });

// Tuple rows: [kebab-directive, resolvedKey, shape?, values?, extra?]
type AxisRow = readonly [
	directive: string,
	key: string,
	shape?: AxisShape,
	values?: readonly (string | boolean)[],
	extra?: Pick<AxisDef, "verbatimKeys" | "emptyArray">,
];

const WIRE_GROUPS: readonly (readonly [readonly CompatRecordName[], readonly AxisRow[]])[] = [
	[
		REQ,
		[
			[
				"completions-reasoning-mode",
				"completionsReasoningMode",
				"scalar",
				["none", "effort", "opt-in", "forced-on"],
			],
			[
				"completions-reasoning-history",
				"completionsReasoningHistory",
				"scalar",
				["omit", "preserved", "interleaved"],
			],
			["completions-allow-missing-thinking", "completionsAllowMissingThinking"],
			[
				"anthropic-thinking",
				"anthropicThinking",
				"scalar",
				["adaptive", "adaptive-summarized", "budget-interleaved", "budget-effort"],
			],
			["anthropic-tool-streaming-beta", "anthropicToolStreamingBeta"],
			["openai-platform-header", "openaiPlatformHeader"],
			["responses-cache-retention", "responsesCacheRetention"],
			["responses-verbosity", "responsesVerbosity", "scalar", ["low"]],
			["responses-service-tier", "responsesServiceTier", "scalar", ["priority", "ultrafast"]],
			["responses-parallel-tool-calls", "responsesParallelToolCalls"],
			["responses-safety-identifier", "responsesSafetyIdentifier"],
			["responses-tool-choice-auto", "responsesToolChoiceAuto"],
			["routing-session-lock", "routingSessionLock"],
			["google-thinking", "googleThinking", "scalar", ["level", "level-medium"]],
			["google-omit-sampling", "googleOmitSampling"],
			["google-pin-max-output-tokens", "googlePinMaxOutputTokens"],
			["google-native-replay", "googleNativeReplay"],
		],
	],
	[
		OAI,
		[
			["allows-synthetic-reasoning-content-for-tool-calls", "allowsSyntheticReasoningContentForToolCalls"],
			["always-send-max-tokens", "alwaysSendMaxTokens"],
			["cache-control-format", "cacheControlFormat", "scalar", ["anthropic"]],
			["clamp-output-to-model-max", "clampOutputToModelMax"],
			["disable-reasoning-on-forced-tool-choice", "disableReasoningOnForcedToolChoice"],
			["disable-reasoning-on-tool-choice", "disableReasoningOnToolChoice"],
			["empty-length-finish-is-context-error", "emptyLengthFinishIsContextError"],
			["filter-reasoning-history", "filterReasoningHistory"],
			["include-encrypted-reasoning", "includeEncryptedReasoning"],
			["omit-reasoning-effort", "omitReasoningEffort"],
			["prompt-cache-breakpoint-ttl", "promptCacheBreakpointTtl", "scalar", ["30m"]],
			["prompt-cache-session-header", "promptCacheSessionHeader"],
			["reject-root-object-union", "rejectRootObjectUnion"],
			["retry-without-strict-on-grammar-error", "retryWithoutStrictOnGrammarError"],
			["session-header", "sessionHeader"],
			[
				"reasoning-content-field",
				"reasoningContentField",
				"scalar",
				["reasoning_content", "reasoning", "reasoning_text"],
			],
			["reasoning-deltas-may-be-cumulative", "reasoningDeltasMayBeCumulative"],
			[
				"reasoning-disable-mode",
				"reasoningDisableMode",
				"scalar",
				[
					"omit",
					"lowest-effort",
					"none-effort",
					"openrouter-enabled-false",
					"cline-enabled-false",
					"venice-disable-thinking",
					"zai-thinking-disabled",
					"qwen-enable-thinking-false",
					"qwen-template-false",
					"chat-template-thinking-false",
				],
			],
			["reasoning-effort-map", "reasoningEffortMap", "object"],
			["fold-user-after-tool-result", "foldUserAfterToolResult"],
			["split-tool-calls", "splitToolCalls"],
			["requires-assistant-content-for-tool-calls", "requiresAssistantContentForToolCalls"],
			["requires-reasoning-content-for-all-assistant-turns", "requiresReasoningContentForAllAssistantTurns"],
			["requires-reasoning-content-for-tool-calls", "requiresReasoningContentForToolCalls"],
			["strip-deepseek-special-tokens", "stripDeepseekSpecialTokens"],
			[
				"stream-markup-healing-pattern",
				"streamMarkupHealingPattern",
				"scalar",
				["kimi", "dsml", "qwen", "thinking", "harmony"],
			],
			["supports-developer-role", "supportsDeveloperRole"],
			["supports-named-tool-choice", "supportsNamedToolChoice"],
			["supports-penalty-and-stop-params", "supportsPenaltyAndStopParams"],
			["supports-prompt-cache-breakpoints", "supportsPromptCacheBreakpoints"],
			["supports-reasoning-effort", "supportsReasoningEffort"],
			["supports-reasoning-params", "supportsReasoningParams"],
			["supports-strict-mode", "supportsStrictMode"],
			["supports-tool-choice", "supportsToolChoice"],
			[
				"thinking-format",
				"thinkingFormat",
				"scalar",
				["openai", "openrouter", "zai", "kimi", "qwen", "qwen-chat-template", "chat-template"],
			],
			["tool-schema-flavor", "toolSchemaFlavor", "scalar", ["moonshot-mfjs", "grammar", "google", "none"]],
			["uses-openai-tool-call-id-limit", "usesOpenAIToolCallIdLimit"],
			[
				"wire-model-id-mode",
				"wireModelIdMode",
				"scalar",
				["raw", "cline-pass", "firepass", "fireworks", "openrouter"],
			],
		],
	],
	[
		O,
		[
			["disable-reasoning-with-tools", "disableReasoningWithTools"],
			["drop-thinking-when-reasoning-effort", "dropThinkingWhenReasoningEffort"],
			["extra-body", "extraBody", "object", undefined, { verbatimKeys: true }],
			["kimi-api-format", "kimiApiFormat", "scalar", ["openai", "anthropic"]],
			["max-tokens-field", "maxTokensField", "scalar", ["max_completion_tokens", "max_tokens"]],
			["mistral-reasoning-content-parts", "mistralReasoningContentParts"],
			["native-kimi-k3-reasoning", "nativeKimiK3Reasoning"],
			["qwen-preserve-thinking", "qwenPreserveThinking"],
			["reasoning-opaque-replay", "reasoningOpaqueReplay"],
			["replay-reasoning-content", "replayReasoningContent"],
			["synthetic-reasoning-content-fallback", "syntheticReasoningContentFallback"],
			["requires-assistant-after-tool-result", "requiresAssistantAfterToolResult"],
			["requires-mistral-tool-ids", "requiresMistralToolIds"],
			["requires-thinking-as-text", "requiresThinkingAsText"],
			["requires-tool-result-name", "requiresToolResultName"],
			["neutralize-deepseek-special-tokens", "neutralizeDeepseekSpecialTokens"],
			["supports-multiple-system-messages", "supportsMultipleSystemMessages"],
			["supports-prompt-cache-key", "supportsPromptCacheKey"],
			["supports-store", "supportsStore"],
			["supports-usage-in-streaming", "supportsUsageInStreaming"],
			["template-reasoning-effort", "qwenTemplateReasoningEffort"],
			["thinking-keep", "thinkingKeep"],
			["tool-strict-mode", "toolStrictMode", "scalar", ["all_strict", "none", "mixed"]],
			["when-thinking", "whenThinking", "object"],
			["zai-reasoning-effort-dialect", "zaiReasoningEffortDialect"],
		],
	],
	[
		R,
		[
			["strict-responses-pairing", "strictResponsesPairing"],
			["connection-bound-native-history", "connectionBoundNativeHistory"],
			["stateful-responses", "statefulResponses"],
			["requires-reasoning-off-juice-instruction", "requiresReasoningOffJuiceInstruction"],
			["supports-all-turns-reasoning-context", "supportsAllTurnsReasoningContext"],
			["supports-configuration-update", "supportsConfigurationUpdate"],
			["supports-steering", "supportsSteering"],
			["uncached-instructions", "uncachedInstructions"],
			["supports-image-detail-original", "supportsImageDetailOriginal"],
			["supports-obfuscation-opt-out", "supportsObfuscationOptOut"],
			["harmony-leak-mitigation", "harmonyLeakMitigation"],
			["supports-reasoning-summary", "supportsReasoningSummary"],
			["store-responses", "storeResponses"],
			["tool-name-prefix", "toolNamePrefix", "scalar", ["_"]],
			["reasoning-summary-default", "reasoningSummaryDefault", "scalar", ["auto", "detailed", "concise"]],
		],
	],
	[
		A,
		[
			["additive-session-header", "additiveSessionHeader", "scalar", ["x-client-session-id"]],
			["bedrock-messages-api", "bedrockMessagesApi"],
			["allow-anthropic-header-overrides", "allowAnthropicHeaderOverrides"],
			["disable-adaptive-thinking", "disableAdaptiveThinking"],
			["disable-strict-tools", "disableStrictTools"],
			["between-tools-effort", "betweenToolsEffort", "scalar", ["low", "medium", "high"]],
			["effort-beta", "effortBeta"],
			["escape-builtin-tool-names", "escapeBuiltinToolNames"],
			["extended-cache-ttl-beta", "extendedCacheTtlBeta"],
			["fast-mode", "fastMode"],
			["first-party-provider", "firstPartyProvider"],
			["honors-claude-code-beta-kill-switch", "honorsClaudeCodeBetaKillSwitch"],
			["inject-claude-code-instruction", "injectClaudeCodeInstruction"],
			["replay-unsigned-thinking", "replayUnsignedThinking"],
			["requires-thinking-enabled", "requiresThinkingEnabled"],
			["requires-thinking-presence", "requiresThinkingPresence"],
			["requires-tool-result-id", "requiresToolResultId"],
			["signing-endpoint", "signingEndpoint"],
			["supports-context-management", "supportsContextManagement"],
			["supports-output-effort", "supportsOutputEffort"],
			["supports-eager-tool-input-streaming", "supportsEagerToolInputStreaming"],
			["supports-long-cache-retention", "supportsLongCacheRetention"],
			["supports-mid-conversation-system", "supportsMidConversationSystem"],
			["supports-mid-conversation-tool-changes", "supportsMidConversationToolChanges"],
			["supports-per-message-effort", "supportsPerMessageEffort"],
			["supports-thinking-display-updates", "supportsThinkingDisplayUpdates"],
			["supports-message-threads", "supportsMessageThreads"],
			["supports-between-tools-thinking", "supportsBetweenToolsThinking"],
			["supports-turn-scoped-system", "supportsTurnScopedSystem"],
			["supports-none-tool-choice", "supportsNoneToolChoice"],
		],
	],
	[
		B,
		[
			["prompt-cache-maximum-checkpoints", "promptCacheMaximumCheckpoints"],
			["prompt-cache-minimum-tokens", "promptCacheMinimumTokens"],
			["prompt-cache-mode", "promptCacheMode", "scalar", ["none", "automatic", "explicit"]],
		],
	],
	[
		D,
		[
			["model-router", "modelRouter"],
			["supports-parallel-tool-calls", "supportsParallelToolCalls"],
			["temperature-floor", "temperatureFloor"],
		],
	],
	[
		G,
		[
			["multimodal-function-response", "multimodalFunctionResponse"],
			["requires-skip-thought-signature", "requiresSkipThoughtSignature"],
			["requires-skip-thought-signature-on-first-function-call", "requiresSkipThoughtSignatureOnFirstFunctionCall"],
			["base64-skip-thought-signature", "base64SkipThoughtSignature"],
			["supports-function-part-id", "supportsFunctionPartId"],
		],
	],
	[
		[...OAI, "bedrock"],
		[
			["supports-long-prompt-cache-retention", "supportsLongPromptCacheRetention"],
			/**
			 * Whether this wire may revise text it has already streamed: bytes
			 * reclassified out of the visible channel (a leaned-on thinking opener),
			 * carved into a tool call, reordered by content-block index, or replaced
			 * wholesale by an authoritative final payload. Unassigned means the wire
			 * only appends, so the transcript may retire finished lines into native
			 * scrollback while the turn is still streaming (see
			 * `AssistantMessageComponent`). Declare `possible` only with a citable
			 * mechanism: the renderer also verifies published rows every frame and stops
			 * retiring the block on the first mismatch, so this axis decides where
			 * mid-stream retirement is attempted, not whether it is safe.
			 */
			["stream-revision", "streamRevision", "scalar", ["none", "possible"]],
		],
	],
	[
		["anthropic", "bedrock"],
		[
			["disabled-thinking", "disabledThinking", "scalar", ["omit", "disabled", "adaptive", "between-tools"]],
			["supports-server-compaction", "supportsServerCompaction"],
			["supports-thinking-binding-controls", "supportsThinkingBindingControls"],
		],
	],
	[
		["anthropic", "google"],
		[
			["max-image-dimension", "maxImageDimension"],
			["max-image-payload-bytes", "maxImagePayloadBytes"],
		],
	],
	[["anthropic", "openai-responses"], [["official-endpoint", "officialEndpoint"]]],
	[["openai", "anthropic", "ollama"], [["strip-thinking-history", "stripThinkingHistory"]]],
	[[...OAI, "devin"], [["trust-explicit-thinking-only", "trustExplicitThinkingOnly"]]],
	[
		[...OAI, "google"],
		[
			["stream-first-event-timeout-ms", "streamFirstEventTimeoutMs"],
			["sampling-parameters", "samplingParameters", "array", SAMPLING_PARAMETER_NAMES],
		],
	],
	[[...OAI, "anthropic", "bedrock", "google"], [["stream-idle-timeout-ms", "streamIdleTimeoutMs"]]],
	[[...OAI, "anthropic", "google"], [["strip-image-input", "stripImageInput"]]],
	[[...OAI, "anthropic", "bedrock"], [["supports-forced-tool-choice", "supportsForcedToolChoice"]]],
	[
		[...OAI, "anthropic", "bedrock", "devin", "google", "ollama"],
		[["supports-sampling-params", "supportsSamplingParams"]],
	],
];

const THINKING_ROWS: readonly AxisRow[] = [
	["thinking-default-level", "defaultLevel", "scalar", EFFORTS],
	["thinking-effort-budgets", "effortBudgets", "object"],
	["thinking-effort-map", "effortMap", "object"],
	["thinking-efforts", "efforts", "array", EFFORTS, { emptyArray: true }],
	["thinking-mode", "mode", "scalar", THINKING_MODES],
	["thinking-requires-effort", "requiresEffort"],
	["thinking-prefix-binding", "prefixBinding"],
	["thinking-suppress-when-off", "suppressWhenOff"],
	["thinking-supports-display", "supportsDisplay"],
	["thinking-upgrade-neutral", "upgradeNeutral"],
	["thinking-unverified", "unverified"],
];

const CATALOG_ROWS: readonly AxisRow[] = [
	["kimi-code-endpoint", "kimiCodeEndpoint", "scalar", BOOL],
	["supports-websockets", "supportsWebsockets", "scalar", BOOL],
	["apply-patch-tool-type", "applyPatchToolType", "scalar", ["freeform", "function"]],
	["requires-native-tools", "requiresNativeTools", "scalar", BOOL],
	["tool-schemas-in-context", "toolSchemasInContext", "scalar", BOOL],
	["requires-tool-free-history-for-tool-opt-out", "requiresToolFreeHistoryForToolOptOut", "scalar", BOOL],
	["tool-call-name-charset", "toolCallNameCharset", "scalar", ["ascii", "google"]],
	["tool-call-name-max-length", "toolCallNameMaxLength"],
	["preserves-max-output-tokens", "preservesMaxOutputTokens", "scalar", BOOL],
	["omit-max-output-tokens", "omitMaxOutputTokens", "scalar", BOOL],
	["stops-output-at-context-window", "stopsOutputAtContextWindow", "scalar", BOOL],
	["classifier-cot-extraction", "classifierCotExtraction", "scalar", BOOL],
	["clamp-context-override", "clampContextOverride"],
	["context-promotion-target", "contextPromotionTarget"],
	["context-window-floor", "contextWindowFloor"],
	["context-window-authoritative", "contextWindowAuthoritative", "scalar", BOOL],
	["long-context-window-uncapped", "longContextWindowUncapped", "scalar", BOOL],
	["cost-patch", "costPatch", "object"],
	["cost-fallback", "costFallback", "object"],
	["cache-read-at-input-rate", "cacheReadAtInputRate", "scalar", BOOL],
	["cache-write-rate", "cacheWriteRate"],
	["tier-cache-follows-input", "tierCacheFollowsInput", "scalar", BOOL],
	["thinking-replay-tokens", "thinkingReplayTokens", "scalar", ["output", "signature"]],
	["thinking-loop-guard", "thinkingLoopGuard", "scalar", ["off", "semantic"]],
	["delegation-bias", "delegationBias", "scalar", DELEGATION_BIASES],
	["discovery-api", "discoveryApi"],
	["edit-prompt-variant", "editPromptVariant", "scalar", ["full", "compact"]],
	["edit-revision", "editRevision"],
	["input-modalities", "inputModalities", "array", ["text", "image"]],
	["kind", "kind", "scalar", MODEL_KINDS],
	["web-search", "webSearch", "scalar", ["gemini", "anthropic", "codex", "xai", "openrouter", "openai"]],
	["web-search-model", "webSearchModel"],
	["selector-revision-suffix", "selectorRevisionSuffix"],
	["hosted-image", "hostedImage", "scalar", BOOL],
	["image-tokenization", "imageTokenization", "object"],
	["image-count-budget", "imageCountBudget"],
	["official-image-count-budget", "officialImageCountBudget"],
	["snapcompact-text-archive", "snapcompactTextArchive", "scalar", BOOL],
	["snapcompact-image-reads", "snapcompactImageReads", "scalar", BOOL],
	["snapcompact-variant", "snapcompactVariant"],
	["snapcompact-frame-size", "snapcompactFrameSize"],
	["image-model", "imageModel"],
	["image-max-edge", "imageMaxEdge"],
	["inline-image-byte-budget", "inlineImageByteBudget"],
	["request-body-byte-limit", "requestBodyByteLimit"],
	["catalog-endpoint-budgets", "catalogEndpointBudgets", "scalar", BOOL],
	["judgment-image-input", "judgmentImageInput", "object"],
	["request-encodings", "requestEncodings", "array", ["zstd", "gzip"]],
	["endpoint-hosts", "endpointHosts", "array"],
	["request-encoding-rejection", "requestEncodingRejection"],
	["judgment-questions-max", "judgmentQuestionsMax"],
	["limits-patch", "limitsPatch", "object"],
	["max-tokens-fallback", "maxTokensFallback"],
	["max-tokens-ceiling", "maxTokensCeiling"],
	["long-context-cost", "longContext", "object"],
	["prompt-cache", "promptCache", "object"],
	["shared-prompt-cache", "sharedPromptCache", "scalar", BOOL],
	["prompt-cache-lookback", "promptCacheLookback"],
	["prompt-cache-persistent", "promptCachePersistent", "scalar", BOOL],
	["prompt-cache-prewarm", "promptCachePrewarm", "scalar", BOOL],
	["reports-aiu", "reportsAiu", "scalar", BOOL],
	["long-usage-limit-fallback", "longUsageLimitFallback"],
	["max-context-window", "maxContextWindow"],
	["portable-reasoning", "portableReasoning", "scalar", BOOL],
	["pricing-status", "pricingStatus", "scalar", ["free", "included", "variable", "unknown"]],
	["requires-cursor-tool-schema-projection", "requiresCursorToolSchemaProjection"],
	["requires-tool-result-image-hoisting", "requiresToolResultImageHoisting"],
	["supports-assistant-prefill", "supportsAssistantPrefill"],
	["server-side-fallback-models", "serverSideFallbackModels", "array"],
	["fallback-credit-targets", "fallbackCreditTargets", "array"],
	["priority", "priority"],
	["service-tier-cost", "serviceTierCost", "object"],
	["time-based-cost", "timeBased", "object"],
	["upstream-rotation", "upstreamRotation", "array", FACTORY_DROID_UPSTREAMS],
	["region-upstreams-global", "regionUpstreamsGlobal", "array", FACTORY_DROID_UPSTREAMS, { emptyArray: true }],
	["region-upstreams-us", "regionUpstreamsUs", "array", FACTORY_DROID_UPSTREAMS, { emptyArray: true }],
	["region-upstreams-eu", "regionUpstreamsEu", "array", FACTORY_DROID_UPSTREAMS, { emptyArray: true }],
	["region-limits-eu", "regionLimitsEu", "object"],
	["credit-rates", "creditRates", "object"],
	["list-price-from", "listPriceFrom", "array"],
	["routing-family", "routingFamily", "scalar", ["anthropic", "openai", "google", "factory", "xai"]],
	["policy-aliases", "policyAliases", "array"],
	["entitlement", "entitlement", "object"],
	["default-reasoning-off", "defaultReasoningOff", "scalar", BOOL],
];

const axesTable: Record<string, AxisDef> = Object.create(null);
for (const [records, rows] of WIRE_GROUPS) {
	for (const [name, key, shape, values, extra] of rows) axesTable[name] = wire(key, records, shape, values, extra);
}
for (const [name, key, shape, values, extra] of THINKING_ROWS) axesTable[name] = think(key, shape, values, extra);
for (const [name, key, shape, values, extra] of CATALOG_ROWS) axesTable[name] = cat(key, shape, values, extra);

export const AXES: Readonly<Record<string, AxisDef>> = axesTable;

export const API_COMPAT_RECORDS: Readonly<Record<string, readonly CompatRecordName[]>> = {
	"ollama-chat": ["ollama"],
	"openai-completions": ["openai"],
	openrouter: ["openai", "openai-responses"],
	"openai-responses": ["openai-responses"],
	"azure-openai-responses": ["openai-responses"],
	"openai-codex-responses": ["openai-responses"],
	"anthropic-messages": ["anthropic"],
	"bedrock-converse-stream": ["bedrock"],
	"devin-agent": ["devin"],
	"google-generative-ai": ["google"],
	"google-vertex": ["google"],
};

export interface RuleAxes {
	wire: Record<string, unknown>;
	thinking: Record<string, unknown>;
	catalog: Record<string, unknown>;
}

/** Authored kebab-case name → resolved axis key or mechanical camelCase. */
export const axisPayloadKey = (name: string): string =>
	(Object.hasOwn(AXES, name) ? AXES[name].key : undefined) ??
	name.replace(/-([a-z0-9])/g, (_, first: string) => first.toUpperCase());

export const axisAcceptsValue = (axis: AxisDef, value: unknown): boolean =>
	axis.values === undefined ||
	((typeof value === "string" || typeof value === "boolean") && axis.values.includes(value));

const isPayloadScalar = (value: unknown): value is string | number | boolean =>
	typeof value === "string" || typeof value === "number" || typeof value === "boolean";

function payloadValue(directive: string, object: Record<string, unknown>, verbatim: boolean): Record<string, unknown> {
	const resolved: Record<string, unknown> = {};
	for (const name in object) {
		if (!verbatim && /[A-Z]/.test(name)) {
			throw new Error(`\`${directive}\`: object payload key \`${name}\` must be kebab-case`);
		}
		const value = object[name];
		const key = verbatim ? name : axisPayloadKey(name);
		if (isPayloadScalar(value)) resolved[key] = value;
		else if (isRecord(value)) resolved[key] = payloadValue(directive, value, verbatim || name === "extra-body");
		else throw new Error(`\`${directive}\`: payload key \`${name}\` must be a scalar or an object`);
	}
	return resolved;
}

function directiveValue(name: string, axis: AxisDef, value: unknown): unknown {
	const scalar = (item: unknown): string | number | boolean => {
		if (!isPayloadScalar(item)) throw new Error(`\`${name}\` takes a string, number, or boolean`);
		if (!axisAcceptsValue(axis, item)) throw new Error(`axis \`${name}\` rejects value \`${item}\``);
		return item;
	};
	if (axis.shape === "scalar") {
		const item = scalar(value);
		if (axis.key === "editRevision" && (typeof item !== "string" || !item.trim())) {
			throw new Error(`\`${name}\` takes a non-empty string`);
		}
		return item;
	}
	if (axis.shape === "array") {
		if (!Array.isArray(value)) throw new Error(`\`${name}\` takes an array`);
		if (value.length === 0 && axis.emptyArray !== true) throw new Error(`\`${name}\` takes at least one value`);
		return value.map(scalar);
	}
	if (!isRecord(value)) throw new Error(`\`${name}\` takes an object`);
	return payloadValue(name, value, axis.verbatimKeys === true);
}

/** Compiles directive → value assignments into validated resolved axes (same rules as the KDL compiler). */
export function compileRuleDirectives(directives: Readonly<Record<string, unknown>>): RuleAxes {
	const axes: RuleAxes = { wire: {}, thinking: {}, catalog: {} };
	for (const name in directives) {
		const axis = Object.hasOwn(AXES, name) ? AXES[name] : undefined;
		if (!axis) throw new Error(`unknown directive \`${name}\``);
		const map = axes[axis.set];
		if (Object.hasOwn(map, axis.key)) throw new Error(`axis \`${axis.key}\` assigned twice`);
		map[axis.key] = directiveValue(name, axis, directives[name]);
	}
	return axes;
}
