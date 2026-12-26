/**
 * Agent loop operating on AgentMessage throughout, transforming to Message[]
 * only at the LLM call boundary.
 */
import {
	type ApiKeyResolution,
	type AssistantMessage,
	type AssistantMessageEvent,
	type ComputerAction,
	type ComputerSafetyCheck,
	type Context,
	EventStream,
	isApiKeyResolver,
	type Model,
	resolveApiKeyOnce,
	seedApiKeyResolver,
	streamSimple,
	stripSchemaDescriptions,
	type Tool,
	type ToolCallProviderMetadata,
	type ToolChoice,
	type ToolEffect,
	type ToolResultMessage,
	type ToolResultProviderMetadata,
	type TSchema,
	toolWireSchema,
	type UserMessage,
	withRequestServiceTier,
} from "@lina-agent-runtime/ai";
import {
	type Dialect,
	encodeInbandToolHistory,
	mintToolCallId,
	renderInbandToolPrompt,
	renderToolExamples,
	wrapInbandToolStream,
} from "@lina-agent-runtime/ai/dialect";
import * as AIError from "@lina-agent-runtime/ai/error";
import { appendDuplicateSuffix, MAX_TOOL_CALL_ID_LENGTH } from "@lina-agent-runtime/ai/providers/transform-messages";
import {
	type CursorExecResolvedCarrier,
	copyCursorExecResolved,
	getStreamingPartialJson,
	kCursorExecResolved,
} from "@lina-agent-runtime/ai/utils/block-symbols";
import { isDsmlLeakRecoveryTarget, removeDsmlToolMarkupLeak } from "@lina-agent-runtime/ai/utils/dsml-leak";
import {
	createHarmonyAuditEvent,
	detectHarmonyLeakInAssistantMessage,
	extractHarmonyRemoved,
	type HarmonyDetection,
	type HarmonyRecoveredToolCall,
	isHarmonyLeakMitigationTarget,
	recoverHarmonyToolCall,
	signalListLabel,
} from "@lina-agent-runtime/ai/utils/harmony-leak";
import { schemaDefinesProperty } from "@lina-agent-runtime/ai/utils/schema/json-schema-validator";
import { stamp } from "@lina-agent-runtime/ai/utils/schema/stamps";
import { cloneJsonTree, Laps, logger, sanitizeText, structuredCloneJSON, toError } from "@lina-agent-runtime/utils";
import { INTENT_FIELD } from "@lina-agent-runtime/wire";
import type { InheritedToolDescriptions } from "./inherited-tool-descriptions";
import { LiveSteeringChannel } from "./live-steering";
import { agentPauseGate } from "./pause";
import dsmlToolCallLeakPrompt from "./prompts/dsml-tool-call-leak.md" with { type: "text" };
import { type AgentRunCoverage, type AgentRunSummary, ToolCallBlockedError } from "./run-collector";
import { SpeculativeOperationCoordinator } from "./speculative-execution";
import {
	type AgentTelemetry,
	failChatSpan,
	finishChatSpan,
	finishExecuteToolSpan,
	finishInvokeAgentSpan,
	fireOnRunEnd,
	OmpGenAIAttr,
	recordSkippedTool,
	resolveTelemetry,
	runInActiveSpan,
	type Span,
	startChatSpan,
	startExecuteToolSpan,
	startInvokeAgentSpan,
} from "./telemetry";
import { validateAgentToolArguments } from "./tool-arguments";
import {
	createAdditionalContextMessage,
	isNonBlankContext,
	joinAdditionalContext,
	TOOL_RESULT_ADDITIONAL_CONTEXT,
	type ToolResultWithAdditionalContext,
	transformToolResultMessage,
} from "./tool-context";
import type {
	AgentContext,
	AgentEvent,
	AgentLoopConfig,
	AgentMessage,
	AgentPreModelCallResult,
	AgentTool,
	AgentToolArgStream,
	AgentToolCall,
	AgentToolResult,
	AgentTurnEndContext,
	AsideMessage,
	BeforeToolCallResult,
	CommittableAsideMessage,
	EarlierToolCall,
	SoftToolRequirement,
	SteeringInterruptSource,
	SteeringQueueState,
	StreamFn,
	ToolApprovalDecision,
} from "./types";
import { ASIDE_MESSAGE_COMMIT, ASIDE_MESSAGE_DISCARD, isSoftToolRequirement } from "./types";

export const STREAM_INTERRUPTED_AFTER_CONTENT_STOP_DETAIL = "stream_interrupted_after_content";
export const TERMINAL_TOOL_RESULT_ABORT_REASON = Symbol.for("pi-agent-core.terminal-tool-result");
export const TOOL_INTERRUPT_ABORT_REASON = Symbol.for("pi-agent-core.tool-interrupt");

const ABORTED: unique symbol = Symbol("agent-loop-aborted");
/**
 * Cap on consecutive re-samples triggered by a non-terminal stop
 * (`stopDetails.type === "pause_turn"`) without an intervening tool call. Each
 * continuation is a full model request, so a backend that never stops pausing
 * must not spin the loop forever. Resets whenever a turn carries tool calls.
 */
const MAX_PAUSED_TURN_CONTINUATIONS = 8;
/**
 * Cap on DSML leak nudges per run; a model that keeps leaking after this many
 * corrections is left to yield. Resets whenever a turn carries tool calls.
 */
const MAX_DSML_LEAK_NUDGES = 2;
/**
 * Cap on forced escalations for one soft tool requirement so an unsatisfiable
 * requirement cannot spin the loop. Resets when the requirement id changes or clears.
 */
const MAX_SOFT_TOOL_ESCALATIONS = 3;
const STEERING_INTERRUPT_POLL_MS = 250;
const MAX_TIMER_MS = 2_147_483_647;
const DEFAULT_INTENT_FIELD_DESCRIPTION = "concise intent";
const EMPTY_ERROR_TOOL_RESULT_TEXT = "Tool failed with no output.";
const INTENT_SCHEMA_UNION_KEYS = ["anyOf", "oneOf"] as const;
const OWNED_DIALECTS = new Set<string>([
	"glm",
	"hermes",
	"kimi",
	"xml",
	"anthropic",
	"deepseek",
	"harmony",
	"qwen3",
	"gemini",
	"gemma",
	"minimax",
]);
const CLICK_BUTTONS = new Set<unknown>(["left", "right", "wheel", "back", "forward"]);
const SYNTHETIC_SOURCES: Record<"aborted" | "error" | "skipped" | "length", SyntheticToolResultDetails["source"]> = {
	aborted: "assistant_stop_aborted",
	error: "assistant_stop_error",
	skipped: "assistant_stop_skipped",
	length: "assistant_stop_length",
};
const SYNTHETIC_MESSAGES: Record<"aborted" | "error" | "skipped" | "length", string> = {
	aborted: "Tool execution was aborted",
	length:
		"Tool call was not executed because the assistant hit its output token limit (stop_reason: length) before the arguments could complete; the recorded arguments are truncated and unsafe to run. Do NOT retry by re-emitting the same large payload — split the work into several smaller tool calls (e.g. for `write`/`edit`, write the first chunk then append the rest with subsequent `edit` insert ops, or break the file into multiple `write` targets)",
	skipped: "Tool call was not executed because the assistant ended its turn",
	error: "Tool call was not executed because the provider stream ended with an error before the tool could run",
};
const SKIP_REASONS: Record<string, [string, string]> = {
	user: ["queued user message", "queued message"],
	agent: ["pending parent steering message", "steering message"],
	system: ["pending system advisory", "advisory"],
	irc: ["pending peer interrupt", "interrupt"],
	aside: ["a queued aside message", "aside"],
	background: ["a queued background completion (job or supervised process)", "completion notice"],
};

type AssistantContentBlock = AssistantMessage["content"][number];
type AssistantToolCallBlock = Extract<AssistantContentBlock, { type: "toolCall" }>;
type AsideInterruptSource = SteeringInterruptSource | "irc" | "aside" | "background";

export class AgentLoopError extends Error {
	constructor(message: string) {
		super(message);
		this.name = "AgentLoopError";
	}
}

export interface ToolScopedAbortReason {
	readonly kind: "tool-scoped-abort";
	readonly message: string;
	readonly toolCallMessages: Record<string, string>;
	readonly defaultToolCallMessage: string;
}

export interface AgentLoopDetailedResult {
	readonly messages: AgentMessage[];
	readonly telemetry: AgentRunSummary | undefined;
	readonly coverage: AgentRunCoverage | undefined;
}

export interface NormalizeToolsOptions {
	injectIntent: boolean;
	intentDescription?: string;
	pruneDescriptions?: boolean;
	inheritedDescriptions?: InheritedToolDescriptions;
}

export interface SyntheticToolResultDetails {
	__synthetic: true;
	source:
		| "assistant_stop_aborted"
		| "assistant_stop_error"
		| "assistant_stop_skipped"
		| "assistant_stop_length"
		| "interrupt_skipped";
	executed: false;
	upstreamError?: string;
}

interface InterruptedToolResultDetails {
	__interrupted: true;
	source: "interrupt_skipped";
	execution: "started";
}

class HarmonyLeakInterruption extends Error {
	constructor(
		readonly detection: HarmonyDetection,
		readonly removed: string,
		readonly recovered?: HarmonyRecoveredToolCall,
	) {
		super(`Detected GPT-5 Harmony protocol leakage (${signalListLabel(detection.signals)})`);
		this.name = "HarmonyLeakInterruption";
	}
}

function isPlainObj(v: unknown): v is Record<string, unknown> {
	return !!v && typeof v === "object" && !Array.isArray(v);
}

function isFiniteNum(v: unknown): v is number {
	return typeof v === "number" && Number.isFinite(v);
}

function isCursorResolved(block: AssistantContentBlock): boolean {
	return (block as CursorExecResolvedCarrier)[kCursorExecResolved] === true;
}

function runnableToolCalls(message: AssistantMessage): AssistantToolCallBlock[] {
	const out: AssistantToolCallBlock[] = [];
	for (const block of message.content) {
		if (block.type === "toolCall" && !isCursorResolved(block)) out.push(block);
	}
	return out;
}

function emptyAssistantMessage(
	model: Model,
	stopReason: AssistantMessage["stopReason"],
	errorMessage: string | undefined,
	content: AssistantMessage["content"] = [],
	errorId?: number,
	includeErrorId = false,
): AssistantMessage {
	return {
		role: "assistant",
		content,
		api: model.api,
		provider: model.provider,
		model: model.id,
		usage: {
			input: 0,
			output: 0,
			cacheRead: 0,
			cacheWrite: 0,
			totalTokens: 0,
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
		},
		stopReason,
		errorMessage,
		...(includeErrorId || errorId !== undefined ? { errorId } : {}),
		timestamp: Date.now(),
	};
}

function emitMessage(stream: EventStream<AgentEvent, AgentMessage[]>, message: AgentMessage): void {
	stream.push({ type: "message_start", message });
	stream.push({ type: "message_end", message });
}

export function resolveToolEffect(
	tool: AgentTool<any, any, any> | undefined,
	args: Record<string, unknown>,
): ToolEffect {
	if (!tool) return "read";
	if (tool.effect) return tool.effect;
	const approval = tool.approval;
	let decision: ToolApprovalDecision | undefined;
	try {
		decision = typeof approval === "function" ? approval(args, undefined, { prompts: false }) : approval;
	} catch {
		return "write";
	}
	return typeof decision === "string" ? decision : (decision?.tier ?? "exec");
}

export function createToolScopedAbortReason(
	message: string,
	toolCallMessages: Record<string, string>,
	defaultToolCallMessage: string,
): ToolScopedAbortReason {
	return { kind: "tool-scoped-abort", message, toolCallMessages, defaultToolCallMessage };
}

export function resolveOwnedDialectFromEnv(value: string | undefined): Dialect | undefined {
	if (value === "1" || value === "true") return "glm";
	return value !== undefined && OWNED_DIALECTS.has(value) ? (value as Dialect) : undefined;
}

function hardToolChoiceBlocks(choice: ToolChoice | undefined, requiredTool: string): boolean {
	if (choice === undefined) return false;
	if (typeof choice === "string") return choice === "none";
	if (choice.type === "computer") return requiredTool !== "computer";
	const name = choice.type === "tool" ? choice.name : "function" in choice ? choice.function.name : choice.name;
	return name !== requiredTool;
}

async function waitForProcessPause(config: AgentLoopConfig, signal?: AbortSignal): Promise<void> {
	try {
		while (agentPauseGate.paused && !signal?.aborted) {
			config.onPauseChange?.(true);
			await agentPauseGate.waitUntilResumed(signal);
		}
	} finally {
		config.onPauseChange?.(false);
	}
}

function snapshotComputerSafetyChecks(value: unknown): ComputerSafetyCheck[] | undefined {
	if (!Array.isArray(value)) return undefined;
	const checks: ComputerSafetyCheck[] = [];
	for (const raw of value) {
		if (!isPlainObj(raw) || typeof raw.id !== "string" || !raw.id) return undefined;
		if (raw.code !== undefined && raw.code !== null && typeof raw.code !== "string") return undefined;
		if (raw.message !== undefined && raw.message !== null && typeof raw.message !== "string") return undefined;
		checks.push({
			id: raw.id,
			...(raw.code !== undefined ? { code: raw.code as string | null } : {}),
			...(raw.message !== undefined ? { message: raw.message as string | null } : {}),
		});
	}
	return checks;
}

function validComputerKeys(v: unknown, optional: boolean): boolean {
	return (optional && v === undefined) || v === null || (Array.isArray(v) && v.every(k => typeof k === "string"));
}

function snapshotComputerAction(value: unknown): ComputerAction | undefined {
	if (!isPlainObj(value)) return undefined;
	const a = value;
	const xyOk = isFiniteNum(a.x) && isFiniteNum(a.y);
	let valid = false;
	switch (a.type) {
		case "click":
			valid = CLICK_BUTTONS.has(a.button) && xyOk && validComputerKeys(a.keys, true);
			break;
		case "double_click":
			valid = xyOk && validComputerKeys(a.keys, false);
			break;
		case "drag":
			valid =
				Array.isArray(a.path) &&
				a.path.every(p => isPlainObj(p) && isFiniteNum(p.x) && isFiniteNum(p.y)) &&
				validComputerKeys(a.keys, true);
			break;
		case "keypress":
			valid = Array.isArray(a.keys) && a.keys.every(k => typeof k === "string");
			break;
		case "move":
			valid = xyOk && validComputerKeys(a.keys, true);
			break;
		case "scroll":
			valid = xyOk && isFiniteNum(a.scroll_x) && isFiniteNum(a.scroll_y) && validComputerKeys(a.keys, true);
			break;
		case "type":
			valid = typeof a.text === "string";
			break;
		case "screenshot":
		case "wait":
			valid = true;
			break;
	}
	return valid ? (structuredCloneJSON(a) as ComputerAction) : undefined;
}

function snapshotToolCallProviderMetadata(value: unknown): ToolCallProviderMetadata | undefined {
	if (!isPlainObj(value) || value.type !== "computer") return undefined;
	if (typeof value.providerItemId !== "string" || !value.providerItemId) return undefined;
	if (!Array.isArray(value.actions) || value.actions.length === 0) return undefined;
	const actions = value.actions.map(snapshotComputerAction);
	if (actions.some(a => a === undefined)) return undefined;
	const pendingSafetyChecks = snapshotComputerSafetyChecks(value.pendingSafetyChecks);
	if (!pendingSafetyChecks) return undefined;
	return {
		type: "computer",
		providerItemId: value.providerItemId,
		actions: actions as ComputerAction[],
		pendingSafetyChecks,
	};
}

