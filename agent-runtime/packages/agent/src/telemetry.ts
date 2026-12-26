/**
 * Opt-in OpenTelemetry instrumentation for the agent loop and oneshot calls.
 * When `telemetry` is `undefined`, helpers short-circuit with zero tracer work.
 */

import {
	type Api,
	type AssistantMessage,
	type Context,
	completeSimple,
	type Message,
	type Model,
	type OneshotRetryOptions,
	retryTransientCompletion,
	type ServiceTier,
	type SimpleStreamOptions,
	type StopReason,
	shouldSendServiceTier,
	type ToolChoice,
	type Usage,
} from "@lina-agent-runtime/ai";
import { $otelEnv } from "@lina-agent-runtime/utils";
import { AgentRunCollector, type AgentRunCoverage, type AgentRunSummary, type ToolStatus } from "./run-collector";
import type { AgentTool } from "./types";

export type AttributeValue =
	| string
	| number
	| boolean
	| Array<string | undefined | null>
	| Array<number | undefined | null>
	| Array<boolean | undefined | null>;
export type Attributes = Record<string, AttributeValue | undefined>;
export type SpanKind = 0 | 1 | 2 | 3 | 4;
export type SpanStatusCode = 0 | 1 | 2;
export interface SpanStatus {
	code: SpanStatusCode;
	message?: string;
}
export interface SpanContext {
	traceId: string;
	spanId: string;
	traceFlags: number;
}
export interface SpanOptions {
	kind?: SpanKind;
	attributes?: Attributes;
	startTime?: number | Date;
}
export interface Span {
	spanContext(): SpanContext;
	setAttribute(key: string, value: AttributeValue): this;
	setAttributes(attributes: Attributes): this;
	addEvent(name: string, attributes?: Attributes): this;
	addLink?(link: unknown): this;
	addLinks?(links: unknown[]): this;
	setStatus(status: SpanStatus): this;
	updateName(name: string): this;
	end(endTime?: number | Date): void;
	isRecording(): boolean;
	recordException(exception: unknown, time?: number | Date): void;
}
export interface Tracer {
	startSpan(name: string, options?: SpanOptions, context?: unknown): Span;
	startActiveSpan?<F extends (span: Span) => unknown>(name: string, fn: F): ReturnType<F>;
}

const NOOP_SPAN: Span = {
	spanContext: () => ({ traceId: "0", spanId: "0", traceFlags: 0 }),
	setAttribute: () => NOOP_SPAN,
	setAttributes: () => NOOP_SPAN,
	addEvent: () => NOOP_SPAN,
	addLink: () => NOOP_SPAN,
	addLinks: () => NOOP_SPAN,
	setStatus: () => NOOP_SPAN,
	updateName: () => NOOP_SPAN,
	end: () => {},
	isRecording: () => false,
	recordException: () => {},
};
const NOOP_TRACER: Tracer = { startSpan: () => NOOP_SPAN };

const SPAN_KIND_INTERNAL: SpanKind = 0;
const SPAN_KIND_CLIENT: SpanKind = 2;
const SPAN_STATUS_ERROR: SpanStatusCode = 2;
const CONTENT_CAPTURE_ENV = "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT";
const MAX_ARRAY_ITEMS = 64;
const MAX_MESSAGES = 16;
const MAX_DEPTH = 3;
const MAX_KEYS = 12;
const MAX_TEXT_CHARS = 240;

export const enum GenAIAttr {
	ProviderName = "gen_ai.provider.name",
	OperationName = "gen_ai.operation.name",
	ConversationId = "gen_ai.conversation.id",
	OutputType = "gen_ai.output.type",
	AgentId = "gen_ai.agent.id",
	AgentName = "gen_ai.agent.name",
	AgentDescription = "gen_ai.agent.description",
	RequestModel = "gen_ai.request.model",
	RequestMaxTokens = "gen_ai.request.max_tokens",
	RequestTemperature = "gen_ai.request.temperature",
	RequestTopP = "gen_ai.request.top_p",
	RequestTopK = "gen_ai.request.top_k",
	RequestFrequencyPenalty = "gen_ai.request.frequency_penalty",
	RequestPresencePenalty = "gen_ai.request.presence_penalty",
	RequestStopSequences = "gen_ai.request.stop_sequences",
	RequestSeed = "gen_ai.request.seed",
	RequestStream = "gen_ai.request.stream",
	ResponseModel = "gen_ai.response.model",
	ResponseId = "gen_ai.response.id",
	ResponseFinishReasons = "gen_ai.response.finish_reasons",
	ResponseTimeToFirstChunk = "gen_ai.response.time_to_first_chunk",
	UsageInputTokens = "gen_ai.usage.input_tokens",
	UsageOutputTokens = "gen_ai.usage.output_tokens",
	UsageCacheReadInputTokens = "gen_ai.usage.cache_read.input_tokens",
	UsageCacheCreationInputTokens = "gen_ai.usage.cache_creation.input_tokens",
	UsageReasoningOutputTokens = "gen_ai.usage.reasoning.output_tokens",
	ToolCallId = "gen_ai.tool.call.id",
	ToolName = "gen_ai.tool.name",
	ToolDescription = "gen_ai.tool.description",
	ToolType = "gen_ai.tool.type",
	ToolCallArguments = "gen_ai.tool.call.arguments",
	ToolCallResult = "gen_ai.tool.call.result",
	InputMessages = "gen_ai.input.messages",
	OutputMessages = "gen_ai.output.messages",
	SystemInstructions = "gen_ai.system_instructions",
	ErrorType = "error.type",
}

export const enum OmpGenAIAttr {
	AgentStepNumber = "omp.gen_ai.agent.step.number",
	AgentStepCount = "omp.gen_ai.agent.step.count",
	RequestReasoningEffort = "omp.gen_ai.request.reasoning.effort",
	RequestToolChoice = "omp.gen_ai.request.tool.choice",
	RequestAvailableTools = "omp.gen_ai.request.available_tools",
	RequestMessages = "omp.gen_ai.request.messages",
	ResponseText = "omp.gen_ai.response.text",
	ResponseToolCalls = "omp.gen_ai.response.tool_calls",
	ResponseUpstreamProvider = "omp.gen_ai.response.upstream_provider",
	UsageTotalTokens = "omp.gen_ai.usage.total_tokens",
	UsageServerSideTools = "omp.gen_ai.usage.server_tool_requests",
	CostEstimatedUsd = "omp.gen_ai.cost.estimated_usd",
	CostInputUsd = "omp.gen_ai.cost.input_usd",
	CostOutputUsd = "omp.gen_ai.cost.output_usd",
	CostUnavailableReason = "omp.gen_ai.cost.unavailable_reason",
	ToolStatus = "omp.gen_ai.tool.status",
	ToolCallIntent = "omp.gen_ai.tool.call.intent",
	HandoffFromAgentName = "omp.gen_ai.handoff.from_agent.name",
	HandoffFromAgentId = "omp.gen_ai.handoff.from_agent.id",
	HandoffToAgentName = "omp.gen_ai.handoff.to_agent.name",
	HandoffToAgentId = "omp.gen_ai.handoff.to_agent.id",
	OneshotKind = "omp.gen_ai.oneshot.kind",
}

