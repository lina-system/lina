/**
 * Stateful Agent wrapper over agent-loop with steering, follow-up, and Cursor
 * exec-channel result buffering.
 */
import { isPromise } from "node:util/types";
import {
	type ApiKey,
	type AssistantMessage,
	type AssistantMessageEvent,
	type Context,
	type CursorExecHandlers,
	type CursorToolResultHandler,
	type Effort,
	type ImageContent,
	type Message,
	type Model,
	type ProviderSessionState,
	type ServiceTier,
	type SimpleStreamOptions,
	streamSimple,
	type TextContent,
	type ThinkingBudgets,
	type Tool,
	type ToolChoice,
	type ToolResultMessage,
} from "@lina-agent-runtime/ai";
import type { Dialect } from "@lina-agent-runtime/ai/dialect";
import * as AIError from "@lina-agent-runtime/ai/error";
import { openAIResponsesReplaysNativeHistory } from "@lina-agent-runtime/ai/providers/openai-responses-state";
import type { HarmonyAuditEvent } from "@lina-agent-runtime/ai/utils/harmony-leak";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { Laps, logger } from "@lina-agent-runtime/utils";
import {
	AgentLoopError,
	abortReasonText,
	agentLoop,
	agentLoopContinue,
	createSyntheticToolResultMessage,
	lastContextMessage,
	type NormalizeToolsOptions,
	normalizeMessagesForProvider,
	normalizeTools,
	resolveOwnedDialectFromEnv,
	steeringQueueState,
	unpairedToolCallTail,
} from "./agent-loop";
import type { AppendOnlyContextManager } from "./append-only-context";
import { InheritedToolDescriptions } from "./inherited-tool-descriptions";
import { agentPauseGate } from "./pause";
import { filterProviderReplayMessages } from "./replay-policy";
import { SentToolDefinitions } from "./sent-tool-definitions";
import { Tokenizer } from "./tokenizer";
import {
	createAdditionalContextMessage,
	joinAdditionalContext,
	TOOL_RESULT_ADDITIONAL_CONTEXT,
	type ToolResultWithAdditionalContext,
	transformToolResultMessage,
} from "./tool-context";
import type {
	AgentBeforeModelCall,
	AgentContext,
	AgentEvent,
	AgentLoopConfig,
	AgentMessage,
	AgentState,
	AgentTool,
	AgentToolCallingOptions,
	AgentToolContext,
	AgentTurnEndContext,
	AsideBoundary,
	AsideMessage,
	PrepareQueuedMessages,
	QueuedMessageGate,
	QueuedMessageQueue,
	SpeculativeToolExecutionConfig,
	StreamFn,
	ToolCallContext,
	ToolChoiceDirective,
} from "./types";
import { isSoftToolRequirement } from "./types";

function defaultConvertToLlm(messages: AgentMessage[]): Message[] {
	return filterProviderReplayMessages(
		messages.filter(
			(m): m is Message =>
				m.role === "assistant" || m.role === "user" || m.role === "developer" || m.role === "toolResult",
		),
	);
}

function refreshToolChoice(choice: ToolChoice | undefined, tools: AgentContext["tools"] = []): ToolChoice | undefined {
	if (!choice || typeof choice === "string") return choice;
	if (choice.type === "computer") return tools.some(t => t.native?.type === "computer") ? choice : undefined;
	const name = choice.type === "tool" ? choice.name : "function" in choice ? choice.function.name : choice.name;
	return tools.some(t => t.name === name) ? choice : undefined;
}

export class AgentBusyError extends Error {
	constructor(
		message = "Agent is already processing. Use steer() or followUp() to queue messages, or wait for completion.",
	) {
		super(message);
		this.name = "AgentBusyError";
	}
}

export interface AgentOptions extends AgentToolCallingOptions {
	initialState?: Partial<AgentState>;
	convertToLlm?: AgentLoopConfig["convertToLlm"];
	transformContext?: (messages: AgentMessage[], signal?: AbortSignal) => Promise<AgentMessage[]>;
	transformProviderContext?: (context: Context, model: Model, signal?: AbortSignal) => Context | Promise<Context>;
	steeringMode?: "all" | "one-at-a-time";
	followUpMode?: "all" | "one-at-a-time";
	interruptMode?: "immediate" | "wait";
	kimiApiFormat?: "openai" | "anthropic";
	preferWebsockets?: boolean;
	streamFn?: StreamFn;
	deadline?: number;
	sessionId?: string;
	promptCacheKey?: string;
	providerSessionState?: Map<string, ProviderSessionState>;
	sentToolDefinitions?: SentToolDefinitions;
	getApiKey?: (model: Model) => Promise<ApiKey | undefined> | ApiKey | undefined;
	onPayload?: SimpleStreamOptions["onPayload"];
	onResponse?: SimpleStreamOptions["onResponse"];
	onSseEvent?: SimpleStreamOptions["onSseEvent"];
	onAssistantMessageEvent?: (message: AssistantMessage, event: AssistantMessageEvent) => void;
	onHarmonyLeak?: (event: HarmonyAuditEvent) => void | Promise<void>;
	thinkingBudgets?: ThinkingBudgets;
	temperature?: number;
	topP?: number;
	topK?: number;
	minP?: number;
	presencePenalty?: number;
	repetitionPenalty?: number;
	serviceTier?: ServiceTier;
	serviceTierResolver?: (model: Model) => ServiceTier | undefined;
	hideThinkingSummary?: boolean;
	maxRetryDelayMs?: number;
	getToolContext?: (toolCall?: ToolCallContext) => AgentToolContext | undefined;
	dialectResolver?: (model: Model) => Dialect | undefined;
	abortOnFabricatedToolResult?: boolean;
	getToolChoice?: () => ToolChoiceDirective | undefined;
	onToolChoiceUnavailable?: () => void;
	cursorExecHandlers?: CursorExecHandlers | (() => Promise<CursorExecHandlers>);
	getCursorTools?: () => AgentTool[];
	cursorOnToolResult?: CursorToolResultHandler;
	cwd?: string;
	cwdResolver?: () => string | undefined;
	beforeToolCall?: AgentLoopConfig["beforeToolCall"];
	afterToolCall?: AgentLoopConfig["afterToolCall"];
	transformAssistantMessage?: AgentLoopConfig["transformAssistantMessage"];
	transformAssistantMessagePreservesToolCalls?: boolean;
	redactToolCalls?: AgentLoopConfig["redactToolCalls"];
	telemetry?: AgentLoopConfig["telemetry"];
	appendOnlyContext?: AppendOnlyContextManager;
}

export interface AgentPromptOptions {
	toolChoice?: ToolChoice;
}

interface CursorToolResultEntry {
	toolResult: ToolResultMessage;
	pending?: Promise<void>;
	additionalContext?: string;
}

interface LiveSteeredEntry {
	message: AgentMessage;
	controller: AbortController | undefined;
	additional?: readonly AgentMessage[];
}

type TurnEndHandler = (
	messages: AgentMessage[],
	signal?: AbortSignal,
	context?: AgentTurnEndContext,
) => Promise<void> | void;

interface QueueDelivery {
	queue: QueuedMessageQueue;
	controller: AbortController | undefined;
	messages: AgentMessage[];
	next: number;
	additional: readonly AgentMessage[];
}

export class Agent {
	#state: AgentState;
	#tokenizer: Tokenizer;
	#listeners = new Set<(e: AgentEvent) => void>();
	#queueListeners = new Set<() => void>();
	#pauseListeners = new Set<(paused: boolean) => void>();
	#abortController?: AbortController;
	#detachController?: AbortController;
	#runningPrompt?: Promise<void>;
	#resolveRunningPrompt?: () => void;
	#isPaused = false;

	#convertToLlm: AgentLoopConfig["convertToLlm"];
	#transformContext?: AgentOptions["transformContext"];
	#transformProviderContext?: AgentOptions["transformProviderContext"];
	#sentToolDefinitions: SentToolDefinitions;
	#standbyTools: AgentTool[] = [];
	#queues: Record<QueuedMessageQueue, AgentMessage[]> = { steering: [], followUp: [] };
	#claims: Partial<Record<QueuedMessageQueue, { messages: AgentMessage[]; controller: AbortController }>> = {};
	#liveSteered: LiveSteeredEntry[] = [];
	// Dequeued originals remain recoverable until transcript events land; `additional`
	// records committed context prep alongside them.
	#deliveries = new Set<QueueDelivery>();
	// Messages taken back ahead of an abort, keyed to the run that must not record them.
	#withdrawn = new WeakMap<AgentMessage, AbortController>();
	#steeringWaiters = new Set<() => void>();
	#queuedMessageGrouping?: (previous: AgentMessage, next: AgentMessage) => boolean;