function snapshotToolResultProviderMetadata(value: unknown): {
	metadata?: ToolResultProviderMetadata;
	malformed: boolean;
} {
	if (value === undefined) return { malformed: false };
	if (!isPlainObj(value) || value.type !== "computer" || !isPlainObj(value.screenshot)) return { malformed: true };
	const shot = value.screenshot;
	const hasUrl = Object.hasOwn(shot, "image_url");
	const hasFile = Object.hasOwn(shot, "file_id");
	if (shot.type !== "computer_screenshot" || hasUrl === hasFile) return { malformed: true };
	const ref = hasUrl ? shot.image_url : shot.file_id;
	if (typeof ref !== "string" || !ref) return { malformed: true };
	const acknowledgedSafetyChecks = snapshotComputerSafetyChecks(value.acknowledgedSafetyChecks);
	if (!acknowledgedSafetyChecks) return { malformed: true };
	return {
		malformed: false,
		metadata: {
			type: "computer",
			screenshot: hasUrl
				? { type: "computer_screenshot", image_url: ref }
				: { type: "computer_screenshot", file_id: ref },
			acknowledgedSafetyChecks,
		},
	};
}

function snapshotBlock(block: AssistantContentBlock): AssistantContentBlock {
	if (block.type === "anthropicServerTool") return { ...block, block: cloneJsonTree(block.block) };
	if (block.type === "fallback") return { ...block, from: { ...block.from }, to: { ...block.to } };
	if (block.type !== "toolCall") return { ...block };
	const snap = {
		...block,
		arguments: cloneJsonTree(block.arguments),
		providerMetadata: snapshotToolCallProviderMetadata(block.providerMetadata),
	};
	// Copy Cursor's non-enumerable/symbol exec-resolved marker explicitly so dispatch skips it.
	copyCursorExecResolved(snap, block);
	return snap;
}

function snapshotUsage(live: AssistantMessage["usage"]): AssistantMessage["usage"] {
	// Always clone usage and cost so a subscriber mutating one snapshot cannot
	// leak into later deltas or retroactively corrupt earlier snapshots.
	return { ...live, cost: { ...live.cost } };
}

function snapshotAssistantMessage(message: AssistantMessage): AssistantMessage {
	return {
		...message,
		content: message.content.map(snapshotBlock),
		usage: snapshotUsage(message.usage),
		disabledFeatures: message.disabledFeatures ? [...message.disabledFeatures] : undefined,
		toolCallAbortMessages: message.toolCallAbortMessages ? { ...message.toolCallAbortMessages } : undefined,
	};
}

/**
 * Incremental delta snapshot: re-clones only appended blocks, `changedIndex`,
 * and still-open blocks (Cursor mutates live blocks without an event), sharing
 * finalized blocks by reference because finalized blocks are never mutated after
 * their end event. This keeps per-delta cost O(open blocks) instead of
 * quadratic over long turns (issue #10605).
 */
function snapshotAssistantMessageIncremental(
	live: AssistantMessage,
	prev: AssistantMessage,
	changedIndex: number,
	openBlocks: ReadonlySet<number> | undefined,
): AssistantMessage {
	const liveContent = live.content;
	const prevContent = prev.content;
	const prevLen = prevContent.length;
	const content = prevContent.slice();
	for (let i = prevLen; i < liveContent.length; i++) content.push(snapshotBlock(liveContent[i]!));
	if (changedIndex >= 0 && changedIndex < prevLen && changedIndex < liveContent.length) {
		content[changedIndex] = snapshotBlock(liveContent[changedIndex]!);
	}
	if (openBlocks) {
		for (const idx of openBlocks) {
			if (idx !== changedIndex && idx >= 0 && idx < prevLen && idx < liveContent.length) {
				content[idx] = snapshotBlock(liveContent[idx]!);
			}
		}
	}
	return {
		...live,
		content,
		usage: snapshotUsage(live.usage),
		disabledFeatures: live.disabledFeatures ? [...live.disabledFeatures] : undefined,
		toolCallAbortMessages: live.toolCallAbortMessages ? { ...live.toolCallAbortMessages } : undefined,
	};
}

function snapshotAssistantMessageEvent(
	event: AssistantMessageEvent,
	partialSnapshot?: AssistantMessage,
): AssistantMessageEvent {
	if (event.type === "done") return { ...event, message: snapshotAssistantMessage(event.message) };
	if (event.type === "error") return { ...event, error: snapshotAssistantMessage(event.error) };
	const partial = partialSnapshot ?? snapshotAssistantMessage(event.partial);
	if (event.type === "toolcall_end") {
		return { ...event, toolCall: snapshotBlock(event.toolCall) as AssistantToolCallBlock, partial };
	}
	return { ...event, partial };
}

function coerceToolResult(raw: unknown): { result: AgentToolResult<unknown>; malformed: boolean } {
	const obj = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : null;
	const details = obj && "details" in obj ? obj.details : {};
	const metaRes = snapshotToolResultProviderMetadata(
		obj && "providerMetadata" in obj ? obj.providerMetadata : undefined,
	);
	if (!Array.isArray(obj?.content)) {
		return {
			result: {
				content: [{ type: "text", text: "Tool returned an invalid result: missing content array." }],
				details,
				isError: true,
			},
			malformed: true,
		};
	}
	const content: AgentToolResult["content"] = [];
	let invalidBlocks = 0;
	for (const block of obj.content) {
		if (!block || typeof block !== "object" || !("type" in block)) {
			invalidBlocks++;
		} else if (block.type === "text" && typeof (block as { text?: unknown }).text === "string") {
			content.push({ type: "text", text: sanitizeText((block as { text: string }).text) });
		} else if (
			block.type === "image" &&
			typeof (block as { data?: unknown }).data === "string" &&
			typeof (block as { mimeType?: unknown }).mimeType === "string"
		) {
			content.push(block as { type: "image"; data: string; mimeType: string });
		} else {
			invalidBlocks++;
		}
	}
	if (invalidBlocks > 0) {
		content.push({
			type: "text",
			text: `Tool returned an invalid result: ${invalidBlocks} content block${invalidBlocks === 1 ? "" : "s"} had an unsupported shape.`,
		});
	}
	if (metaRes.malformed) {
		content.push({
			type: "text",
			text: "Tool returned an invalid result: computer providerMetadata had an unsupported shape.",
		});
	}
	const isError = Boolean(obj.isError) || invalidBlocks > 0 || metaRes.malformed;
	// Anthropic rejects `is_error: true` tool results with empty content.
	if (isError && !content.some(b => b.type === "image" || (b.type === "text" && b.text.trim().length > 0))) {
		content.length = 0;
		content.push({ type: "text", text: EMPTY_ERROR_TOOL_RESULT_TEXT });
	}
	return {
		result: {
			content,
			details,
			providerMetadata: metaRes.metadata,
			...(isError ? { isError: true } : {}),
			...(obj.useless && !isError ? { useless: true } : {}),
			...(obj.noop && !isError ? { noop: true } : {}),
		},
		malformed: invalidBlocks > 0 || metaRes.malformed,
	};
}

function createAgentStream(): EventStream<AgentEvent, AgentMessage[]> {
	return new EventStream<AgentEvent, AgentMessage[]>(
		event => event.type === "agent_end",
		event => (event.type === "agent_end" ? event.messages : []),
	);
}

export function agentLoop(
	prompts: AgentMessage[],
	context: AgentContext,
	config: AgentLoopConfig,
	signal?: AbortSignal,
	streamFn?: StreamFn,
): EventStream<AgentEvent, AgentMessage[]> {
	const stream = createAgentStream();
	(async () => {
		try {
			const newMessages: AgentMessage[] = [...prompts];
			const currentContext: AgentContext = { ...context, messages: [...context.messages, ...prompts] };
			for (const p of prompts) (p as CommittableAsideMessage)[ASIDE_MESSAGE_COMMIT]?.();
			stream.push({ type: "agent_start" });
			await runLoop(currentContext, newMessages, config, signal, stream, streamFn, prompts);
		} catch (err) {
			stream.fail(err);
		}
	})();
	return stream;
}

export function isExcludedFromContext(message: AgentMessage): boolean {
	return "excludeFromContext" in message && message.excludeFromContext === true;
}

export function lastContextIndex(messages: readonly AgentMessage[]): number {
	let i = messages.length - 1;
	while (i >= 0 && isExcludedFromContext(messages[i])) i--;
	return i;
}

export function lastContextMessage(messages: readonly AgentMessage[]): AgentMessage | undefined {
	return messages[lastContextIndex(messages)];
}

export function unpairedToolCallTail(messages: readonly AgentMessage[]): AssistantMessage | undefined {
	const tail = messages[messages.length - 1];
	if (tail?.role !== "assistant" || (tail.stopReason !== "toolUse" && tail.stopReason !== "stop")) return undefined;
	return runnableToolCalls(tail).length > 0 ? tail : undefined;
}

export function agentLoopContinue(
	context: AgentContext,
	config: AgentLoopConfig,
	signal?: AbortSignal,
	streamFn?: StreamFn,
): EventStream<AgentEvent, AgentMessage[]> {
	if (context.messages.length === 0) throw new Error("Cannot continue: no messages in context");
	const tail = context.messages[context.messages.length - 1];
	if (tail.role === "assistant" && !unpairedToolCallTail(context.messages)) {
		throw new Error("Cannot continue from message role: assistant");
	}
	const stream = createAgentStream();
	(async () => {
		try {
			const currentContext: AgentContext = { ...context, messages: [...context.messages] };
			// Resume an unpaired tool_use tail before accepting steering; injecting
			// between tool_use blocks and their results breaks the provider's pairing invariant.
			const resumeTail = unpairedToolCallTail(currentContext.messages);
			stream.push(
				resumeTail
					? {
							type: "agent_start",
							resumedToolCallIds: resumeTail.content.flatMap(b => (b.type === "toolCall" ? [b.id] : [])),
						}
					: { type: "agent_start" },
			);
			await runLoop(currentContext, [], config, signal, stream, streamFn);
		} catch (err) {
			stream.fail(err);
		}
	})();
	return stream;
}

function wrapDetailed(
	config: AgentLoopConfig,
	start: (wired: AgentLoopConfig) => EventStream<AgentEvent, AgentMessage[]>,
) {
	let captured: { summary: AgentRunSummary; coverage: AgentRunCoverage } | undefined;
	const userHook = config.telemetry?.onRunEnd;
	const stream = start({
		...config,
		telemetry: {
			...config.telemetry,
			onRunEnd: (summary, coverage) => {
				captured = { summary, coverage };
				userHook?.(summary, coverage);
			},
		},
	});
	return {
		stream,
		detailed: async (): Promise<AgentLoopDetailedResult> => ({
			messages: await stream.result(),
			telemetry: captured?.summary,
			coverage: captured?.coverage,
		}),
	};
}

export function agentLoopDetailed(
	prompts: AgentMessage[],
	context: AgentContext,
	config: AgentLoopConfig,
	signal?: AbortSignal,
	streamFn?: StreamFn,
) {
	return wrapDetailed(config, wired => agentLoop(prompts, context, wired, signal, streamFn));
}

export function agentLoopContinueDetailed(
	context: AgentContext,
	config: AgentLoopConfig,
	signal?: AbortSignal,
	streamFn?: StreamFn,
) {
	return wrapDetailed(config, wired => agentLoopContinue(context, wired, signal, streamFn));
}

function buildAgentEndEvent(
	messages: AgentMessage[],
	telemetry: AgentTelemetry | undefined,
	stepCount: number,
): Extract<AgentEvent, { type: "agent_end" }> {
	if (!telemetry) return { type: "agent_end", messages };
	const snapshot = telemetry.collector.snapshot({ stepCount });
	if (telemetry.collector.markRunEnded()) fireOnRunEnd(telemetry, snapshot.summary, snapshot.coverage);
	return { type: "agent_end", messages, telemetry: snapshot.summary, coverage: snapshot.coverage };
}

function endAgentStream(
	stream: EventStream<AgentEvent, AgentMessage[]>,
	newMessages: AgentMessage[],
	telemetry: AgentTelemetry | undefined,
	stepCount: number,
): void {
	stream.push(buildAgentEndEvent(newMessages, telemetry, stepCount));
	stream.end(newMessages);
}

async function emitTurnEnd(
	stream: EventStream<AgentEvent, AgentMessage[]>,
	currentContext: AgentContext,
	message: AgentMessage,
	toolResults: ToolResultMessage[],
	config: AgentLoopConfig,
	signal?: AbortSignal,
	context?: Omit<AgentTurnEndContext, "message" | "toolResults">,
	runHookOnAbortedMessage = false,
): Promise<void> {
	stream.push({ type: "turn_end", message, toolResults });
	config.onTurnEndEmitted?.();
	const terminalYield = signal?.reason === TERMINAL_TOOL_RESULT_ABORT_REASON;
	const badStop = message.role === "assistant" && (message.stopReason === "aborted" || message.stopReason === "error");
	if ((signal?.aborted && !terminalYield) || (badStop && !runHookOnAbortedMessage)) return;
	await config.onTurnEnd?.(currentContext.messages, terminalYield ? undefined : signal, {
		message,
		toolResults,
		additionalMessages: [],
		willContinue: false,
		...context,
	});
}

export function normalizeMessagesForProvider(
	messages: Context["messages"],
	model: AgentLoopConfig["model"],
): Context["messages"] {
	const compat = model.api === "openai-completions" ? model.compat : undefined;
	if (!compat || !("stripThinkingHistory" in compat) || compat.stripThinkingHistory !== true) return messages;
	const hasThinking = messages.some(
		m => m.role === "assistant" && Array.isArray(m.content) && m.content.some(b => b.type === "thinking"),
	);
	if (!hasThinking) return messages;
	return messages.map(m => {
		if (m.role !== "assistant" || !Array.isArray(m.content)) return m;
		const filtered = m.content.filter(b => b.type !== "thinking");
		return filtered.length === m.content.length ? m : { ...m, content: filtered };
	});
}

const INTENT_STAMPS = { require: new Map<string, symbol>(), optional: new Map<string, symbol>() } as const;
const schemaHasIntentCache = new WeakMap<object, boolean>();

function cachedSchemaHasIntent(wire: unknown): boolean {
	if (!wire || typeof wire !== "object") return false;
	const hit = schemaHasIntentCache.get(wire);
	if (hit !== undefined) return hit;
	const defined = schemaDefinesProperty(wire, INTENT_FIELD);
	schemaHasIntentCache.set(wire, defined);
	return defined;
}

function memoizedInjectIntentIntoSchema(
	schema: Record<string, unknown>,
	mode: "require" | "optional",
	description: string | undefined,
): unknown {
	const stamps = INTENT_STAMPS[mode];
	const variant = description ?? "";
	let key = stamps.get(variant);
	if (!key) {
		key = Symbol(`intent:${mode}`);
		stamps.set(variant, key);
	}
	return stamp(schema, key, host => injectIntentIntoSchema(host, mode, description));
}

function injectIntentIntoSchema(
	schema: unknown,
	mode: "require" | "optional",
	description: string | undefined,
): unknown {
	if (!isPlainObj(schema)) return schema;
	const hasOwnProps = isPlainObj(schema.properties);
	if (!hasOwnProps) {
		for (const key of INTENT_SCHEMA_UNION_KEYS) {
			if (Array.isArray(schema[key])) {
				return { ...schema, [key]: schema[key].map(v => injectIntentIntoSchema(v, mode, description)) };
			}
		}
	}
	const properties = hasOwnProps ? (schema.properties as Record<string, unknown>) : {};
	const required = Array.isArray(schema.required)
		? schema.required.filter((i): i is string => typeof i === "string")
		: [];
	if (INTENT_FIELD in properties) {
		const { [INTENT_FIELD]: intentProp, ...rest } = properties;
		const needsReorder = Object.keys(properties)[0] !== INTENT_FIELD;
		const needsRequired = mode === "require" && !required.includes(INTENT_FIELD);
		if (!needsReorder && !needsRequired) return schema;
		return {
			...schema,
			...(needsReorder ? { properties: { [INTENT_FIELD]: intentProp, ...rest } } : {}),
			...(needsRequired ? { required: [...required, INTENT_FIELD] } : {}),
		};
	}
	return {
		...schema,
		properties: {
			[INTENT_FIELD]: description === undefined ? { type: "string" } : { type: "string", description },
			...properties,
		},
		...(mode === "require" ? { required: [...required, INTENT_FIELD] } : {}),
	};
}