export const enum OmpGenAIAggregateAttr {
	ChatsCount = "omp.gen_ai.agent.chats.count",
	ChatsTotalLatencyMs = "omp.gen_ai.agent.chats.total_latency_ms",
	ChatsStopReasonPrefix = "omp.gen_ai.agent.chats.stop_reason.",
	ToolsCount = "omp.gen_ai.agent.tools.count",
	ToolsOkCount = "omp.gen_ai.agent.tools.ok.count",
	ToolsErrorCount = "omp.gen_ai.agent.tools.error.count",
	ToolsSkippedCount = "omp.gen_ai.agent.tools.skipped.count",
	ToolsBlockedCount = "omp.gen_ai.agent.tools.blocked.count",
	ToolsTimeoutCount = "omp.gen_ai.agent.tools.timeout.count",
	ToolsAbortedCount = "omp.gen_ai.agent.tools.aborted.count",
	ToolsTotalLatencyMs = "omp.gen_ai.agent.tools.total_latency_ms",
	ToolsInvoked = "omp.gen_ai.agent.tools.invoked",
	ToolsAvailable = "omp.gen_ai.agent.tools.available",
	ToolsUnused = "omp.gen_ai.agent.tools.unused",
	UsageInputTokensTotal = "omp.gen_ai.agent.usage.input_tokens.total",
	UsageOutputTokensTotal = "omp.gen_ai.agent.usage.output_tokens.total",
	UsageCacheReadInputTokensTotal = "omp.gen_ai.agent.usage.cache_read.input_tokens.total",
	UsageCacheCreationInputTokensTotal = "omp.gen_ai.agent.usage.cache_creation.input_tokens.total",
	UsageReasoningOutputTokensTotal = "omp.gen_ai.agent.usage.reasoning.output_tokens.total",
	UsageTotalTokensTotal = "omp.gen_ai.agent.usage.total_tokens.total",
	CostEstimatedUsdTotal = "omp.gen_ai.agent.cost.estimated_usd.total",
	ErrorsCount = "omp.gen_ai.agent.errors.count",
}

export const EXECUTE_TOOL_STATUS_ATTR = OmpGenAIAttr.ToolStatus;

export type TelemetrySpanKind = "invoke_agent" | "chat" | "execute_tool" | "handoff" | "judgment";
export type TelemetryContentCapture = boolean | "none" | "summary" | "full";
export type ResolvedTelemetryContentCapture = "none" | "summary" | "full";

export interface ChatUsageSnapshot {
	readonly inputTokens: number;
	readonly outputTokens: number;
	readonly totalTokens: number;
	readonly cachedInputTokens: number | undefined;
	readonly cacheWriteTokens: number | undefined;
	readonly reasoningOutputTokens: number | undefined;
}

export interface CostEstimatorContext {
	readonly provider: string;
	readonly providerId: string | undefined;
	readonly model: string;
	readonly modelId: string | undefined;
	readonly serviceTier: ServiceTier | undefined;
	readonly usage: ChatUsageSnapshot;
	readonly usageCost: Usage["cost"];
}

export type CostEstimate =
	| { readonly usd: number; readonly inputUsd?: number; readonly outputUsd?: number }
	| { readonly unavailable: string };

export interface CostDelta {
	readonly conversationId: string | undefined;
	readonly agent: AgentIdentity | undefined;
	readonly stepNumber: number | undefined;
	readonly provider: string;
	readonly model: string;
	readonly serviceTier: ServiceTier | undefined;
	readonly usage: ChatUsageSnapshot;
	readonly costUsd: number | undefined;
	readonly inputUsd: number | undefined;
	readonly outputUsd: number | undefined;
	readonly costUnavailableReason: string | undefined;
}

export interface ChatUsageEvent {
	readonly span: Span;
	readonly operation: string;
	readonly agent: AgentIdentity | undefined;
	readonly conversationId: string | undefined;
	readonly stepNumber: number | undefined;
	readonly model: string;
	readonly provider: string | undefined;
	readonly serviceTier: ServiceTier | undefined;
	readonly usage: ChatUsageSnapshot;
	readonly cost: CostEstimate | undefined;
	readonly attributes: Attributes | undefined;
	readonly headers: Readonly<Record<string, string>> | undefined;
}

export interface TelemetryContentSerializer {
	readonly requestMessages?: (request: ChatRequestSnapshot) => string | undefined;
	readonly responseText?: (message: AssistantMessage) => string | undefined;
	readonly responseToolCalls?: (message: AssistantMessage) => string | undefined;
	readonly toolCallArguments?: (args: unknown) => string | undefined;
	readonly toolCallResult?: (result: unknown) => string | undefined;
}

export interface AgentIdentity {
	readonly id?: string;
	readonly name?: string;
	readonly description?: string;
}

export interface AgentTelemetryWarning {
	readonly code:
		| "resolve_attributes_failed"
		| "content_serializer_failed"
		| "on_cost_delta_failed"
		| "on_chat_usage_failed"
		| "cost_estimator_failed"
		| "on_run_end_failed"
		| "on_span_start_failed"
		| "on_span_end_failed"
		| "normalize_agent_name_failed"
		| "normalize_provider_failed"
		| "on_telemetry_warning_failed";
	readonly message: string;
	readonly error?: unknown;
}

export interface TelemetryAttributeContext {
	readonly kind: TelemetrySpanKind;
	readonly model: Model | undefined;
	readonly agent: AgentIdentity | undefined;
	readonly conversationId: string | undefined;
	readonly stepNumber?: number;
	readonly toolCallId?: string;
	readonly toolName?: string;
}

export interface TelemetryHookContext extends TelemetryAttributeContext {
	readonly span: Span;
}

export interface AgentTelemetryConfig {
	readonly tracer?: Tracer;
	readonly tracerName?: string;
	/** Opt-in content capture (`"summary"`, `"full"`, or `true`); omitted/false avoids payload capture. */
	readonly captureMessageContent?: TelemetryContentCapture;
	readonly attributes?: Attributes;
	readonly resolveAttributes?: (ctx: TelemetryAttributeContext) => Attributes | undefined;
	readonly agent?: AgentIdentity;
	readonly conversationId?: string;
	readonly costEstimator?: (input: CostEstimatorContext) => CostEstimate | undefined;
	readonly onCostDelta?: (delta: CostDelta) => void;
	readonly onChatUsage?: (event: ChatUsageEvent) => void | Promise<void>;
	readonly normalizeProvider?: (provider: string | undefined) => string | undefined;
	readonly normalizeAgentName?: (name: string | undefined) => string | undefined;
	readonly contentSerializer?: TelemetryContentSerializer;
	readonly onSpanStart?: (ctx: TelemetryHookContext) => void;
	readonly onSpanEnd?: (ctx: TelemetryHookContext) => void;
	/** Non-fatal: exceptions are caught, warned, and swallowed so telemetry can never fail a run. */
	readonly onRunEnd?: (summary: AgentRunSummary, coverage: AgentRunCoverage) => void;
	readonly onTelemetryWarning?: (warning: AgentTelemetryWarning) => void;
}

