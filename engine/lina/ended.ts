/**
 * A long tool result of a turn that has ended goes out cut in every request: its start, then a line that says how much
 * was left out and that running the tool again reads it. The core names the stored lines of ended turns
 * (`open.ended_lines`), and the cut depends on a result's text alone, so every later request carries the same bytes and
 * the cached start of the conversation stays. The session's lines keep the whole text.
 */
import type { ToolResultMessage } from "@oh-my-pi/pi-ai";
import { prompt } from "@oh-my-pi/pi-utils";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
import { parseSessionEntries } from "../packages/coding-agent/src/session/session-loader";
import endedResult from "./ended-result.md" with { type: "text" };

/**
 * The characters of an ended turn's tool result a request carries, as on the core's former loop. It is above the
 * preview a result too large for its round already became, so that preview and its saved path go out whole, and below
 * the size of a web page or a long file.
 */
const ENDED_RESULT = 3_000;

/** A tool result as both the stored lines and a request's messages name it: the call it answers and when it came. */
function resultKey(message: Pick<ToolResultMessage, "toolCallId" | "timestamp">): string {
	return `${message.toolCallId}\n${message.timestamp}`;
}

/** The tool results among `lines`, the stored lines of turns that have ended. */
export function endedResults(lines: readonly string[]): Set<string> {
	const ended = new Set<string>();
	for (const entry of parseSessionEntries(lines.map(line => `${line}\n`).join(""))) {
		if (entry.type === "message" && entry.message.role === "toolResult") ended.add(resultKey(entry.message));
	}
	return ended;
}

/** The result as a request carries it: whole within {@link ENDED_RESULT} characters, else cut, its images kept. */
function cut(message: ToolResultMessage): ToolResultMessage {
	const text = message.content
		.filter(part => part.type === "text")
		.map(part => part.text)
		.join("\n");
	// Counted in code points, as the core counts characters.
	const characters = Array.from(text);
	if (characters.length <= ENDED_RESULT) return message;
	const note = prompt.render(endedResult, { left: characters.length - ENDED_RESULT }).trim();
	const start = characters.slice(0, ENDED_RESULT).join("");
	return {
		...message,
		content: [{ type: "text", text: `${start}\n${note}` }, ...message.content.filter(part => part.type !== "text")],
	};
}

/** Cuts the results named in `ended` in every request of the session's agent. */
export function createEndedResultsExtension(ended: ReadonlySet<string>): ExtensionFactory {
	return pi => {
		if (ended.size === 0) return;
		pi.on("context", event => ({
			messages: event.messages.map(message =>
				message.role === "toolResult" && ended.has(resultKey(message)) ? cut(message) : message,
			),
		}));
	};
}
