import {
	CloserIndexes,
	canCloseDelimiter,
	canOpenDelimiter,
	escapedAt,
	InlineClosers,
	matchDestination,
} from "./inline-closers";
import { TextRun, TextStops } from "./inline-text";

/** Token shapes emitted by the Markdown lexer. */
export namespace Tokens {
	export interface Blockquote {
		type: "blockquote";
		raw: string;
		text: string;
		tokens: Token[];
	}
	export interface Br {
		type: "br";
		raw: string;
	}
	export interface Checkbox {
		type: "checkbox";
		raw: string;
		checked: boolean;
	}
	export interface Code {
		type: "code";
		raw: string;
		codeBlockStyle?: "indented";
		lang?: string;
		text: string;
		escaped?: boolean;
	}
	export interface Codespan {
		type: "codespan";
		raw: string;
		text: string;
	}
	export interface Def {
		type: "def";
		raw: string;
		tag: string;
		href: string;
		title?: string;
	}
	export interface Del {
		type: "del";
		raw: string;
		text: string;
		tokens: Token[];
	}
	export interface Em {
		type: "em";
		raw: string;
		text: string;
		tokens: Token[];
	}
	export interface Escape {
		type: "escape";
		raw: string;
		text: string;
	}
	export interface Generic {
		// Upstream marked deliberately permits arbitrary extension-token fields.
		[key: string]: any;
		type: string;
		raw: string;
		tokens?: Token[];
	}
	export interface Heading {
		type: "heading";
		raw: string;
		depth: number;
		text: string;
		tokens: Token[];
	}
	export interface Hr {
		type: "hr";
		raw: string;
	}
	export interface HTML {
		type: "html";
		raw: string;
		pre?: boolean;
		text: string;
		block: boolean;
		inLink?: boolean;
		inRawBlock?: boolean;
	}
	export interface Image {
		type: "image";
		raw: string;
		href: string;
		title: string | null;
		text: string;
		tokens: Token[];
	}
	export interface Link {
		type: "link";
		raw: string;
		href: string;
		title?: string | null;
		text: string;
		tokens: Token[];
	}
	export interface List {
		type: "list";
		raw: string;
		ordered: boolean;
		start: number | "";
		loose: boolean;
		items: ListItem[];
	}
	export interface ListItem {
		type: "list_item";
		raw: string;
		task: boolean;
		checked?: boolean;
		loose: boolean;
		text: string;
		tokens: Token[];
	}
	export interface Paragraph {
		type: "paragraph";
		raw: string;
		pre?: boolean;
		text: string;
		tokens: Token[];
	}
	export interface Space {
		type: "space";
		raw: string;
	}
	export interface Strong {
		type: "strong";
		raw: string;
		text: string;
		tokens: Token[];
	}
	export interface TableCell {
		text: string;
		tokens: Token[];
		header: boolean;
		align: "center" | "left" | "right" | null;
	}
	export interface Table {
		type: "table";
		raw: string;
		align: Array<"center" | "left" | "right" | null>;
		header: TableCell[];
		rows: TableCell[][];
	}
	export interface Text {
		type: "text";
		raw: string;
		text: string;
		tokens?: Token[];
		escaped?: boolean;
	}
}

type KnownToken =
	| Tokens.Blockquote
	| Tokens.Br
	| Tokens.Checkbox
	| Tokens.Code
	| Tokens.Codespan
	| Tokens.Def
	| Tokens.Del
	| Tokens.Em
	| Tokens.Escape
	| Tokens.Heading
	| Tokens.Hr
	| Tokens.HTML
	| Tokens.Image
	| Tokens.Link
	| Tokens.List
	| Tokens.ListItem
	| Tokens.Paragraph
	| Tokens.Space
	| Tokens.Strong
	| Tokens.Table
	| Tokens.Text;

export type Token = KnownToken | Tokens.Generic;
export type Links = Record<string, Pick<Tokens.Link | Tokens.Image, "href" | "title">>;
type TokensList = Token[] & { links: Links };

export interface TokenizerThis {
	lexer: Lexer;
	/**
	 * The whole source the lexer works through. The `src` a tokenizer receives is the part of it before `end` that
	 * starts at `end - src.length`. Tokenizers get one context object per source (shared with nested labels and
	 * emphasis inline), so a tokenizer can keep state for it in a `WeakMap`.
	 */
	source?: string;
	end?: number;
}
type TokenizerExtensionFunction = (
	this: TokenizerThis,
	src: string,
	tokens: Token[] | TokensList,
) => Tokens.Generic | undefined;
type TokenizerStartFunction = (this: TokenizerThis, src: string) => number | void;
/**
 * Offset form of a start hint: first index at or after `from` in `src` where the extension could match, or
 * `undefined` (not -1) for none; anything else below `from` throws. Read-only from that index forward so the answer
 * can be reused across text steps and nested inline sources.
 */
export type TokenizerStartFromFunction = (this: TokenizerThis, src: string, from: number) => number | undefined;

export interface TokenizerExtension {
	name: string;
	level: "block" | "inline";
	start?: TokenizerStartFunction;
	startFrom?: TokenizerStartFromFunction;
	tokenizer: TokenizerExtensionFunction;
	childTokens?: string[];
}
type RendererExtensionFunction = (this: { parser: Parser }, token: Tokens.Generic) => string | false | undefined;
interface RendererExtension {
	name: string;
	renderer: RendererExtensionFunction;
}
type TokenizerAndRendererExtension = TokenizerExtension | RendererExtension | (TokenizerExtension & RendererExtension);

interface TokenizerObject {
	url?(this: { lexer: Lexer }, src: string): Tokens.Link | undefined | false;
	lheading?(this: { lexer: Lexer }, src: string): Tokens.Heading | undefined | false;
	del?(this: { lexer: Lexer }, src: string, maskedSrc?: string, prevChar?: string): Tokens.Del | undefined | false;
}