export interface AgentTelemetry {
	readonly config: AgentTelemetryConfig;
	readonly tracer: Tracer;
	readonly captureMessageContent: boolean;
	readonly contentCapture: ResolvedTelemetryContentCapture;
	readonly conversationId: string | undefined;
	readonly agent: AgentIdentity | undefined;
	readonly collector: AgentRunCollector;
}

export interface ChatRequestSnapshot {
	readonly maxTokens?: number;
	readonly temperature?: number;
	readonly topP?: number;
	readonly topK?: number;
	readonly frequencyPenalty?: number;
	readonly presencePenalty?: number;
	readonly stopSequences?: readonly string[];
	readonly seed?: number;
	readonly serviceTier?: ServiceTier;
	readonly reasoningEffort?: string;
	readonly toolChoice?: ToolChoice;
	readonly tools?: readonly { readonly name: string }[];
	readonly systemPrompt?: string | readonly string[];
	readonly messages?: readonly Message[];
}

export interface InstrumentedChatSpanOptions {
	readonly telemetry: AgentTelemetry | undefined;
	readonly parent?: Span;
	readonly stepNumber?: number;
	readonly oneshotKind?: string;
	readonly attributes?: Attributes;
	readonly completeImpl?: <TApi extends Api>(
		model: Model<TApi>,
		ctx: Context,
		options: SimpleStreamOptions,
	) => Promise<AssistantMessage>;
	readonly retry?: OneshotRetryOptions;
}

const PROVIDER_OTEL_NAMES: Readonly<Record<string, string>> = {
	"amazon-bedrock": "aws.bedrock",
	google: "gcp.gemini",
	"google-vertex": "gcp.vertex_ai",
	mistral: "mistral_ai",
	"openai-codex": "openai",
	xai: "x_ai",
};

const STATUS_ERROR_TYPE: Record<Exclude<ToolStatus, "ok">, string> = {
	error: "tool_error",
	skipped: "tool_skipped",
	blocked: "tool_blocked",
	timeout: "tool_timeout",
	aborted: "tool_aborted",
};

const STOP_REASON_MAP: Partial<Record<StopReason, string>> = {
	stop: "stop",
	length: "length",
	toolUse: "tool_calls",
	error: "error",
	aborted: "error",
};

let contentCaptureEnvCache: ResolvedTelemetryContentCapture | undefined;

function readContentCaptureEnv(): ResolvedTelemetryContentCapture {
	if (contentCaptureEnvCache !== undefined) return contentCaptureEnvCache;
	const raw = $otelEnv(CONTENT_CAPTURE_ENV)?.trim().toLowerCase();
	contentCaptureEnvCache =
		raw === "summary"
			? "summary"
			: raw === "true" || raw === "1" || raw === "yes" || raw === "full"
				? "full"
				: "none";
	return contentCaptureEnvCache;
}

export function resolveTelemetry(
	config: AgentTelemetryConfig | undefined,
	sessionId: string | undefined,
): AgentTelemetry | undefined {
	if (!config) return undefined;
	const raw = config.captureMessageContent ?? readContentCaptureEnv();
	const contentCapture: ResolvedTelemetryContentCapture =
		raw === true || raw === "full" ? "full" : raw === "summary" ? "summary" : "none";
	return {
		config,
		tracer: config.tracer ?? NOOP_TRACER,
		captureMessageContent: contentCapture === "full",
		contentCapture,
		conversationId: config.conversationId ?? sessionId,
		agent: config.agent,
		collector: new AgentRunCollector(),
	};
}

export function recordTelemetryWarning(telemetry: AgentTelemetry | undefined, warning: AgentTelemetryWarning): void {
	const hook = telemetry?.config.onTelemetryWarning;
	if (!hook) {
		if (warning.error === undefined) console.warn(`[pi-agent] ${warning.message}`);
		else console.warn(`[pi-agent] ${warning.message}`, warning.error);
		return;
	}
	try {
		hook(warning);
	} catch (err) {
		console.warn("[pi-agent] onTelemetryWarning threw; swallowing:", err);
	}
}

/** Run a non-fatal telemetry callback, reporting throws via `onTelemetryWarning`. */
function tryHook<T>(
	telemetry: AgentTelemetry | undefined,
	code: AgentTelemetryWarning["code"],
	message: string,
	fn: () => T,
	fallback: T,
): T {
	try {
		return fn();
	} catch (error) {
		recordTelemetryWarning(telemetry, { code, message, error });
		return fallback;
	}
}

function normalizeProvider(telemetry: AgentTelemetry | undefined, provider: string | undefined): string | undefined {
	const otel = provider ? (PROVIDER_OTEL_NAMES[provider] ?? provider) : provider;
	const fn = telemetry?.config.normalizeProvider;
	return fn
		? tryHook(
				telemetry,
				"normalize_provider_failed",
				"normalizeProvider threw; using OTEL label",
				() => fn(provider) ?? otel,
				otel,
			)
		: otel;
}

function normalizeAgent(
	telemetry: AgentTelemetry | undefined,
	agent: AgentIdentity | undefined = telemetry?.agent,
): AgentIdentity | undefined {
	const fn = telemetry?.config.normalizeAgentName;
	if (!agent || !fn || !agent.name) return agent;
	return tryHook(
		telemetry,
		"normalize_agent_name_failed",
		"normalizeAgentName threw; using original name",
		() => {
			const name = fn(agent.name);
			return name === agent.name ? agent : { ...agent, name };
		},
		agent,
	);
}

function attrContext(
	telemetry: AgentTelemetry,
	kind: TelemetrySpanKind,
	opts: {
		model?: Model;
		agent?: AgentIdentity;
		stepNumber?: number;
		toolCallId?: string;
		toolName?: string;
	} = {},
): TelemetryAttributeContext {
	return {
		kind,
		model: opts.model,
		agent: opts.agent ?? normalizeAgent(telemetry),
		conversationId: telemetry.conversationId,
		stepNumber: opts.stepNumber,
		toolCallId: opts.toolCallId,
		toolName: opts.toolName,
	};
}

