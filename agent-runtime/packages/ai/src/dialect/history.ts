import type { Context, ImageContent, Message, TextContent, ToolCall, ToolResultMessage } from "../types";
import { getDialectDefinition } from "./factory";
import type { Dialect, DialectToolResult, InbandTool } from "./types";

export function encodeInbandToolHistory(
	messages: Context["messages"],
	dialect: Dialect,
	tools: readonly InbandTool[] = [],
): Context["messages"] {
	const definition = getDialectDefinition(dialect);
	const out: Message[] = [];
	for (let i = 0; i < messages.length; i++) {
		const message = messages[i]!;
		if (message.role === "assistant") {
			const toolCalls = message.content.filter((b): b is ToolCall => b.type === "toolCall");
			if (toolCalls.length === 0) {
				out.push(message);
				continue;
			}
			const prose = message.content
				.filter((b): b is TextContent => b.type === "text")
				.map(b => b.text)
				.join("\n");
			const rendered = definition.renderAssistantToolCalls(toolCalls, { tools });
			const text = prose.trim().length > 0 ? `${prose.trimEnd()}\n${rendered}` : rendered;
			out.push({ ...message, content: [{ type: "text", text }] });
			continue;
		}
		if (message.role === "toolResult") {
			const results: DialectToolResult[] = [];
			const images: ImageContent[] = [];
			let j = i;
			while (j < messages.length && messages[j]!.role === "toolResult") {
				const result = messages[j] as ToolResultMessage;
				let text = "";
				for (const block of result.content) {
					if (block.type === "text") text += block.text;
					else if (block.type === "image") images.push(block);
				}
				results.push({
					id: result.toolCallId,
					name: result.toolName,
					index: results.length,
					text,
					isError: result.isError,
				});
				j++;
			}
			out.push({
				role: "user",
				content: [{ type: "text", text: definition.renderToolResults(results) }, ...images],
				timestamp: (messages[i] as ToolResultMessage).timestamp ?? Date.now(),
			});
			i = j - 1;
			continue;
		}
		out.push(message);
	}
	return out;
}
