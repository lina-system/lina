import type { ToolResultMessage } from "@lina-agent-runtime/ai";
import { parseSpillUrl } from "@lina-agent-runtime/utils";
import type { AgentMessage, AgentToolCall } from "../types";
import type { SessionEntry } from "./entries";

export interface ProtectedToolContext {
	readonly toolResult: ToolResultMessage;
	readonly toolCall: AgentToolCall | undefined;
}

export type ProtectedToolMatcher = string | ((context: ProtectedToolContext) => boolean);

export function collectToolCallsById(
	entries: readonly SessionEntry[],
	start = 0,
	end = entries.length,
): Map<string, AgentToolCall> {
	const calls = new Map<string, AgentToolCall>();
	for (let i = start; i < end; i++) {
		const entry = entries[i];
		if (entry.type !== "message" || entry.message.role !== "assistant") continue;
		for (const block of entry.message.content) {
			if (block.type === "toolCall") calls.set(block.id, block);
		}
	}
	return calls;
}

export function getToolResultMessage(entry: SessionEntry): ToolResultMessage | undefined {
	if (entry.type !== "message") return undefined;
	const message = entry.message as AgentMessage;
	return message.role === "toolResult" ? (message as ToolResultMessage) : undefined;
}

export function getReadToolPath({ toolResult, toolCall }: ProtectedToolContext): string | undefined {
	if (toolResult.toolName !== "read" || toolCall?.name !== "read") return undefined;
	const path = (toolCall.arguments as Record<string, unknown>).path;
	return typeof path === "string" ? path : undefined;
}

export function isSkillReadToolResult(context: ProtectedToolContext): boolean {
	return getReadToolPath(context)?.startsWith("skill://") ?? false;
}

function isSpillPath(path: string | undefined): boolean {
	return path !== undefined && parseSpillUrl(path) !== undefined;
}

export function isArtifactRecoveryToolResult(context: ProtectedToolContext): boolean {
	if (isSpillPath(getReadToolPath(context))) return true;
	const meta = (context.toolResult.details as { meta?: { source?: { type?: string; value?: string } } } | undefined)
		?.meta;
	return meta?.source?.type === "internal" && isSpillPath(meta.source.value);
}

export function isProtectedToolResult(
	toolResult: ToolResultMessage,
	toolCall: AgentToolCall | undefined,
	matchers: readonly ProtectedToolMatcher[],
): boolean {
	for (const matcher of matchers) {
		if (typeof matcher === "string" ? toolResult.toolName === matcher : matcher({ toolResult, toolCall })) {
			return true;
		}
	}
	return false;
}