/** Start a span with standard GenAI envelope attributes; returns `undefined` when telemetry is disabled. */
function startSpan(
	telemetry: AgentTelemetry | undefined,
	kind: TelemetrySpanKind,
	name: string,
	opts: {
		spanKind: SpanKind;
		model?: Model;
		parent?: Span;
		attributes?: Attributes;
		stepNumber?: number;
		toolCallId?: string;
		toolName?: string;
	},
): Span | undefined {
	if (!telemetry) return undefined;
	const ctx = attrContext(telemetry, kind, opts);
	const attrs: Attributes = { [GenAIAttr.OperationName]: kind };
	if (opts.model) {
		attrs[GenAIAttr.RequestModel] = opts.model.id;
		const provider = normalizeProvider(telemetry, opts.model.provider);
		if (provider) attrs[GenAIAttr.ProviderName] = provider;
	}
	if (telemetry.conversationId) attrs[GenAIAttr.ConversationId] = telemetry.conversationId;
	if (ctx.agent?.id) attrs[GenAIAttr.AgentId] = ctx.agent.id;
	if (ctx.agent?.name) attrs[GenAIAttr.AgentName] = ctx.agent.name;
	if (ctx.agent?.description) attrs[GenAIAttr.AgentDescription] = ctx.agent.description;
	if (telemetry.config.attributes) Object.assign(attrs, telemetry.config.attributes);
	const resolve = telemetry.config.resolveAttributes;
	if (resolve) {
		const dyn = tryHook(
			telemetry,
			"resolve_attributes_failed",
			"resolveAttributes threw",
			() => resolve(ctx),
			undefined,
		);
		if (dyn) Object.assign(attrs, dyn);
	}
	if (opts.attributes) Object.assign(attrs, opts.attributes);
	const span = telemetry.tracer.startSpan(name, { kind: opts.spanKind, attributes: attrs });
	const onStart = telemetry.config.onSpanStart;
	if (onStart)
		tryHook(telemetry, "on_span_start_failed", "onSpanStart threw", () => onStart({ ...ctx, span }), undefined);
	return span;
}

function endHook(
	telemetry: AgentTelemetry | undefined,
	span: Span,
	kind: TelemetrySpanKind,
	extra?: { agent?: AgentIdentity; stepNumber?: number; toolCallId?: string; toolName?: string },
): void {
	const onEnd = telemetry?.config.onSpanEnd;
	if (!telemetry || !onEnd) return;
	tryHook(
		telemetry,
		"on_span_end_failed",
		"onSpanEnd threw",
		() => onEnd({ ...attrContext(telemetry, kind, extra), span }),
		undefined,
	);
}

export function startInvokeAgentSpan(telemetry: AgentTelemetry | undefined, model: Model): Span | undefined {
	if (!telemetry) return undefined;
	const name = normalizeAgent(telemetry)?.name;
	return startSpan(telemetry, "invoke_agent", name ? `invoke_agent ${name}` : "invoke_agent", {
		spanKind: SPAN_KIND_INTERNAL,
		model,
	});
}

export function startChatSpan(
	telemetry: AgentTelemetry | undefined,
	model: Model,
	options: { readonly parent?: Span; readonly stepNumber: number; readonly request: ChatRequestSnapshot },
): Span | undefined {
	if (!telemetry) return undefined;
	const { request, stepNumber } = options;
	const attrs: Attributes = {
		[OmpGenAIAttr.AgentStepNumber]: stepNumber,
		[GenAIAttr.OutputType]: "text",
		[GenAIAttr.RequestStream]: true,
	};
	if (request.maxTokens != null) attrs[GenAIAttr.RequestMaxTokens] = request.maxTokens;
	if (request.temperature != null) attrs[GenAIAttr.RequestTemperature] = request.temperature;
	if (request.topP != null) attrs[GenAIAttr.RequestTopP] = request.topP;
	if (request.topK != null) attrs[GenAIAttr.RequestTopK] = request.topK;
	if (request.frequencyPenalty != null) attrs[GenAIAttr.RequestFrequencyPenalty] = request.frequencyPenalty;
	if (request.presencePenalty != null) attrs[GenAIAttr.RequestPresencePenalty] = request.presencePenalty;
	if (request.seed != null) attrs[GenAIAttr.RequestSeed] = request.seed;
	if (request.stopSequences?.length) attrs[GenAIAttr.RequestStopSequences] = [...request.stopSequences];
	if (request.serviceTier && shouldSendServiceTier(request.serviceTier, model)) {
		attrs["openai.request.service_tier"] = request.serviceTier;
	}
	if (request.reasoningEffort) attrs[OmpGenAIAttr.RequestReasoningEffort] = request.reasoningEffort;
	const tc = request.toolChoice;
	if (typeof tc === "string") attrs[OmpGenAIAttr.RequestToolChoice] = tc;
	else if (tc && typeof tc === "object") {
		const label = "name" in tc && typeof tc.name === "string" ? tc.name : "type" in tc ? tc.type : undefined;
		if (label) attrs[OmpGenAIAttr.RequestToolChoice] = label;
	}
	if (request.tools?.length) attrs[OmpGenAIAttr.RequestAvailableTools] = request.tools.map(t => t.name);

	const span = startSpan(telemetry, "chat", `chat ${model.id}`, {
		spanKind: SPAN_KIND_CLIENT,
		model,
		stepNumber,
		attributes: attrs,
	});
	if (!span) return undefined;
	telemetry.collector.beginChat(span, { stepNumber, model, provider: normalizeProvider(telemetry, model.provider) });
	telemetry.collector.noteAvailableTools(request.tools);
	if (telemetry.contentCapture !== "none") {
		const ser = telemetry.config.contentSerializer?.requestMessages;
		const reqText = ser
			? tryHook(
					telemetry,
					"content_serializer_failed",
					"requestMessages serializer threw",
					() => ser(request),
					undefined,
				)
			: serializeRequestSummary(request);
		if (reqText) span.setAttribute(OmpGenAIAttr.RequestMessages, reqText);
		if (telemetry.contentCapture === "full") {
			const sys = systemParts(request.systemPrompt);
			if (sys.length > 0)
				span.setAttribute(
					GenAIAttr.SystemInstructions,
					JSON.stringify(sys.map(content => ({ type: "text", content }))),
				);
			if (request.messages?.length) {
				span.setAttribute(GenAIAttr.InputMessages, JSON.stringify(request.messages.map(toOtelMessage)));
			}
		}
	}
	return span;
}

function systemParts(sp: string | readonly string[] | undefined): readonly string[] {
	return !sp ? [] : typeof sp === "string" ? [sp] : sp;
}