	#steeringMode: "all" | "one-at-a-time";
	#followUpMode: "all" | "one-at-a-time";
	#interruptMode: "immediate" | "wait";
	#steerSkipsWaitingCalls = false;
	#metadata?: Record<string, unknown>;
	#metadataResolver?: (provider: string) => Record<string, unknown> | undefined;
	#modelResolver?: (model: Model) => Model;
	#cursorExecHandlers?: CursorExecHandlers;
	#loadCursorExecHandlers?: () => Promise<CursorExecHandlers>;
	#getCursorTools?: () => AgentTool[];
	#cursorOnToolResult?: CursorToolResultHandler;
	#getToolContext?: (toolCall?: ToolCallContext) => AgentToolContext | undefined;
	#cwd?: string;
	#cwdResolver?: () => string | undefined;
	#kimiApiFormat?: "openai" | "anthropic";
	#preferWebsockets?: boolean;
	#deadline?: number;
	#transformToolCallArguments?: AgentToolCallingOptions["transformToolCallArguments"];
	#prepareToolExecutionArguments?: AgentToolCallingOptions["prepareToolExecutionArguments"];
	#transformToolResult?: AgentToolCallingOptions["transformToolResult"];
	#sanitizeToolText?: AgentToolCallingOptions["sanitizeToolText"];
	#speculativeToolExecution?: SpeculativeToolExecutionConfig;
	#resolveFallbackTool?: AgentLoopConfig["resolveFallbackTool"];
	#suggestFallbackToolNames?: () => Iterable<string>;
	#inheritedToolDescriptions?: InheritedToolDescriptions;
	#dialect?: Dialect;
	#dialectResolver?: (model: Model) => Dialect | undefined;
	#getToolChoice?: () => ToolChoiceDirective | undefined;
	#onToolChoiceUnavailable?: () => void;
	#softState: NonNullable<AgentLoopConfig["softToolRequirementState"]> = { escalations: 0 };
	#deferredToolChoice?: ToolChoice;
	#onPayload?: SimpleStreamOptions["onPayload"];
	#onResponse?: SimpleStreamOptions["onResponse"];
	#onSseEvent?: SimpleStreamOptions["onSseEvent"];
	#onAssistantMessageEvent?: AgentOptions["onAssistantMessageEvent"];
	#onHarmonyLeak?: AgentOptions["onHarmonyLeak"];
	readonly #redactToolCalls: AgentLoopConfig["redactToolCalls"];
	#onBeforeYield?: () => Promise<void> | void;
	#onTurnEnd?: TurnEndHandler;
	#onModelCallSystemPrompt?: (systemPrompt: string[]) => void;
	#beforeModelCall?: AgentBeforeModelCall;
	#extraBeforeModelCalls = new Set<AgentBeforeModelCall>();
	#asideProvider?: (boundary: AsideBoundary) => AsideMessage[] | Promise<AsideMessage[]>;
	#telemetry?: AgentLoopConfig["telemetry"];
	#appendOnlyContext?: AppendOnlyContextManager;
	#beforeDequeueHooks = new Set<(signal?: AbortSignal) => Promise<void> | void>();
	#beforeModelCallHooks = new Set<(signal: AbortSignal | undefined, context: AgentContext) => Promise<void> | void>();
	#cursorBuffer: CursorToolResultEntry[] = [];
	#cursorDrain: CursorToolResultEntry[] | undefined;

	#sessionId?: string;
	#promptCacheKey?: string;
	#providerSessionState?: Map<string, ProviderSessionState>;
	#thinkingBudgets?: ThinkingBudgets;
	#temperature?: number;
	#topP?: number;
	#topK?: number;
	#minP?: number;
	#presencePenalty?: number;
	#repetitionPenalty?: number;
	#serviceTier?: ServiceTier;
	#serviceTierResolver?: (model: Model) => ServiceTier | undefined;
	#hideThinkingSummary?: boolean;
	#pruneToolDescriptions: boolean;
	#intentTracing: boolean;
	readonly #intentDescription?: string;
	#abortOnFabricatedToolResult?: boolean;
	#maxRetryDelayMs?: number;
	logContext: Readonly<Record<string, unknown>> | undefined;
	streamFn: StreamFn;
	getApiKey?: (model: Model) => Promise<ApiKey | undefined> | ApiKey | undefined;
	prepareQueuedMessages?: PrepareQueuedMessages;
	queuedMessageGate?: QueuedMessageGate;
	beforeToolCall?: AgentLoopConfig["beforeToolCall"];
	afterToolCall?: AgentLoopConfig["afterToolCall"];
	transformAssistantMessage?: AgentLoopConfig["transformAssistantMessage"];
	transformAssistantMessagePreservesToolCalls?: boolean;
	hasIrcInterrupts?: AgentLoopConfig["hasIrcInterrupts"];
	hasBackgroundCompletions?: AgentLoopConfig["hasBackgroundCompletions"];
	hasQueuedAsides?: AgentLoopConfig["hasQueuedAsides"];