interface ExtensionRegistry {
	block: TokenizerExtension[];
	inline: TokenizerExtension[];
	renderers: Record<string, RendererExtensionFunction>;
}

interface MarkedOptions {
	breaks?: boolean;
	gfm?: boolean;
	pedantic?: boolean;
	silent?: boolean;
	tokenizer?: TokenizerObject | null;
	tokenizerOverrides?: TokenizerObject;
	extensions?: ExtensionRegistry | null;
}

interface MarkedExtension extends Omit<MarkedOptions, "extensions"> {
	extensions?: TokenizerAndRendererExtension[] | null;
}

const DEFAULTS: MarkedOptions = {
	breaks: false,
	gfm: true,
	pedantic: false,
	silent: false,
	tokenizer: null,
	extensions: null,
};

function tokenList(links: Links = Object.create(null)): TokensList {
	const list = [] as unknown as TokensList;
	// Null-prototype map: user-controlled reference labels like `[x][constructor]` or `[x][__proto__]` must miss
	// instead of resolving to inherited Object.prototype properties (issue #10283).
	list.links = links;
	return list;
}

function unescapeMarkdown(value: string): string {
	return value.replace(/\\([!"#$%&'()*+,\-./:;<=>?@[\\\]^_`{|}~])/g, "$1");
}

function cleanUrl(value: string): string {
	return unescapeMarkdown(value.trim().replace(/^<|>$/g, ""));
}

function escapeHtml(value: string, encode = true): string {
	const out = value
		.replace(/&(?!(?:#\d+|#x[\da-f]+|\w+);)/gi, "&amp;")
		.replace(/</g, "&lt;")
		.replace(/>/g, "&gt;")
		.replace(/"/g, "&quot;")
		.replace(/'/g, "&#39;");
	return encode ? out : out.replace(/&amp;(#\d+|#x[\da-f]+|\w+);/gi, "&$1;");
}

function defaultDel(src: string, lexer: Lexer): Tokens.Del | undefined {
	if (!src.startsWith("~~") || /\s/.test(src[2] ?? "")) return undefined;
	let end = src.indexOf("~~", 2);
	while (end !== -1 && escapedAt(src, end)) end = src.indexOf("~~", end + 2);
	if (end < 2 || /\s/.test(src[end - 1] ?? "")) return undefined;
	const text = src.slice(2, end);
	return { type: "del", raw: src.slice(0, end + 2), text, tokens: lexer.inlineTokens(text) };
}

// Nested inline sources (link labels, emphasis text) share the root source's closers, text stops, and tokenizer
// context via a one-shot offer consumed only if `lexer.inlineTokens` reaches us with that exact string.
let offered: { lexer: Lexer; nested: NestedMatch; outer: InlineLex } | undefined;

function openInlineSource(src: string, lexer: Lexer, output: Token[]): InlineLex {
	const offer = offered;
	offered = undefined;
	const shared = offer?.lexer === lexer && offer.nested.src === src ? offer : undefined;
	const closers = shared ? shared.nested.closers : new InlineClosers(new CloserIndexes(src), src.length);
	return {
		src,
		lexer,
		output,
		closers,
		stops: shared ? shared.outer.stops.nested(src, closers.end) : new TextStops(src, lexer),
		textRun: new TextRun(src),
		context: shared ? shared.outer.context : { lexer, source: src, end: src.length },
		rest: src,
	};
}

function hasDefinitions(links: Links): boolean {
	if (Object.getPrototypeOf(links) !== null) return true;
	for (const _label in links) return true;
	return false;
}

interface NestedMatch {
	token: Tokens.Link | Tokens.Image | Tokens.Em | Tokens.Strong;
	src: string;
	closers: InlineClosers;
}

function matchLink(src: string, lexer: Lexer, closers: InlineClosers): NestedMatch | undefined {
	const image = src.startsWith("![");
	if (!image && !src.startsWith("[")) return undefined;
	const labelStart = image ? 2 : 1;
	const labelEnd = closers.closeSquare(src, labelStart);
	if (labelEnd === -1) return undefined;
	const label = src.slice(labelStart, labelEnd);
	let rawEnd: number;
	let href: string;
	let title: string | null;
	if (src[labelEnd + 1] === "(") {
		const destinationEnd = closers.closeRound(src, labelEnd + 2);
		if (destinationEnd === -1) return undefined;
		const titleMatch = matchDestination(src.slice(labelEnd + 2, destinationEnd));
		if (!titleMatch) return undefined;
		rawEnd = destinationEnd + 1;
		href = cleanUrl(titleMatch[1]!);
		title = titleMatch[2] ?? titleMatch[3] ?? titleMatch[4] ?? null;
	} else {
		rawEnd = labelEnd + 1;
		let refStart = labelStart;
		let refEnd = labelEnd;
		if (src[rawEnd] === "[") {
			const end = closers.closeSquare(src, rawEnd + 1);
			if (end === -1) return undefined;
			if (end > rawEnd + 1) {
				refStart = rawEnd + 1;
				refEnd = end;
			}
			rawEnd = end + 1;
		}
		// Definition labels come from `[^\]]+`, so a reference holding an unescaped "]" cannot resolve.
		const links = lexer.tokens.links;
		if (!hasDefinitions(links) || closers.squareCloserWithin(src, refStart, refEnd)) return undefined;
		const def = links[src.slice(refStart, refEnd).replace(/\s+/g, " ").toLowerCase()];
		if (!def) return undefined;
		href = def.href;
		title = def.title ?? null;
	}
	const raw = src.slice(0, rawEnd);
	// Nested images each unescape their label; skip scanning labels with no backslash escape.
	const token: Tokens.Image | Tokens.Link = image
		? {
				type: "image",
				raw,
				href,
				title,
				text: closers.escapeWithin(src, labelStart, labelEnd) ? unescapeMarkdown(label) : label,
				tokens: [],
			}
		: { type: "link", raw, href, title, text: label, tokens: [] };
	return { token, src: label, closers: closers.nested(src, labelEnd) };
}

function matchEmphasis(rest: string, output: Token[], closers: InlineClosers): NestedMatch | undefined {
	const marker = rest[0];
	if (marker !== "*" && marker !== "_") return undefined;
	const previous = output.at(-1)?.raw.at(-1) ?? "\n";
	const triple = marker.repeat(3);
	if (rest.startsWith(triple) && canOpenDelimiter(rest, 0, 3, marker, previous)) {
		const end = closers.findDelimiter(rest, triple, 3);
		if (end !== -1 && canCloseDelimiter(rest, end, marker)) {
			// Inner text keeps the inner pair (`**inner**`) so nested lexing produces `strong` inside `em`.
			const text = rest.slice(1, end + 2);
			return {
				token: { type: "em", raw: rest.slice(0, end + 3), text, tokens: [] },
				src: text,
				closers: closers.nested(rest, end + 2),
			};
		}
	}
	const width = rest[1] === marker ? 2 : 1;
	if (!canOpenDelimiter(rest, 0, width, marker, previous)) return undefined;
	const end = closers.closeEmphasis(rest, marker, width);
	if (end === -1) return undefined;
	const raw = rest.slice(0, end + width);
	const text = rest.slice(width, end);
	return {
		token: { type: width === 2 ? "strong" : "em", raw, text, tokens: [] },
		src: text,
		closers: closers.nested(rest, end),
	};
}

function trimBareUrl(candidate: string): string {
	// In CJK prose with no spaces between words, an unbalanced `)` before non-ASCII text closes surrounding parens.
	let depth = 0;
	let end = candidate.length;
	for (let i = 0; i < end; i++) {
		const char = candidate[i]!;
		if (char === "(") depth++;
		else if (char === ")" && depth > 0) depth--;
		else if (char === ")" && i + 1 < end && candidate.charCodeAt(i + 1) > 0x7f) end = i;
	}
	candidate = candidate.slice(0, end);
	end = candidate.length;
	while (end > 0 && ".,:;!?".includes(candidate[end - 1]!)) end--;
	let out = candidate.slice(0, end);
	let opens = 0;
	let closes = 0;
	for (const char of out) {
		if (char === "(") opens++;
		else if (char === ")") closes++;
	}
	while (closes-- > opens && out.endsWith(")")) out = out.slice(0, -1);
	return out;
}

interface InlineLex {
	readonly src: string;
	readonly lexer: Lexer;
	readonly output: Token[];
	readonly closers: InlineClosers;
	readonly stops: TextStops;
	readonly textRun: TextRun;
	readonly context: TokenizerThis;
	rest: string;
}

// Keep recursion frame tiny: `lexToNested` yields each link/image/emphasis before its inner text is lexed.
function inlineTokens(src: string, lexer: Lexer, output: Token[]): Token[] {
	const lex = openInlineSource(src, lexer, output);
	for (let nested = lexToNested(lex); nested; nested = lexToNested(lex)) {
		offered = { lexer, nested, outer: lex };
		nested.token.tokens = lexer.inlineTokens(nested.src);
		// Clear the offer in case an override returned without lexing `nested.src`.
		offered = undefined;
		output.push(nested.token);
	}
	return output;
}

function linkToken(raw: string, text: string, href: string): Tokens.Link {
	return { type: "link", raw, text, href, tokens: [{ type: "text", raw: text, text }] };
}

function lexToNested(lex: InlineLex): NestedMatch | undefined {
	const { src, lexer, output, closers, stops, textRun, context } = lex;
	context.end = closers.end;
	let rest = lex.rest;
	// A consumed token (extension, override, or escape) may leave the cursor inside a backtick run where a code span
	// may open; only a plain-text advance suppresses retrying an unclosed run narrower.
	let resumed = false;
	const consumeToken = (token: Token): void => {
		output.push(token);
		rest = rest.slice(token.raw.length);
		resumed = true;
	};
	while (rest !== "") {
		const resumedHere = resumed;
		resumed = false;
		let custom: Tokens.Generic | undefined;
		for (const extension of lexer.extensions.inline) {
			custom = extension.tokenizer.call(context, rest, output);
			if (custom?.raw) break;
		}
		if (custom?.raw) {
			consumeToken(custom);
			continue;
		}
		const escaped = /^\\([!"#$%&'()*+,\-./:;<=>?@[\\\]^_`{|}~])/.exec(rest);
		if (escaped) {
			consumeToken({ type: "escape", raw: escaped[0], text: escaped[1]! });
			continue;
		}
		const br = (lexer.options.breaks ? /^(?: {2,}|\\)?\n/ : /^(?: {2,}|\\)\n/).exec(rest);
		if (br) {
			consumeToken({ type: "br", raw: br[0] });
			continue;
		}
		if (rest[0] === "`") {
			const width = closers.codeOpenerWidth(rest, resumedHere);
			const end = closers.closeCode(rest, width);
			if (end !== -1) {
				const raw = rest.slice(0, end + width);
				let text = rest.slice(width, end).replace(/\n/g, " ");
				if (/^ .* $/.test(text) && text.trim() !== "") text = text.slice(1, -1);
				consumeToken({ type: "codespan", raw, text });
				continue;
			}
		}
		if (rest.startsWith("<")) {
			const autolink = closers.autolinkLength(rest);
			if (autolink !== -1) {
				const raw = rest.slice(0, autolink);
				const text = raw.slice(1, -1);
				consumeToken(
					linkToken(
						raw,
						text,
						text.includes("@") && !/^[a-z][a-z+.-]*:\/\//i.test(text) ? `mailto:${text}` : text,
					),
				);
				continue;
			}
			const html = closers.htmlLength(rest);
			if (html !== -1) {
				const raw = rest.slice(0, html);
				consumeToken({ type: "html", raw, inLink: false, inRawBlock: false, block: false, text: raw });
				continue;
			}
		}
		const nested = matchLink(rest, lexer, closers) ?? matchEmphasis(rest, output, closers);
		if (nested) {
			lex.rest = rest.slice(nested.token.raw.length);
			return nested;
		}
		if (rest.startsWith("~~")) {
			const override = lexer.tokenizerOverrides.del;
			let del: Tokens.Del | undefined | false = override ? override.call({ lexer }, rest, rest) : false;
			if (del === false) del = defaultDel(rest, lexer);
			if (del) {
				consumeToken(del);
				continue;
			}
		}
		const pos = src.length - rest.length;
		const urlOverride = lexer.tokenizerOverrides.url;
		let url: Tokens.Link | undefined | false = urlOverride ? urlOverride.call({ lexer }, rest) : false;
		if (url === false) {
			const match = stops.bareUrlCanStart(pos)
				? /^(?:(?:https?:\/\/|ftp:\/\/|www\.)[^\s<]+|[A-Za-z0-9._+-]+@[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)+)/i.exec(
						rest,
					)
				: null;
			if (match) {
				const text = trimBareUrl(match[0]);
				const href =
					text.includes("@") && !text.includes("://")
						? `mailto:${text}`
						: text.startsWith("www.")
							? `http://${text}`
							: text;
				url = linkToken(text, text, href);
			}
		}
		if (url) {
			consumeToken(url);
			continue;
		}
		const next = stops.textLength(rest);
		textRun.append(output, pos, pos + next);
		rest = rest.slice(next);
	}
	lex.rest = rest;
	return undefined;
}

function splitTableRow(line: string): string[] {
	let value = line.trim();
	if (value.startsWith("|")) value = value.slice(1);
	if (value.endsWith("|") && !value.endsWith("\\|")) value = value.slice(0, -1);
	const cells: string[] = [];
	let cell = "";
	for (let i = 0; i < value.length; i++) {
		const char = value[i]!;
		if (char === "|" && value[i - 1] !== "\\") {
			cells.push(cell.trim());
			cell = "";
		} else cell += char;
	}
	cells.push(cell.trim());
	return cells.map(entry => entry.replace(/\\\|/g, "|"));
}

const HEADING_RE = /^ {0,3}#{1,6}(?:\s|$)/;
const HR_RE = /^ {0,3}((?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})(?:\n|$)$/;
const LIST_RE = /^( {0,3})((?:[*+-])|(?:\d{1,9}[.)]))(?:[ \t]+|(?=\n|$))(.*?)(?:\n|$)$/;
const BLOCKQUOTE_RE = /^ {0,3}>/;
const DEFINITION_RE = /^ {0,3}\[[^\]]+\]:/;
const HTML_START_RE =
	/^ {0,3}(?:<!--|<(?:script|pre|style|textarea|address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|dd|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|frameset|h[1-6]|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|nav|noframes|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr|track|ul)(?:\s|\/?>))/i;

function isFence(line: string): RegExpExecArray | null {
	// Unicode line separators may occur in the info string; backtick fences disallow backticks there.
	const match = /^ {0,3}(`{3,}|~{3,})([^\n]*?)(?:\n|$)$/.exec(line);
	return match && match[1]!.startsWith("`") && match[2]!.includes("`") ? null : match;
}

function leadingSpacesUpTo4(line: string): number {
	let n = 0;
	while (n < 4 && line.charCodeAt(n) === 0x20) n++;
	return n;
}

/** Equivalent to `line.trim() === ""` without allocating a trimmed string. */
function isBlankLine(line: string): boolean {
	for (let i = 0; i < line.length; i++) {
		const c = line.charCodeAt(i);
		if (c === 0x20 || c === 0x09 || c === 0x0a || c === 0x0d) continue;
		if (c >= 0x21 && c <= 0x7e) return false;
		return line.trim() === "";
	}
	return true;
}

function isBlankNewline(line: string): boolean {
	return line.endsWith("\n") && isBlankLine(line);
}

function isSetextUnderline(line: string): boolean {
	const indent = leadingSpacesUpTo4(line);
	if (indent >= 4) return false;
	const ch = line.charCodeAt(indent);
	return (ch === 0x3d || ch === 0x2d) && /^ {0,3}(?:=+|-+)[ \t]*(?:\n|$)$/.test(line);
}

function isBlockStart(lines: string[], index: number): boolean {
	const line = lines[index] ?? "";
	if (line === "\n" || (line.charCodeAt(0) === 0x0a && /^\n+$/.test(line))) return true;
	const indent = leadingSpacesUpTo4(line);
	if (indent === 4) {
		if (/^ {4}\S/.test(line)) return true;
	} else {
		const ch = line.charCodeAt(indent);
		if ((ch === 0x60 || ch === 0x7e) && isFence(line)) return true;
		if (ch === 0x23 && HEADING_RE.test(line)) return true;
		if (ch === 0x3e && BLOCKQUOTE_RE.test(line)) return true;
		if (ch === 0x3c && HTML_START_RE.test(line)) return true;
		if (ch === 0x5b && DEFINITION_RE.test(line)) return true;
		if ((ch === 0x2a || ch === 0x2d || ch === 0x5f) && HR_RE.test(line)) return true;
		if ((ch === 0x2a || ch === 0x2b || ch === 0x2d || (ch >= 0x30 && ch <= 0x39)) && LIST_RE.test(line)) return true;
	}
	if (index + 1 < lines.length) {
		const next = lines[index + 1]!;
		if (isSetextUnderline(next)) return true;
		if (line.includes("|") && next.includes("-") && splitTableRow(next).every(c => /^:?-{1,}:?$/.test(c)))
			return true;
	}
	return false;
}

// Split strictly on `\n`: `.` stops at U+2028/U+2029, which end no Markdown line.
function lineArray(src: string): string[] {
	if (!src) return [];
	const lines: string[] = [];
	for (let start = 0; start < src.length;) {
		const nl = src.indexOf("\n", start);
		if (nl === -1) {
			lines.push(src.slice(start));
			break;
		}
		lines.push(src.slice(start, nl + 1));
		start = nl + 1;
	}
	return lines;
}

function stripFinalNewline(value: string): string {
	return value.endsWith("\n") ? value.slice(0, -1) : value;
}

function makeTable(lines: string[], index: number, lexer: Lexer): { token: Tokens.Table; count: number } | undefined {
	if (index + 1 >= lines.length) return undefined;
	const headerLine = lines[index]!;
	const delimiterLine = lines[index + 1]!;
	if (!headerLine.includes("|") || !delimiterLine.includes("-")) return undefined;
	const headerValues = splitTableRow(stripFinalNewline(headerLine));
	const delimiterValues = splitTableRow(stripFinalNewline(delimiterLine));
	if (headerValues.length !== delimiterValues.length || !delimiterValues.every(c => /^:?-{1,}:?$/.test(c)))
		return undefined;
	const align = delimiterValues.map(cell =>
		cell.startsWith(":") && cell.endsWith(":")
			? ("center" as const)
			: cell.startsWith(":")
				? ("left" as const)
				: cell.endsWith(":")
					? ("right" as const)
					: null,
	);
	let count = 2;
	const body: string[][] = [];
	while (index + count < lines.length && !isBlankLine(lines[index + count]!)) {
		const cells = splitTableRow(stripFinalNewline(lines[index + count]!));
		if (cells.length === 1 && !lines[index + count]!.includes("|")) break;
		while (cells.length < headerValues.length) cells.push("");
		body.push(cells.slice(0, headerValues.length));
		count++;
	}
	const cell = (text: string, column: number, header: boolean): Tokens.TableCell => ({
		text,
		tokens: lexer.inline(text, []),
		header,
		align: align[column]!,
	});
	const token: Tokens.Table = {
		type: "table",
		raw: lines.slice(index, index + count).join(""),
		header: headerValues.map((text, column) => cell(text, column, true)),
		align,
		rows: body.map(row => row.map((text, column) => cell(text, column, false))),
	};
	return { token, count };
}

function sameListMarker(match: RegExpExecArray | null, ordered: boolean, delimiter: string): boolean {
	if (!match) return false;
	return /^\d/.test(match[2]!) === ordered && (ordered ? match[2]!.at(-1) === delimiter : match[2] === delimiter);
}

function parseList(lines: string[], index: number, lexer: Lexer): { token: Tokens.List; count: number } | undefined {
	const first = LIST_RE.exec(lines[index]!);
	if (!first) return undefined;
	const ordered = /^\d/.test(first[2]!);
	const delimiter = ordered ? first[2]!.at(-1)! : first[2]!;
	const start = ordered ? Number.parseInt(first[2]!, 10) : "";
	const rawItems: Array<{ raw: string; text: string; taskRaw?: string; checked?: boolean }> = [];
	let cursor = index;
	while (cursor < lines.length) {
		const match = LIST_RE.exec(lines[cursor]!);
		if (!sameListMarker(match, ordered, delimiter)) break;
		const itemStart = cursor;
		const markerWidth = match![1]!.length + match![2]!.length + 1;
		let text = (match![3] ?? "") + (lines[cursor]!.endsWith("\n") ? "\n" : "");
		cursor++;
		while (cursor < lines.length) {
			const next = lines[cursor]!;
			const indent = /^ */.exec(next)![0].length;
			if (!isBlankLine(next) && indent <= first[1]!.length && isBlockStart(lines, cursor)) break;
			if (!/^\s/.test(next) && next !== "\n") break;
			if (isBlankNewline(next)) {
				let lookahead = cursor + 1;
				while (lookahead < lines.length && isBlankNewline(lines[lookahead]!)) lookahead++;
				// A blank line closes the list unless followed by a compatible item or indented content; keeping trailing
				// blanks outside the list raw preserves streaming prefix stability.
				if (lookahead >= lines.length) break;
				const following = lines[lookahead]!;
				if (/^ */.exec(following)![0].length <= first[1]!.length) {
					if (!sameListMarker(LIST_RE.exec(following), ordered, delimiter)) break;
				}
				text += next;
			} else {
				text += next.slice(Math.min(indent, markerWidth));
			}
			cursor++;
			if (/\n\s*\n$/.test(text) && cursor < lines.length && !/^\s/.test(lines[cursor]!)) break;
		}
		let raw = lines.slice(itemStart, cursor).join("");
		if (cursor === lines.length || isBlankNewline(lines[cursor]!)) raw = stripFinalNewline(raw);
		const task = /^\[([ xX])\][ \t]+/.exec(text);
		const taskRaw = task?.[0];
		const checked = task ? task[1]!.toLowerCase() === "x" : undefined;
		if (task) text = text.slice(task[0].length);
		rawItems.push({ raw, text: stripFinalNewline(text), taskRaw, checked });
	}
	if (rawItems.length === 0) return undefined;
	const raw = lines.slice(index, cursor).join("");
	const loose = rawItems.some(item => /\n\s*\n/.test(item.raw)) || /\n\s*\n/.test(raw);
	const items = rawItems.map(item => {
		let tokens = lexer.blockTokens(item.text, []);
		if (!loose) {
			tokens = tokens.map(token =>
				token.type === "paragraph"
					? ({ type: "text", raw: token.raw, text: token.text, tokens: token.tokens } as Tokens.Text)
					: token,
			);
		}
		if (item.taskRaw !== undefined)
			tokens.unshift({ type: "checkbox", raw: item.taskRaw, checked: item.checked === true });
		const listItem: Tokens.ListItem = {
			type: "list_item",
			raw: item.raw,
			task: item.taskRaw !== undefined,
			loose,
			text: item.text,
			tokens,
		};
		if (item.checked !== undefined) listItem.checked = item.checked;
		return listItem;
	});
	return { token: { type: "list", raw, ordered, start, loose, items }, count: cursor - index };
}

function blockTokens(src: string, lexer: Lexer, output: Token[]): Token[] {
	const lines = lineArray(src);
	// Precompute line offsets once when block extensions or an lheading override need `src.slice(...)`.
	const blockExtensions = lexer.extensions.block;
	const context: TokenizerThis = { lexer, source: src, end: src.length };
	const lheadingOverride = lexer.tokenizerOverrides.lheading;
	let lineStarts: number[] | undefined;
	if (blockExtensions.length > 0 || lheadingOverride) {
		lineStarts = [];
		for (let offset = 0, index = 0; index < lines.length; index++) {
			lineStarts.push(offset);
			offset += lines[index]!.length;
		}
	}
	let i = 0;
	while (i < lines.length) {
		let custom: Tokens.Generic | undefined;
		if (blockExtensions.length > 0) {
			const remaining = src.slice(lineStarts![i]);
			for (const extension of blockExtensions) {
				custom = extension.tokenizer.call(context, remaining, output);
				if (custom?.raw) break;
			}
		}
		if (custom?.raw) {
			output.push(custom);
			for (let consumed = custom.raw.length; i < lines.length && consumed > 0; i++) consumed -= lines[i]!.length;
			continue;
		}
		const line = lines[i]!;
		if (isBlankNewline(line)) {
			let raw = "";
			while (i < lines.length && isBlankNewline(lines[i]!)) raw += lines[i++]!;
			if (output.length > 0) {
				const previous = output.at(-1)!;
				if (previous.raw.endsWith("\n")) previous.raw = previous.raw.slice(0, -1);
				raw = `\n${raw}`;
			}
			if (raw.length > 1) output.push({ type: "space", raw });
			continue;
		}
		const indent = leadingSpacesUpTo4(line);
		if (indent === 4) {
			let raw = "";
			let text = "";
			while (i < lines.length && leadingSpacesUpTo4(lines[i]!) === 4) {
				raw += lines[i]!;
				text += lines[i++]!.slice(4);
				if (i + 1 < lines.length && isBlankNewline(lines[i]!) && leadingSpacesUpTo4(lines[i + 1]!) === 4) {
					raw += lines[i]!;
					text += lines[i++]!;
				}
			}
			if (i < lines.length && isBlankNewline(lines[i]!)) {
				raw = stripFinalNewline(raw);
				text = stripFinalNewline(text);
			}
			output.push({ type: "code", raw, codeBlockStyle: "indented", text: text.replace(/\n+$/, "\n") });
			continue;
		}
		const ch = line.charCodeAt(indent);
		if (ch === 0x60 || ch === 0x7e) {
			const fence = isFence(line);
			if (fence) {
				const marker = fence[1]!;
				let raw = line;
				let text = "";
				i++;
				const closer = new RegExp(`^ {0,3}${marker[0]}{${marker.length},}[ \\t]*(?:\\n|$)$`);
				while (i < lines.length) {
					const next = lines[i++]!;
					raw += next;
					if (closer.test(next)) break;
					text += next;
				}
				const rawToken = i < lines.length && isBlankNewline(lines[i]!) ? stripFinalNewline(raw) : raw;
				output.push({ type: "code", raw: rawToken, lang: fence[2]!.trim(), text: stripFinalNewline(text) });
				continue;
			}
		} else if (ch === 0x23) {
			const heading = /^ {0,3}(#{1,6})(?:[ \t]+|$)(.*?)(?:\n|$)$/.exec(line);
			if (heading) {
				const text = heading[2]!.replace(/[ \t]+#+[ \t]*$/, "").trim();
				const raw = i + 1 < lines.length && isBlankNewline(lines[i + 1]!) ? stripFinalNewline(line) : line;
				output.push({ type: "heading", raw, depth: heading[1]!.length, text, tokens: lexer.inline(text, []) });
				i++;
				continue;
			}
		} else if ((ch === 0x2a || ch === 0x2d || ch === 0x5f) && HR_RE.test(line)) {
			output.push({ type: "hr", raw: line });
			i++;
			continue;
		} else if (ch === 0x3e) {
			let raw = "";
			let text = "";
			while (i < lines.length) {
				const next = lines[i]!;
				if (BLOCKQUOTE_RE.test(next)) {
					raw += next;
					text += next.replace(/^ {0,3}>[ \t]?/, "");
					i++;
				} else if (!isBlankNewline(next) && !isBlockStart(lines, i)) {
					raw += next;
					text += next;
					i++;
				} else break;
			}
			text = stripFinalNewline(text);
			output.push({ type: "blockquote", raw, tokens: lexer.blockTokens(text, []), text });
			continue;
		} else if (ch === 0x3c && HTML_START_RE.test(line)) {
			let raw = line;
			const tag = /^ {0,3}<([A-Za-z][\w-]*)/.exec(line)?.[1]?.toLowerCase();
			i++;
			if (line.trimStart().startsWith("<!--")) {
				while (!raw.includes("-->") && i < lines.length) raw += lines[i++]!;
			} else if (tag) {
				// Closing tags never span lines, so testing each appended line avoids rescanning the block.
				const closeTag = new RegExp(`</${tag}>`, "i");
				if (!closeTag.test(raw)) {
					while (i < lines.length) {
						const next = lines[i++]!;
						raw += next;
						if (closeTag.test(next)) break;
					}
				}
			}
			const value = i < lines.length && isBlankNewline(lines[i]!) ? stripFinalNewline(raw) : raw;
			output.push({
				type: "html",
				block: true,
				raw: value,
				pre: tag === "pre" || tag === "script" || tag === "style",
				text: value,
			});
			continue;
		} else if (ch === 0x5b) {
			const def =
				/^ {0,3}\[([^\]]+)\]:[ \t]*(?:<([^>]+)>|(\S+))(?:[ \t]+(?:"([^"]*)"|'([^']*)'|\(([^)]*)\)))?[ \t]*(?:\n|$)$/.exec(
					line,
				);
			if (def) {
				const tag = def[1]!.replace(/\s+/g, " ").toLowerCase();
				const href = cleanUrl(def[2] ?? def[3] ?? "");
				const title = def[4] ?? def[5] ?? def[6];
				lexer.tokens.links[tag] = { href, title: title ?? null };
				const token: Tokens.Def = { type: "def", tag, raw: line, href };
				if (title !== undefined) token.title = title;
				output.push(token);
				i++;
				continue;
			}
		}
		if (ch === 0x2a || ch === 0x2b || ch === 0x2d || (ch >= 0x30 && ch <= 0x39)) {
			const list = parseList(lines, i, lexer);
			if (list) {
				output.push(list.token);
				i += list.count;
				continue;
			}
		}
		const table = makeTable(lines, i, lexer);
		if (table) {
			output.push(table.token);
			i += table.count;
			continue;
		}
		if (i + 1 < lines.length && isSetextUnderline(lines[i + 1]!)) {
			const fallback = lheadingOverride ? lheadingOverride.call({ lexer }, src.slice(lineStarts![i])) : false;
			if (fallback === false) {
				const raw = line + lines[i + 1]!;
				const text = stripFinalNewline(line);
				output.push({
					type: "heading",
					raw,
					depth: lines[i + 1]!.trimStart()[0] === "=" ? 1 : 2,
					text,
					tokens: lexer.inline(text, []),
				});
				i += 2;
				continue;
			}
			if (fallback) {
				output.push(fallback);
				i += Math.max(1, lineArray(fallback.raw).length);
				continue;
			}
		}
		let raw = line;
		i++;
		// CommonMark lazy continuation: an indented line directly attached to paragraph text stays in the paragraph,
		// whereas one after a whitespace-padded blank line opens an indented code block.
		let prevBlankish = false;
		while (i < lines.length) {
			const next = lines[i]!;
			const blank = isBlankLine(next);
			const indented = !blank && leadingSpacesUpTo4(next) === 4;
			if (indented ? prevBlankish : isBlockStart(lines, i)) break;
			prevBlankish = blank;
			raw += next;
			i++;
		}
		const text = stripFinalNewline(raw);
		output.push({ type: "paragraph", raw, text, tokens: lexer.inline(text, []) });
	}
	return output;
}

/** Stateful block and inline Markdown lexer. */
export class Lexer {
	tokens: TokensList;
	options: MarkedOptions;
	inlineQueue: Array<{ src: string; tokens: Token[] }> = [];
	tokenizerOverrides: TokenizerObject;
	extensions: ExtensionRegistry;

	constructor(options: MarkedOptions = {}) {
		this.options = { ...DEFAULTS, ...options };
		this.tokens = tokenList();
		this.extensions = options.extensions ?? { block: [], inline: [], renderers: {} };
		this.tokenizerOverrides = options.tokenizerOverrides ?? options.tokenizer ?? {};
	}

	static lex(src: string, options: MarkedOptions = {}): TokensList {
		return new Lexer(options).lex(src);
	}

	static lexInline(src: string, options: MarkedOptions = {}): Token[] {
		return new Lexer(options).inlineTokens(src);
	}

	lex(src: string): TokensList {
		this.tokens = tokenList();
		this.inlineQueue = [];
		this.blockTokens(src.replace(/\r\n|\r/g, "\n").replace(/\t/g, "    "), this.tokens);
		for (const queued of this.inlineQueue) this.inlineTokens(queued.src, queued.tokens);
		this.inlineQueue = [];
		return this.tokens;
	}

	blockTokens(src: string, tokens: Token[] | TokensList = this.tokens): Token[] | TokensList {
		return blockTokens(src, this, tokens);
	}

	inline(src: string, tokens: Token[] = []): Token[] {
		this.inlineQueue.push({ src, tokens });
		return tokens;
	}

	inlineTokens(src: string, tokens: Token[] = []): Token[] {
		return inlineTokens(src, this, tokens);
	}
}

export class Parser {
	readonly #renderers: Record<string, RendererExtensionFunction>;

	constructor(options: MarkedOptions = {}) {
		this.#renderers = options.extensions?.renderers ?? Object.create(null);
	}

	static parse(tokens: Token[], options: MarkedOptions = {}): string {
		return new Parser(options).parse(tokens);
	}

	static parseInline(tokens: Token[], options: MarkedOptions = {}): string {
		return new Parser(options).parseInline(tokens);
	}

	parse(tokens: Token[], inline = false): string {
		let out = "";
		for (const token of tokens) {
			const ext = this.#renderers[token.type];
			if (ext) {
				const rendered = ext.call({ parser: this }, token);
				if (rendered !== false && rendered !== undefined) {
					out += rendered;
					continue;
				}
			}
			out += this.#renderToken(token, inline);
		}
		return out;
	}

	parseInline(tokens: Token[]): string {
		return this.parse(tokens, true);
	}

	#renderToken(token: Token, inline: boolean): string {
		if (!inline) {
			switch (token.type) {
				case "space":
				case "def":
					return "";
				case "hr":
					return "<hr>\n";
				case "heading": {
					const h = token as Tokens.Heading;
					return `<h${h.depth}>${this.parse(h.tokens, true)}</h${h.depth}>\n`;
				}
				case "code": {
					const c = token as Tokens.Code;
					const lang = (c.lang ?? "").match(/^\S*/)?.[0] ?? "";
					return `<pre><code${lang ? ` class="language-${escapeHtml(lang)}"` : ""}>${c.escaped ? c.text : escapeHtml(c.text)}${c.text.endsWith("\n") ? "" : "\n"}</code></pre>\n`;
				}
				case "blockquote":
					return `<blockquote>\n${this.parse((token as Tokens.Blockquote).tokens)}</blockquote>\n`;
				case "list": {
					const list = token as Tokens.List;
					const tag = list.ordered ? "ol" : "ul";
					return `<${tag}${list.ordered && list.start !== 1 ? ` start="${list.start}"` : ""}>\n${list.items.map(item => `<li>${this.parse(item.tokens)}</li>\n`).join("")}</${tag}>\n`;
				}
				case "paragraph":
					return `<p>${this.parse((token as Tokens.Paragraph).tokens, true)}</p>\n`;
				case "table": {
					const table = token as Tokens.Table;
					const row = (cells: Tokens.TableCell[]) =>
						`<tr>\n${cells.map(c => `<${c.header ? "th" : "td"}${c.align ? ` align="${c.align}"` : ""}>${this.parse(c.tokens, true)}</${c.header ? "th" : "td"}>\n`).join("")}</tr>\n`;
					return `<table>\n<thead>\n${row(table.header)}</thead>\n${table.rows.length ? `<tbody>${table.rows.map(row).join("")}</tbody>` : ""}</table>\n`;
				}
				case "text": {
					const t = token as Tokens.Text;
					if (t.tokens) return this.parse(t.tokens, true);
				}
			}
		}
		switch (token.type) {
			case "escape":
			case "text":
				return escapeHtml((token as Tokens.Text | Tokens.Escape).text, false);
			case "checkbox":
				return `<input${(token as Tokens.Checkbox).checked ? ' checked=""' : ""} disabled="" type="checkbox"> `;
			case "html":
				return (token as Tokens.HTML).text;
			case "link": {
				const l = token as Tokens.Link;
				return `<a href="${escapeHtml(encodeURI(l.href))}"${l.title ? ` title="${escapeHtml(l.title)}"` : ""}>${this.parse(l.tokens, true)}</a>`;
			}
			case "image": {
				const img = token as Tokens.Image;
				return `<img src="${escapeHtml(encodeURI(img.href))}" alt="${escapeHtml(img.text)}"${img.title ? ` title="${escapeHtml(img.title)}"` : ""}>`;
			}
			case "strong":
				return `<strong>${this.parse((token as Tokens.Strong).tokens, true)}</strong>`;
			case "em":
				return `<em>${this.parse((token as Tokens.Em).tokens, true)}</em>`;
			case "codespan":
				return `<code>${escapeHtml((token as Tokens.Codespan).text)}</code>`;
			case "br":
				return "<br>";
			case "del":
				return `<del>${this.parse((token as Tokens.Del).tokens, true)}</del>`;
			default:
				if ("tokens" in token && token.tokens) return this.parse(token.tokens, true);
				return "text" in token && typeof token.text === "string" ? escapeHtml(token.text) : "";
		}
	}
}

function freshExtensions(): ExtensionRegistry {
	return { block: [], inline: [], renderers: Object.create(null) };
}

/** Configurable Markdown lexer and HTML parser. */
export class Marked {
	defaults: MarkedOptions;

	constructor(...extensions: MarkedExtension[]) {
		this.defaults = { ...DEFAULTS, extensions: freshExtensions() };
		if (extensions.length) this.use(...extensions);
	}

	use(...extensions: MarkedExtension[]): this {
		for (const extension of extensions) {
			const registry = this.defaults.extensions ?? freshExtensions();
			for (const ext of extension.extensions ?? []) {
				if ("tokenizer" in ext) registry[ext.level].unshift(ext);
				if ("renderer" in ext) registry.renderers[ext.name] = ext.renderer;
			}
			this.defaults.extensions = registry;
			if (extension.tokenizer) this.defaults.tokenizer = { ...this.defaults.tokenizer, ...extension.tokenizer };
			for (const key of ["breaks", "gfm", "pedantic", "silent"] as const) {
				if (extension[key] !== undefined) this.defaults[key] = extension[key];
			}
		}
		return this;
	}

	options(options: MarkedOptions): this {
		return this.setOptions(options);
	}

	#merge(options: MarkedOptions | null = null): MarkedOptions {
		return { ...this.defaults, ...options, extensions: options?.extensions ?? this.defaults.extensions };
	}

	setOptions(options: MarkedOptions): this {
		this.defaults = this.#merge(options);
		return this;
	}

	lexer(src: string, options?: MarkedOptions): TokensList {
		return Lexer.lex(src, this.#merge(options));
	}

	parser(tokens: Token[], options?: MarkedOptions): string {
		return Parser.parse(tokens, this.#merge(options));
	}

	parse(src: string, options: MarkedOptions | null = null): string {
		const merged = this.#merge(options);
		return Parser.parse(Lexer.lex(src, merged), merged);
	}

	parseInline(src: string, options?: MarkedOptions): string {
		const merged = this.#merge(options);
		return Parser.parseInline(Lexer.lexInline(src, merged), merged);
	}
}

const shared = new Marked();
export function marked(src: string, options: MarkedOptions | null = null): string {
	return shared.parse(src, options);
}
export const parse = marked;
export const lexer = Lexer.lex;
export const parser = Parser.parse;
export const defaults = DEFAULTS;