function serializeRequestSummary(request: ChatRequestSnapshot): string | undefined {
	const sys = systemParts(request.systemPrompt);
	const msgs = request.messages ?? [];
	const total = sys.length + msgs.length;
	if (total === 0) return undefined;
	const out: Array<{ role: string; content: unknown }> = [];
	for (const text of sys) {
		if (out.length === MAX_MESSAGES) break;
		out.push({ role: "system", content: summarizeValue(text) });
	}
	for (const msg of msgs) {
		if (out.length === MAX_MESSAGES) break;
		out.push({ role: msg.role, content: summarizeValue(msg.content) });
	}
	if (total > MAX_MESSAGES)
		out.push({ role: "system", content: { kind: "truncated", omittedMessages: total - MAX_MESSAGES } });
	return JSON.stringify(out);
}

function toOtelParts(content: Message["content"]): Array<Record<string, unknown>> {
	if (typeof content === "string") return [{ type: "text", content }];
	const parts: Array<Record<string, unknown>> = [];
	for (const p of content) {
		if (p.type === "text") parts.push({ type: "text", content: p.text });
		else if (p.type === "image")
			parts.push({ type: "blob", modality: "image", mime_type: p.mimeType, content: p.data });
		else if (p.type === "thinking") parts.push({ type: "reasoning", content: p.thinking });
		else if (p.type === "redactedThinking") parts.push({ type: "reasoning", content: p.data });
		else if (p.type === "toolCall") parts.push({ type: "tool_call", id: p.id, name: p.name, arguments: p.arguments });
	}
	return parts;
}

function toOtelMessage(msg: Message): Record<string, unknown> {
	if (msg.role !== "toolResult") return { role: msg.role, parts: toOtelParts(msg.content) };
	return {
		role: "tool",
		name: msg.toolName,
		parts: [
			{
				type: "tool_call_response",
				id: msg.toolCallId,
				response: { content: toOtelParts(msg.content), details: msg.details, is_error: msg.isError },
			},
		],
	};
}

function summarizeText(text: string): string {
	return text.length <= MAX_TEXT_CHARS
		? text
		: `${text.slice(0, MAX_TEXT_CHARS)} [${text.length - MAX_TEXT_CHARS} chars omitted]`;
}

function summarizeValue(value: unknown, depth = 0, seen?: Set<object>): unknown {
	if (typeof value === "string") return summarizeText(value);
	if (typeof value === "number" || typeof value === "boolean" || value == null) return value;
	if (typeof value === "bigint") return value.toString();
	if (typeof value === "function") return "[Function]";
	if (value instanceof Error) return { name: value.name, message: summarizeText(value.message) };
	if (Array.isArray(value)) {
		if (depth >= MAX_DEPTH) return { kind: "array", length: value.length };
		const ancestors = seen ?? new Set<object>();
		if (ancestors.has(value)) return "[Circular]";
		ancestors.add(value);
		const items = value.slice(0, MAX_ARRAY_ITEMS).map(item => summarizeValue(item, depth + 1, ancestors));
		if (value.length > MAX_ARRAY_ITEMS)
			items.push({ kind: "truncated", omittedItems: value.length - MAX_ARRAY_ITEMS });
		ancestors.delete(value);
		return items;
	}
	if (typeof value !== "object") return String(value);
	const proto = Object.getPrototypeOf(value);
	if (proto !== Object.prototype && proto !== null) return String(value);
	const ancestors = seen ?? new Set<object>();
	if (ancestors.has(value)) return "[Circular]";
	const entries = Object.entries(value);
	if (depth >= MAX_DEPTH) {
		const keys = entries.slice(0, MAX_KEYS).map(([k]) => k);
		return entries.length > MAX_KEYS
			? { kind: "object", keys, telemetrySummary: { omittedKeys: entries.length - MAX_KEYS } }
			: { kind: "object", keys };
	}
	ancestors.add(value);
	const summary: Record<string, unknown> = {};
	for (const [k, v] of entries.slice(0, MAX_KEYS)) summary[k] = summarizeValue(v, depth + 1, ancestors);
	if (entries.length > MAX_KEYS) summary.telemetrySummary = { omittedKeys: entries.length - MAX_KEYS };
	ancestors.delete(value);
	return summary;
}

function serializeToolData(
	telemetry: AgentTelemetry,
	kind: "toolCallArguments" | "toolCallResult",
	value: unknown,
): string | undefined {
	const ser = telemetry.config.contentSerializer?.[kind];
	if (ser)
		return tryHook(telemetry, "content_serializer_failed", `${kind} serializer threw`, () => ser(value), undefined);
	if (telemetry.contentCapture === "full") {
		try {
			return JSON.stringify(value);
		} catch {
			return String(value);
		}
	}
	return JSON.stringify(summarizeValue(value));
}

function buildUsageSnapshot(usage: Usage): ChatUsageSnapshot {
	const inputTokens = (usage.input ?? 0) + (usage.cacheRead ?? 0) + (usage.cacheWrite ?? 0);
	const outputTokens = usage.output ?? 0;
	return {
		inputTokens,
		outputTokens,
		totalTokens: usage.totalTokens ?? inputTokens + outputTokens,
		cachedInputTokens: usage.cacheRead,
		cacheWriteTokens: usage.cacheWrite,
		reasoningOutputTokens: usage.reasoningTokens,
	};
}

function applyUsage(span: Span, usage: Usage | undefined): void {
	if (!usage) return;
	const snap = buildUsageSnapshot(usage);
	span.setAttribute(GenAIAttr.UsageInputTokens, snap.inputTokens);
	span.setAttribute(GenAIAttr.UsageOutputTokens, snap.outputTokens);
	span.setAttribute(OmpGenAIAttr.UsageTotalTokens, snap.totalTokens);
	if (usage.cacheRead != null) span.setAttribute(GenAIAttr.UsageCacheReadInputTokens, usage.cacheRead);
	if (usage.cacheWrite != null) span.setAttribute(GenAIAttr.UsageCacheCreationInputTokens, usage.cacheWrite);
	if (usage.reasoningTokens != null) span.setAttribute(GenAIAttr.UsageReasoningOutputTokens, usage.reasoningTokens);
	if (usage.server) {
		const sums = (usage.server.webSearch ?? 0) + (usage.server.webFetch ?? 0);
		if (sums > 0) span.setAttribute(OmpGenAIAttr.UsageServerSideTools, sums);
	}
}

interface AppliedCost {
	readonly costUsd: number | undefined;
	readonly inputUsd: number | undefined;
	readonly outputUsd: number | undefined;
	readonly costUnavailableReason: string | undefined;
}
const EMPTY_COST: AppliedCost = Object.freeze({
	costUsd: undefined,
	inputUsd: undefined,
	outputUsd: undefined,
	costUnavailableReason: undefined,
});

function stampError(span: Span, errorType: string, message: string): void {
	span.setAttribute(GenAIAttr.ErrorType, errorType);
	span.setStatus({ code: SPAN_STATUS_ERROR, message });
}

