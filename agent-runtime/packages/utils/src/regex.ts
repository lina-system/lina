/** `RegExp` that cannot backtrack catastrophically, with JavaScript's own matches; see {@link LinearRegExp}. */
export type { RegexStream } from "./regex/stream";
export * from "./regex/linear-regexp";

/** Capturing groups in `source`, ignoring escapes and (under `v`) nested classes. */
export function countCapturingGroups(source: string, flags = ""): number {
	const unicodeSets = flags.includes("v");
	let count = 0;
	for (let index = 0; index < source.length; index++) {
		const char = source[index];
		if (char === "\\") index++;
		else if (char === "[") {
			let depth = 1;
			for (index++; index < source.length && depth > 0; index++) {
				if (source[index] === "\\") index++;
				else if (source[index] === "]") depth--;
				else if (unicodeSets && source[index] === "[") depth++;
			}
			index--;
		} else if (char === "(" && (source[index + 1] !== "?" || isGroupName(source, index))) {
			count++;
		}
	}
	return count;
}

function isGroupName(source: string, open: number): boolean {
	return source[open + 1] === "?" && source[open + 2] === "<" && source[open + 3] !== "=" && source[open + 3] !== "!";
}