	constructor(opts: AgentOptions = {}) {
		const initialModel = opts.initialState?.model ?? getBundledModel("google", "gemini-2.5-flash-lite-preview-06-17");
		this.#state = {
			systemPrompt: [],
			model: initialModel,
			thinkingLevel: undefined,
			disableReasoning: false,
			tools: [],
			messages: [],
			isStreaming: false,
			streamMessage: null,
			pendingToolCalls: new Set<string>(),
			error: undefined,
			...opts.initialState,
		};
		if (opts.initialState?.messages) this.#state.messages = opts.initialState.messages.slice();
		if (opts.initialState?.pendingToolCalls)
			this.#state.pendingToolCalls = new Set(opts.initialState.pendingToolCalls);
		this.#tokenizer = new Tokenizer(this.#state.model, {
			nativeHistoryReplay: openAIResponsesReplaysNativeHistory(this.#state.model, opts.providerSessionState),
		});
		this.#convertToLlm = opts.convertToLlm || defaultConvertToLlm;
		this.#transformContext = opts.transformContext;
		this.#transformProviderContext = opts.transformProviderContext;
		this.#sentToolDefinitions = opts.sentToolDefinitions ?? new SentToolDefinitions();
		this.#steeringMode = opts.steeringMode || "one-at-a-time";
		this.#followUpMode = opts.followUpMode || "one-at-a-time";
		this.#interruptMode = opts.interruptMode || "immediate";
		this.streamFn = opts.streamFn || streamSimple;
		this.#sessionId = opts.sessionId;
		this.#deadline = opts.deadline;
		this.#promptCacheKey = opts.promptCacheKey;
		this.#providerSessionState = opts.providerSessionState;
		this.#thinkingBudgets = opts.thinkingBudgets;
		this.#temperature = opts.temperature;
		this.#topP = opts.topP;
		this.#topK = opts.topK;
		this.#minP = opts.minP;
		this.#presencePenalty = opts.presencePenalty;
		this.#repetitionPenalty = opts.repetitionPenalty;
		this.#serviceTier = opts.serviceTier;
		this.#serviceTierResolver = opts.serviceTierResolver;
		this.#hideThinkingSummary = opts.hideThinkingSummary;
		this.#maxRetryDelayMs = opts.maxRetryDelayMs;
		this.getApiKey = opts.getApiKey;
		this.#onPayload = opts.onPayload;
		this.#onResponse = opts.onResponse;
		this.#onSseEvent = opts.onSseEvent;
		this.#getToolContext = opts.getToolContext;
		if (typeof opts.cursorExecHandlers === "function") {
			const load = opts.cursorExecHandlers;
			this.#loadCursorExecHandlers = async () => (this.#cursorExecHandlers ??= await load());
		} else {
			this.#cursorExecHandlers = opts.cursorExecHandlers;
		}
		this.#getCursorTools = opts.getCursorTools;
		this.#cursorOnToolResult = opts.cursorOnToolResult;
		this.#cwd = opts.cwd;
		this.#cwdResolver = opts.cwdResolver;
		this.#kimiApiFormat = opts.kimiApiFormat;
		this.#preferWebsockets = opts.preferWebsockets;
		this.#transformToolCallArguments = opts.transformToolCallArguments;
		this.#prepareToolExecutionArguments = opts.prepareToolExecutionArguments;
		this.#transformToolResult = opts.transformToolResult;
		this.#sanitizeToolText = opts.sanitizeToolText;
		this.#speculativeToolExecution = opts.speculativeToolExecution;
		this.#resolveFallbackTool = opts.resolveFallbackTool;
		this.#suggestFallbackToolNames = opts.suggestFallbackToolNames;
		this.#intentTracing = opts.intentTracing === true;
		this.#intentDescription = opts.intentDescription;
		this.#pruneToolDescriptions = opts.pruneToolDescriptions === true;
		this.#dialect = opts.dialect;
		this.#dialectResolver = opts.dialectResolver;
		this.#abortOnFabricatedToolResult = opts.abortOnFabricatedToolResult;
		this.#getToolChoice = opts.getToolChoice;
		this.#onToolChoiceUnavailable = opts.onToolChoiceUnavailable;
		this.#onAssistantMessageEvent = opts.onAssistantMessageEvent;
		this.#onHarmonyLeak = opts.onHarmonyLeak;
		this.#redactToolCalls = opts.redactToolCalls;
		this.beforeToolCall = opts.beforeToolCall;
		this.afterToolCall = opts.afterToolCall;
		this.transformAssistantMessage = opts.transformAssistantMessage;
		this.transformAssistantMessagePreservesToolCalls = opts.transformAssistantMessagePreservesToolCalls;
		this.#telemetry = opts.telemetry;
		this.#appendOnlyContext = opts.appendOnlyContext;
	}

	get state(): AgentState {
		return this.#state;
	}

	get sessionId(): string | undefined {
		return this.#sessionId;
	}
	set sessionId(value: string | undefined) {
		this.#sessionId = value;
	}

	get promptCacheKey(): string | undefined {
		return this.#promptCacheKey;
	}
	set promptCacheKey(value: string | undefined) {
		this.#promptCacheKey = value;
	}

	get providerSessionState(): Map<string, ProviderSessionState> | undefined {
		return this.#providerSessionState;
	}
	set providerSessionState(value: Map<string, ProviderSessionState> | undefined) {
		this.#providerSessionState = value;
	}

	get thinkingBudgets(): ThinkingBudgets | undefined {
		return this.#thinkingBudgets;
	}
	set thinkingBudgets(value: ThinkingBudgets | undefined) {
		this.#thinkingBudgets = value;
	}

	get temperature(): number | undefined {
		return this.#temperature;
	}
	set temperature(value: number | undefined) {
		this.#temperature = value;
	}

	get topP(): number | undefined {
		return this.#topP;
	}
	set topP(value: number | undefined) {
		this.#topP = value;
	}

	get topK(): number | undefined {
		return this.#topK;
	}
	set topK(value: number | undefined) {
		this.#topK = value;
	}

	get minP(): number | undefined {
		return this.#minP;
	}
	set minP(value: number | undefined) {
		this.#minP = value;
	}

	get presencePenalty(): number | undefined {
		return this.#presencePenalty;
	}
	set presencePenalty(value: number | undefined) {
		this.#presencePenalty = value;
	}

	get repetitionPenalty(): number | undefined {
		return this.#repetitionPenalty;
	}
	set repetitionPenalty(value: number | undefined) {
		this.#repetitionPenalty = value;
	}

	get serviceTier(): ServiceTier | undefined {
		return this.#serviceTier;
	}
	set serviceTier(value: ServiceTier | undefined) {
		this.#serviceTier = value;
	}

	get serviceTierResolver(): ((model: Model) => ServiceTier | undefined) | undefined {
		return this.#serviceTierResolver;
	}
	set serviceTierResolver(value: ((model: Model) => ServiceTier | undefined) | undefined) {
		this.#serviceTierResolver = value;
	}

	get hideThinkingSummary(): boolean | undefined {
		return this.#hideThinkingSummary;
	}
	set hideThinkingSummary(value: boolean | undefined) {
		this.#hideThinkingSummary = value;
	}

	get pruneToolDescriptions(): boolean {
		return this.#pruneToolDescriptions;
	}
	set pruneToolDescriptions(value: boolean) {
		this.#pruneToolDescriptions = value;
	}

	get intentTracing(): boolean {
		return this.#intentTracing;
	}
	set intentTracing(value: boolean) {
		this.#intentTracing = value;
	}

	/** Read-only intent field schema description this agent was built with (`PI_INTENT_DESC` still overrides it). */
	get intentDescription(): string | undefined {
		return this.#intentDescription;
	}

	get abortOnFabricatedToolResult(): boolean | undefined {
		return this.#abortOnFabricatedToolResult;
	}
	set abortOnFabricatedToolResult(value: boolean | undefined) {
		this.#abortOnFabricatedToolResult = value;
	}

	get maxRetryDelayMs(): number | undefined {
		return this.#maxRetryDelayMs;
	}
	set maxRetryDelayMs(value: number | undefined) {
		this.#maxRetryDelayMs = value;
	}

	get isPaused(): boolean {
		return this.#isPaused && agentPauseGate.paused && !this.#abortController?.signal.aborted;
	}

	get isAborting(): boolean {
		return this.#abortController?.signal.aborted === true && this.#state.isStreaming;
	}

	get metadata(): Record<string, unknown> | undefined {
		return this.#metadata;
	}

	set metadata(value: Record<string, unknown> | undefined) {
		this.#metadata = value;
		this.#metadataResolver = undefined;
	}

	metadataForProvider(provider: string): Record<string, unknown> | undefined {
		return this.#metadataResolver ? this.#metadataResolver(provider) : this.#metadata;
	}

	setMetadataResolver(resolver: ((provider: string) => Record<string, unknown> | undefined) | undefined): void {
		this.#metadataResolver = resolver;
	}

	get telemetry(): AgentLoopConfig["telemetry"] | undefined {
		return this.#telemetry;
	}

	setTelemetry(telemetry: AgentLoopConfig["telemetry"] | undefined): void {
		this.#telemetry = telemetry;
	}

	get appendOnlyContext(): AppendOnlyContextManager | undefined {
		return this.#appendOnlyContext;
	}

	setAppendOnlyContext(manager?: AppendOnlyContextManager): void {
		this.#appendOnlyContext = manager;
	}

	get tokenizer(): Tokenizer {
		// The provider warms or closes a session inside a request, so replay state is checked here too.
		const model = this.#state.model;
		if (
			openAIResponsesReplaysNativeHistory(model, this.#providerSessionState) !== this.#tokenizer.nativeHistoryReplay
		) {
			this.#syncTokenizer(model);
		}
		return this.#tokenizer;
	}

	/** Swap only when counting semantics change so the warm per-message memo survives same-pricing model switches. */
	#syncTokenizer(model: Model | null | undefined): void {
		const options = { nativeHistoryReplay: openAIResponsesReplaysNativeHistory(model, this.#providerSessionState) };
		if (!this.#tokenizer.countsAlike(model, options)) this.#tokenizer = new Tokenizer(model, options);
	}

	#ownedDialect(model: Model): Dialect | undefined {
		return (
			(this.#dialectResolver ? this.#dialectResolver(model) : this.#dialect) ??
			resolveOwnedDialectFromEnv(Bun.env.PI_DIALECT)
		);
	}

	#toolOptions(): NormalizeToolsOptions {
		return {
			injectIntent: this.#intentTracing,
			intentDescription: this.#intentDescription,
			pruneDescriptions: this.#pruneToolDescriptions,
			inheritedDescriptions: this.#inheritedToolDescriptions,
		};
	}

	#toolsForModel(model: Model): AgentTool[] {
		if (model.api !== "cursor-agent" || !this.#getCursorTools) return this.#state.tools;
		const cursorTools = this.#getCursorTools();
		if (cursorTools.length === 0) return this.#state.tools;
		const names = new Set(this.#state.tools.map(t => t.name));
		let merged: AgentTool[] | undefined;
		for (const t of cursorTools) {
			if (names.has(t.name)) continue;
			(merged ??= this.#state.tools.slice()).push(t);
			names.add(t.name);
		}
		return merged ?? this.#state.tools;
	}

	prunesToolDescriptions(model: Model | undefined): boolean {
		// Owned dialects render full definitions in-band, so they never prune.
		return this.#pruneToolDescriptions && model !== undefined && !this.#ownedDialect(model);
	}

	copySentToolDefinitions(keep?: (name: string) => boolean): SentToolDefinitions {
		return this.#sentToolDefinitions.copy(keep);
	}

	normalizedTools(): Tool[] {
		const model = this.#state.model;
		if (!model || this.#ownedDialect(model)) return [];
		return normalizeTools(this.#toolsForModel(model), this.#toolOptions()) ?? [];
	}

	inheritToolDescriptions(owner: readonly Tool[]): void {
		this.#inheritedToolDescriptions = undefined;
		this.#inheritedToolDescriptions = new InheritedToolDescriptions(this.normalizedTools(), owner);
	}

	async buildSideRequestContext(
		llmMessages: Message[],
		systemPrompt: string[] = this.#state.systemPrompt,
		signal?: AbortSignal,
	): Promise<Context> {
		const model = this.#state.model;
		if (!model) throw new Error("No active model on agent");
		const owned = this.#ownedDialect(model);
		const toolOpts = this.#toolOptions();
		const tools = owned ? [] : (normalizeTools(this.#toolsForModel(model), toolOpts) ?? []);
		const standby = owned ? undefined : normalizeTools(this.#standbyTools, toolOpts);
		let ctx: Context = { systemPrompt, messages: normalizeMessagesForProvider(llmMessages, model), tools };
		ctx = this.#sentToolDefinitions.withInactiveTools(ctx, standby);
		if (this.#transformProviderContext) ctx = await this.#transformProviderContext(ctx, model, signal);
		return this.#sentToolDefinitions.withInactiveTools(ctx, ctx.inactiveTools);
	}

	#notify<A extends unknown[]>(listeners: Iterable<(...args: A) => unknown>, label: string, ...args: A): void {
		for (const listener of listeners) {
			try {
				const res = listener(...args);
				if (isPromise(res)) {
					res.catch(err =>
						logger.warn(`Agent ${label} rejected`, { error: err instanceof Error ? err.message : String(err) }),
					);
				}
			} catch (err) {
				logger.warn(`Agent ${label} threw`, { error: err instanceof Error ? err.message : String(err) });
			}
		}
	}

	#emitQueueChanged(): void {
		this.#notify(this.#queueListeners, "queue listener");
	}

	subscribe(fn: (e: AgentEvent) => void): () => void {
		this.#listeners.add(fn);
		return () => this.#listeners.delete(fn);
	}

	onQueueChange(listener: () => void): () => void {
		this.#queueListeners.add(listener);
		return () => this.#queueListeners.delete(listener);
	}

	onPauseChange(listener: (paused: boolean) => void): () => void {
		this.#pauseListeners.add(listener);
		return () => this.#pauseListeners.delete(listener);
	}

	addBeforeQueuedMessageDequeueHook(hook: (signal?: AbortSignal) => Promise<void> | void): () => void {
		const reg = (signal?: AbortSignal) => hook(signal);
		this.#beforeDequeueHooks.add(reg);
		return () => this.#beforeDequeueHooks.delete(reg);
	}

	addBeforeModelCallHook(
		hook: (signal: AbortSignal | undefined, context: AgentContext) => Promise<void> | void,
	): () => void {
		const reg = (signal: AbortSignal | undefined, context: AgentContext) => hook(signal, context);
		this.#beforeModelCallHooks.add(reg);
		return () => this.#beforeModelCallHooks.delete(reg);
	}

	setProviderResponseInterceptor(fn: SimpleStreamOptions["onResponse"] | undefined): void {
		this.#onResponse = fn;
	}
	setRawSseEventInterceptor(fn: SimpleStreamOptions["onSseEvent"] | undefined): void {
		this.#onSseEvent = fn;
	}
	setAssistantMessageEventInterceptor(fn: AgentOptions["onAssistantMessageEvent"] | undefined): void {
		this.#onAssistantMessageEvent = fn;
	}
	setOnBeforeYield(fn: (() => Promise<void> | void) | undefined): void {
		this.#onBeforeYield = fn;
	}
	setOnTurnEnd(fn: TurnEndHandler | undefined): void {
		this.#onTurnEnd = fn;
	}
	setOnModelCallSystemPrompt(fn: ((systemPrompt: string[]) => void) | undefined): void {
		this.#onModelCallSystemPrompt = fn;
	}
	setBeforeModelCall(fn: AgentBeforeModelCall | undefined): void {
		this.#beforeModelCall = fn;
	}
	addBeforeModelCall(fn: AgentBeforeModelCall): () => void {
		this.#extraBeforeModelCalls.add(fn);
		return () => this.#extraBeforeModelCalls.delete(fn);
	}
	setAsideMessageProvider(
		fn: ((boundary: AsideBoundary) => AsideMessage[] | Promise<AsideMessage[]>) | undefined,
	): void {
		this.#asideProvider = fn;
	}

	emitExternalEvent(event: AgentEvent): void {
		if (event.type === "message_start" || event.type === "message_update") this.#state.streamMessage = event.message;
		else if (event.type === "message_end") {
			this.#state.streamMessage = null;
			this.appendMessage(event.message);
		} else if (event.type === "tool_execution_start") this.#state.pendingToolCalls.add(event.toolCallId);
		else if (event.type === "tool_execution_end") this.#state.pendingToolCalls.delete(event.toolCallId);
		this.#notify(this.#listeners, "listener", event);
	}

	setSystemPrompt(v: string[] | string): void {
		this.#state.systemPrompt = typeof v === "string" ? [v] : v;
	}
	setModel(model: Model): void {
		const resolved = this.#modelResolver && model ? this.#modelResolver(model) : model;
		this.#state.model = resolved;
		this.#syncTokenizer(resolved);
	}
	setModelResolver(resolver: ((model: Model) => Model) | undefined): void {
		this.#modelResolver = resolver;
		if (resolver && this.#state.model) this.setModel(this.#state.model);
	}
	setThinkingLevel(l: Effort | undefined): void {
		this.#state.thinkingLevel = l;
	}
	setDisableReasoning(disabled: boolean): void {
		this.#state.disableReasoning = disabled;
	}
	setSteeringMode(mode: "all" | "one-at-a-time"): void {
		this.#steeringMode = mode;
	}
	getSteeringMode(): "all" | "one-at-a-time" {
		return this.#steeringMode;
	}
	setFollowUpMode(mode: "all" | "one-at-a-time"): void {
		this.#followUpMode = mode;
	}
	getFollowUpMode(): "all" | "one-at-a-time" {
		return this.#followUpMode;
	}
	setInterruptMode(mode: "immediate" | "wait"): void {
		this.#interruptMode = mode;
	}
	getInterruptMode(): "immediate" | "wait" {
		return this.#interruptMode;
	}
	setSteerSkipsWaitingCalls(skips: boolean): void {
		this.#steerSkipsWaitingCalls = skips;
	}
	setTools(t: AgentTool<any>[]): void {
		this.#state.tools = t;
	}
	setStandbyTools(tools: AgentTool[]): void {
		this.#standbyTools = tools;
	}
	replaceMessages(ms: AgentMessage[]): void {
		this.#state.messages = ms.slice();
	}
	clearMessages(): void {
		this.#state.messages.length = 0;
	}

	#modeOf(queue: QueuedMessageQueue): "all" | "one-at-a-time" {
		return queue === "steering" ? this.#steeringMode : this.#followUpMode;
	}

	#notifySteeringWaiters(): void {
		for (const resolve of [...this.#steeringWaiters]) resolve();
	}

	#cancelPreparation(queue: QueuedMessageQueue, restore = false): void {
		if (!restore) {
			for (const d of this.#deliveries) if (d.queue === queue) this.#deliveries.delete(d);
		}
		const claim = this.#claims[queue];
		if (!claim) return;
		delete this.#claims[queue];
		this.queuedMessageGate?.release(claim.messages);
		if (restore) {
			this.#queues[queue] = [...claim.messages, ...this.#queues[queue]];
			if (queue === "steering") this.#notifySteeringWaiters();
			this.#emitQueueChanged();
		}
		claim.controller.abort();
	}

	#restoreUndelivered(controller: AbortController): void {
		if (this.#deliveries.size === 0 && this.#liveSteered.length === 0) return;
		const restored: Record<QueuedMessageQueue, AgentMessage[]> = { steering: [], followUp: [] };
		this.#liveSteered = this.#liveSteered.filter(e => {
			if (e.controller !== controller) return true;
			if (e.message.role === "user") delete e.message.liveSteered;
			restored.steering.push(e.message);
			return false;
		});
		for (const d of this.#deliveries) {
			if (d.controller !== controller) continue;
			this.#deliveries.delete(d);
			for (let i = d.next; i < d.messages.length; i++) restored[d.queue].push(d.messages[i]);
		}
		if (!restored.steering.length && !restored.followUp.length) return;
		this.queuedMessageGate?.release([...restored.steering, ...restored.followUp]);
		if (restored.steering.length) {
			this.#queues.steering = [...restored.steering, ...this.#queues.steering];
			this.#notifySteeringWaiters();
		}
		if (restored.followUp.length) this.#queues.followUp = [...restored.followUp, ...this.#queues.followUp];
		this.#emitQueueChanged();
	}

	#adoptLiveSteering(taken: readonly AgentMessage[]): void {
		let adopted = false;
		for (const d of this.#deliveries) {
			const pending = d.messages.slice(d.next);
			const kept = pending.filter(m => !taken.includes(m));
			if (kept.length === pending.length) continue;
			adopted = true;
			let last: LiveSteeredEntry | undefined;
			for (const m of pending) {
				if (taken.includes(m)) {
					last = { message: m, controller: d.controller };
					this.#liveSteered.push(last);
				}
			}
			if (kept.length === 0) {
				if (last && d.additional.length > 0) last.additional = d.additional;
				this.#deliveries.delete(d);
			} else {
				d.messages = kept;
				d.next = 0;
			}
		}
		if (adopted) this.#emitQueueChanged();
	}

	#dequeueMessages(queue: QueuedMessageQueue): AgentMessage[] {
		const mode = this.#modeOf(queue);
		const sliceBatch = (list: readonly AgentMessage[]) => {
			if (mode === "all") return list.slice();
			let count = Math.min(1, list.length);
			while (count < list.length && this.#queuedMessageGrouping?.(list[count - 1], list[count])) count++;
			return list.slice(0, count);
		};
		let batch = sliceBatch(this.#queues[queue]);
		const gate = this.queuedMessageGate;
		if (gate && batch.length > 0) {
			let claimed: AgentMessage[] | undefined;
			let dropped = false;
			while (batch.length > 0) {
				const veto = gate.claim(queue, batch);
				if (veto.length === 0) break;
				const drop = new Set(veto);
				const kept = this.#queues[queue].filter(m => !drop.has(m));
				if (kept.length === this.#queues[queue].length) break;
				for (const m of batch) if (!drop.has(m)) (claimed ??= []).push(m);
				this.#queues[queue] = kept;
				dropped = true;
				batch = sliceBatch(kept);
			}
			if (claimed) {
				const finalSet = new Set(batch);
				const stale = claimed.filter(m => !finalSet.has(m));
				if (stale.length > 0) gate.release(stale);
			}
			if (dropped && batch.length === 0) this.#emitQueueChanged();
		}
		this.#queues[queue] = this.#queues[queue].slice(batch.length);
		return batch;
	}

	async #runBeforeDequeueHooks(signal: AbortSignal): Promise<void> {
		for (const hook of this.#beforeDequeueHooks) await hook(signal);
	}

	async #runBeforeModelCallHooks(signal: AbortSignal | undefined, context: AgentContext): Promise<void> {
		for (const hook of this.#beforeModelCallHooks) await hook(signal, context);
	}

	async #dequeueAfterHooks(queue: QueuedMessageQueue, signal: AbortSignal): Promise<AgentMessage[]> {
		if (signal.aborted || this.#queues[queue].length === 0) return [];
		const laps = new Laps();
		await this.#runBeforeDequeueHooks(signal);
		laps.lap("hooksMs");
		if (signal.aborted || this.#claims[queue]) return [];
		const messages = this.#dequeueMessages(queue);
		if (messages.length === 0) return messages;
		const prepare = this.prepareQueuedMessages;
		const runController = this.#abortController;
		if (!prepare) {
			this.#deliveries.add({ queue, controller: runController, messages, next: 0, additional: [] });
			this.#emitQueueChanged();
			laps.lap("prepareMs");
			logger.debug("Queued messages dequeued", { queue, count: messages.length, ...laps.record() });
			return messages;
		}
		const claim = { messages, controller: new AbortController() };
		this.#claims[queue] = claim;
		const prepSignal = AbortSignal.any([signal, claim.controller.signal]);
		this.#emitQueueChanged();
		try {
			const preparation = await prepare(messages, prepSignal, queue);
			signal.throwIfAborted();
			if (prepSignal.aborted || this.#claims[queue] !== claim) return [];
			const additional = preparation?.commit();
			if (prepSignal.aborted || this.#claims[queue] !== claim) return [];
			if (preparation && additional === undefined) {
				runController?.abort();
				throw new DOMException("Queued message preparation cancelled", "AbortError");
			}
			delete this.#claims[queue];
			this.#deliveries.add({ queue, controller: runController, messages, next: 0, additional: additional ?? [] });
			this.#emitQueueChanged();
			const out = additional?.length ? [...messages, ...additional] : messages;
			laps.lap("prepareMs");
			logger.debug("Queued messages dequeued", { queue, count: out.length, ...laps.record() });
			return out;
		} catch (error) {
			if (signal.aborted) throw error;
			if (prepSignal.aborted || this.#claims[queue] !== claim) return [];
			throw error;
		} finally {
			if (this.#claims[queue] === claim) this.#cancelPreparation(queue, true);
		}
	}

	replaceQueues(steering: AgentMessage[], followUp: AgentMessage[]): void {
		this.#queues.steering = steering.slice();
		this.#queues.followUp = followUp.slice();
		this.#cancelPreparation("steering");
		this.#cancelPreparation("followUp");
		this.#notifySteeringWaiters();
		this.#emitQueueChanged();
	}

	replaceQueue(queue: QueuedMessageQueue, messages: readonly AgentMessage[]): void {
		this.#queues[queue] = messages.slice();
		this.#cancelPreparation(queue);
		if (queue === "steering") this.#notifySteeringWaiters();
		this.#emitQueueChanged();
	}

	moveFollowUpsToSteering(followUp: readonly AgentMessage[], promoted: readonly AgentMessage[]): void {
		this.#queues.followUp = followUp.slice();
		this.#cancelPreparation("followUp");
		this.#queues.steering.push(...promoted);
		this.#notifySteeringWaiters();
		this.#emitQueueChanged();
	}

	steer(m: AgentMessage): void {
		this.#queues.steering.push(m);
		this.#notifySteeringWaiters();
		this.#emitQueueChanged();
	}

	followUp(m: AgentMessage): void {
		this.#queues.followUp.push(m);
		this.#emitQueueChanged();
	}

	prioritizeSteering(messages: readonly AgentMessage[]): void {
		const wanted = new Set(messages);
		const front = this.#queues.steering.filter(m => wanted.has(m));
		if (front.every((m, i) => this.#queues.steering[i] === m)) return;
		this.#queues.steering = [...front, ...this.#queues.steering.filter(m => !wanted.has(m))];
		this.#emitQueueChanged();
	}

	clearSteeringQueue(): void {
		this.#queues.steering = [];
		this.#cancelPreparation("steering");
		this.#notifySteeringWaiters();
		this.#emitQueueChanged();
	}

	clearFollowUpQueue(): void {
		this.#queues.followUp = [];
		this.#cancelPreparation("followUp");
		this.#emitQueueChanged();
	}

	clearDeferredToolDirectives(): void {
		this.#deferredToolChoice = undefined;
		this.#softState = { escalations: 0 };
	}

	clearAllQueues(): void {
		this.#queues.steering = [];
		this.#queues.followUp = [];
		this.#liveSteered = [];
		this.#cancelPreparation("steering");
		this.#cancelPreparation("followUp");
		this.#notifySteeringWaiters();
		this.clearDeferredToolDirectives();
		this.#emitQueueChanged();
	}

	hasQueuedMessages(): boolean {
		return (
			this.#queues.steering.length > 0 ||
			this.#queues.followUp.length > 0 ||
			this.#claims.steering !== undefined ||
			this.#claims.followUp !== undefined
		);
	}

	peekSteeringQueue(): readonly AgentMessage[] {
		const claim = this.#claims.steering;
		return claim ? [...claim.messages, ...this.#queues.steering] : this.#queues.steering;
	}

	peekFollowUpQueue(): readonly AgentMessage[] {
		const claim = this.#claims.followUp;
		return claim ? [...claim.messages, ...this.#queues.followUp] : this.#queues.followUp;
	}

	peekLiveSteeredMessages(): AgentMessage[] {
		return this.#liveSteered.map(e => e.message);
	}

	peekDeliveringMessages(queue?: QueuedMessageQueue): AgentMessage[] {
		const out: AgentMessage[] = [];
		for (const d of this.#deliveries) {
			if (queue !== undefined && d.queue !== queue) continue;
			for (let i = d.next; i < d.messages.length; i++) out.push(d.messages[i]);
		}
		return out;
	}

	peekUndeliveredQueuedMessages(): AgentMessage[] {
		return [...this.peekLiveSteeredMessages(), ...this.peekDeliveringMessages()];
	}

	#isUndelivered(message: AgentMessage): boolean {
		for (const e of this.#liveSteered) if (e.message === message || e.additional?.includes(message)) return true;
		for (const d of this.#deliveries) {
			if (d.additional.includes(message)) return true;
			for (let i = d.next; i < d.messages.length; i++) if (d.messages[i] === message) return true;
		}
		return false;
	}

	withdrawUndeliveredQueuedMessages(): { steering: AgentMessage[]; followUp: AgentMessage[] } {
		const out: Record<QueuedMessageQueue, AgentMessage[]> = { steering: [], followUp: [] };
		const suppress = (m: AgentMessage, c: AbortController | undefined) => {
			if (c) this.#withdrawn.set(m, c);
		};
		const hadAny = this.#liveSteered.length > 0 || this.#deliveries.size > 0;
		for (const { message, controller, additional } of this.#liveSteered) {
			out.steering.push(message);
			suppress(message, controller);
			for (const ctx of additional ?? []) suppress(ctx, controller);
		}
		this.#liveSteered = [];
		for (const d of this.#deliveries) {
			const pending = d.messages.slice(d.next);
			out[d.queue].push(...pending);
			for (const m of [...pending, ...d.additional]) suppress(m, d.controller);
		}
		this.#deliveries.clear();
		if (out.steering.length > 0 || out.followUp.length > 0)
			this.queuedMessageGate?.release([...out.steering, ...out.followUp]);
		if (hadAny) this.#emitQueueChanged();
		return out;
	}

	#popLast(queue: QueuedMessageQueue): AgentMessage | undefined {
		if (this.#queues[queue].length === 0) this.#cancelPreparation(queue, true);
		const popped = this.#queues[queue].pop();
		if (popped !== undefined) this.#emitQueueChanged();
		return popped;
	}

	popLastSteer(): AgentMessage | undefined {
		return this.#popLast("steering");
	}

	popLastFollowUp(): AgentMessage | undefined {
		return this.#popLast("followUp");
	}

	setQueuedMessageGrouping(predicate: ((previous: AgentMessage, next: AgentMessage) => boolean) | undefined): void {
		this.#queuedMessageGrouping = predicate;
	}

	appendMessage(m: AgentMessage): void {
		this.#state.messages.push(m);
		const liveIdx = this.#liveSteered.findIndex(e => e.message === m);
		if (liveIdx >= 0) {
			this.#liveSteered.splice(liveIdx, 1);
			this.#emitQueueChanged();
			return;
		}
		for (const d of this.#deliveries) {
			if (d.messages[d.next] !== m) continue;
			if (++d.next === d.messages.length) this.#deliveries.delete(d);
			this.#emitQueueChanged();
			break;
		}
	}

	popMessage(): AgentMessage | undefined {
		const removed = this.#state.messages.pop();
		if (removed && this.#state.streamMessage === removed) this.#state.streamMessage = null;
		return removed;
	}

	getPendingToolResults(): readonly ToolResultMessage[] {
		const results = this.#cursorDrain?.map(e => e.toolResult) ?? [];
		for (const e of this.#cursorBuffer) results.push(e.toolResult);
		return results;
	}

	abort(reason?: unknown, options?: { detachTools?: boolean }): void {
		if (options?.detachTools) this.#detachController?.abort();
		this.#abortController?.abort(reason);
	}

	waitForIdle(): Promise<void> {
		return this.#runningPrompt ?? Promise.resolve();
	}

	#waitForSteering(signal?: AbortSignal): Promise<void> {
		if (this.#queues.steering.length > 0 || signal?.aborted) return Promise.resolve();
		const { promise, resolve } = Promise.withResolvers<void>();
		const onAbort = () => resolve();
		this.#steeringWaiters.add(resolve);
		signal?.addEventListener("abort", onAbort, { once: true });
		return promise.finally(() => {
			this.#steeringWaiters.delete(resolve);
			signal?.removeEventListener("abort", onAbort);
		});
	}

	reset(): void {
		if (this.#claims.steering || this.#claims.followUp) {
			this.#abortController?.abort();
			this.#abortController = undefined;
			this.#resolveRunningPrompt?.();
			this.#runningPrompt = undefined;
			this.#resolveRunningPrompt = undefined;
		}
		this.#state.messages.length = 0;
		this.#state.isStreaming = false;
		this.#state.streamMessage = null;
		this.#state.pendingToolCalls.clear();
		this.#state.error = undefined;
		this.clearAllQueues();
	}

	#inLogContext<T>(fn: () => T): T {
		return this.logContext ? logger.withContext(this.logContext, fn) : fn();
	}

	#claimRun() {
		const { promise, resolve } = Promise.withResolvers<void>();
		const controller = new AbortController();
		this.#runningPrompt = promise;
		this.#resolveRunningPrompt = resolve;
		this.#abortController = controller;
		this.#state.isStreaming = true;
		this.#state.streamMessage = null;
		this.#state.error = undefined;
		return { promise, resolve, controller };
	}

	#releaseRun(controller: AbortController, resolve: () => void, promise?: Promise<void>): void {
		this.#restoreUndelivered(controller);
		resolve();
		if (this.#abortController === controller && (!promise || this.#runningPrompt === promise)) {
			this.#state.isStreaming = false;
			this.#state.streamMessage = null;
			this.#state.pendingToolCalls.clear();
			this.#abortController = undefined;
			this.#runningPrompt = undefined;
			this.#resolveRunningPrompt = undefined;
		}
	}

	async prompt(message: AgentMessage | AgentMessage[], options?: AgentPromptOptions): Promise<void>;
	async prompt(input: string, options?: AgentPromptOptions): Promise<void>;
	async prompt(input: string, images?: ImageContent[], options?: AgentPromptOptions): Promise<void>;
	async prompt(
		input: string | AgentMessage | AgentMessage[],
		imagesOrOptions?: ImageContent[] | AgentPromptOptions,
		options?: AgentPromptOptions,
	): Promise<void> {
		if (this.#state.isStreaming) throw new AgentBusyError();
		if (!this.#state.model) throw new Error("No model configured");
		let msgs: AgentMessage[];
		let promptOpts: AgentPromptOptions | undefined;
		if (Array.isArray(input)) {
			msgs = input;
			promptOpts = imagesOrOptions as AgentPromptOptions | undefined;
		} else if (typeof input === "string") {
			const content: Array<TextContent | ImageContent> = [{ type: "text", text: input }];
			if (Array.isArray(imagesOrOptions)) {
				content.push(...imagesOrOptions);
				promptOpts = options;
			} else {
				promptOpts = imagesOrOptions;
			}
			msgs = [{ role: "user", content, timestamp: Date.now() }];
		} else {
			msgs = [input];
			promptOpts = imagesOrOptions as AgentPromptOptions | undefined;
		}
		await this.#inLogContext(() => this.#runLoop(msgs, promptOpts));
	}

	continue(signal?: AbortSignal, options?: { queuedOnly?: boolean }): Promise<void> {
		return this.#inLogContext(() => this.#continue(signal, options));
	}

	async #continue(signal?: AbortSignal, options?: { queuedOnly?: boolean }): Promise<void> {
		if (this.#state.isStreaming) throw new AgentBusyError();
		if (options?.queuedOnly && !this.hasQueuedMessages()) return;
		const { promise, resolve, controller } = this.#claimRun();
		try {
			const signals: AbortSignal[] = [controller.signal];
			if (signal) signals.push(signal);
			if (this.#deadline !== undefined) {
				const delay = this.#deadline - Date.now();
				if (delay <= 0) {
					const ac = new AbortController();
					ac.abort(new DOMException("Deadline exceeded", "TimeoutError"));
					signals.push(ac.signal);
				} else {
					signals.push(AbortSignal.timeout(delay));
				}
			}
			const dequeueSig = signals.length === 1 ? signals[0] : AbortSignal.any(signals);
			const literalTail = this.#state.messages.at(-1);
			const tail = lastContextMessage(this.#state.messages);
			if (options?.queuedOnly || !tail || tail.role === "assistant") {
				if (tail?.role === "assistant" && unpairedToolCallTail([tail])) {
					await this.#runLoop(undefined, undefined, signal, true);
					return;
				}
				const steering = await this.#dequeueAfterHooks("steering", dequeueSig);
				if (this.#abortController !== controller) return;
				if (steering.length > 0) {
					await this.#runLoop(steering, { skipInitialSteeringPoll: true }, signal, true);
					return;
				}
				const followUp = await this.#dequeueAfterHooks("followUp", dequeueSig);
				if (this.#abortController !== controller) return;
				if (followUp.length > 0) {
					await this.#runLoop(followUp, undefined, signal, true);
					return;
				}
				if (options?.queuedOnly) return;
				if (!literalTail) throw new Error("No messages to continue from");
				if (literalTail === tail) throw new Error("Cannot continue from message role: assistant");
			}
			await this.#runLoop(undefined, undefined, signal, true);
		} finally {
			this.#releaseRun(controller, resolve, promise);
		}
	}

	// Awaits in-flight async `cursorOnToolResult` transforms before persisting so a
	// late rewrite is not lost when `message_end` or a provider error arrives mid-transform.
	// Keeping `#cursorDrain` populated keeps the latest provisional result observable
	// through `message_end` emission.
	async #drainCursorBuffer(trackDrain = false): Promise<CursorToolResultEntry[]> {
		const buffer = this.#cursorBuffer;
		this.#cursorBuffer = [];
		if (trackDrain) this.#cursorDrain = buffer;
		const pending = buffer.filter(e => e.pending !== undefined).map(e => e.pending);
		if (pending.length > 0) await Promise.all(pending);
		return buffer;
	}

	async #runLoop(
		messages?: AgentMessage[],
		options?: AgentPromptOptions & { skipInitialSteeringPoll?: boolean },
		continuationSignal?: AbortSignal,
		runStateClaimed = false,
	): Promise<void> {
		const model = this.#state.model;
		if (!model) throw new Error("No model configured");
		let skipInitialSteeringPoll = options?.skipInitialSteeringPoll === true;
		const claimed = runStateClaimed ? undefined : this.#claimRun();
		const loopController = this.#abortController;
		const resolveRun = this.#resolveRunningPrompt;
		if (!loopController) throw new Error("Agent run state was not initialized");
		const loopSignal = continuationSignal
			? AbortSignal.any([loopController.signal, continuationSignal])
			: loopController.signal;
		const detachController = new AbortController();
		this.#detachController = detachController;
		this.#state.isStreaming = true;
		this.#state.streamMessage = null;
		this.#state.error = undefined;
		this.#isPaused = false;
		this.#cursorBuffer = [];

		const context: AgentContext = {
			systemPrompt: this.#state.systemPrompt,
			messages: this.#state.messages.slice(),
			tools: this.#state.tools,
			standbyTools: this.#standbyTools,
		};

		const cursorOnToolResult = async (message: ToolResultMessage) => {
			const entry: CursorToolResultEntry = {
				toolResult: message,
				additionalContext: (message as ToolResultWithAdditionalContext)[TOOL_RESULT_ADDITIONAL_CONTEXT],
			};
			const superseded = this.#cursorBuffer.findIndex(e => e.toolResult.toolCallId === message.toolCallId);
			if (superseded >= 0) this.#cursorBuffer.splice(superseded, 1);
			this.#cursorBuffer.push(entry);
			const transform = this.#cursorOnToolResult;
			if (transform) {
				const pending = (async () => {
					let updated = message;
					try {
						updated = (await transform(message)) ?? message;
					} catch (error) {
						const text = error instanceof Error ? error.message : String(error);
						logger.warn("agent: cursor tool result transform failed", {
							error: this.#sanitizeToolText?.(text) ?? text,
						});
					}
					entry.toolResult = transformToolResultMessage(
						updated,
						this.#transformToolResult,
						this.#sanitizeToolText,
					);
				})();
				entry.pending = pending;
				await pending;
				entry.pending = undefined;
			}
			return entry.toolResult;
		};

		let claimedToolChoice: ToolChoice | undefined;
		const getToolChoice = (): ToolChoiceDirective | undefined => {
			claimedToolChoice = undefined;
			if (this.#deferredToolChoice !== undefined) {
				const deferred = this.#deferredToolChoice;
				this.#deferredToolChoice = undefined;
				const active = refreshToolChoice(deferred, this.#state.tools);
				if (active !== undefined) {
					claimedToolChoice = deferred;
					return active;
				}
				this.#onToolChoiceUnavailable?.();
			}
			const queued = this.#getToolChoice?.();
			if (queued !== undefined) {
				if (isSoftToolRequirement(queued)) {
					return this.#state.tools?.some(t => t.name === queued.toolName) ? queued : undefined;
				}
				const active = refreshToolChoice(queued, this.#state.tools);
				if (active !== undefined) claimedToolChoice = queued;
				return active;
			}
			return refreshToolChoice(options?.toolChoice, this.#state.tools);
		};

		let requestModel: Model | undefined;
		const config: AgentLoopConfig = {
			model,
			reasoning: this.#state.thinkingLevel,
			disableReasoning: this.#state.disableReasoning,
			temperature: this.#temperature,
			topP: this.#topP,
			topK: this.#topK,
			minP: this.#minP,
			presencePenalty: this.#presencePenalty,
			repetitionPenalty: this.#repetitionPenalty,
			serviceTier: this.#serviceTier,
			hideThinkingSummary: this.#hideThinkingSummary,
			interruptMode: this.#interruptMode,
			steerSkipsWaitingCalls: this.#steerSkipsWaitingCalls,
			detachSignal: detachController.signal,
			sessionId: this.#sessionId,
			deadline: this.#deadline,
			promptCacheKey: this.#promptCacheKey,
			metadata: this.#metadataResolver ? undefined : this.#metadata,
			metadataResolver: this.#metadataResolver,
			providerSessionState: this.#providerSessionState,
			thinkingBudgets: this.#thinkingBudgets,
			maxRetryDelayMs: this.#maxRetryDelayMs,
			kimiApiFormat: this.#kimiApiFormat,
			preferWebsockets: this.#preferWebsockets,
			convertToLlm: this.#convertToLlm,
			transformProviderContext: this.#transformProviderContext,
			sentToolDefinitions: this.#sentToolDefinitions,
			transformContext: this.#transformContext,
			onPayload: this.#onPayload,
			onResponse: this.#onResponse,
			onSseEvent: this.#onSseEvent,
			getApiKey: this.getApiKey,
			getToolContext: this.#getToolContext,
			syncContextBeforeModelCall: async (ctx, sig) => {
				await this.#runBeforeModelCallHooks(sig, ctx);
				if (this.#listeners.size > 0) await Bun.sleep(0);
				ctx.systemPrompt = this.#state.systemPrompt;
				this.#onModelCallSystemPrompt?.(ctx.systemPrompt);
				ctx.tools = this.#toolsForModel(this.#state.model ?? model);
				ctx.standbyTools = this.#standbyTools;
			},
			beforeModelCall:
				this.#beforeModelCall || this.#extraBeforeModelCalls.size > 0
					? async (ctx, sig) => {
							const res = (await this.#beforeModelCall?.(ctx, sig)) || undefined;
							if (res?.stop) return res;
							for (const cb of this.#extraBeforeModelCalls) {
								const cbRes = (await cb(ctx, sig)) || undefined;
								if (cbRes?.stop) return cbRes;
							}
							return undefined;
						}
					: undefined,
			cursorExecHandlers: this.#cursorExecHandlers,
			loadCursorExecHandlers: this.#loadCursorExecHandlers,
			cursorOnToolResult,
			cwd: this.#cwd,
			getCwd: this.#cwdResolver,
			transformToolCallArguments: this.#transformToolCallArguments,
			prepareToolExecutionArguments: this.#prepareToolExecutionArguments,
			transformToolResult: this.#transformToolResult,
			sanitizeToolText: this.#sanitizeToolText,
			speculativeToolExecution: this.#speculativeToolExecution,
			resolveFallbackTool: this.#resolveFallbackTool,
			suggestFallbackToolNames: this.#suggestFallbackToolNames,
			intentTracing: this.#intentTracing,
			intentDescription: this.#intentDescription,
			pruneToolDescriptions: this.#pruneToolDescriptions,
			getPruneToolDescriptions: () => this.#pruneToolDescriptions,
			inheritedToolDescriptions: this.#inheritedToolDescriptions,
			dialect: this.#dialect,
			getDialect: this.#dialectResolver,
			abortOnFabricatedToolResult: this.#abortOnFabricatedToolResult,
			appendOnlyContext: this.#appendOnlyContext,
			beforeToolCall: this.beforeToolCall ? (ctx, sig) => this.beforeToolCall?.(ctx, sig) : undefined,
			afterToolCall: this.afterToolCall ? (ctx, sig) => this.afterToolCall?.(ctx, sig) : undefined,
			transformAssistantMessage: this.transformAssistantMessage
				? (m, sig) => this.transformAssistantMessage?.(m, sig)
				: undefined,
			transformAssistantMessagePreservesToolCalls: this.transformAssistantMessagePreservesToolCalls,
			redactToolCalls: this.#redactToolCalls,
			onAssistantMessageEvent: this.#onAssistantMessageEvent,
			onHarmonyLeak: this.#onHarmonyLeak,
			onTurnEnd: (msgs, sig, ctx) => this.#onTurnEnd?.(msgs, sig, ctx),
			onTurnEndEmitted: () => {
				requestModel = undefined;
			},
			onPauseChange: paused => {
				if (this.#isPaused === paused) return;
				this.#isPaused = paused;
				this.#notify(this.#pauseListeners, "pause listener", paused);
			},
			getToolChoice,
			softToolRequirementState: this.#softState,
			onToolChoiceRejected: () => {
				if (claimedToolChoice !== undefined) this.#deferredToolChoice = claimedToolChoice;
			},
			getModel: () => (requestModel = this.#state.model ?? model),
			getReasoning: () => this.#state.thinkingLevel,
			getDisableReasoning: () => this.#state.disableReasoning,
			getServiceTier: this.#serviceTierResolver,
			getSteeringMessages: async sig => {
				if (skipInitialSteeringPoll) {
					skipInitialSteeringPoll = false;
					return [];
				}
				return this.#dequeueAfterHooks("steering", sig ?? loopSignal);
			},
			isUndeliveredQueuedMessage: m => this.#isUndelivered(m),
			hasSteeringMessages: () =>
				steeringQueueState(
					this.#queues.steering,
					this.#steeringMode === "one-at-a-time"
						? Math.min(1, this.#queues.steering.length)
						: this.#queues.steering.length,
				),
			waitForSteeringMessages: sig => this.#waitForSteering(sig),
			onLiveSteeringTaken: msgs => this.#adoptLiveSteering(msgs),
			hasIrcInterrupts: this.hasIrcInterrupts,
			hasBackgroundCompletions: this.hasBackgroundCompletions,
			hasQueuedAsides: this.hasQueuedAsides,
			getFollowUpMessages: sig => this.#dequeueAfterHooks("followUp", sig ?? loopSignal),
			getAsideMessages: async boundary => (await this.#asideProvider?.(boundary)) ?? [],
			onBeforeYield: () => this.#onBeforeYield?.(),
			onDetachedToolUpdate: event => this.emitExternalEvent(event),
			telemetry: this.#telemetry,
		};

		let partial: AgentMessage | null = null;
		const completedIds = new Set<string>();
		let turnOpen = false;
		const emit = (e: AgentEvent) => this.#notify(this.#listeners, "listener", e);
		const emitExtraContext = (text: string): AgentMessage => {
			const msg = createAdditionalContextMessage(text);
			emit({ type: "message_start", message: msg });
			this.appendMessage(msg);
			emit({ type: "message_end", message: msg });
			return msg;
		};

		try {
			const stream = messages
				? agentLoop(messages, context, config, loopSignal, this.streamFn)
				: agentLoopContinue(context, config, loopSignal, this.streamFn);
			for await (let event of stream) {
				if (this.#abortController !== loopController) return;
				if (
					(event.type === "message_start" || event.type === "message_end") &&
					this.#withdrawn.get(event.message) === loopController
				) {
					continue;
				}
				if (event.type === "agent_end") {
					const kept = event.messages.filter(m => this.#withdrawn.get(m) !== loopController);
					if (kept.length < event.messages.length) event = { ...event, messages: kept };
				}
				if (event.type === "turn_start") turnOpen = true;
				else if (event.type === "turn_end") {
					turnOpen = false;
					if (event.message.role === "assistant" && event.message.errorMessage)
						this.#state.error = event.message.errorMessage;
				}
				if (event.type === "message_start" || event.type === "message_update") {
					partial = event.message;
					this.#state.streamMessage = event.message;
					if (event.type === "message_update" && event.assistantMessageEvent.type === "toolcall_end") {
						completedIds.add(event.assistantMessageEvent.toolCall.id);
					}
				} else if (event.type === "message_end") {
					partial = null;
					if (event.message.role === "assistant" && this.#cursorBuffer.length > 0) {
						try {
							const buffer = await this.#drainCursorBuffer(true);
							this.#state.streamMessage = null;
							this.appendMessage(event.message);
							emit({ type: "message_end", message: event.message });
							for (const { toolResult } of buffer) {
								emit({ type: "message_start", message: toolResult });
								this.appendMessage(toolResult);
								emit({ type: "message_end", message: toolResult });
							}
							const extra = joinAdditionalContext(buffer.map(e => e.additionalContext));
							if (extra !== undefined) emitExtraContext(extra);
						} finally {
							this.#cursorDrain = undefined;
						}
						continue;
					}
					this.#state.streamMessage = null;
					this.appendMessage(event.message);
				} else if (event.type === "tool_execution_start") {
					this.#state.pendingToolCalls.add(event.toolCallId);
				} else if (event.type === "tool_execution_end") {
					this.#state.pendingToolCalls.delete(event.toolCallId);
				} else if (event.type === "agent_end") {
					this.#state.isStreaming = false;
					this.#state.streamMessage = null;
				}
				emit(event);
			}
			if (partial?.role === "assistant" && Array.isArray(partial.content) && partial.content.length > 0) {
				const nonEmpty = partial.content.some(
					c =>
						(c.type === "thinking" && c.thinking.trim().length > 0) ||
						(c.type === "text" && c.text.trim().length > 0) ||
						(c.type === "toolCall" && c.name.trim().length > 0),
				);
				if (nonEmpty) this.appendMessage(partial);
				else if (loopSignal.aborted) throw new Error("Request was aborted");
			}
		} catch (err) {
			if (this.#abortController !== loopController) return;
			const aborted = loopSignal.aborted;
			const rawError = aborted ? abortReasonText(loopSignal) : err instanceof Error ? err.message : String(err);
			const errorMessage = this.#sanitizeToolText?.(rawError) ?? rawError;
			const errorModel = requestModel ?? this.#state.model ?? model;
			const errorStatus = aborted ? undefined : AIError.status(err);
			const errorId = aborted
				? rawError === "Request was aborted"
					? AIError.create(AIError.Flag.Abort)
					: AIError.classify(loopSignal.reason) || undefined
				: AIError.classify(err, errorModel.api) || undefined;
			const errorFromAgentLoop = (!aborted && err instanceof AgentLoopError) || undefined;
			const assistantPartial = partial?.role === "assistant" ? partial : undefined;
			// Same contract as message_end: await in-flight transforms before snapshotting.
			// Keep #cursorBuffer in place during the await so late results arriving mid-wait
			// are retained and emitted as real results; do not expose them via #cursorDrain
			// while emitting results, and preserve #cursorBuffer across aborts.
			const pendingTransforms = this.#cursorBuffer
				.filter(entry => entry.pending !== undefined)
				.map(entry => entry.pending);
			if (pendingTransforms.length > 0) await Promise.all(pendingTransforms);
			const buffered = this.#cursorBuffer.map(({ toolResult }) => toolResult);
			const cursorContext = joinAdditionalContext(
				this.#cursorBuffer.map(({ additionalContext }) => additionalContext),
			);
			const retainedIds = new Set(completedIds);
			for (const { toolCallId } of buffered) retainedIds.add(toolCallId);
			const errorMsg: AssistantMessage =
				!aborted && assistantPartial
					? {
							...assistantPartial,
							content: assistantPartial.content.filter(b => b.type !== "toolCall" || retainedIds.has(b.id)),
							stopReason: "error",
							errorMessage,
							errorStatus,
							errorId,
							errorFromAgentLoop,
						}
					: {
							role: "assistant",
							content: [{ type: "text", text: "" }],
							api: errorModel.api,
							provider: errorModel.provider,
							model: errorModel.id,
							usage: {
								input: 0,
								output: 0,
								cacheRead: 0,
								cacheWrite: 0,
								totalTokens: 0,
								cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
							},
							stopReason: aborted ? "aborted" : "error",
							errorMessage,
							errorStatus,
							errorId,
							errorFromAgentLoop,
							timestamp: Date.now(),
						};
			if (!turnOpen) emit({ type: "turn_start" });
			if (!assistantPartial) {
				this.#state.streamMessage = errorMsg;
				emit({ type: "message_start", message: errorMsg });
			}
			this.#state.streamMessage = null;
			this.appendMessage(errorMsg);
			this.#state.error = errorMessage;
			emit({ type: "message_end", message: errorMsg });
			if (aborted) {
				emit({ type: "turn_end", message: errorMsg, toolResults: [] });
				emit({ type: "agent_end", messages: [errorMsg] });
			} else {
				const toolResults: ToolResultMessage[] = [];
				this.#cursorBuffer = [];
				const bufferedIds = new Set(buffered.map(({ toolCallId }) => toolCallId));
				for (const toolResult of buffered) {
					this.appendMessage(toolResult);
					emit({ type: "message_start", message: toolResult });
					emit({ type: "message_end", message: toolResult });
					toolResults.push(toolResult);
				}
				for (const block of errorMsg.content) {
					if (block.type !== "toolCall" || bufferedIds.has(block.id)) continue;
					const tr = transformToolResultMessage(
						createSyntheticToolResultMessage(block, "error", errorMessage),
						this.#transformToolResult,
					);
					emit({
						type: "tool_execution_start",
						toolCallId: block.id,
						toolName: block.name,
						args: block.arguments,
						intent: block.intent,
					});
					emit({
						type: "tool_execution_end",
						toolCallId: block.id,
						toolName: block.name,
						result: { content: tr.content, details: tr.details },
						isError: true,
					});
					this.appendMessage(tr);
					emit({ type: "message_start", message: tr });
					emit({ type: "message_end", message: tr });
					toolResults.push(tr);
				}
				const endMsgs: AgentMessage[] = [errorMsg, ...toolResults];
				if (cursorContext !== undefined) endMsgs.push(emitExtraContext(cursorContext));
				emit({ type: "turn_end", message: errorMsg, toolResults });
				emit({ type: "agent_end", messages: endMsgs });
			}
		} finally {
			this.#isPaused = false;
			if (this.#detachController === detachController) this.#detachController = undefined;
			if (claimed) this.#releaseRun(loopController, claimed.resolve, claimed.promise);
			else {
				this.#restoreUndelivered(loopController);
				resolveRun?.();
				if (this.#abortController === loopController) {
					this.#state.isStreaming = false;
					this.#state.streamMessage = null;
					this.#state.pendingToolCalls.clear();
					this.#abortController = undefined;
					this.#runningPrompt = undefined;
					this.#resolveRunningPrompt = undefined;
				}
			}
		}
	}
}