async function emitChatUsage(
	telemetry: AgentTelemetry,
	span: Span,
	message: AssistantMessage,
	options: {
		readonly stepNumber: number;
		readonly serviceTier?: ServiceTier;
		readonly responseHeaders?: Readonly<Record<string, string>>;
	},
	provider: string | undefined,
	cost: AppliedCost,
): Promise<void> {
	const onChatUsage = telemetry.config.onChatUsage;
	if (!onChatUsage || !message.usage) return;
	const resolve = telemetry.config.resolveAttributes;
	const event: ChatUsageEvent = {
		span,
		operation: "chat",
		agent: normalizeAgent(telemetry),
		conversationId: telemetry.conversationId,
		stepNumber: options.stepNumber,
		model: message.model,
		provider,
		serviceTier: options.serviceTier,
		usage: buildUsageSnapshot(message.usage),
		cost:
			cost.costUsd != null
				? { usd: cost.costUsd, inputUsd: cost.inputUsd, outputUsd: cost.outputUsd }
				: cost.costUnavailableReason != null
					? { unavailable: cost.costUnavailableReason }
					: undefined,
		attributes: resolve
			? tryHook(
					telemetry,
					"resolve_attributes_failed",
					"resolveAttributes threw",
					() => resolve(attrContext(telemetry, "chat", { stepNumber: options.stepNumber })),
					undefined,
				)
			: undefined,
		headers: options.responseHeaders,
	};
	try {
		await onChatUsage(event);
	} catch (error) {
		recordTelemetryWarning(telemetry, { code: "on_chat_usage_failed", message: "onChatUsage threw", error });
	}
}

export async function finishChatSpan(
	telemetry: AgentTelemetry | undefined,
	span: Span | undefined,
	message: AssistantMessage,
	options: {
		readonly stepNumber: number;
		readonly modelId?: string;
		readonly serviceTier?: ServiceTier;
		readonly responseHeaders?: Readonly<Record<string, string>>;
		readonly baseUrl?: string;
	},
): Promise<void> {
	if (!span) return;
	const promoted = options.modelId !== undefined && message.model !== options.modelId;
	span.setAttribute(GenAIAttr.ResponseModel, promoted ? message.model : (message.upstreamModel ?? message.model));
	if (message.responseId) span.setAttribute(GenAIAttr.ResponseId, message.responseId);
	if (message.upstreamProvider) span.setAttribute(OmpGenAIAttr.ResponseUpstreamProvider, message.upstreamProvider);
	if (message.ttft != null) span.setAttribute(GenAIAttr.ResponseTimeToFirstChunk, message.ttft / 1000);
	const finishReason = STOP_REASON_MAP[message.stopReason];
	if (finishReason) span.setAttribute(GenAIAttr.ResponseFinishReasons, [finishReason]);
	applyUsage(span, message.usage);

	let cost: AppliedCost = EMPTY_COST;
	const provider = telemetry ? normalizeProvider(telemetry, message.provider) : undefined;
	const estimator = telemetry?.config.costEstimator;
	if (telemetry && estimator && message.usage && provider) {
		const usageSnap = buildUsageSnapshot(message.usage);
		const est = tryHook(
			telemetry,
			"cost_estimator_failed",
			"costEstimator threw",
			() =>
				estimator({
					provider,
					providerId: message.provider,
					model: message.model,
					modelId: options.modelId,
					serviceTier: options.serviceTier,
					usage: usageSnap,
					usageCost: message.usage.cost,
				}),
			undefined,
		);
		if (est) {
			if ("unavailable" in est) {
				span.setAttribute(OmpGenAIAttr.CostUnavailableReason, est.unavailable);
				cost = {
					costUsd: undefined,
					inputUsd: undefined,
					outputUsd: undefined,
					costUnavailableReason: est.unavailable,
				};
			} else {
				span.setAttribute(OmpGenAIAttr.CostEstimatedUsd, est.usd);
				if (est.inputUsd != null) span.setAttribute(OmpGenAIAttr.CostInputUsd, est.inputUsd);
				if (est.outputUsd != null) span.setAttribute(OmpGenAIAttr.CostOutputUsd, est.outputUsd);
				cost = {
					costUsd: est.usd,
					inputUsd: est.inputUsd,
					outputUsd: est.outputUsd,
					costUnavailableReason: undefined,
				};
			}
			const onCostDelta = telemetry.config.onCostDelta;
			if (onCostDelta) {
				tryHook(
					telemetry,
					"on_cost_delta_failed",
					"onCostDelta threw",
					() =>
						onCostDelta({
							agent: normalizeAgent(telemetry),
							conversationId: telemetry.conversationId,
							costUsd: cost.costUsd,
							costUnavailableReason: cost.costUnavailableReason,
							inputUsd: cost.inputUsd,
							model: message.model,
							outputUsd: cost.outputUsd,
							provider,
							serviceTier: options.serviceTier,
							stepNumber: options.stepNumber,
							usage: usageSnap,
						}),
					undefined,
				);
			}
		}
	}

	if (telemetry) {
		await emitChatUsage(telemetry, span, message, options, provider, cost).catch(error => {
			recordTelemetryWarning(telemetry, { code: "on_chat_usage_failed", message: "onChatUsage rejected", error });
		});
	}

	if (telemetry && telemetry.contentCapture !== "none") {
		const s = telemetry.config.contentSerializer;
		const textOut = s?.responseText
			? tryHook(
					telemetry,
					"content_serializer_failed",
					"responseText serializer threw",
					() => s.responseText!(message),
					undefined,
				)
			: (() => {
					const texts = message.content.flatMap(p => (p.type === "text" ? [summarizeText(p.text)] : []));
					if (texts.length === 0) return undefined;
					const limited = texts.slice(0, MAX_ARRAY_ITEMS);
					if (texts.length > MAX_ARRAY_ITEMS)
						limited.push(`[${texts.length - MAX_ARRAY_ITEMS} additional text entries omitted]`);
					return JSON.stringify(limited);
				})();
		if (textOut) span.setAttribute(OmpGenAIAttr.ResponseText, textOut);
		const tcOut = s?.responseToolCalls
			? tryHook(
					telemetry,
					"content_serializer_failed",
					"responseToolCalls serializer threw",
					() => s.responseToolCalls!(message),
					undefined,
				)
			: (() => {
					const calls = message.content.flatMap(p =>
						p.type === "toolCall"
							? [{ input: summarizeValue(p.arguments), toolCallId: p.id, toolName: p.name }]
							: [],
					);
					if (calls.length === 0) return undefined;
					const limited = calls.slice(0, MAX_ARRAY_ITEMS);
					if (calls.length > MAX_ARRAY_ITEMS)
						limited.push({
							toolCallId: "[truncated]",
							toolName: "[truncated]",
							input: { kind: "truncated", omittedToolCalls: calls.length - MAX_ARRAY_ITEMS },
						});
					return JSON.stringify(limited);
				})();
		if (tcOut) span.setAttribute(OmpGenAIAttr.ResponseToolCalls, tcOut);
		if (telemetry.contentCapture === "full") {
			span.setAttribute(
				GenAIAttr.OutputMessages,
				JSON.stringify([
					{
						role: "assistant",
						parts: toOtelParts(message.content),
						finish_reason: finishReason ?? message.stopReason ?? "stop",
					},
				]),
			);
		}
	}

	endHook(telemetry, span, "chat", { stepNumber: options.stepNumber });
	if (message.stopReason === "error" || message.stopReason === "aborted") {
		stampError(span, message.stopReason, message.errorMessage ?? message.stopReason);
	}
	telemetry?.collector.endChat(span, message, cost);
	span.end();
}

