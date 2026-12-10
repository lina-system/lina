/** Truncates long tool results from ended turns deterministically to preserve prompt prefix cache. */
import type { ToolResultMessage } from "@oh-my-pi/pi-ai";
import { prompt } from "@oh-my-pi/pi-utils";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
import { parseSessionEntries } from "../packages/coding-agent/src/session/session-loader";
import endedResult from "./ended-result.md" with { type: "text" };

const ENDED_RESULT = 3_000;
const [NOTE_START, NOTE_END] = endedResult.trim().split("{{left}}");
const resultKey = (m: Pick<ToolResultMessage, "toolCallId" | "timestamp">) => `${m.toolCallId}\n${m.timestamp}`;

export function endedResults(lines: readonly string[]): Set<string> {
	const ended = new Set<string>();
	for (const entry of parseSessionEntries(lines.map(line => `${line}\n`).join(""))) {
		if (entry.type === "message" && entry.message.role === "toolResult") ended.add(resultKey(entry.message));
	}
	return ended;
}

function isCut(text: string): boolean {
	const at = text.lastIndexOf("\n");
	if (at < 0) return false;
	const note = text.slice(at + 1);
	if (note.length <= NOTE_START.length + NOTE_END.length) return false;
	if (!note.startsWith(NOTE_START) || !note.endsWith(NOTE_END)) return false;
	const left = note.slice(NOTE_START.length, note.length - NOTE_END.length);
	return /^[1-9][0-9]*$/.test(left) && Array.from(text.slice(0, at)).length === ENDED_RESULT;
}

function cut(message: ToolResultMessage): ToolResultMessage {
	const text = message.content
		.filter(part => part.type === "text")
		.map(part => part.text)
		.join("\n");
	const chars = Array.from(text);
	if (chars.length <= ENDED_RESULT || isCut(text)) return message;
	const note = prompt.render(endedResult, { left: chars.length - ENDED_RESULT }).trim();
	return {
		...message,
		content: [{ type: "text", text: `${chars.slice(0, ENDED_RESULT).join("")}\n${note}` }, ...message.content.filter(p => p.type !== "text")],
	};
}

export function createEndedResultsExtension(ended: ReadonlySet<string>): ExtensionFactory {
	return pi => {
		if (ended.size === 0) return;
		pi.on("context", event => ({
			messages: event.messages.map(m => (m.role === "toolResult" && ended.has(resultKey(m)) ? cut(m) : m)),
		}));
	};
}
