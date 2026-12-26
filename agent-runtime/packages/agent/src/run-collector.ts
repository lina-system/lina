/**
 * Per-invocation telemetry aggregator folding chat/tool records into immutable
 * {@link AgentRunSummary} and {@link AgentRunCoverage} rollups.
 */

import type { AssistantMessage, Model, StopReason } from "@lina-agent-runtime/ai";
import type { Span } from "./telemetry";

export type ToolStatus = "ok" | "error" | "skipped" | "blocked" | "timeout" | "aborted";

export interface ChatRecord {
	readonly stepNumber: number;
	readonly model: string;
	readonly provider: string;
	readonly stopReason: StopReason | undefined;
	readonly latencyMs: number;
	readonly inputTokens: number;
	readonly outputTokens: number;
	readonly cachedInputTokens: number;
	readonly cacheWriteTokens: number;
	readonly reasoningOutputTokens: number;
	readonly totalTokens: number;
	readonly costUsd: number | undefined;
	readonly costUnavailableReason: string | undefined;
	readonly errorType: string | undefined;
}

export interface ToolRecord {
	readonly toolCallId: string;
	readonly toolName: string;
	readonly status: ToolStatus;
	readonly latencyMs: number;
	readonly errorType: string | undefined;
}

export interface ToolCounters {
	readonly total: number;
	readonly ok: number;
	readonly error: number;
	readonly skipped: number;
	readonly blocked: number;
	readonly timeout: number;
	readonly aborted: number;
	readonly totalLatencyMs: number;
}

export interface AgentRunSummary {
	readonly chats: {
		readonly total: number;
		readonly byStopReason: Readonly<Record<string, number>>;
		readonly totalLatencyMs: number;
	};
	readonly tools: ToolCounters & { readonly byName: Readonly<Record<string, ToolCounters>> };
	readonly usage: {
		readonly inputTokens: number;
		readonly outputTokens: number;
		readonly cachedInputTokens: number;
		readonly cacheWriteTokens: number;
		readonly reasoningOutputTokens: number;
		readonly totalTokens: number;
	};
	readonly cost: {
		readonly estimatedUsd: number;
		readonly unavailableReasons: readonly string[];
	};
	readonly errors: {
		readonly total: number;
		readonly byType: Readonly<Record<string, number>>;
	};
	readonly stepCount: number;
}

export interface AgentRunCoverage {
	readonly toolsAvailable: readonly string[];
	readonly toolsInvoked: readonly string[];
	readonly toolsUnused: readonly string[];
	readonly modelsUsed: readonly string[];
	readonly providersUsed: readonly string[];
}

interface StartMark {
	readonly stepNumber?: number;
	readonly toolCallId?: string;
	readonly toolName?: string;
	readonly model?: string;
	readonly provider?: string;
	readonly startedAtMs: number;
}

const kChatStart = Symbol("agent.run-collector.chatStart");
const kToolStart = Symbol("agent.run-collector.toolStart");
type MarkedSpan = Span & { [kChatStart]?: StartMark; [kToolStart]?: StartMark };

function zeroCounters(): { -readonly [K in keyof ToolCounters]: number } {
	return { total: 0, ok: 0, error: 0, skipped: 0, blocked: 0, timeout: 0, aborted: 0, totalLatencyMs: 0 };
}

function addCounters(target: { -readonly [K in keyof ToolCounters]: number }, src: ToolCounters): void {
	target.total += src.total;
	target.ok += src.ok;
	target.error += src.error;
	target.skipped += src.skipped;
	target.blocked += src.blocked;
	target.timeout += src.timeout;
	target.aborted += src.aborted;
	target.totalLatencyMs += src.totalLatencyMs;
}

function sortedRecord<V>(record: Record<string, V>): Record<string, V> {
	const out: Record<string, V> = {};
	for (const key of Object.keys(record).sort()) out[key] = record[key];
	return out;
}

function bumpMap(map: Record<string, number>, key: string, delta = 1): void {
	map[key] = (map[key] ?? 0) + delta;
}

