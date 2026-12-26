import type { ToolResultMessage } from "@lina-agent-runtime/ai";
import type { AgentMessage, AgentToolCallingOptions } from "./types";

export const TOOL_RESULT_ADDITIONAL_CONTEXT = Symbol("tool-result-additional-context");

export type ToolResultWithAdditionalContext = ToolResultMessage & { [TOOL_RESULT_ADDITIONAL_CONTEXT]?: string };

export function transformToolResultMessage(
	message: ToolResultWithAdditionalContext,
	transformResult: AgentToolCallingOptions["transformToolResult"],
	sanitizeText?: AgentToolCallingOptions["sanitizeToolText"],
): ToolResultWithAdditionalContext {
	const transformed = transformResult?.(message, message.toolName) ?? message;
	const ctx = message[TOOL_RESULT_ADDITIONAL_CONTEXT];
	const safeCtx = ctx !== undefined && sanitizeText ? sanitizeText(ctx) : ctx;
	if (transformed === message && safeCtx === ctx) return message;
	return {
		...message,
		content: transformed.content,
		details: transformed.details,
		providerMetadata: transformed.providerMetadata,
		isError: transformed.isError ?? message.isError,
		useless: transformed.useless,
		noop: transformed.noop,
		...(safeCtx !== undefined ? { [TOOL_RESULT_ADDITIONAL_CONTEXT]: safeCtx } : {}),
	};
}

export function isNonBlankContext(value: unknown): value is string {
	return typeof value === "string" && value.trim().length > 0;
}

export function joinAdditionalContext(values: Iterable<string | undefined>): string | undefined {
	const seen = new Set<string>();
	const kept: string[] = [];
	for (const value of values) {
		if (!isNonBlankContext(value)) continue;
		const key = value.trim();
		if (seen.has(key)) continue;
		seen.add(key);
		kept.push(value);
	}
	return kept.length > 0 ? kept.join("\n\n") : undefined;
}

export function createAdditionalContextMessage(text: string): AgentMessage {
	return { role: "developer", content: [{ type: "text", text }], attribution: "agent", timestamp: Date.now() };
}
