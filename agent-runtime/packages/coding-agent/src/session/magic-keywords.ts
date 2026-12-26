import { keywordInProse } from "./markdown-prose";

/** Characters that bind a magic keyword into an identifier or path segment. */
const LEFT_BOUNDARY = String.raw`(?<![\p{L}\p{N}_./\\-])(?<!::)`;

/** Characters that cannot immediately follow a standalone magic keyword. */
const RIGHT_BOUNDARY = String.raw`(?![\p{L}\p{N}_/\\-])(?!\.[\p{L}\p{N}_-])(?!\()`;

/**
 * Build a case-sensitive matcher for `word` at prose punctuation boundaries.
 *
 * Sentence punctuation and quotes may touch the keyword, but letters, digits,
 * underscores, slashes, backslashes, hyphens, file-extension dots, symbol
 * references (`foo::keyword`), and immediate call parentheses (`keyword()`)
 * keep the occurrence embedded in code rather than prose.
 */
function magicKeywordRegex(word: string, flags = ""): RegExp {
	const escaped = word.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&");
	return new RegExp(`${LEFT_BOUNDARY}${escaped}${RIGHT_BOUNDARY}`, `${flags}u`);
}

/** Non-global standalone-prose matcher per word, shared by detection paths. */
const matchers = new Map<string, RegExp>();

function matcherFor(word: string): RegExp {
	let matcher = matchers.get(word);
	if (!matcher) {
		matcher = magicKeywordRegex(word);
		matchers.set(word, matcher);
	}
	return matcher;
}

/**
 * Whether `text` contains `word` as standalone lowercase prose — never inside
 * a code block, inline code span, or XML/HTML section. Pure: does not require
 * `word` to be registered.
 */
export function containsMagicKeyword(text: string, word: string): boolean {
	return keywordInProse(text, matcherFor(word));
}
