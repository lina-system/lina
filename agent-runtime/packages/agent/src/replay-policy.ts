import type { AssistantMessage, Message, ToolResultMessage } from "@lina-agent-runtime/ai";

export const PROVIDER_ERROR_NOT_EXECUTED_TEXT =
	"Tool call was not executed because the provider stream ended with an error before the tool could run.";

export function isProviderRefusalMessage(message: AssistantMessage): boolean {
	const t = message.stopReason === "error" ? message.stopDetails?.type : undefined;
	return t === "refusal" || t === "sensitive";
}

export function toProviderReplayMessage(message: Message): Message | undefined {
	if (message.role === "assistant") return isProviderRefusalMessage(message) ? undefined : message;
	if (message.role !== "toolResult") return message;
	const d = (message as ToolResultMessage).details as { __synthetic?: unknown; source?: unknown } | undefined;
	// Drop upstream refusal text on replay so the classifier is not fed its own verdict.
	return d?.__synthetic === true && d.source === "assistant_stop_error"
		? { ...message, content: [{ type: "text", text: PROVIDER_ERROR_NOT_EXECUTED_TEXT }] }
		: message;
}

export function filterProviderReplayMessages(messages: readonly Message[]): Message[] {
	const out: Message[] = [];
	for (const m of messages) {
		const replay = toProviderReplayMessage(m);
		if (replay) out.push(replay);
	}
	return out;
}