export class AgentRunCollector {
	readonly #chats: ChatRecord[] = [];
	readonly #tools: ToolRecord[] = [];
	readonly #available = new Set<string>();
	readonly #invoked = new Set<string>();
	readonly #models = new Set<string>();
	readonly #providers = new Set<string>();
	#runEnded = false;

	get runEnded(): boolean {
		return this.#runEnded;
	}

	markRunEnded(): boolean {
		if (this.#runEnded) return false;
		this.#runEnded = true;
		return true;
	}

	noteAvailableTools(tools: readonly { readonly name: string }[] | undefined): void {
		if (tools) for (const t of tools) this.#available.add(t.name);
	}

	beginChat(
		span: Span,
		init: { readonly stepNumber: number; readonly model: Model; readonly provider?: string },
	): void {
		const provider = init.provider ?? init.model.provider;
		(span as MarkedSpan)[kChatStart] = {
			stepNumber: init.stepNumber,
			model: init.model.id,
			provider,
			startedAtMs: performance.now(),
		};
		this.#models.add(init.model.id);
		if (provider) this.#providers.add(provider);
	}

	endChat(
		span: Span,
		message: AssistantMessage,
		fields: { readonly costUsd: number | undefined; readonly costUnavailableReason: string | undefined },
	): void {
		const start = (span as MarkedSpan)[kChatStart];
		(span as MarkedSpan)[kChatStart] = undefined;
		const u = message.usage;
		// `inputTokens` includes cache reads/writes because callers sum each field independently.
		const cached = u?.cacheRead ?? 0;
		const write = u?.cacheWrite ?? 0;
		const input = (u?.input ?? 0) + cached + write;
		const output = u?.output ?? 0;
		this.#chats.push({
			stepNumber: start?.stepNumber ?? -1,
			model: start?.model ?? message.model,
			provider: start?.provider ?? message.provider,
			stopReason: message.stopReason,
			latencyMs: start ? Math.max(0, performance.now() - start.startedAtMs) : 0,
			inputTokens: input,
			outputTokens: output,
			cachedInputTokens: cached,
			cacheWriteTokens: write,
			reasoningOutputTokens: u?.reasoningTokens ?? 0,
			totalTokens: u?.totalTokens ?? input + output,
			costUsd: fields.costUsd,
			costUnavailableReason: fields.costUnavailableReason,
			errorType: message.stopReason === "error" || message.stopReason === "aborted" ? message.stopReason : undefined,
		});
	}

	failChat(span: Span, fields: { readonly errorType: string }): void {
		const start = (span as MarkedSpan)[kChatStart];
		(span as MarkedSpan)[kChatStart] = undefined;
		this.#chats.push({
			stepNumber: start?.stepNumber ?? -1,
			model: start?.model ?? "",
			provider: start?.provider ?? "",
			stopReason: "error",
			latencyMs: start ? Math.max(0, performance.now() - start.startedAtMs) : 0,
			inputTokens: 0,
			outputTokens: 0,
			cachedInputTokens: 0,
			cacheWriteTokens: 0,
			reasoningOutputTokens: 0,
			totalTokens: 0,
			costUsd: undefined,
			costUnavailableReason: undefined,
			errorType: fields.errorType,
		});
	}

	beginTool(span: Span, init: { readonly toolCallId: string; readonly toolName: string }): void {
		(span as MarkedSpan)[kToolStart] = {
			toolCallId: init.toolCallId,
			toolName: init.toolName,
			startedAtMs: performance.now(),
		};
		this.#invoked.add(init.toolName);
	}

	endTool(span: Span, fields: { readonly status: ToolStatus; readonly errorType: string | undefined }): void {
		const start = (span as MarkedSpan)[kToolStart];
		(span as MarkedSpan)[kToolStart] = undefined;
		this.#tools.push({
			toolCallId: start?.toolCallId ?? "",
			toolName: start?.toolName ?? "",
			status: fields.status,
			latencyMs: start ? Math.max(0, performance.now() - start.startedAtMs) : 0,
			errorType: fields.errorType,
		});
	}

	recordOrphanTool(record: {
		readonly toolCallId: string;
		readonly toolName: string;
		readonly status: ToolStatus;
	}): void {
		this.#invoked.add(record.toolName);
		this.#tools.push({
			toolCallId: record.toolCallId,
			toolName: record.toolName,
			status: record.status,
			latencyMs: 0,
			errorType: undefined,
		});
	}

	snapshot(opts: { readonly stepCount: number }): {
		readonly summary: AgentRunSummary;
		readonly coverage: AgentRunCoverage;
	} {
		const byStopReason: Record<string, number> = {};
		const byName: Record<string, { -readonly [K in keyof ToolCounters]: number }> = {};
		const errorsByType: Record<string, number> = {};
		const unavailable = new Set<string>();
		const totals = zeroCounters();
		let chatLatency = 0;
		let inputTokens = 0;
		let outputTokens = 0;
		let cachedInputTokens = 0;
		let cacheWriteTokens = 0;
		let reasoningOutputTokens = 0;
		let totalTokens = 0;
		let estimatedUsd = 0;

		for (const c of this.#chats) {
			chatLatency += c.latencyMs;
			inputTokens += c.inputTokens;
			outputTokens += c.outputTokens;
			cachedInputTokens += c.cachedInputTokens;
			cacheWriteTokens += c.cacheWriteTokens;
			reasoningOutputTokens += c.reasoningOutputTokens;
			totalTokens += c.totalTokens;
			if (c.stopReason) bumpMap(byStopReason, c.stopReason);
			if (c.costUsd != null) estimatedUsd += c.costUsd;
			if (c.costUnavailableReason) unavailable.add(c.costUnavailableReason);
			if (c.errorType) bumpMap(errorsByType, c.errorType);
		}
		for (const t of this.#tools) {
			totals.total++;
			totals[t.status]++;
			totals.totalLatencyMs += t.latencyMs;
			const entry = (byName[t.toolName] ??= zeroCounters());
			entry.total++;
			entry[t.status]++;
			entry.totalLatencyMs += t.latencyMs;
			if (t.errorType) bumpMap(errorsByType, t.errorType);
		}
		let errorTotal = 0;
		for (const v of Object.values(errorsByType)) errorTotal += v;

		const toolsAvailable = [...this.#available].sort();
		return {
			summary: {
				chats: { total: this.#chats.length, byStopReason: sortedRecord(byStopReason), totalLatencyMs: chatLatency },
				tools: { ...totals, byName: sortedRecord(byName) },
				usage: {
					inputTokens,
					outputTokens,
					cachedInputTokens,
					cacheWriteTokens,
					reasoningOutputTokens,
					totalTokens,
				},
				cost: { estimatedUsd, unavailableReasons: [...unavailable].sort() },
				errors: { total: errorTotal, byType: sortedRecord(errorsByType) },
				stepCount: opts.stepCount,
			},
			coverage: {
				toolsAvailable,
				toolsInvoked: [...this.#invoked].sort(),
				toolsUnused: toolsAvailable.filter(name => !this.#invoked.has(name)),
				modelsUsed: [...this.#models].sort(),
				providersUsed: [...this.#providers].sort(),
			},
		};
	}
}

export function aggregateAgentRunSummaries(summaries: readonly AgentRunSummary[]): AgentRunSummary {
	if (summaries.length === 0) return EMPTY_SUMMARY;
	if (summaries.length === 1) return summaries[0];
	const byStopReason: Record<string, number> = {};
	const byName: Record<string, { -readonly [K in keyof ToolCounters]: number }> = {};
	const errorsByType: Record<string, number> = {};
	const unavailable = new Set<string>();
	const totals = zeroCounters();
	let chatTotal = 0;
	let chatLatency = 0;
	let inputTokens = 0;
	let outputTokens = 0;
	let cachedInputTokens = 0;
	let cacheWriteTokens = 0;
	let reasoningOutputTokens = 0;
	let totalTokens = 0;
	let estimatedUsd = 0;
	let errorsTotal = 0;
	let stepCount = 0;

	for (const s of summaries) {
		chatTotal += s.chats.total;
		chatLatency += s.chats.totalLatencyMs;
		for (const [k, v] of Object.entries(s.chats.byStopReason)) bumpMap(byStopReason, k, v);
		addCounters(totals, s.tools);
		for (const [name, c] of Object.entries(s.tools.byName)) addCounters((byName[name] ??= zeroCounters()), c);
		inputTokens += s.usage.inputTokens;
		outputTokens += s.usage.outputTokens;
		cachedInputTokens += s.usage.cachedInputTokens;
		cacheWriteTokens += s.usage.cacheWriteTokens;
		reasoningOutputTokens += s.usage.reasoningOutputTokens;
		totalTokens += s.usage.totalTokens;
		estimatedUsd += s.cost.estimatedUsd;
		for (const r of s.cost.unavailableReasons) unavailable.add(r);
		for (const [k, v] of Object.entries(s.errors.byType)) bumpMap(errorsByType, k, v);
		errorsTotal += s.errors.total;
		stepCount += s.stepCount;
	}
	return {
		chats: { total: chatTotal, byStopReason: sortedRecord(byStopReason), totalLatencyMs: chatLatency },
		tools: { ...totals, byName: sortedRecord(byName) },
		usage: { inputTokens, outputTokens, cachedInputTokens, cacheWriteTokens, reasoningOutputTokens, totalTokens },
		cost: { estimatedUsd, unavailableReasons: [...unavailable].sort() },
		errors: { total: errorsTotal, byType: sortedRecord(errorsByType) },
		stepCount,
	};
}

export function aggregateAgentRunCoverage(coverages: readonly AgentRunCoverage[]): AgentRunCoverage {
	if (coverages.length === 0) return EMPTY_COVERAGE;
	if (coverages.length === 1) return coverages[0];
	const available = new Set<string>();
	const invoked = new Set<string>();
	const models = new Set<string>();
	const providers = new Set<string>();
	for (const c of coverages) {
		for (const t of c.toolsAvailable) available.add(t);
		for (const t of c.toolsInvoked) invoked.add(t);
		for (const m of c.modelsUsed) models.add(m);
		for (const p of c.providersUsed) providers.add(p);
	}
	const toolsAvailable = [...available].sort();
	return {
		toolsAvailable,
		toolsInvoked: [...invoked].sort(),
		toolsUnused: toolsAvailable.filter(name => !invoked.has(name)),
		modelsUsed: [...models].sort(),
		providersUsed: [...providers].sort(),
	};
}

const EMPTY_SUMMARY: AgentRunSummary = Object.freeze({
	chats: Object.freeze({ total: 0, byStopReason: Object.freeze({}), totalLatencyMs: 0 }),
	tools: Object.freeze({ ...zeroCounters(), byName: Object.freeze({}) }),
	usage: Object.freeze({
		inputTokens: 0,
		outputTokens: 0,
		cachedInputTokens: 0,
		cacheWriteTokens: 0,
		reasoningOutputTokens: 0,
		totalTokens: 0,
	}),
	cost: Object.freeze({ estimatedUsd: 0, unavailableReasons: Object.freeze([]) as readonly string[] }),
	errors: Object.freeze({ total: 0, byType: Object.freeze({}) }),
	stepCount: 0,
}) as AgentRunSummary;

const EMPTY_COVERAGE: AgentRunCoverage = Object.freeze({
	toolsAvailable: Object.freeze([]) as readonly string[],
	toolsInvoked: Object.freeze([]) as readonly string[],
	toolsUnused: Object.freeze([]) as readonly string[],
	modelsUsed: Object.freeze([]) as readonly string[],
	providersUsed: Object.freeze([]) as readonly string[],
}) as AgentRunCoverage;

export function emptyAgentRunSummary(): AgentRunSummary {
	return EMPTY_SUMMARY;
}

export function emptyAgentRunCoverage(): AgentRunCoverage {
	return EMPTY_COVERAGE;
}

export class ToolCallBlockedError extends Error {
	override readonly name = "ToolCallBlockedError";
	constructor(reason?: string) {
		super(reason ?? "Tool execution was blocked");
	}
}