function toolSpec(t: AgentTool, parameters: TSchema, description: string): Tool {
	const spec: Tool = { name: t.name, description, parameters };
	if (t.strict !== undefined) spec.strict = t.strict;
	if (t.deferLoading !== undefined) spec.deferLoading = t.deferLoading;
	if (t.customFormat !== undefined) spec.customFormat = t.customFormat;
	if (t.customWireName !== undefined) spec.customWireName = t.customWireName;
	if (t.native !== undefined) spec.native = t.native;
	if (t.examples !== undefined) spec.examples = t.examples;
	return spec;
}

export function normalizeTools(tools: AgentContext["tools"], options: NormalizeToolsOptions): Context["tools"] {
	if (!tools) return undefined;
	const prune = options.pruneDescriptions === true;
	const injectIntent = options.injectIntent && Bun.env.PI_NO_INTENT !== "1";
	const intentDesc = Bun.env.PI_INTENT_DESC || options.intentDescription || DEFAULT_INTENT_FIELD_DESCRIPTION;
	const out = new Array<Tool>(tools.length);
	for (let i = 0; i < tools.length; i++) {
		const t = tools[i]!;
		const intentMode =
			typeof t.intent === "function"
				? "omit"
				: t.intent === "optional" || t.intent === "omit"
					? t.intent
					: "require";
		const wire = toolWireSchema(t);
		const doInject = injectIntent && intentMode !== "omit" && !cachedSchemaHasIntent(wire);
		if (prune) {
			const stripped = stripSchemaDescriptions(wire);
			const parameters = (
				doInject ? memoizedInjectIntentIntoSchema(stripped, intentMode, undefined) : stripped
			) as TSchema;
			out[i] = toolSpec(t, parameters, "");
			continue;
		}
		const parameters = (doInject ? memoizedInjectIntentIntoSchema(wire, intentMode, intentDesc) : wire) as TSchema;
		const baseDesc = t.description ?? "";
		const examples =
			t.examples && t.examples.length > 0
				? renderToolExamples({ ...t, parameters }, doInject ? INTENT_FIELD : undefined)
				: "";
		const finalDesc = examples ? `${baseDesc}\n\n${examples}` : baseDesc;
		out[i] = toolSpec(
			t,
			parameters,
			options.inheritedDescriptions ? options.inheritedDescriptions.resolve(t.name, finalDesc) : finalDesc,
		);
	}
	return out;
}

export function extractIntent(args: Record<string, unknown>): {
	intent?: string;
	strippedArgs: Record<string, unknown>;
} {
	if (!(INTENT_FIELD in args)) return { strippedArgs: { ...args } };
	const { [INTENT_FIELD]: intent, ...strippedArgs } = args;
	if (typeof intent !== "string") return { strippedArgs };
	const trimmed = intent
		.trim()
		.replace(/\s*\.+$/, "")
		.trim();
	return { intent: trimmed.length > 0 ? trimmed : undefined, strippedArgs };
}

function isDeadlineExceeded(deadline: number | undefined): boolean {
	return deadline !== undefined && Date.now() >= deadline;
}

function injectAdditionalContext(
	currentContext: AgentContext,
	newMessages: AgentMessage[],
	stream: EventStream<AgentEvent, AgentMessage[]>,
	text: string | undefined,
): AgentMessage | undefined {
	if (text === undefined) return undefined;
	const msg = createAdditionalContextMessage(text);
	currentContext.messages.push(msg);
	newMessages.push(msg);
	emitMessage(stream, msg);
	return msg;
}

function discardAsides(messages: readonly AgentMessage[], error: Error): void {
	for (const message of messages) {
		try {
			(message as CommittableAsideMessage)[ASIDE_MESSAGE_DISCARD]?.(error);
		} catch (discardError) {
			logger.error("Aside discard hook threw", { error: discardError });
		}
	}
}

function resolveAsides(entries: AsideMessage[] | undefined): AgentMessage[] {
	if (!entries?.length) return [];
	const out: AgentMessage[] = [];
	try {
		for (const entry of entries) {
			const message = typeof entry === "function" ? entry() : entry;
			if (message) out.push(message);
		}
	} catch (error) {
		discardAsides(out, toError(error));
		throw error;
	}
	return out;
}

function pushSyntheticResults(
	toolCalls: AssistantToolCallBlock[],
	reason: "aborted" | "error" | "skipped" | "length",
	context: AgentContext,
	newMessages: AgentMessage[],
	toolResults: ToolResultMessage[],
	stream: EventStream<AgentEvent, AgentMessage[]>,
	config: AgentLoopConfig,
	telemetry: AgentTelemetry | undefined,
	statusFor: (call: AssistantToolCallBlock) => "aborted" | "error" | "skipped",
	messageFor: (call: AssistantToolCallBlock) => string | undefined,
): void {
	for (const call of toolCalls) {
		const result = createAbortedToolResult(call, stream, reason, messageFor(call), config.transformToolResult);
		context.messages.push(result);
		newMessages.push(result);
		toolResults.push(result);
		if (telemetry)
			recordSkippedTool(telemetry, { toolCallId: call.id, toolName: call.name, status: statusFor(call) });
	}
}

async function runLoop(
	currentContext: AgentContext,
	newMessages: AgentMessage[],
	config: AgentLoopConfig,
	signal: AbortSignal | undefined,
	stream: EventStream<AgentEvent, AgentMessage[]>,
	streamFn?: StreamFn,
	initialMessages: AgentMessage[] = [],
): Promise<void> {
	const telemetry = config.telemetry ? resolveTelemetry(config.telemetry, config.sessionId) : undefined;
	const invokeAgentSpan = telemetry ? startInvokeAgentSpan(telemetry, config.model) : undefined;
	const stepCounter = { count: 0 };
	let caughtError: unknown;
	try {
		const run = () =>
			runLoopBody(
				currentContext,
				newMessages,
				config,
				signal,
				stream,
				telemetry,
				invokeAgentSpan,
				stepCounter,
				initialMessages,
				streamFn,
			);
		await (invokeAgentSpan ? runInActiveSpan(invokeAgentSpan, run) : run());
	} catch (err) {
		caughtError = err;
		throw err;
	} finally {
		if (invokeAgentSpan)
			finishInvokeAgentSpan(telemetry, invokeAgentSpan, { stepCount: stepCounter.count, errorObject: caughtError });
	}
}

