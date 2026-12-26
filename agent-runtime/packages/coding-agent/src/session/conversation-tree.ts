import { textContent } from "./transcript/transcript-entry";

/**
 * The text of a message record's `content`, blocks joined by a space. Records are read unvalidated, so a
 * malformed one (content missing, an object, non-text or null blocks) yields what text it has, or "", rather
 * than throwing.
 */
export function recordText(content: unknown): string {
	if (typeof content === "string") return content;
	if (!Array.isArray(content)) return "";
	return textContent(
		content.filter(
			(block): block is { type: "text"; text: string } => block?.type === "text" && typeof block.text === "string",
		),
		" ",
	);
}