export function failChatSpan(
	telemetry: AgentTelemetry | undefined,
	span: Span | undefined,
	options: {
		readonly errorObject: unknown;
		readonly errorType?: string;
		readonly responseHeaders?: Readonly<Record<string, string>>;
		readonly baseUrl?: string;
	},
): void {
	if (!span) return;
	const err = options.errorObject;
	const errorType = options.errorType ?? (err instanceof Error ? err.name || "Error" : "Error");
	if (err instanceof Error) span.recordException(err);
	stampError(span, errorType, err instanceof Error ? err.message : String(err));
	telemetry?.collector.failChat(span, { errorType });
	span.end();
}

export async function instrumentedCompleteSimple<TApi extends Api>(
	model: Model<TApi>,
	ctx: Context,
	{ onAttempt, ...options }: SimpleStreamOptions & { onAttempt?: (message: AssistantMessage) => void },
	span: InstrumentedChatSpanOptions,
): Promise<AssistantMessage> {
	const { telemetry, parent, oneshotKind } = span;
	const stepNumber = span.stepNumber ?? -1;
	const chatSpan = telemetry
		? startChatSpan(telemetry, model, {
				parent,
				stepNumber,
				request: {
					maxTokens: options.maxTokens,
					temperature: options.temperature,
					topP: options.topP,
					topK: options.topK,
					presencePenalty: options.presencePenalty,
					serviceTier: options.serviceTier,
					reasoningEffort: typeof options.reasoning === "string" ? options.reasoning : undefined,
					toolChoice: options.toolChoice,
					tools: ctx.tools,
					systemPrompt: ctx.systemPrompt,
					messages: ctx.messages,
				},
			})
		: undefined;
	if (chatSpan) {
		if (oneshotKind) chatSpan.setAttribute(OmpGenAIAttr.OneshotKind, oneshotKind);
		if (span.attributes) chatSpan.setAttributes(span.attributes);
	}
	let capturedHeaders: Readonly<Record<string, string>> | undefined;
	const userOnResponse = options.onResponse;
	const captureOnResponse: NonNullable<SimpleStreamOptions["onResponse"]> = (response, modelInfo) => {
		capturedHeaders = response.headers;
		return userOnResponse?.(response, modelInfo);
	};
	const complete = span.completeImpl ?? completeSimple;
	const runOnce = async () => {
		// Clear so a prior attempt's `retry-after` cannot leak to a headerless failure.
		capturedHeaders = undefined;
		const message = await complete(model, ctx, { ...options, onResponse: captureOnResponse });
		onAttempt?.(message);
		return message;
	};
	try {
		const message = span.retry
			? await retryTransientCompletion(runOnce, {
					...span.retry,
					provider: model.provider,
					baseUrl: model.baseUrl,
					// Framework-owned so callers cannot detach the abort signal or header source.
					signal: options.signal,
					getResponseHeaders: () => capturedHeaders,
				})
			: await runOnce();
		if (chatSpan) {
			await finishChatSpan(telemetry, chatSpan, message, {
				stepNumber,
				modelId: model.id,
				serviceTier: options.serviceTier,
				responseHeaders: capturedHeaders,
				baseUrl: model.baseUrl,
			});
		}
		return message;
	} catch (err) {
		if (chatSpan)
			failChatSpan(telemetry, chatSpan, {
				errorObject: err,
				responseHeaders: capturedHeaders,
				baseUrl: model.baseUrl,
			});
		throw err;
	}
}

export function startExecuteToolSpan(
	telemetry: AgentTelemetry | undefined,
	options: {
		readonly tool: AgentTool | undefined;
		readonly toolName: string;
		readonly toolCallId: string;
		readonly args: unknown;
		readonly parent?: Span;
	},
): Span | undefined {
	if (!telemetry) return undefined;
	const attrs: Attributes = {
		[GenAIAttr.ToolName]: options.toolName,
		[GenAIAttr.ToolCallId]: options.toolCallId,
		[GenAIAttr.ToolType]: "function",
	};
	if (options.tool?.description) attrs[GenAIAttr.ToolDescription] = options.tool.description;
	const span = startSpan(telemetry, "execute_tool", `execute_tool ${options.toolName}`, {
		spanKind: SPAN_KIND_INTERNAL,
		toolCallId: options.toolCallId,
		toolName: options.toolName,
		attributes: attrs,
	});
	if (!span) return undefined;
	telemetry.collector.beginTool(span, { toolCallId: options.toolCallId, toolName: options.toolName });
	if (telemetry.contentCapture !== "none") {
		const args = serializeToolData(telemetry, "toolCallArguments", options.args);
		if (args) span.setAttribute(GenAIAttr.ToolCallArguments, args);
	}
	return span;
}

export function finishExecuteToolSpan(
	telemetry: AgentTelemetry | undefined,
	span: Span | undefined,
	options: {
		readonly result?: unknown;
		readonly isError: boolean;
		readonly status?: ToolStatus;
		readonly errorMessage?: string;
		readonly errorObject?: unknown;
		readonly sanitizeText?: (text: string) => string;
		readonly toolCallId: string;
		readonly toolName: string;
	},
): void {
	if (!span) return;
	if (telemetry && telemetry.contentCapture !== "none" && options.result !== undefined) {
		const serialized = serializeToolData(telemetry, "toolCallResult", options.result);
		if (serialized) span.setAttribute(GenAIAttr.ToolCallResult, serialized);
	}
	endHook(telemetry, span, "execute_tool", { toolCallId: options.toolCallId, toolName: options.toolName });
	const status: ToolStatus = options.status ?? (options.isError ? "error" : "ok");
	const error = options.errorObject instanceof Error ? options.errorObject : undefined;
	const san = options.sanitizeText;
	const errorName = error && (san ? san(error.name) : error.name);
	const errorMessage = error && (san ? san(error.message) : error.message);
	let errorType: string | undefined;
	if (status !== "ok") {
		errorType = status === "error" && error ? errorName || "Error" : STATUS_ERROR_TYPE[status];
		span.setAttribute(GenAIAttr.ErrorType, errorType);
		span.setAttribute(EXECUTE_TOOL_STATUS_ATTR, status);
		span.setStatus({ code: SPAN_STATUS_ERROR, message: errorMessage ?? options.errorMessage ?? errorType });
	} else {
		span.setAttribute(EXECUTE_TOOL_STATUS_ATTR, status);
	}
	if (error) {
		span.recordException(
			san
				? { name: errorName ?? "Error", message: errorMessage ?? "", stack: error.stack && san(error.stack) }
				: error,
		);
	}
	telemetry?.collector.endTool(span, { status, errorType });
	span.end();
}

