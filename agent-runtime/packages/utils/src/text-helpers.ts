/** Pure text/theme helpers shared without depending on @oh-my-pi/pi-tui. */

import { sanitizeText } from "./sanitize-text";

/** Every whitespace run (line breaks and tabs included) collapsed to one space, trimmed. */
export function flattenLine(text: string): string {
	return text.replace(/\s+/g, " ").trim();
}

/** Control characters and escape sequences stripped for a single-line summary. */
export function stripControl(text: string): string {
	return sanitizeText(text);
}

/** Tabs expanded and line breaks collapsed to spaces, for text confined to one row. */
export function singleLine(text: string): string {
	return text.replaceAll("\t", "   ").replace(/[\r\n]+/g, " ");
}

const ENTITY: Readonly<Record<string, string>> = {
	amp: "&",
	lt: "<",
	gt: ">",
	quot: '"',
	apos: "'",
	nbsp: " ",
};

/** Decode HTML character references (`&amp;`, `&#128512;`, `&#x1F600;`). */
export function decodeEntities(text: string): string {
	if (!text.includes("&")) return text;
	return text.replace(/&(#\d+|#x[\da-f]+|[a-z]+);/gi, (whole, body: string) => {
		if (body[0] === "#") {
			const code = body[1] === "x" || body[1] === "X" ? Number.parseInt(body.slice(2), 16) : Number(body.slice(1));
			return Number.isFinite(code) && code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : whole;
		}
		return ENTITY[body.toLowerCase()] ?? whole;
	});
}

/** Foreground color tokens a theme file declares. */
export const FOREGROUND_KEYS = [
	"accent",
	"border",
	"borderAccent",
	"borderMuted",
	"success",
	"error",
	"warning",
	"muted",
	"dim",
	"text",
	"assistantMessageText",
	"thinkingText",
	"userMessageText",
	"customMessageText",
	"customMessageLabel",
	"toolTitle",
	"toolOutput",
	"mdHeading",
	"mdLink",
	"mdExtensionLink",
	"mdLinkUrl",
	"mdCode",
	"mdCodeBlock",
	"mdCodeBlockBorder",
	"mdQuote",
	"mdQuoteBorder",
	"mdHr",
	"mdListBullet",
	"toolDiffAdded",
	"toolDiffRemoved",
	"toolDiffContext",
	"syntaxComment",
	"syntaxKeyword",
	"syntaxFunction",
	"syntaxVariable",
	"syntaxString",
	"syntaxNumber",
	"syntaxType",
	"syntaxOperator",
	"syntaxPunctuation",
	"thinkingOff",
	"thinkingMinimal",
	"thinkingLow",
	"thinkingMedium",
	"thinkingHigh",
	"thinkingXhigh",
	"thinkingMax",
	"bashMode",
	"pythonMode",
	"btwMode",
	"statusLineSep",
	"statusLineModel",
	"statusLinePath",
	"statusLineGitClean",
	"statusLineGitDirty",
	"statusLineContext",
	"statusLineSpend",
	"statusLineStaged",
	"statusLineDirty",
	"statusLineUntracked",
	"statusLineOutput",
	"statusLineCost",
	"statusLineSubagents",
	"subagent1",
	"subagent2",
	"subagent3",
	"subagent4",
	"subagent5",
	"subagent6",
] as const;

export type ForegroundKey = (typeof FOREGROUND_KEYS)[number];

const FOREGROUND_KEY_SET: ReadonlySet<string> = new Set(FOREGROUND_KEYS);

/** Whether `key` names a foreground color token. */
export function isForegroundKey(key: string): key is ForegroundKey {
	return FOREGROUND_KEY_SET.has(key);
}
