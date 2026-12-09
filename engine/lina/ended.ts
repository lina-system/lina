/**
 * A long tool result of a turn that has ended goes out cut in every request: its start, then a line that says how much
 * was left out and that running the tool again reads it. The core names the stored lines of ended turns
 * (`open.ended_lines`), and the cut depends on a result's text alone, so every later request carries the same bytes and
 * the cached start of the conversation stays. A result the core already cut goes out as it is.
 */
import type { ToolResultMessage } from "@oh-my-pi/pi-ai";
import { prompt } from "@oh-my-pi/pi-utils";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
import { parseSessionEntries } from "../packages/coding-agent/src/session/session-loader";
import endedResult from "./ended-result.md" with { type: "text" };

/**
 * The characters of an ended turn's tool result a request carries, as on the core's former loop and in the lines the
 * core writes for a shortened history (`wire::before`). It is above the 1,500-character preview of a host tool's result
 * too large for its round, so that preview and its saved path go out whole. An engine tool's line naming where the rest
 * was saved may fall past it; the note then says to run the tool again.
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

/** The note's words before and after the count, the same as the core's (`wire::before`). */
const [NOTE_START, NOTE_END] = endedResult.trim().split("{{left}}");

/**
 * Whether `text` is already a cut: {@link ENDED_RESULT} characters, a newline and the note. The lines the core writes
 * for a shortened history hold the results of ended turns so, and the note keeps the original's count.
 */
function isCut(text: string): boolean {
	const at = text.lastIndexOf("\n");
	if (at < 0) return false;
	const note = text.slice(at + 1);
	if (note.length <= NOTE_START.length + NOTE_END.length) return false;
	if (!note.startsWith(NOTE_START) || !note.endsWith(NOTE_END)) return false;
	const left = note.slice(NOTE_START.length, note.length - NOTE_END.length);
	return /^[1-9][0-9]*$/.test(left) && Array.from(text.slice(0, at)).length === ENDED_RESULT;
}

/**
 * The result as a request carries it: whole within {@link ENDED_RESULT} characters or when it is already a cut, else
 * cut, its images kept.
 */
function cut(message: ToolResultMessage): ToolResultMessage {
	const text = message.content
		.filter(part => part.type === "text")
		.map(part => part.text)
		.join("\n");
	// Counted in code points, as the core counts characters.
	const characters = Array.from(text);
	if (characters.length <= ENDED_RESULT || isCut(text)) return message;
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