async function runLoopBody(
	currentContext: AgentContext,
	newMessages: AgentMessage[],
	config: AgentLoopConfig,
	signal: AbortSignal | undefined,
	stream: EventStream<AgentEvent, AgentMessage[]>,
	telemetry: AgentTelemetry | undefined,
	invokeAgentSpan: Span | undefined,
	stepCounter: { count: number },
	initialMessages: AgentMessage[],
	streamFn?: StreamFn,
): Promise<void> {
	let deadlineTimer: Timer | undefined;
	if (config.deadline !== undefined) {
		const deadline = config.deadline;
		const ac = new AbortController();
		const reason = new DOMException("Deadline exceeded", "TimeoutError");
		// Slice waits below 2^31-1 ms so long deadlines never overflow into ~1 ms aborts.
		const arm = () => {
			const delay = deadline - Date.now();
			if (delay <= 0) ac.abort(reason);
			else deadlineTimer = setTimeout(arm, Math.min(delay, MAX_TIMER_MS));
		};
		arm();
		signal = signal ? AbortSignal.any([signal, ac.signal]) : ac.signal;
	}

	const softState = config.softToolRequirementState ?? { escalations: 0 };
	let preserveSoftState = false;
	let pendingMessages: AgentMessage[] = [];
	let deliveryLaps: Laps | undefined = new Laps();
	let liveAccepted: AgentMessage[] = [];
	let liveDeferred: AgentMessage[] = [];

	const emitInputs = (messages: readonly AgentMessage[]) => {
		for (const msg of messages) emitMessage(stream, msg);
	};
	const endAbortedBeforeModel = async (messages: AgentMessage[], turnOpen: boolean): Promise<boolean> => {
		if (!signal?.aborted || !config.isUndeliveredQueuedMessage) return false;
		const undelivered = new Set(messages.filter(m => config.isUndeliveredQueuedMessage?.(m)));
		for (const list of [currentContext.messages, newMessages]) {
			for (let i = list.length - 1; i >= 0; i--) if (undelivered.has(list[i])) list.splice(i, 1);
		}
		if (!turnOpen) stream.push({ type: "turn_start" });
		emitInputs(messages.filter(m => !undelivered.has(m)));
		const aborted = await emitAbortedAssistantMessage(
			null,
			false,
			new Set(),
			currentContext,
			config,
			stream,
			signal,
			"beforeModel",
		);
		newMessages.push(aborted);
		await emitTurnEnd(stream, currentContext, aborted, [], config, signal, { willContinue: false });
		endAgentStream(stream, newMessages, telemetry, stepCounter.count);
		return true;
	};

	try {
		let messagesToEmit = initialMessages.length > 0 ? [...initialMessages] : [];
		if (isDeadlineExceeded(config.deadline)) {
			emitInputs(messagesToEmit);
			endAgentStream(stream, newMessages, telemetry, stepCounter.count);
			return;
		}
		try {
			pendingMessages = signal?.aborted ? [] : (await config.getSteeringMessages?.(signal)) || [];
			deliveryLaps?.lap("steeringMs");
		} catch (error) {
			if (signal?.aborted && (await endAbortedBeforeModel(messagesToEmit, false))) return;
			stream.push({ type: "turn_start" });
			emitInputs(messagesToEmit);
			throw error;
		}

		let harmonyRetryAttempt = 0;
		let harmonyTruncateResumeCount = 0;
		let pausedTurnContinuations = 0;
		let dsmlLeakNudges = 0;
		let hostToolChoice: ToolChoice | undefined;
		let softRequiredTool: string | undefined;
		let softSatisfies: SoftToolRequirement["satisfies"];
		let softUnsatisfiedNotice: SoftToolRequirement["unsatisfiedNotice"];
		let directiveResolved = false;
		let turnOpen = false;

		// Resume an unpaired tool_use tail before accepting steering; injecting
		// between tool_use blocks and their results breaks the provider's pairing invariant.
		const resumeTail = unpairedToolCallTail(currentContext.messages);
		if (resumeTail) {
			stream.push({ type: "turn_start" });
			emitInputs(messagesToEmit);
			messagesToEmit = [];
			const exec = await executeToolCalls(
				currentContext,
				resumeTail,
				signal,
				stream,
				config,
				telemetry,
				invokeAgentSpan,
				[],
			);
			for (const r of exec.toolResults) {
				currentContext.messages.push(r);
				newMessages.push(r);
			}
			const ctxMsg = injectAdditionalContext(currentContext, newMessages, stream, exec.additionalContext);
			await emitTurnEnd(stream, currentContext, resumeTail, exec.toolResults, config, signal, {
				willContinue: !isDeadlineExceeded(config.deadline),
				unresolvedToolCallIds: exec.unresolvedToolCallIds,
				...(ctxMsg ? { additionalMessages: [ctxMsg] } : {}),
			});
			deliveryLaps?.lap("resumedToolsMs");
			if (signal?.reason === TERMINAL_TOOL_RESULT_ABORT_REASON) {
				endAgentStream(stream, newMessages, telemetry, stepCounter.count);
				return;
			}
		}

		while (true) {
			let hasMoreToolCalls = true;
			while (hasMoreToolCalls || pendingMessages.length > 0) {
				if (isDeadlineExceeded(config.deadline)) {
					emitInputs(messagesToEmit);
					endAgentStream(stream, newMessages, telemetry, stepCounter.count);
					return;
				}
				if (agentPauseGate.paused) {
					await waitForProcessPause(config, signal);
					deliveryLaps?.lap("pausedMs");
				}
				let laps = deliveryLaps;
				deliveryLaps = undefined;
				const turnMessages = messagesToEmit;
				messagesToEmit = [];
				for (const msg of pendingMessages) {
					currentContext.messages.push(msg);
					newMessages.push(msg);
					turnMessages.push(msg);
					(msg as CommittableAsideMessage)[ASIDE_MESSAGE_COMMIT]?.();
				}
				pendingMessages = [];

				const emitTurnInputs = () => {
					if (laps) {
						laps.lap("requestSetupMs");
						logger.debug("Input reached its model request", { count: turnMessages.length, ...laps.record() });
						laps = undefined;
					}
					emitInputs(
						signal?.aborted && config.isUndeliveredQueuedMessage
							? turnMessages.filter(m => !config.isUndeliveredQueuedMessage?.(m))
							: turnMessages,
					);
				};

				let prepared: PreparedProviderCall;
				let gateResult: AgentPreModelCallResult;
				try {
					if (config.syncContextBeforeModelCall) await config.syncContextBeforeModelCall(currentContext, signal);
					laps?.lap("syncContextMs");
					if (signal?.aborted && (await endAbortedBeforeModel(turnMessages, turnOpen))) return;
					if (!directiveResolved) {
						const directive = signal?.aborted ? undefined : config.getToolChoice?.();
						const isSoft = isSoftToolRequirement(directive);
						const softReq = isSoft ? directive : undefined;
						hostToolChoice = directive === undefined || isSoft ? undefined : directive;
						softRequiredTool = softReq?.toolName;
						softSatisfies = softReq?.satisfies;
						softUnsatisfiedNotice = softReq?.unsatisfiedNotice;
						if (softReq) {
							if (softReq.id !== softState.id) {
								softState.id = softReq.id;
								softState.forcedToolChoice = undefined;
								softState.escalations = 0;
								for (const r of softReq.reminder) {
									currentContext.messages.push(r);
									newMessages.push(r);
									turnMessages.push(r);
								}
							}
						} else {
							softState.id = undefined;
							softState.forcedToolChoice = undefined;
							softState.escalations = 0;
						}
						directiveResolved = true;
					}
					prepared = await prepareProviderCall(currentContext, config, signal);
					laps?.lap("prepareProviderMs");
					if (signal?.aborted && (await endAbortedBeforeModel(turnMessages, turnOpen))) return;
					prepared.liveSteering = openLiveSteering(config, signal, prepared);
					gateResult = (await config.beforeModelCall?.(prepared.context, signal)) || undefined;
					laps?.lap("beforeModelCallMs");
				} catch (error) {
					if (signal?.aborted && (await endAbortedBeforeModel(turnMessages, turnOpen))) return;
					if (!turnOpen) {
						stream.push({ type: "turn_start" });
						emitTurnInputs();
						turnOpen = true;
					}
					throw error;
				}

				if (signal?.aborted && (await endAbortedBeforeModel(turnMessages, turnOpen))) return;
				if (config.beforeModelCall && signal?.aborted) gateResult = { stop: true };
				if (gateResult?.stop) {
					if (gateResult.reason)
						logger.debug("Agent loop stopped before the model call", { reason: gateResult.reason });
					if (!turnOpen && !signal?.aborted) {
						try {
							config.onToolChoiceRejected?.();
						} catch (error) {
							stream.push({ type: "turn_start" });
							emitInputs(turnMessages);
							turnOpen = true;
							throw error;
						}
					}
					emitInputs(turnMessages);
					if (turnOpen) {
						const stopMsg = emptyAssistantMessage(
							prepared.model,
							"aborted",
							gateResult.reason ?? "Stopped before model call",
							[{ type: "text", text: "" }],
						);
						currentContext.messages.push(stopMsg);
						newMessages.push(stopMsg);
						emitMessage(stream, stopMsg);
						await emitTurnEnd(stream, currentContext, stopMsg, [], config, signal, { willContinue: false }, true);
						turnOpen = false;
					}
					preserveSoftState = !signal?.aborted;
					endAgentStream(stream, newMessages, telemetry, stepCounter.count);
					return;
				}

				if (!turnOpen) {
					stream.push({ type: "turn_start" });
					turnOpen = true;
				}
				const canDispatch = (msg: AssistantMessage): boolean => {
					const calls = runnableToolCalls(msg);
					if (
						calls.length === 0 ||
						(msg.stopReason !== "toolUse" && msg.stopReason !== "stop") ||
						isDeadlineExceeded(config.deadline)
					) {
						return false;
					}
					const active =
						softRequiredTool !== undefined && !hardToolChoiceBlocks(config.toolChoice, softRequiredTool);
					return !active || calls.every(c => softSatisfies?.(c) ?? c.name === softRequiredTool);
				};

				let recovered: HarmonyRecoveredToolCall | undefined;
				let message: AssistantMessage;
				let inputsEmitted = false;
				try {
					if (agentPauseGate.paused) await waitForProcessPause(config, signal);
					message = await streamAssistantResponse(
						currentContext,
						config,
						signal,
						stream,
						telemetry,
						invokeAgentSpan,
						stepCounter,
						streamFn,
						harmonyRetryAttempt,
						hostToolChoice,
						softState.forcedToolChoice,
						prepared,
						() => {
							if (config.isUndeliveredQueuedMessage) signal?.throwIfAborted();
							emitTurnInputs();
							inputsEmitted = true;
						},
						canDispatch,
					);
					harmonyRetryAttempt = 0;
					harmonyTruncateResumeCount = 0;
				} catch (err) {
					if (!inputsEmitted) {
						if (signal?.aborted && (await endAbortedBeforeModel(turnMessages, turnOpen))) return;
						emitTurnInputs();
					}
					if (!(err instanceof HarmonyLeakInterruption)) throw err;
					if (err.recovered) {
						if (harmonyTruncateResumeCount >= 2) {
							await emitHarmonyAudit(config, err, "escalated", harmonyRetryAttempt);
							throw new Error(
								`GPT-5 Harmony leak recurred after truncate-and-resume recovery (${signalListLabel(err.detection.signals)}).`,
							);
						}
						harmonyTruncateResumeCount++;
						recovered = err.recovered;
						message = recovered.message;
						await emitHarmonyAudit(config, err, "truncate_resume", harmonyRetryAttempt);
						harmonyRetryAttempt = 0;
					} else {
						if (harmonyRetryAttempt >= 2) {
							await emitHarmonyAudit(config, err, "escalated", harmonyRetryAttempt);
							throw new Error(
								`GPT-5 Harmony leak persisted after ${harmonyRetryAttempt} retries (${signalListLabel(err.detection.signals)}).`,
							);
						}
						await emitHarmonyAudit(config, err, "abort_retry", harmonyRetryAttempt);
						harmonyRetryAttempt++;
						continue;
					}
				} finally {
					if (prepared.liveSteering) {
						liveAccepted.push(...prepared.liveSteering.accepted);
						liveDeferred.push(...prepared.liveSteering.deferred);
					}
				}

				if (recovered) {
					ensureUniqueToolCallIds(message, toolCallIdsDispatchedUnder(currentContext));
					message = snapshotAssistantMessage(message);
					if (!signal?.aborted && canDispatch(message)) {
						preparedDispatchByMessage.set(
							message,
							await prepareToolCallDispatch(message, currentContext, config, signal),
						);
					}
					await config.redactToolCalls?.(message);
					currentContext.messages.push(message);
					emitMessage(stream, snapshotAssistantMessage(message));
				}
				newMessages.push(message);
				softState.forcedToolChoice = undefined;
				directiveResolved = false;

				const toolCalls = runnableToolCalls(message);
				if (message.stopReason === "error" || message.stopReason === "aborted") {
					const scoped = toolScopedAbortReason(signal);
					const abortMsgs =
						message.toolCallAbortMessages ?? (scoped ? buildToolCallAbortMessages(message, scoped) : undefined);
					const toolResults: ToolResultMessage[] = [];
					const status = message.stopReason === "aborted" ? "aborted" : "error";
					pushSyntheticResults(
						toolCalls,
						message.stopReason,
						currentContext,
						newMessages,
						toolResults,
						stream,
						config,
						telemetry,
						() => status,
						c => abortMsgs?.[c.id] ?? message.errorMessage,
					);
					await emitTurnEnd(stream, currentContext, message, toolResults, config, signal, { willContinue: false });
					turnOpen = false;
					endAgentStream(stream, newMessages, telemetry, stepCounter.count);
					return;
				}

				const deadlinePassed = isDeadlineExceeded(config.deadline);
				hasMoreToolCalls =
					(message.stopReason === "toolUse" || message.stopReason === "stop") &&
					toolCalls.length > 0 &&
					!deadlinePassed;
				const softGateActive =
					softRequiredTool !== undefined && !hardToolChoiceBlocks(config.toolChoice, softRequiredTool);
				const softNonCompliant =
					softGateActive &&
					(toolCalls.length === 0 || !toolCalls.every(c => softSatisfies?.(c) ?? c.name === softRequiredTool));
				const toolResults: ToolResultMessage[] = [];
				const additionalMessages: AgentMessage[] = [];
				let unresolvedToolCallIds: string[] | undefined;

				if (softNonCompliant && softRequiredTool !== undefined) {
					SpeculativeOperationCoordinator.discardForMessage(message, "soft tool requirement deferred execution");
					pushSyntheticResults(
						toolCalls,
						"skipped",
						currentContext,
						newMessages,
						toolResults,
						stream,
						config,
						telemetry,
						() => "skipped",
						c =>
							(c.name === softRequiredTool && softSatisfies?.(c) === false
								? softUnsatisfiedNotice?.(c)
								: undefined) ??
							`Not executed: call the \`${softRequiredTool}\` tool to resolve the pending action before using other tools.`,
					);
					if (softState.escalations >= MAX_SOFT_TOOL_ESCALATIONS) {
						throw new AgentLoopError(
							`Soft tool requirement '${softRequiredTool}' was not satisfied after ${MAX_SOFT_TOOL_ESCALATIONS} forced turns; aborting to avoid an unbounded force loop.`,
						);
					}
					softState.forcedToolChoice = { type: "tool", name: softRequiredTool };
					softState.escalations++;
					hasMoreToolCalls = true;
				} else if (hasMoreToolCalls) {
					const exec = await executeToolCalls(
						currentContext,
						message,
						signal,
						stream,
						config,
						telemetry,
						invokeAgentSpan,
						liveAccepted.length || liveDeferred.length ? [...liveAccepted, ...liveDeferred] : [],
					);
					toolResults.push(...exec.toolResults);
					unresolvedToolCallIds = exec.unresolvedToolCallIds;
					for (const r of toolResults) {
						currentContext.messages.push(r);
						newMessages.push(r);
					}
					const injected = injectAdditionalContext(currentContext, newMessages, stream, exec.additionalContext);
					if (injected) additionalMessages.push(injected);
				} else if (toolCalls.length > 0) {
					SpeculativeOperationCoordinator.discardForMessage(
						message,
						deadlinePassed ? "deadline exceeded before dispatch" : "final message was not runnable",
					);
					const skipReason = deadlinePassed ? "aborted" : message.stopReason === "length" ? "length" : "skipped";
					const skipStatus = deadlinePassed ? "aborted" : "skipped";
					pushSyntheticResults(
						toolCalls,
						skipReason,
						currentContext,
						newMessages,
						toolResults,
						stream,
						config,
						telemetry,
						() => skipStatus,
						() => (deadlinePassed ? "Deadline exceeded" : undefined),
					);
					if (message.stopReason === "length" && toolResults.length > 0 && !deadlinePassed)
						hasMoreToolCalls = true;
				}

				if (signal?.reason === TERMINAL_TOOL_RESULT_ABORT_REASON) hasMoreToolCalls = false;
				if (toolCalls.length > 0) {
					pausedTurnContinuations = 0;
					dsmlLeakNudges = 0;
				} else if (!hasMoreToolCalls && message.stopReason === "stop") {
					if (
						message.stopDetails?.type === "pause_turn" &&
						pausedTurnContinuations < MAX_PAUSED_TURN_CONTINUATIONS
					) {
						pausedTurnContinuations++;
						hasMoreToolCalls = true;
					} else if (dsmlLeakMessages.has(message) && dsmlLeakNudges < MAX_DSML_LEAK_NUDGES) {
						const nudge = injectAdditionalContext(currentContext, newMessages, stream, dsmlToolCallLeakPrompt);
						if (nudge) additionalMessages.push(nudge);
						dsmlLeakNudges++;
						hasMoreToolCalls = true;
					}
				}

				await emitTurnEnd(stream, currentContext, message, toolResults, config, signal, {
					additionalMessages,
					willContinue: hasMoreToolCalls && !isDeadlineExceeded(config.deadline),
					unresolvedToolCallIds,
				});
				turnOpen = false;
				if (isDeadlineExceeded(config.deadline)) {
					endAgentStream(stream, newMessages, telemetry, stepCounter.count);
					return;
				}

				const live = signal?.aborted
					? []
					: liveAccepted.length || liveDeferred.length
						? [...liveAccepted, ...liveDeferred]
						: [];
				const liveReachedModel = !signal?.aborted && liveAccepted.length > 0;
				if (liveReachedModel) {
					for (const m of liveAccepted) if (m.role === "user") m.liveSteered = true;
				}
				liveAccepted = [];
				liveDeferred = [];
				if (liveReachedModel) {
					pendingMessages = live;
				} else {
					const steeringLaps = new Laps();
					const steered = signal?.aborted ? [] : (await config.getSteeringMessages?.(signal)) || [];
					const steering = live.length ? [...live, ...steered] : steered;
					steeringLaps.lap("steeringMs");
					if (steering.length > 0) deliveryLaps = steeringLaps;
					if (hasMoreToolCalls) {
						const asides = signal?.aborted ? [] : resolveAsides(await config.getAsideMessages?.("work"));
						steeringLaps.lap("asidesMs");
						pendingMessages = asides.length > 0 ? [...steering, ...asides] : steering;
					} else {
						// Leave stop-boundary asides for the yield drain so they batch with follow-ups.
						pendingMessages = steering;
					}
				}
			}

			if (isDeadlineExceeded(config.deadline)) {
				endAgentStream(stream, newMessages, telemetry, stepCounter.count);
				return;
			}
			const yieldLaps = new Laps();
			await config.onBeforeYield?.();
			yieldLaps.lap("beforeYieldMs");
			if (isDeadlineExceeded(config.deadline)) {
				endAgentStream(stream, newMessages, telemetry, stepCounter.count);
				return;
			}
			const lateSteering = signal?.aborted ? [] : (await config.getSteeringMessages?.(signal)) || [];
			yieldLaps.lap("steeringMs");
			const asideMessages = signal?.aborted ? [] : resolveAsides(await config.getAsideMessages?.("stop"));
			yieldLaps.lap("asidesMs");
			const followUpMessages = signal?.aborted ? [] : (await config.getFollowUpMessages?.(signal)) || [];
			yieldLaps.lap("followUpMs");
			if (lateSteering.length > 0 || asideMessages.length > 0 || followUpMessages.length > 0) {
				pendingMessages = [...lateSteering, ...asideMessages, ...followUpMessages];
				if (lateSteering.length > 0 || followUpMessages.length > 0) deliveryLaps = yieldLaps;
				continue;
			}
			break;
		}
		endAgentStream(stream, newMessages, telemetry, stepCounter.count);
	} finally {
		discardAsides(pendingMessages, new Error("Aside message was not committed before the agent loop ended"));
		if (!preserveSoftState) {
			softState.id = undefined;
			softState.forcedToolChoice = undefined;
			softState.escalations = 0;
		}
		if (deadlineTimer) clearTimeout(deadlineTimer);
	}
}

async function emitHarmonyAudit(
	config: AgentLoopConfig,
	interruption: HarmonyLeakInterruption,
	action: "truncate_resume" | "abort_retry" | "escalated",
	retryN: number,
): Promise<void> {
	await config.onHarmonyLeak?.(
		createHarmonyAuditEvent({
			action,
			detection: interruption.detection,
			model: config.getModel?.() ?? config.model,
			retryN,
			removed: interruption.removed,
		}),
	);
}

interface PreparedProviderCall {
	model: Model;
	context: Context;
	promptToolWireTools: Context["tools"];
	ownedDialect: Dialect | undefined;
	liveSteering?: LiveSteeringChannel;
}

export function steeringQueueState(messages: readonly AgentMessage[], count = messages.length): SteeringQueueState {
	if (count === 0) return { queued: false };
	let hasAgent = false;
	for (let i = 0; i < count; i++) {
		const m = messages[i];
		const attribution = "attribution" in m ? m.attribution : undefined;
		if (attribution === "user") return { queued: true, source: "user" };
		if ("role" in m && m.role === "user") {
			if (attribution !== "agent") return { queued: true, source: "user" };
			hasAgent = true;
		}
	}
	return { queued: true, source: hasAgent ? "agent" : "system" };
}

function openLiveSteering(
	config: AgentLoopConfig,
	loopSignal: AbortSignal | undefined,
	prepared: PreparedProviderCall,
): LiveSteeringChannel | undefined {
	const { getSteeringMessages, waitForSteeringMessages } = config;
	if (!getSteeringMessages || !waitForSteeringMessages || prepared.ownedDialect) return undefined;
	const bound = (signal: AbortSignal) => (loopSignal ? AbortSignal.any([signal, loopSignal]) : signal);
	return new LiveSteeringChannel({
		wait: signal => waitForSteeringMessages(bound(signal)),
		take: async signal => {
			const messages = await getSteeringMessages(bound(signal));
			if (messages.length > 0) config.onLiveSteeringTaken?.(messages);
			return messages;
		},
		toProvider: async (messages, signal) => {
			const transformed = config.transformContext
				? await config.transformContext(messages, bound(signal))
				: messages;
			const converted = normalizeMessagesForProvider(
				await config.convertToLlm(transformed, prepared.model),
				prepared.model,
			);
			const userMessages: UserMessage[] = [];
			for (const msg of converted) {
				if (msg.role !== "user") return undefined;
				if (typeof msg.content !== "string" && msg.content.some(p => p.type === "image")) return undefined;
				userMessages.push(msg);
			}
			return userMessages.length > 0 ? userMessages : undefined;
		},
	});
}

