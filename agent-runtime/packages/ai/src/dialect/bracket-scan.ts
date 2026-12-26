/**
 * Bracket-depth walks over call-argument text, shared by the Pythonic (gemini)
 * and token-string (gemma) argument parsers.
 */

/** Index just past a string or comment span opening at `i`, or -1 when none opens there. */
export type SpanSkip = (text: string, i: number) => number;

/** Index of the `close` delimiter matching `open` at `openIndex`, skipping spans; -1 when unclosed. */
export function matchClose(text: string, openIndex: number, open: string, close: string, skip: SpanSkip): number {
	let depth = 0;
	for (let i = openIndex; i < text.length;) {
		const skipped = skip(text, i);
		if (skipped !== -1) {
			i = skipped;
			continue;
		}
		const ch = text[i]!;
		if (ch === open) depth++;
		else if (ch === close && --depth === 0) return i;
		i++;
	}
	return -1;
}

function walkTopLevel(text: string, target: string, skip: SpanSkip, split: boolean): string[] | number {
	const parts: string[] = [];
	let depth = 0;
	let start = 0;
	for (let i = 0; i < text.length;) {
		const skipped = skip(text, i);
		if (skipped !== -1) {
			i = skipped;
			continue;
		}
		const ch = text[i]!;
		if (ch === "(" || ch === "[" || ch === "{") depth++;
		else if (ch === ")" || ch === "]" || ch === "}") depth--;
		else if (depth === 0 && ch === target) {
			if (!split) return i;
			parts.push(text.slice(start, i));
			start = i + 1;
		}
		i++;
	}
	if (!split) return -1;
	parts.push(text.slice(start));
	return parts;
}

/** Split on `sep` at bracket depth 0, skipping spans. */
export function splitTopLevel(text: string, sep: string, skip: SpanSkip): string[] {
	return walkTopLevel(text, sep, skip, true) as string[];
}

/** First index of `ch` at bracket depth 0, skipping spans; -1 when absent. */
export function topLevelIndexOf(text: string, ch: string, skip: SpanSkip): number {
	return walkTopLevel(text, ch, skip, false) as number;
}