/** Record a tool that bypassed spans (interrupted or tail-swept) so coverage still counts it. */
export function recordSkippedTool(
	telemetry: AgentTelemetry | undefined,
	options: {
		readonly toolCallId: string;
		readonly toolName: string;
		readonly status: Extract<ToolStatus, "skipped" | "aborted" | "error">;
	},
): void {
	telemetry?.collector.recordOrphanTool(options);
}

export function finishInvokeAgentSpan(
	telemetry: AgentTelemetry | undefined,
	span: Span | undefined,
	options: { readonly stepCount: number; readonly errorObject?: unknown },
): { readonly summary: AgentRunSummary; readonly coverage: AgentRunCoverage } | undefined {
	if (!span) return undefined;
	span.setAttribute(OmpGenAIAttr.AgentStepCount, options.stepCount);
	const snapshot = telemetry ? telemetry.collector.snapshot({ stepCount: options.stepCount }) : undefined;
	if (snapshot) {
		const { summary: s, coverage: c } = snapshot;
		span.setAttribute(OmpGenAIAggregateAttr.ChatsCount, s.chats.total);
		span.setAttribute(OmpGenAIAggregateAttr.ChatsTotalLatencyMs, s.chats.totalLatencyMs);
		for (const [reason, count] of Object.entries(s.chats.byStopReason)) {
			span.setAttribute(`${OmpGenAIAggregateAttr.ChatsStopReasonPrefix}${reason}.count`, count);
		}
		span.setAttribute(OmpGenAIAggregateAttr.ToolsCount, s.tools.total);
		span.setAttribute(OmpGenAIAggregateAttr.ToolsOkCount, s.tools.ok);
		span.setAttribute(OmpGenAIAggregateAttr.ToolsErrorCount, s.tools.error);
		span.setAttribute(OmpGenAIAggregateAttr.ToolsSkippedCount, s.tools.skipped);
		span.setAttribute(OmpGenAIAggregateAttr.ToolsBlockedCount, s.tools.blocked);
		span.setAttribute(OmpGenAIAggregateAttr.ToolsTimeoutCount, s.tools.timeout);
		span.setAttribute(OmpGenAIAggregateAttr.ToolsAbortedCount, s.tools.aborted);
		span.setAttribute(OmpGenAIAggregateAttr.ToolsTotalLatencyMs, s.tools.totalLatencyMs);
		if (c.toolsInvoked.length) span.setAttribute(OmpGenAIAggregateAttr.ToolsInvoked, [...c.toolsInvoked]);
		if (c.toolsAvailable.length) span.setAttribute(OmpGenAIAggregateAttr.ToolsAvailable, [...c.toolsAvailable]);
		if (c.toolsUnused.length) span.setAttribute(OmpGenAIAggregateAttr.ToolsUnused, [...c.toolsUnused]);
		span.setAttribute(OmpGenAIAggregateAttr.UsageInputTokensTotal, s.usage.inputTokens);
		span.setAttribute(OmpGenAIAggregateAttr.UsageOutputTokensTotal, s.usage.outputTokens);
		span.setAttribute(OmpGenAIAggregateAttr.UsageCacheReadInputTokensTotal, s.usage.cachedInputTokens);
		span.setAttribute(OmpGenAIAggregateAttr.UsageCacheCreationInputTokensTotal, s.usage.cacheWriteTokens);
		span.setAttribute(OmpGenAIAggregateAttr.UsageReasoningOutputTokensTotal, s.usage.reasoningOutputTokens);
		span.setAttribute(OmpGenAIAggregateAttr.UsageTotalTokensTotal, s.usage.totalTokens);
		if (s.cost.estimatedUsd > 0) span.setAttribute(OmpGenAIAggregateAttr.CostEstimatedUsdTotal, s.cost.estimatedUsd);
		span.setAttribute(OmpGenAIAggregateAttr.ErrorsCount, s.errors.total);
	}
	endHook(telemetry, span, "invoke_agent");
	if (telemetry && snapshot && telemetry.collector.markRunEnded()) {
		fireOnRunEnd(telemetry, snapshot.summary, snapshot.coverage);
	}
	if (options.errorObject instanceof Error) {
		span.recordException(options.errorObject);
		stampError(span, options.errorObject.name || "Error", options.errorObject.message);
	}
	span.end();
	return snapshot;
}

export function fireOnRunEnd(telemetry: AgentTelemetry, summary: AgentRunSummary, coverage: AgentRunCoverage): void {
	const hook = telemetry.config.onRunEnd;
	if (hook)
		tryHook(
			telemetry,
			"on_run_end_failed",
			"onRunEnd threw; swallowing telemetry callback failure",
			() => hook(summary, coverage),
			undefined,
		);
}

export function runInActiveSpan<T>(_span: Span | undefined, fn: () => Promise<T>): Promise<T> {
	return fn();
}

export function recordHandoff(
	telemetry: AgentTelemetry | undefined,
	options: {
		readonly fromAgent: AgentIdentity | undefined;
		readonly toAgent: AgentIdentity;
		readonly parent?: Span;
		readonly attributes?: Attributes;
	},
): void {
	if (!telemetry) return;
	const attrs: Attributes = {};
	const fromAgent = options.fromAgent ? normalizeAgent(telemetry, options.fromAgent) : undefined;
	const toAgent = normalizeAgent(telemetry, options.toAgent)!;
	if (fromAgent?.name) attrs[OmpGenAIAttr.HandoffFromAgentName] = fromAgent.name;
	if (fromAgent?.id) attrs[OmpGenAIAttr.HandoffFromAgentId] = fromAgent.id;
	if (toAgent.name) attrs[OmpGenAIAttr.HandoffToAgentName] = toAgent.name;
	if (toAgent.id) attrs[OmpGenAIAttr.HandoffToAgentId] = toAgent.id;
	const name = toAgent.name
		? fromAgent?.name
			? `handoff ${fromAgent.name} → ${toAgent.name}`
			: `handoff to ${toAgent.name}`
		: "handoff";
	const span = startSpan(telemetry, "handoff", name, {
		spanKind: SPAN_KIND_INTERNAL,
		parent: options.parent,
		// Spread caller attributes last so caller overrides win over default handoff attrs.
		attributes: { ...attrs, ...options.attributes },
	});
	if (!span) return;
	endHook(telemetry, span, "handoff", { agent: toAgent });
	span.end();
}