async function prepareProviderCall(
	context: AgentContext,
	config: AgentLoopConfig,
	signal: AbortSignal | undefined,
): Promise<PreparedProviderCall> {
	const model = config.getModel?.() ?? config.model;
	const prune = config.getPruneToolDescriptions?.() ?? !!config.pruneToolDescriptions;
	const messages = config.transformContext
		? await config.transformContext(context.messages, signal)
		: context.messages;
	const normalizedMessages = normalizeMessagesForProvider(await config.convertToLlm(messages, model), model);
	const ownedDialect =
		(config.getDialect ? config.getDialect(model) : config.dialect) ?? resolveOwnedDialectFromEnv(Bun.env.PI_DIALECT);
	const toolOptions: NormalizeToolsOptions = {
		injectIntent: !!config.intentTracing,
		intentDescription: config.intentDescription,
		pruneDescriptions: prune && !ownedDialect,
		inheritedDescriptions: config.inheritedToolDescriptions,
	};
	let llmContext: Context;
	if (config.appendOnlyContext) {
		config.appendOnlyContext.syncMessages(normalizedMessages);
		llmContext = config.appendOnlyContext.build(context, {
			intentTracing: toolOptions.injectIntent,
			intentDescription: toolOptions.intentDescription,
			pruneToolDescriptions: toolOptions.pruneDescriptions,
			inheritedToolDescriptions: toolOptions.inheritedDescriptions,
		});
	} else {
		llmContext = {
			systemPrompt: context.systemPrompt,
			messages: normalizedMessages,
			tools: normalizeTools(context.tools, toolOptions),
		};
	}
	if (config.sentToolDefinitions) {
		llmContext = config.sentToolDefinitions.withInactiveTools(
			llmContext,
			normalizeTools(context.standbyTools, toolOptions),
		);
	}
	if (config.transformProviderContext) llmContext = await config.transformProviderContext(llmContext, model, signal);
	let promptToolWireTools: Context["tools"];
	if (ownedDialect && llmContext.tools?.length) {
		promptToolWireTools = llmContext.tools;
		llmContext = {
			...llmContext,
			systemPrompt: [...(llmContext.systemPrompt ?? []), renderInbandToolPrompt(promptToolWireTools, ownedDialect)],
			messages: encodeInbandToolHistory(llmContext.messages, ownedDialect, promptToolWireTools),
			tools: undefined,
		};
	}
	if (config.sentToolDefinitions) {
		if (llmContext.tools) config.sentToolDefinitions.record(llmContext.tools);
		if (llmContext.inactiveTools) config.sentToolDefinitions.record(llmContext.inactiveTools);
		llmContext = config.sentToolDefinitions.withInactiveTools(llmContext, llmContext.inactiveTools);
	}
	return { model, context: llmContext, promptToolWireTools, ownedDialect };
}

async function streamAssistantResponse(
	context: AgentContext,
	config: AgentLoopConfig,
	signal: AbortSignal | undefined,
	stream: EventStream<AgentEvent, AgentMessage[]>,
	telemetry: AgentTelemetry | undefined,
	invokeAgentSpan: Span | undefined,
	stepCounter: { count: number },
	streamFn?: StreamFn,
	harmonyRetryAttempt = 0,
	hostToolChoice?: ToolChoice,
	forcedToolChoice?: ToolChoice,
	prepared?: PreparedProviderCall,
	onProviderStart?: () => void,
	canDispatchFinalToolCalls?: (message: AssistantMessage) => boolean,
): Promise<AssistantMessage> {
	const providerCall = prepared ?? (await prepareProviderCall(context, config, signal));
	const { model, context: llmContext, promptToolWireTools, ownedDialect } = providerCall;
	const streamFunction = streamFn || streamSimple;
	const effectiveServiceTier = config.getServiceTier ? config.getServiceTier(model) : config.serviceTier;
	const harmonyMitigation = isHarmonyLeakMitigationTarget(model);
	const dsmlRecovery = isDsmlLeakRecoveryTarget(model);
	const harmonyAbort = harmonyMitigation ? new AbortController() : undefined;
	const requestSignal = harmonyAbort
		? signal
			? AbortSignal.any([signal, harmonyAbort.signal])
			: harmonyAbort.signal
		: signal;
	const promptToolAbort = ownedDialect ? new AbortController() : undefined;
	const finalRequestSignal =
		promptToolAbort && requestSignal
			? AbortSignal.any([requestSignal, promptToolAbort.signal])
			: (promptToolAbort?.signal ?? requestSignal);

	const requestApiKey = withRequestServiceTier(
		(config.getApiKey ? await config.getApiKey(model) : undefined) ?? config.apiKey,
		effectiveServiceTier,
	);
	let resolvedCredential: ApiKeyResolution;
	const resolvedApiKey = await resolveApiKeyOnce(requestApiKey, finalRequestSignal, resolved => {
		resolvedCredential = resolved;
	});
	const apiKey = isApiKeyResolver(requestApiKey)
		? seedApiKeyResolver(resolvedCredential ?? resolvedApiKey, requestApiKey)
		: requestApiKey;
	const resolvedMetadata = config.metadataResolver ? config.metadataResolver(model.provider) : config.metadata;
	const effectiveTemperature =
		harmonyRetryAttempt > 0 && config.temperature !== undefined ? config.temperature + 0.05 : config.temperature;
	const effectiveToolChoice = ownedDialect ? undefined : (hostToolChoice ?? forcedToolChoice ?? config.toolChoice);
	const effectiveReasoning = config.getReasoning?.() ?? config.reasoning;
	const effectiveDisableReasoning = config.getDisableReasoning?.() ?? config.disableReasoning;
	const effectiveCwd = config.getCwd?.() ?? config.cwd;

	const chatStepNumber = stepCounter.count++;
	const chatSpan = telemetry
		? startChatSpan(telemetry, model, {
				parent: invokeAgentSpan,
				stepNumber: chatStepNumber,
				request: {
					maxTokens: config.maxTokens,
					temperature: effectiveTemperature,
					topP: config.topP,
					topK: config.topK,
					presencePenalty: config.presencePenalty,
					serviceTier: effectiveServiceTier,
					reasoningEffort: typeof effectiveReasoning === "string" ? effectiveReasoning : undefined,
					toolChoice: effectiveToolChoice,
					tools: llmContext.tools,
					systemPrompt: llmContext.systemPrompt,
					messages: llmContext.messages,
				},
			})
		: undefined;

	let capturedHeaders: Readonly<Record<string, string>> | undefined;
	const userOnResponse = config.onResponse;
	const onResponse: AgentLoopConfig["onResponse"] =
		telemetry || userOnResponse
			? (response, modelInfo) => {
					capturedHeaders = response.headers;
					return userOnResponse?.(response, modelInfo);
				}
			: undefined;

	const cursorResults = config.cursorOnToolResult
		? ([] as { result: ToolResultMessage; additionalContext: string | undefined; pending: Promise<void> }[])
		: undefined;
	const userCursorOnToolResult = config.cursorOnToolResult;
	// Entries are reserved synchronously so concurrent transforms keep arrival order.
	// When the server re-sends a call it already ran (issue #15749), the newer result
	// replaces the earlier one to match the single result the host persists.
	const collectCursorToolResult: AgentLoopConfig["cursorOnToolResult"] =
		userCursorOnToolResult && cursorResults
			? async rawResult => {
					const result = transformToolResultMessage(
						rawResult,
						config.transformToolResult,
						config.sanitizeToolText,
					);
					const superseded = cursorResults.findIndex(e => e.result.toolCallId === result.toolCallId);
					if (superseded >= 0) cursorResults.splice(superseded, 1);
					const additionalContext = (result as ToolResultWithAdditionalContext)[TOOL_RESULT_ADDITIONAL_CONTEXT];
					const { promise: pending, resolve: settle } = Promise.withResolvers<void>();
					const entry = { result, additionalContext, pending };
					cursorResults.push(entry);
					try {
						const settled = await userCursorOnToolResult(result);
						entry.result = transformToolResultMessage(
							settled ?? result,
							config.transformToolResult,
							config.sanitizeToolText,
						);
						return settled ? entry.result : settled;
					} finally {
						settle();
					}
				}
			: undefined;
	const appendCursorResults = async () => {
		await Promise.all(cursorResults ? cursorResults.map(e => e.pending) : []);
		if (!cursorResults || cursorResults.length === 0) return;
		for (const { result } of cursorResults) context.messages.push(result);
		const extra = joinAdditionalContext(cursorResults.map(e => e.additionalContext));
		if (extra !== undefined) context.messages.push(createAdditionalContextMessage(extra));
	};

	const finishChat = async (message: AssistantMessage): Promise<void> => {
		await finishChatSpan(telemetry, chatSpan, message, {
			stepNumber: chatStepNumber,
			modelId: model.id,
			serviceTier: effectiveServiceTier,
			responseHeaders: capturedHeaders,
			baseUrl: model.baseUrl,
		});
	};

	const executeStream = async (): Promise<AssistantMessage> => {
		if (model.api === "cursor-agent" && !config.cursorExecHandlers && config.loadCursorExecHandlers) {
			config.cursorExecHandlers = await config.loadCursorExecHandlers();
		}
		onProviderStart?.();
		let response = await streamFunction(model, llmContext, {
			...config,
			apiKey,
			metadata: resolvedMetadata,
			toolChoice: effectiveToolChoice,
			reasoning: effectiveReasoning,
			disableReasoning: effectiveDisableReasoning,
			temperature: effectiveTemperature,
			serviceTier: effectiveServiceTier,
			cwd: effectiveCwd,
			signal: finalRequestSignal,
			onResponse,
			cursorOnToolResult: collectCursorToolResult,
			liveSteering: providerCall.liveSteering,
		});
		if (promptToolWireTools && ownedDialect) {
			response = wrapInbandToolStream(
				response,
				promptToolWireTools,
				ownedDialect,
				() => promptToolAbort?.abort(),
				config.abortOnFabricatedToolResult ?? true,
			);
		}

		let partialMessage: AssistantMessage | null = null;
		let addedPartial = false;
		let turnSnapshot: AssistantMessage | null = null;
		let openBlocks: Set<number> | undefined;
		const completedToolCallIds = new Set<string>();
		let argStreams: Map<number, { id: string; stream: AgentToolArgStream }> | undefined;
		const speculationCoordinator =
			config.speculativeToolExecution?.enabled === true
				? new SpeculativeOperationCoordinator(config.speculativeToolExecution)
				: undefined;
		const speculationFromStream =
			!config.transformAssistantMessage || config.transformAssistantMessagePreservesToolCalls === true;

		let providerSettled = false;
		let speculationSettled = false;
		let pendingFinal: { raw: AssistantMessage; timedOut: boolean; fromStreamEnd: boolean } | undefined;
		const iterator = response[Symbol.asyncIterator]();

		const finishAborted = async (): Promise<AssistantMessage> => {
			try {
				const cleanup = iterator.return?.();
				if (cleanup) void cleanup.catch(() => {});
			} catch {
				// Provider cleanup errors cannot alter the committed abort.
			}
			await speculationCoordinator?.close("run aborted");
			speculationSettled = true;
			const aborted = await emitAbortedAssistantMessage(
				partialMessage,
				addedPartial,
				completedToolCallIds,
				context,
				config,
				stream,
				requestSignal,
				"streaming",
			);
			await finishChat(aborted);
			return aborted;
		};

		let abortRacePromise: Promise<typeof ABORTED> | undefined;
		let detachAbort: (() => void) | undefined;
		if (requestSignal) {
			if (requestSignal.aborted) return await finishAborted();
			const { promise, resolve } = Promise.withResolvers<typeof ABORTED>();
			const onAbort = () => resolve(ABORTED);
			requestSignal.addEventListener("abort", onAbort, { once: true });
			abortRacePromise = promise;
			detachAbort = () => requestSignal.removeEventListener("abort", onAbort);
		}

		try {
			while (true) {
				let next: IteratorResult<AssistantMessageEvent>;
				if (abortRacePromise) {
					const res = await Promise.race([iterator.next(), abortRacePromise]);
					if (res === ABORTED) return await finishAborted();
					next = res;
				} else {
					next = await iterator.next();
				}
				if (next.done) {
					providerSettled = true;
					break;
				}
				const event = next.value;
				if (event.type === "done" || event.type === "error") {
					const result = await response.result();
					const timedOut =
						result.stopReason === "error" &&
						result.content.length === 0 &&
						AIError.is(result.errorId, AIError.Flag.Timeout) &&
						turnSnapshot !== null &&
						turnSnapshot.content.length > 0;
					pendingFinal = { raw: result, timedOut, fromStreamEnd: false };
					break;
				}
				if (requestSignal?.aborted) return await finishAborted();

				if (event.type === "toolcall_start") {
					const block = event.partial.content[event.contentIndex];
					if (block?.type === "toolCall") {
						const tool = resolveToolForCall(context.tools, block, config.resolveFallbackTool);
						if (tool?.openArgStream) {
							try {
								const s = tool.openArgStream({
									toolCallId: block.id,
									toolName: block.name,
									customWireName: block.customWireName,
									emit: update =>
										stream.push({
											type: "tool_stream_update",
											toolCallId: block.id,
											toolName: block.name,
											update,
										}),
								});
								if (s) (argStreams ??= new Map()).set(event.contentIndex, { id: block.id, stream: s });
							} catch (error) {
								logger.debug("Tool argument stream open failed", { toolCallId: block.id, error });
							}
						}
					}
				} else if (event.type === "toolcall_delta") {
					const entry = argStreams?.get(event.contentIndex);
					if (entry) {
						try {
							entry.stream.push(event.delta);
						} catch (error) {
							logger.debug("Tool argument stream push failed", { toolCallId: entry.id, error });
						}
					}
				} else if (event.type === "toolcall_end") {
					const entry = argStreams?.get(event.contentIndex);
					if (entry) {
						try {
							entry.stream.end(event.toolCall.arguments);
						} catch (error) {
							logger.debug("Tool argument stream end failed", { toolCallId: entry.id, error });
						} finally {
							argStreams!.delete(event.contentIndex);
						}
					}
				}

				if (event.type === "start") {
					partialMessage = event.partial;
					if (addedPartial) {
						context.messages[context.messages.length - 1] = partialMessage;
						completedToolCallIds.clear();
						openBlocks?.clear();
						const snap = snapshotAssistantMessage(partialMessage);
						turnSnapshot = snap;
						stream.push({
							type: "message_update",
							assistantMessageEvent: snapshotAssistantMessageEvent(event, snap),
							message: snap,
						});
					} else {
						context.messages.push(partialMessage);
						addedPartial = true;
						turnSnapshot = snapshotAssistantMessage(partialMessage);
						stream.push({ type: "message_start", message: turnSnapshot });
					}
					continue;
				}
				if (!partialMessage) continue;

				if (event.type === "toolcall_start" && speculationCoordinator && speculationFromStream) {
					const call = event.partial.content[event.contentIndex];
					if (call?.type === "toolCall") {
						const tool = findToolByName(context.tools, call.name);
						try {
							const session = await tool?.speculation?.stream?.open({
								coordinator: speculationCoordinator,
								parentToolCallId: call.id,
							});
							if (session && !speculationCoordinator.registerStreamSession(call.id, session)) {
								await session.discard("stream speculation coordinator rejected session");
							}
						} catch {
							await speculationCoordinator.discardStreamSession(
								call.id,
								"stream speculation policy failed to open",
							);
						}
					}
				} else if (event.type === "toolcall_delta") {
					const call = event.partial.content[event.contentIndex];
					if (call?.type === "toolCall") {
						try {
							await speculationCoordinator?.streamSession(call.id)?.update(call, getStreamingPartialJson(call));
						} catch {
							await speculationCoordinator?.discardStreamSession(call.id, "stream speculation update failed");
						}
					}
				} else if (event.type === "toolcall_end") {
					completedToolCallIds.add(event.toolCall.id);
					try {
						await speculationCoordinator?.streamSession(event.toolCall.id)?.finalize({
							toolCall: event.toolCall,
							args: isPlainObj(event.toolCall.arguments) ? event.toolCall.arguments : {},
						});
					} catch {
						await speculationCoordinator?.discardStreamSession(
							event.toolCall.id,
							"stream speculation finalize failed",
						);
					}
				}
				partialMessage = event.partial;
				context.messages[context.messages.length - 1] = partialMessage;
				config.onAssistantMessageEvent?.(partialMessage, event);
				const contentIndex = (event as { contentIndex?: number }).contentIndex;
				if (contentIndex !== undefined) {
					if (event.type.endsWith("_start")) (openBlocks ??= new Set()).add(contentIndex);
					else if (event.type.endsWith("_end")) openBlocks?.delete(contentIndex);
				}
				// READ-ONLY-CONSUMER INVARIANT (issue #10605): `message` and
				// `assistantMessageEvent.partial` intentionally share one incremental snapshot;
				// consumers MUST treat both and every content block inside as read-only so
				// finalized blocks can stay shared across deltas.
				const snap = turnSnapshot
					? snapshotAssistantMessageIncremental(partialMessage, turnSnapshot, contentIndex ?? -1, openBlocks)
					: snapshotAssistantMessage(partialMessage);
				turnSnapshot = snap;
				stream.push({
					type: "message_update",
					assistantMessageEvent: snapshotAssistantMessageEvent(event, snap),
					message: snap,
				});
			}

			// Finalize done/error inline inside `try` (no extra async return hop after finishChat) so
			// session persistence and post-tool steering observe baseline's exact microtask boundary.
			if (pendingFinal !== undefined) {
				let msg = pendingFinal.timedOut
					? retainCompletedToolCalls({ ...pendingFinal.raw, content: turnSnapshot!.content }, completedToolCallIds)
					: recoverTransientErrorToolTurn(
							retainCompletedToolCalls(pendingFinal.raw, completedToolCallIds),
							context.tools ?? [],
						);
				if (harmonyMitigation) {
					const detection = detectHarmonyLeakInAssistantMessage(msg);
					if (detection) {
						const recovered = recoverHarmonyToolCall(msg, detection);
						const removed = recovered?.removed ?? extractHarmonyRemoved(msg, detection);
						if (addedPartial) {
							if (partialMessage) {
								const discarded = snapshotAssistantMessage({
									...partialMessage,
									stopReason: "error",
									errorMessage: `Discarded after GPT-5 Harmony protocol leakage (${signalListLabel(detection.signals)})`,
								});
								await config.redactToolCalls?.(discarded);
								stream.push({ type: "message_end", message: discarded });
							}
							context.messages.pop();
							addedPartial = false;
						}
						throw new HarmonyLeakInterruption(detection, removed, recovered);
					}
				}
				msg = snapshotAssistantMessage(msg);
				const dsmlNudge = dsmlRecovery && removeDsmlLeak(msg);
				if (config.transformAssistantMessage) await config.transformAssistantMessage(msg, requestSignal);
				if (dsmlNudge) dsmlLeakMessages.add(msg);
				const canDispatch =
					!requestSignal?.aborted &&
					(canDispatchFinalToolCalls?.(msg) ??
						(msg.stopReason !== "error" && msg.stopReason !== "aborted" && msg.stopReason !== "length"));
				const preparedDispatch = canDispatch
					? await prepareToolCallDispatch(msg, context, config, requestSignal)
					: undefined;
				if (preparedDispatch?.size) preparedDispatchByMessage.set(msg, preparedDispatch);
				if (speculationCoordinator) {
					if (!canDispatch || !preparedDispatch) {
						await speculationCoordinator.close("final message cannot reach tool dispatch");
					} else {
						await speculationCoordinator.reconcileFinalCalls(
							speculativeFinalCalls(msg, preparedDispatch, config.transformToolCallArguments),
						);
						speculationCoordinator.attach(msg);
					}
				}
				await config.redactToolCalls?.(msg);
				if (addedPartial) context.messages[context.messages.length - 1] = msg;
				else context.messages.push(msg);
				await appendCursorResults();
				if (!addedPartial) stream.push({ type: "message_start", message: snapshotAssistantMessage(msg) });
				stream.push({ type: "message_end", message: snapshotAssistantMessage(msg) });
				// Keep the microtask yield after message_end so session persistence commits before tool execution starts.
				await finishChat(msg);
				speculationSettled = true;
				providerSettled = true;
				return msg;
			}
		} finally {
			detachAbort?.();
			if (argStreams) {
				for (const { id, stream: s } of argStreams.values()) {
					try {
						s.cancel();
					} catch (error) {
						logger.debug("Tool argument stream cancel failed", { toolCallId: id, error });
					}
				}
				argStreams.clear();
			}
			if (!providerSettled) {
				await speculationCoordinator?.close("provider stream failed");
				speculationSettled = true;
			}
		}

		// Stream ended without done/error: run after `finally` so abort detachment and arg-stream
		// cancellation precede response.result(), and match baseline's exact transform/snapshot/message_start order.
		try {
			let trailing = recoverTransientErrorToolTurn(
				retainCompletedToolCalls(await response.result(), completedToolCallIds),
				context.tools ?? [],
			);
			if (harmonyMitigation) {
				const detection = detectHarmonyLeakInAssistantMessage(trailing);
				if (detection) {
					const recovered = recoverHarmonyToolCall(trailing, detection);
					const removed = recovered?.removed ?? extractHarmonyRemoved(trailing, detection);
					if (addedPartial) {
						if (partialMessage) {
							const discarded = snapshotAssistantMessage({
								...partialMessage,
								stopReason: "error",
								errorMessage: `Discarded after GPT-5 Harmony protocol leakage (${signalListLabel(detection.signals)})`,
							});
							await config.redactToolCalls?.(discarded);
							stream.push({ type: "message_end", message: discarded });
						}
						context.messages.pop();
						addedPartial = false;
					}
					throw new HarmonyLeakInterruption(detection, removed, recovered);
				}
			}
			const dsmlNudge = dsmlRecovery && removeDsmlLeak(trailing);
			if (config.transformAssistantMessage) await config.transformAssistantMessage(trailing, requestSignal);
			trailing = snapshotAssistantMessage(trailing);
			if (dsmlNudge) dsmlLeakMessages.add(trailing);
			const canDispatch =
				!requestSignal?.aborted &&
				(canDispatchFinalToolCalls?.(trailing) ??
					(trailing.stopReason !== "error" &&
						trailing.stopReason !== "aborted" &&
						trailing.stopReason !== "length"));
			const preparedDispatch = canDispatch
				? await prepareToolCallDispatch(trailing, context, config, requestSignal)
				: undefined;
			if (preparedDispatch?.size) preparedDispatchByMessage.set(trailing, preparedDispatch);
			if (speculationCoordinator) {
				if (!canDispatch || !preparedDispatch) {
					await speculationCoordinator.close("final message cannot reach tool dispatch");
				} else {
					await speculationCoordinator.reconcileFinalCalls(
						speculativeFinalCalls(trailing, preparedDispatch, config.transformToolCallArguments),
					);
					speculationCoordinator.attach(trailing);
				}
			}
			await config.redactToolCalls?.(trailing);
			if (addedPartial) {
				context.messages[context.messages.length - 1] = trailing;
			} else {
				context.messages.push(trailing);
				stream.push({ type: "message_start", message: snapshotAssistantMessage(trailing) });
			}
			await appendCursorResults();
			stream.push({ type: "message_end", message: snapshotAssistantMessage(trailing) });
			await finishChat(trailing);
			speculationSettled = true;
			providerSettled = true;
			return trailing;
		} catch (error) {
			if (!speculationSettled) {
				await speculationCoordinator?.close("provider stream finalization failed");
			}
			throw error;
		}
	};

	try {
		return chatSpan ? await runInActiveSpan(chatSpan, executeStream) : await executeStream();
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

function retainCompletedToolCalls(message: AssistantMessage, completedIds: ReadonlySet<string>): AssistantMessage {
	if (message.stopReason !== "error" && message.stopReason !== "aborted") return message;
	let dropped = false;
	const content = message.content.filter(b => {
		if (b.type !== "toolCall") return true;
		const keep = completedIds.has(b.id);
		if (!keep) dropped = true;
		return keep;
	});
	if (!dropped) return message;
	return {
		...message,
		content,
		stopDetails:
			message.stopDetails?.type === STREAM_INTERRUPTED_AFTER_CONTENT_STOP_DETAIL
				? message.stopDetails
				: {
						type: STREAM_INTERRUPTED_AFTER_CONTENT_STOP_DETAIL,
						category: message.stopDetails?.type ?? null,
						explanation: message.stopDetails?.explanation ?? message.errorMessage ?? null,
					},
	};
}

function recoverTransientErrorToolTurn(
	message: AssistantMessage,
	availableTools: ReadonlyArray<Pick<AgentTool, "name" | "customWireName">>,
): AssistantMessage {
	if (message.stopReason !== "error") return message;
	const calls = message.content.filter(b => b.type === "toolCall");
	if (calls.length === 0) return message;
	const dt = message.stopDetails?.type;
	const dc = message.stopDetails?.category;
	if (dt === "refusal" || dt === "sensitive" || dc === "refusal" || dc === "sensitive") return message;
	const names = new Set<string>();
	for (const t of availableTools) {
		names.add(t.name);
		if (t.customWireName !== undefined) names.add(t.customWireName);
	}
	if (!calls.every(c => names.has(c.name))) return message;
	const text = `${message.errorMessage ?? ""}\n${message.stopDetails?.explanation ?? ""}`;
	if (
		!AIError.isStreamReadErrorText(text) &&
		!AIError.isStreamEnvelopeErrorText(text) &&
		!AIError.isTransientStreamParseError(message.errorMessage) &&
		!AIError.isTransientStreamParseError(message.stopDetails?.explanation)
	) {
		return message;
	}
	return {
		...message,
		stopReason: "toolUse",
		stopDetails:
			dt === STREAM_INTERRUPTED_AFTER_CONTENT_STOP_DETAIL
				? message.stopDetails
				: {
						type: STREAM_INTERRUPTED_AFTER_CONTENT_STOP_DETAIL,
						category: dt ?? null,
						explanation: message.stopDetails?.explanation ?? message.errorMessage ?? null,
					},
		errorMessage: undefined,
		errorId: undefined,
		errorStatus: undefined,
	};
}

function toolScopedAbortReason(signal: AbortSignal | undefined): ToolScopedAbortReason | undefined {
	const reason = signal?.reason;
	if (!reason || typeof reason !== "object") return undefined;
	if (Reflect.get(reason, "kind") !== "tool-scoped-abort") return undefined;
	if (
		typeof Reflect.get(reason, "message") !== "string" ||
		typeof Reflect.get(reason, "defaultToolCallMessage") !== "string"
	) {
		return undefined;
	}
	const map = Reflect.get(reason, "toolCallMessages");
	return isPlainObj(map) && Object.values(map).every(v => typeof v === "string")
		? (reason as ToolScopedAbortReason)
		: undefined;
}

function buildToolCallAbortMessages(
	message: AssistantMessage,
	reason: ToolScopedAbortReason,
): Record<string, string> | undefined {
	let any = false;
	const out: Record<string, string> = {};
	for (const b of message.content) {
		if (b.type !== "toolCall") continue;
		any = true;
		out[b.id] = reason.toolCallMessages[b.id] ?? reason.defaultToolCallMessage;
	}
	return any ? out : undefined;
}

export function abortReasonText(signal: AbortSignal | undefined): string {
	return toolScopedAbortReason(signal)?.message ?? AIError.callerAbortReason(signal) ?? "Request was aborted";
}

async function emitAbortedAssistantMessage(
	partialMessage: AssistantMessage | null,
	addedPartial: boolean,
	completedIds: ReadonlySet<string>,
	context: AgentContext,
	config: AgentLoopConfig,
	stream: EventStream<AgentEvent, AgentMessage[]>,
	requestSignal: AbortSignal | undefined,
	phase: "beforeModel" | "streaming",
): Promise<AssistantMessage> {
	const errorMessage = abortReasonText(requestSignal);
	const errorId =
		errorMessage === "Request was aborted"
			? AIError.create(AIError.Flag.Abort)
			: AIError.classify(requestSignal?.reason) || undefined;
	const base = partialMessage
		? { ...partialMessage, stopReason: "aborted" as const, errorMessage, errorId }
		: emptyAssistantMessage(config.getModel?.() ?? config.model, "aborted", errorMessage, [], errorId, true);
	const retained = retainCompletedToolCalls(base, completedIds);
	const scoped = toolScopedAbortReason(requestSignal);
	const abortMsgs = scoped ? buildToolCallAbortMessages(retained, scoped) : undefined;
	if (abortMsgs) retained.toolCallAbortMessages = abortMsgs;
	const msg = snapshotAssistantMessage(retained);
	await config.redactToolCalls?.(msg);
	if (addedPartial) context.messages[context.messages.length - 1] = msg;
	else {
		context.messages.push(msg);
		stream.push({ type: "message_start", message: snapshotAssistantMessage(msg) });
	}
	stream.push({
		type: "message_end",
		message: snapshotAssistantMessage(msg),
		abortedBeforeModel: phase === "beforeModel",
	});
	return msg;
}

interface PreparedToolCall {
	tool: AgentTool<any> | undefined;
	args: Record<string, unknown>;
	additionalContext?: string;
	rewrittenArgs?: Record<string, unknown>;
	transformError?: { error: unknown };
	validationErrorMessage?: string;
	blocked?: boolean;
	blockReason?: string;
	prepareError?: unknown;
}

const dsmlLeakMessages = new WeakSet<AssistantMessage>();
const kToolCallIdsRepaired = Symbol("agent-loop.toolCallIdsRepaired");
const dispatchedToolCallIdsByContext = new WeakMap<AgentContext, Set<string>>();
const preparedDispatchByMessage = new WeakMap<AssistantMessage, Map<string, PreparedToolCall>>();

function removeDsmlLeak(message: AssistantMessage): boolean {
	const hasToolCall = message.content.some(b => b.type === "toolCall");
	return removeDsmlToolMarkupLeak(message) && message.stopReason === "stop" && !hasToolCall;
}

function toolCallIdsDispatchedUnder(context: AgentContext): Set<string> {
	let set = dispatchedToolCallIdsByContext.get(context);
	if (!set) {
		set = new Set();
		dispatchedToolCallIdsByContext.set(context, set);
	}
	return set;
}

/**
 * Enforce the run-wide invariant that every `toolCall.id` is unique and non-empty
 * across the entire run (not just within one message). Cursor server-resolved blocks
 * are never re-keyed because the provider correlates them by original id.
 */
function ensureUniqueToolCallIds(
	message: AssistantMessage & { [kToolCallIdsRepaired]?: true },
	dispatchedIds: Set<string>,
): void {
	if (message[kToolCallIdsRepaired] === true) return;
	// Fast path: most messages carry 1–2 valid unseen toolCall ids; avoid Set allocations.
	let clean = true;
	let count = 0;
	let firstId: string | undefined;
	for (const b of message.content) {
		if (b.type !== "toolCall") continue;
		if (isCursorResolved(b)) {
			clean = false;
			break;
		}
		const id = b.id;
		if (!id?.trim() || dispatchedIds.has(id) || (count > 0 && (count > 1 || id === firstId))) {
			clean = false;
			break;
		}
		if (count === 0) firstId = id;
		count++;
	}
	if (clean) {
		for (const b of message.content) {
			if (b.type === "toolCall") dispatchedIds.add(b.id);
		}
		message[kToolCallIdsRepaired] = true;
		return;
	}

	const reserved = new Set<string>();
	for (const b of message.content) if (b.type === "toolCall" && b.id) reserved.add(b.id);
	const seen = new Set<string>();
	for (const b of message.content) {
		if (b.type !== "toolCall") continue;
		if (isCursorResolved(b)) {
			if (b.id?.trim()) dispatchedIds.add(b.id);
			continue;
		}
		if (b.id?.trim() && !seen.has(b.id) && !dispatchedIds.has(b.id)) {
			seen.add(b.id);
			dispatchedIds.add(b.id);
			continue;
		}
		let candidate: string;
		if (b.id?.trim()) {
			let suffix = 1;
			do {
				candidate = appendDuplicateSuffix(b.id, `_dup${suffix++}`, MAX_TOOL_CALL_ID_LENGTH);
			} while (seen.has(candidate) || reserved.has(candidate) || dispatchedIds.has(candidate));
		} else {
			do {
				candidate = mintToolCallId();
			} while (seen.has(candidate) || reserved.has(candidate) || dispatchedIds.has(candidate));
		}
		b.id = candidate;
		seen.add(candidate);
		dispatchedIds.add(candidate);
	}
	message[kToolCallIdsRepaired] = true;
}

function findToolByName(tools: AgentTool<any>[] | undefined, name: string): AgentTool<any> | undefined {
	if (!tools) return undefined;
	for (let i = 0; i < tools.length; i++) if (tools[i]!.name === name) return tools[i]!;
	return undefined;
}

function buildToolLookup(tools: AgentTool<any>[] | undefined): Map<string, AgentTool<any>> | undefined {
	if (!tools || tools.length <= 4) return undefined;
	const map = new Map<string, AgentTool<any>>();
	for (let i = 0; i < tools.length; i++) {
		const t = tools[i]!;
		if (!map.has(t.name)) map.set(t.name, t);
	}
	for (let i = 0; i < tools.length; i++) {
		const t = tools[i]!;
		if (t.customWireName !== undefined && !map.has(t.customWireName)) map.set(t.customWireName, t);
	}
	return map;
}

function resolveToolForCall(
	tools: AgentTool<any>[] | undefined,
	toolCall: AgentToolCall,
	resolveFallbackTool: AgentLoopConfig["resolveFallbackTool"],
	lookup?: Map<string, AgentTool<any>>,
): AgentTool<any> | undefined {
	if (lookup) return lookup.get(toolCall.name) ?? resolveFallbackTool?.(toolCall.name, tools ?? []);
	if (tools) {
		for (let i = 0; i < tools.length; i++) if (tools[i]!.name === toolCall.name) return tools[i]!;
		for (let i = 0; i < tools.length; i++) {
			const t = tools[i]!;
			if (t.customWireName !== undefined && t.customWireName === toolCall.name) return t;
		}
	}
	return resolveFallbackTool?.(toolCall.name, tools ?? []);
}

function formatToolNotFoundMessage(
	name: string,
	tools: ReadonlyArray<Pick<AgentTool, "name" | "customWireName">> | undefined,
	fallbackNames?: Iterable<string>,
): string {
	const candidates: string[] = [];
	for (const t of tools ?? []) {
		candidates.push(t.name);
		if (t.customWireName !== undefined) candidates.push(t.customWireName);
	}
	if (fallbackNames !== undefined) for (const fn of fallbackNames) candidates.push(fn);
	const segments: string[] = [];
	for (const sep of ["__", "_"]) {
		const idx = name.lastIndexOf(sep);
		if (idx < 0) continue;
		const seg = name.slice(idx + sep.length);
		if (seg.length >= 3 && !segments.includes(seg)) segments.push(seg);
	}
	segments.sort((a, b) => b.length - a.length);
	const matches: string[] = [];
	for (const seg of segments) {
		for (const c of candidates) {
			if (c !== name && !matches.includes(c) && (c === seg || c.endsWith(`_${seg}`))) matches.push(c);
		}
	}
	if (matches.length === 0) return `Tool ${name} not found`;
	return matches.length === 1
		? `Tool ${name} not found. Did you mean ${matches[0]}?`
		: `Tool ${name} not found. Closest available: ${matches.slice(0, 3).join(", ")}`;
}

async function prepareToolCallDispatch(
	assistantMessage: AssistantMessage,
	context: AgentContext,
	config: AgentLoopConfig,
	signal: AbortSignal | undefined,
): Promise<Map<string, PreparedToolCall>> {
	const { resolveFallbackTool, suggestFallbackToolNames, intentTracing, beforeToolCall } = config;
	ensureUniqueToolCallIds(assistantMessage, toolCallIdsDispatchedUnder(context));
	const prepared = new Map<string, PreparedToolCall>();
	const toolLookup = buildToolLookup(context.tools);
	for (const toolCall of assistantMessage.content) {
		if (toolCall.type !== "toolCall" || isCursorResolved(toolCall)) continue;
		const tool = resolveToolForCall(context.tools, toolCall, resolveFallbackTool, toolLookup);
		if (tool && toolCall.name !== tool.name && toolCall.name !== tool.customWireName) toolCall.name = tool.name;
		const entry: PreparedToolCall = { tool, args: toolCall.arguments as Record<string, unknown> };
		prepared.set(toolCall.id, entry);
		let argsForExec = toolCall.arguments as Record<string, unknown>;
		if (intentTracing) {
			const ownsIntent = tool !== undefined && cachedSchemaHasIntent(toolWireSchema(tool));
			const { intent, strippedArgs } = ownsIntent
				? { intent: undefined, strippedArgs: argsForExec }
				: extractIntent(argsForExec);
			argsForExec = strippedArgs;
			if (intent) {
				toolCall.intent = intent;
			} else if (typeof tool?.intent === "function") {
				try {
					const derived = tool.intent(strippedArgs as never)?.trim();
					if (derived) toolCall.intent = derived;
				} catch {
					// intent function must never break dispatch
				}
			}
		}
		const validate = (args: Record<string, unknown>): Record<string, unknown> | undefined => {
			try {
				if (!tool)
					throw new Error(formatToolNotFoundMessage(toolCall.name, context.tools, suggestFallbackToolNames?.()));
				return validateAgentToolArguments(
					tool,
					args === toolCall.arguments ? toolCall : { ...toolCall, arguments: args },
				);
			} catch (err) {
				entry.args = "__parseError" in args ? { __parseError: args.__parseError } : args;
				entry.validationErrorMessage = err instanceof Error ? err.message : String(err);
				return undefined;
			}
		};
		const observable = validate(argsForExec);
		if (observable === undefined) continue;
		entry.args = observable;
		if (!beforeToolCall || !tool) continue;
		let beforeResult: BeforeToolCallResult | undefined;
		try {
			beforeResult = await beforeToolCall({ assistantMessage, toolCall, tool, args: observable, context }, signal);
		} catch (e) {
			entry.prepareError = e;
			continue;
		}
		if (beforeResult?.block) {
			entry.blocked = true;
			entry.blockReason = beforeResult.reason;
			continue;
		}
		if (isNonBlankContext(beforeResult?.additionalContext)) entry.additionalContext = beforeResult.additionalContext;
		if (beforeResult?.args !== undefined) {
			const revised = validate(beforeResult.args);
			if (revised === undefined) continue;
			toolCall.arguments = beforeResult.args;
			entry.args = revised;
		}
	}
	return prepared;
}

/**
 * What a refused `call` is told. Its message quotes the arguments, so where `redactToolCalls` may have rewritten those
 * after the call was prepared, it is written again from what the message keeps.
 */
function keptValidationMessage(
	prepared: Pick<PreparedToolCall, "tool" | "validationErrorMessage">,
	call: AgentToolCall,
	config: AgentLoopConfig,
): string | undefined {
	const { tool, validationErrorMessage } = prepared;
	if (validationErrorMessage === undefined || !tool || !config.redactToolCalls) return validationErrorMessage;
	try {
		const ownsIntent = !config.intentTracing || cachedSchemaHasIntent(toolWireSchema(tool));
		const args = call.arguments as Record<string, unknown>;
		validateAgentToolArguments(tool, { ...call, arguments: ownsIntent ? args : extractIntent(args).strippedArgs });
	} catch (error) {
		return error instanceof Error ? error.message : String(error);
	}
	return `Validation failed for tool "${call.name}": the arguments do not fit its schema.`;
}

function speculativeFinalCalls(
	assistantMessage: AssistantMessage,
	preparedDispatch: ReadonlyMap<string, PreparedToolCall>,
	transformArgs: AgentLoopConfig["transformToolCallArguments"],
): Map<string, AgentToolCall> {
	const calls = new Map<string, AgentToolCall>();
	for (const block of assistantMessage.content) {
		if (block.type !== "toolCall" || isCursorResolved(block)) continue;
		const p = preparedDispatch.get(block.id);
		if (
			!p ||
			p.blocked ||
			p.prepareError !== undefined ||
			p.validationErrorMessage !== undefined ||
			p.transformError !== undefined
		)
			continue;
		if (p.rewrittenArgs === undefined) {
			try {
				p.rewrittenArgs = transformArgs ? transformArgs(p.args, block.name) : p.args;
			} catch (error) {
				p.transformError = { error };
				continue;
			}
		}
		calls.set(block.id, { ...block, arguments: p.rewrittenArgs });
	}
	return calls;
}

async function executeToolCalls(
	currentContext: AgentContext,
	assistantMessage: AssistantMessage,
	signal: AbortSignal | undefined,
	stream: EventStream<AgentEvent, AgentMessage[]>,
	config: AgentLoopConfig,
	telemetry: AgentTelemetry | undefined,
	invokeAgentSpan: Span | undefined,
	liveSteering: readonly AgentMessage[],
): Promise<{ toolResults: ToolResultMessage[]; additionalContext?: string; unresolvedToolCallIds: string[] }> {
	const tools = currentContext.tools;
	const {
		hasSteeringMessages,
		hasIrcInterrupts,
		hasBackgroundCompletions,
		hasQueuedAsides,
		interruptMode = "immediate",
		steerSkipsWaitingCalls = false,
		getToolContext,
		transformToolCallArguments,
		prepareToolExecutionArguments,
		transformToolResult,
		sanitizeToolText,
		resolveFallbackTool,
		suggestFallbackToolNames,
		afterToolCall,
	} = config;
	const toolCalls = runnableToolCalls(assistantMessage);
	const emittedToolResults: ToolResultMessage[] = [];
	const toolCallInfos = getToolContext ? toolCalls.map(c => ({ id: c.id, name: c.name })) : [];
	const batchId = getToolContext ? `${assistantMessage.timestamp ?? Date.now()}_${toolCalls[0]?.id ?? "batch"}` : "";
	const softInterrupts = interruptMode !== "wait";
	const hasAsidePeek =
		hasIrcInterrupts !== undefined || hasBackgroundCompletions !== undefined || hasQueuedAsides !== undefined;
	const needsInterrupts =
		liveSteering.length > 0 ||
		hasSteeringMessages !== undefined ||
		hasAsidePeek ||
		steerSkipsWaitingCalls ||
		config.detachSignal !== undefined;

	// Allocate abort controllers lazily per batch so hookless batches avoid churn
	// without sharing a process-global AbortSignal that leaks abort listeners across runs.
	let steeringAbort: AbortController | undefined;
	let ircAbort: AbortController | undefined;
	let steeringSoft: AbortController | undefined;
	let fallbackAbortSignal: AbortSignal | undefined;
	const getSteeringAbort = () => (steeringAbort ??= new AbortController());
	const getIrcAbort = () => (ircAbort ??= new AbortController());
	const getSteeringSoft = () => (steeringSoft ??= new AbortController());
	const getNonInterruptibleSignal = () => signal ?? (fallbackAbortSignal ??= new AbortController().signal);
	const getInterruptibleSignal = () => {
		const s = getSteeringAbort().signal;
		const i = getIrcAbort().signal;
		return signal ? AbortSignal.any([signal, s, i]) : AbortSignal.any([s, i]);
	};
	const interruptState: { triggered: boolean; source?: AsideInterruptSource } = { triggered: false };

	const preparedDispatch =
		preparedDispatchByMessage.get(assistantMessage) ??
		(await prepareToolCallDispatch(assistantMessage, currentContext, config, signal));
	const speculationCoordinator = SpeculativeOperationCoordinator.take(assistantMessage);
	const toolLookup = buildToolLookup(tools);

	const records = toolCalls.map(toolCall => {
		const p = preparedDispatch.get(toolCall.id) ?? {
			tool: resolveToolForCall(tools, toolCall, resolveFallbackTool, toolLookup),
			args: toolCall.arguments as Record<string, unknown>,
		};
		const mode = p.tool?.interruptible;
		let interruptible = false;
		if (typeof mode === "function") {
			try {
				interruptible = mode(p.args);
			} catch {
				interruptible = false;
			}
		} else {
			interruptible = mode === true;
		}
		return {
			toolCall,
			tool: p.tool,
			args: p.args,
			interruptible,
			handlesToolInterrupt: interruptible && p.tool?.handlesToolInterrupt === true,
			signal: interruptible && needsInterrupts ? getInterruptibleSignal() : getNonInterruptibleSignal(),
			started: false,
			result: undefined as AgentToolResult<any> | undefined,
			isError: false,
			skipped: false,
			toolResultMessage: undefined as ToolResultMessage | undefined,
			resultEmitted: false,
			validationErrorMessage: keptValidationMessage(p, toolCall, config),
			blocked: p.blocked === true,
			blockReason: p.blockReason,
			prepareError: p.prepareError,
			preparedContext: p.additionalContext,
			reportedContext: undefined as string[] | undefined,
			rewrittenArgs: p.rewrittenArgs,
			transformError: p.transformError,
			steerSkipped: false,
		};
	});

	const hasInterruptible = records.some(r => r.interruptible);
	const watchSteering =
		(softInterrupts || hasIrcInterrupts !== undefined || hasInterruptible) &&
		(hasSteeringMessages !== undefined || hasAsidePeek);

	const earlierCalls: EarlierToolCall[] | undefined = getToolContext
		? records.map(r => ({
				id: r.toolCall.id,
				name: r.toolCall.name,
				tool: r.tool,
				args: r.args,
				effect: resolveToolEffect(r.tool, r.args),
			}))
		: undefined;
	const settled = getToolContext ? records.map(() => Promise.withResolvers<void>()) : undefined;

	const checkAsideInterrupts = async () => {
		// Asides fire once: an interrupt already recorded must not re-abort, unless
		// a completion or "wait"-mode steer left the cooperative signal down so a peer IRC can still escalate.
		if (!hasAsidePeek || signal?.aborted || (interruptState.triggered && steeringSoft?.signal.aborted)) return;
		let source: AsideInterruptSource | undefined;
		if (hasIrcInterrupts && (await hasIrcInterrupts())) source = "irc";
		else if (!interruptState.triggered && hasQueuedAsides && (await hasQueuedAsides())) source = "aside";
		else if (!interruptState.triggered && hasBackgroundCompletions && (await hasBackgroundCompletions()))
			source = "background";
		if (!source) return;
		if (!interruptState.triggered) {
			interruptState.triggered = true;
			interruptState.source = source;
			getIrcAbort().abort(TOOL_INTERRUPT_ABORT_REASON);
		}
		if (source === "irc") getSteeringSoft().abort("irc");
	};

	const checkSteering = async () => {
		if (signal?.aborted) return;
		let queued = false;
		let source: SteeringInterruptSource | undefined;
		if (liveSteering.length > 0) {
			queued = true;
			source = steeringQueueState(liveSteering).source;
		} else if (hasSteeringMessages) {
			const state = await hasSteeringMessages();
			if (typeof state === "boolean") {
				queued = state;
				source = state ? "user" : undefined;
			} else {
				queued = state.queued;
				source = state.source ?? (state.queued ? "unknown" : undefined);
			}
		}
		if (queued) {
			if (!steeringAbort?.signal.aborted) {
				interruptState.triggered = true;
				interruptState.source = source ?? "unknown";
				getSteeringAbort().abort(TOOL_INTERRUPT_ABORT_REASON);
				if (softInterrupts) getSteeringSoft().abort(interruptState.source);
			}
			if (softInterrupts) return;
		}
		await checkAsideInterrupts();
	};

	const earlierSettled = (index: number, matches: (call: EarlierToolCall) => boolean): Promise<void> | undefined => {
		if (!earlierCalls || !settled) return undefined;
		const waits: Promise<void>[] = [];
		for (let i = 0; i < index; i++) if (matches(earlierCalls[i])) waits.push(settled[i].promise);
		if (waits.length === 0) return undefined;
		return Promise.all(waits).then(async () => {
			if (steerSkipsWaitingCalls && !records[index].interruptible) {
				if (!steeringAbort?.signal.aborted) await checkSteering().catch(() => undefined);
				if (steeringAbort?.signal.aborted) {
					records[index].steerSkipped = true;
					throw new Error("skipped for a steering message");
				}
			}
		});
	};

	const refreshPauseState = () => {
		if (!config.onPauseChange) return;
		config.onPauseChange(
			agentPauseGate.paused &&
				!signal?.aborted &&
				records.some(r => !r.started && !r.skipped && !r.toolResultMessage) &&
				!records.some(r => r.started && !r.toolResultMessage),
		);
	};

	const isToolAborted = (r: (typeof records)[number]) =>
		signal?.aborted === true ||
		(r.signal.aborted && !(r.handlesToolInterrupt && r.signal.reason === TOOL_INTERRUPT_ABORT_REASON));

	let nextResultIndex = 0;
	const emitToolResult = (r: (typeof records)[number], result: AgentToolResult<any>, isError: boolean) => {
		if (r.resultEmitted) return;
		if (!r.started) {
			stream.push({
				type: "tool_execution_start",
				toolCallId: r.toolCall.id,
				toolName: r.toolCall.name,
				args: r.args,
				intent: r.toolCall.intent,
			});
		}
		stream.push({
			type: "tool_execution_end",
			toolCallId: r.toolCall.id,
			toolName: r.toolCall.name,
			result,
			isError,
		});
		r.result = result;
		r.isError = isError;
		r.toolResultMessage = {
			role: "toolResult",
			toolCallId: r.toolCall.id,
			toolName: r.toolCall.name,
			content: result.content,
			details: result.details,
			providerMetadata: result.providerMetadata,
			isError,
			...(result.useless && !isError ? { useless: true } : {}),
			...(result.noop && !isError ? { noop: true } : {}),
			timestamp: Date.now(),
		};
		r.resultEmitted = true;
		for (; nextResultIndex < records.length; nextResultIndex++) {
			const msg = records[nextResultIndex].toolResultMessage;
			if (!msg) break;
			emittedToolResults.push(msg);
			emitMessage(stream, msg);
		}
	};

	const runTool = async (r: (typeof records)[number], index: number) => {
		if (interruptState.triggered && r.interruptible && !r.handlesToolInterrupt) {
			r.skipped = true;
			return;
		}
		while (agentPauseGate.paused && !r.signal.aborted) {
			refreshPauseState();
			await agentPauseGate.waitUntilResumed(r.signal);
		}
		config.onPauseChange?.(false);

		const { toolCall, tool } = r;
		const transformRes = (res: AgentToolResult<unknown>) =>
			transformToolResult ? transformToolResult(res, toolCall.name) : res;
		const abortedRes = () =>
			transformRes({
				content: [
					{
						type: "text",
						text: `Tool was not executed because the run was aborted: ${abortReasonText(signal?.aborted ? signal : r.signal)}.`,
					},
				],
				details: {},
			});
		if (r.validationErrorMessage !== undefined) {
			emitToolResult(
				r,
				transformRes({
					content: [{ type: "text", text: r.validationErrorMessage }],
					details: { isError: true, error: r.validationErrorMessage },
				}),
				true,
			);
			return;
		}
		if (isToolAborted(r)) {
			r.skipped = true;
			if (telemetry)
				recordSkippedTool(telemetry, { toolCallId: toolCall.id, toolName: toolCall.name, status: "aborted" });
			emitToolResult(r, abortedRes(), true);
			return;
		}
		let transformFailure = r.transformError;
		if (transformFailure === undefined && !r.blocked && r.prepareError === undefined && tool) {
			try {
				r.args =
					r.rewrittenArgs ??
					(transformToolCallArguments ? transformToolCallArguments(r.args, toolCall.name) : r.args);
			} catch (error) {
				transformFailure = { error };
			}
		}
		const observableArgs = r.args;
		r.started = true;
		stream.push({
			type: "tool_execution_start",
			toolCallId: toolCall.id,
			toolName: toolCall.name,
			args: observableArgs,
			intent: toolCall.intent,
		});

		const toolSpan = telemetry
			? startExecuteToolSpan(telemetry, {
					tool,
					toolName: toolCall.name,
					toolCallId: toolCall.id,
					args: observableArgs,
					parent: invokeAgentSpan,
				})
			: undefined;
		if (toolSpan && toolCall.intent) toolSpan.setAttribute(OmpGenAIAttr.ToolCallIntent, toolCall.intent);

		let result: AgentToolResult<any> = { content: [], details: {} };
		let isError = false;
		let caughtError: unknown;
		let completed = false;
		let executionStarted = false;
		const abortBefore = () => {
			if (!isToolAborted(r)) return false;
			result = abortedRes();
			isError = true;
			return true;
		};

		const execBody = async () => {
			try {
				if (!tool) throw new Error(formatToolNotFoundMessage(toolCall.name, tools, suggestFallbackToolNames?.()));
				if (abortBefore()) return;
				if (r.prepareError !== undefined) throw r.prepareError;
				if (r.blocked) throw new ToolCallBlockedError(r.blockReason);
				if (transformFailure !== undefined) throw transformFailure.error;
				if (abortBefore()) return;
				const toolContext = getToolContext?.({
					batchId,
					index,
					total: toolCalls.length,
					toolCalls: toolCallInfos,
					earlierSettled: matches => earlierSettled(index, matches),
					steeringSignal: getSteeringSoft().signal,
					providerMetadata: toolCall.providerMetadata,
					addAdditionalContext: ctx => {
						if (isNonBlankContext(ctx)) (r.reportedContext ??= []).push(ctx);
					},
				});
				const streamSession = speculationCoordinator?.takeStreamSession(toolCall.id);
				let rawResult: unknown;
				try {
					if (abortBefore()) return;
					const privateArgs = prepareToolExecutionArguments
						? prepareToolExecutionArguments(observableArgs, toolCall.name, tool)
						: observableArgs;
					if (abortBefore()) return;
					executionStarted = true;
					rawResult = await tool.execute(
						toolCall.id,
						privateArgs,
						r.signal,
						partial => {
							const coerced = coerceToolResult(partial).result;
							const event: Extract<AgentEvent, { type: "tool_execution_update" }> = {
								type: "tool_execution_update",
								toolCallId: toolCall.id,
								toolName: toolCall.name,
								args: observableArgs,
								partialResult: transformToolResult
									? transformToolResult(coerced, toolCall.name, true)
									: coerced,
							};
							if (stream.done) config.onDetachedToolUpdate?.(event);
							else stream.push(event);
						},
						toolContext,
					);
				} finally {
					await streamSession?.discard("outer tool completed without committing stream speculation");
				}
				completed = true;
				const coerced = coerceToolResult(rawResult);
				result = transformRes(coerced.result);
				if (coerced.malformed || result.isError) isError = true;
			} catch (e) {
				caughtError = e;
				result = transformRes({
					content: [{ type: "text", text: e instanceof Error ? e.message : String(e) }],
					details: {},
					isError: true,
				});
				isError = true;
			}
			if (afterToolCall && !r.steerSkipped && (!r.signal.aborted || completed)) {
				try {
					const after = await afterToolCall(
						{ assistantMessage, toolCall, args: observableArgs, result, isError, context: currentContext },
						r.signal,
					);
					if (after) {
						const coerced = coerceToolResult({
							content: after.content ?? result.content,
							details: after.details ?? result.details,
							isError: after.isError ?? result.isError,
							providerMetadata: after.providerMetadata ?? result.providerMetadata,
							useless: after.useless ?? result.useless,
							noop: result.noop,
						});
						result = coerced.result;
						isError = coerced.malformed || (after.isError ?? isError);
						if (isNonBlankContext(after.additionalContext))
							(r.reportedContext ??= []).push(after.additionalContext);
					}
					result = transformRes(result);
				} catch (e) {
					caughtError = e;
					result = transformRes({
						content: [{ type: "text", text: e instanceof Error ? e.message : String(e) }],
						details: {},
						isError: true,
					});
					isError = true;
				}
			}
		};

		await (toolSpan ? runInActiveSpan(toolSpan, execBody) : execBody());
		const abortedDuringExec = r.signal.aborted && isError && !completed;
		if (r.steerSkipped && !signal?.aborted) {
			r.skipped = true;
			if (telemetry)
				recordSkippedTool(telemetry, { toolCallId: toolCall.id, toolName: toolCall.name, status: "skipped" });
			emitToolResult(r, transformRes(createSkippedToolResult(interruptState.source, false)), true);
		} else if (r.interruptible && interruptState.triggered && abortedDuringExec && !signal?.aborted) {
			r.skipped = true;
			emitToolResult(r, transformRes(createSkippedToolResult(interruptState.source, executionStarted)), true);
		} else {
			// A tool that finished before the interrupt landed keeps its real result so
			// the model sees the work it actually performed (#4752).
			emitToolResult(r, result, isError);
		}
		if (toolSpan) {
			const first = result.content?.[0];
			finishExecuteToolSpan(telemetry, toolSpan, {
				result,
				isError,
				status: abortedDuringExec
					? "aborted"
					: caughtError instanceof ToolCallBlockedError
						? "blocked"
						: isError
							? "error"
							: "ok",
				errorMessage: caughtError === undefined && isError && first?.type === "text" ? first.text : undefined,
				errorObject: caughtError,
				sanitizeText: sanitizeToolText,
				toolCallId: toolCall.id,
				toolName: toolCall.name,
			});
		}
		// Best-effort post-tool probe: a rejecting host callback must not fail a completed tool result.
		await checkSteering().catch(() => undefined);
	};

	if (liveSteering.length > 0) await checkSteering();
	const eventDriven =
		watchSteering && config.waitForSteeringMessages !== undefined && hasSteeringMessages !== undefined;
	let watchAbort: AbortController | undefined;
	let watchPromise: Promise<void> | undefined;
	let watchTimer: Timer | undefined;
	const detachSignal = config.detachSignal;
	const onDetach = () => getSteeringSoft().abort("user");
	if (detachSignal?.aborted) onDetach();
	else detachSignal?.addEventListener("abort", onDetach, { once: true });

	if (eventDriven) {
		watchAbort = new AbortController();
		const watchSig = signal ? AbortSignal.any([signal, watchAbort.signal]) : watchAbort.signal;
		const { promise: abortedP, resolve: resolveAborted } = Promise.withResolvers<void>();
		if (watchSig.aborted) resolveAborted();
		else watchSig.addEventListener("abort", () => resolveAborted(), { once: true });
		const abortedFalse = abortedP.then(() => false);
		watchPromise = (async () => {
			while (!watchSig.aborted) {
				const queued = config.waitForSteeringMessages?.(watchSig).then(
					() => true,
					() => false,
				);
				const checked = checkSteering().then(
					() => true,
					() => false,
				);
				if (!(await Promise.race([checked, abortedFalse]))) return;
				if (watchSig.aborted || steeringSoft?.signal.aborted || (!softInterrupts && interruptState.triggered))
					return;
				if (!(await Promise.race([queued, abortedFalse]))) return;
			}
		})();
	}
	if (watchSteering && (!eventDriven || hasAsidePeek)) {
		watchTimer = setInterval(
			() => void (eventDriven ? checkAsideInterrupts() : checkSteering()),
			STEERING_INTERRUPT_POLL_MS,
		);
	}

	try {
		await Promise.allSettled(
			records.map((r, i) =>
				runTool(r, i).finally(() => {
					settled?.[i].resolve();
					refreshPauseState();
				}),
			),
		);
	} finally {
		config.onPauseChange?.(false);
		watchAbort?.abort();
		await watchPromise?.catch(() => undefined);
		if (watchTimer) clearInterval(watchTimer);
		detachSignal?.removeEventListener("abort", onDetach);
	}

	for (const r of records) {
		if (!r.toolResultMessage) {
			r.skipped = true;
			if (telemetry)
				recordSkippedTool(telemetry, { toolCallId: r.toolCall.id, toolName: r.toolCall.name, status: "skipped" });
			const res = createSkippedToolResult(interruptState.source, false);
			emitToolResult(r, transformToolResult?.(res, r.toolCall.name) ?? res, true);
		}
	}
	await speculationCoordinator?.close("outer tool call was not dispatched");

	let contextPieces: string[] | undefined;
	let unresolvedToolCallIds: string[] | undefined;
	for (const r of records) {
		if (r.tool === undefined) (unresolvedToolCallIds ??= []).push(r.toolCall.id);
		if (r.skipped) continue;
		if (r.reportedContext) for (const t of r.reportedContext) (contextPieces ??= []).push(sanitizeToolText?.(t) ?? t);
		if (!r.toolResultMessage?.isError && r.preparedContext !== undefined) {
			(contextPieces ??= []).push(sanitizeToolText?.(r.preparedContext) ?? r.preparedContext);
		}
	}
	const additionalContext = contextPieces ? joinAdditionalContext(contextPieces) : undefined;
	return {
		toolResults: emittedToolResults,
		...(additionalContext !== undefined ? { additionalContext } : {}),
		unresolvedToolCallIds: unresolvedToolCallIds ?? [],
	};
}

export function isSyntheticToolResultMessage(
	message: AgentMessage | undefined,
): message is ToolResultMessage<SyntheticToolResultDetails> {
	return (
		message?.role === "toolResult" &&
		(message.details as SyntheticToolResultDetails | undefined)?.__synthetic === true
	);
}

export function createSyntheticToolResultMessage(
	toolCall: AssistantToolCallBlock,
	reason: "aborted" | "error" | "skipped" | "length",
	errorMessage?: string,
): ToolResultMessage<SyntheticToolResultDetails> {
	const text = SYNTHETIC_MESSAGES[reason];
	return {
		role: "toolResult",
		toolCallId: toolCall.id,
		toolName: toolCall.name,
		content: [{ type: "text", text: errorMessage ? `${text}: ${errorMessage}` : `${text}.` }],
		details: {
			__synthetic: true,
			source: SYNTHETIC_SOURCES[reason],
			executed: false,
			...(reason === "error" && errorMessage ? { upstreamError: errorMessage } : {}),
		},
		isError: true,
		timestamp: Date.now(),
	};
}

function createAbortedToolResult(
	toolCall: AssistantToolCallBlock,
	stream: EventStream<AgentEvent, AgentMessage[]>,
	reason: "aborted" | "error" | "skipped" | "length",
	errorMessage?: string,
	transformResult?: AgentLoopConfig["transformToolResult"],
): ToolResultMessage {
	const msg = transformToolResultMessage(
		createSyntheticToolResultMessage(toolCall, reason, errorMessage),
		transformResult,
	);
	stream.push({
		type: "tool_execution_start",
		toolCallId: toolCall.id,
		toolName: toolCall.name,
		args: toolCall.arguments,
		intent: toolCall.intent,
	});
	stream.push({
		type: "tool_execution_end",
		toolCallId: toolCall.id,
		toolName: toolCall.name,
		result: { content: msg.content, details: msg.details },
		isError: true,
	});
	emitMessage(stream, msg);
	return msg;
}

function createSkippedToolResult(
	source: AsideInterruptSource | undefined,
	executionStarted: boolean,
): AgentToolResult<SyntheticToolResultDetails | InterruptedToolResultDetails> {
	const [reason, blocker] = (source && SKIP_REASONS[source]) || ["pending steering message", "queued message"];
	return {
		content: [
			{
				type: "text",
				text: `Skipped due to ${reason}. Do not count this skipped result as completed work or verification. After the ${blocker} is handled on the next step, retry the skipped tool if it is still needed.`,
			},
		],
		details: executionStarted
			? { __interrupted: true, source: "interrupt_skipped", execution: "started" }
			: { __synthetic: true, source: "interrupt_skipped", executed: false },
	};
}
