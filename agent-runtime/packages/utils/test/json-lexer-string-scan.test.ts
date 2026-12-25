import { afterEach, describe, expect, it, vi } from "bun:test";
import { JsonLexer, QUOTE } from "@lina-agent-runtime/utils/json-lexer";
import { parseStreamingJson } from "@lina-agent-runtime/utils/json-parse";

afterEach(() => {
	vi.restoreAllMocks();
});

/** Characters looked at through `indexOf` and `charCodeAt` while running `fn`. The lexer scans with these two; no other read is counted. */
function countCharsRead(fn: () => void): number {
	const { indexOf, charCodeAt } = String.prototype;
	let read = 0;
	const searches = vi.spyOn(String.prototype, "indexOf").mockImplementation(function (this: string, needle, from = 0) {
		const at = indexOf.call(this, needle, from);
		read += (at === -1 ? this.length : at + needle.length) - from;
		return at;
	});
	const lookups = vi.spyOn(String.prototype, "charCodeAt").mockImplementation(function (this: string, index) {
		read++;
		return charCodeAt.call(this, index);
	});
	fn();
	searches.mockRestore();
	lookups.mockRestore();
	return read;
}

/** `indexOf` calls made while running `fn`, by searched needle. */
function countSearches(fn: () => void): string[] {
	const indexOf = vi.spyOn(String.prototype, "indexOf");
	fn();
	const needles = indexOf.mock.calls.map(args => String(args[0]));
	indexOf.mockRestore();
	return needles;
}

// Streaming arguments re-lex on every append, so string scanning must remain linear.
describe("JsonLexer string scan", () => {
	it.each([
		["`", 0x60],
		["「", 0x300c],
	] as const)("honors a nonstandard %s delimiter after a long run", (delimiter, quote) => {
		const prefix = "prefix: ";
		const value = "abc".repeat(32);
		const lexer = new JsonLexer(`${prefix}${delimiter}${value}${delimiter},next`, "strict", prefix.length);

		expect(lexer.string(quote)).toEqual({ value, complete: true, stableLen: value.length });
		expect(lexer.src.slice(lexer.pos)).toBe(",next");
	});

	it("does not reinterpret a wrapped delimiter as an escape while streaming", () => {
		const value = `${"abc".repeat(32)}\`,next`;
		const lexer = new JsonLexer(`\`${value}`, "incoming");
		expect(lexer.string(0x10060)).toEqual({ value, complete: false, stableLen: value.length });
	});

	it.each([
		["adjacent escapes", "\\\\", false],
		["mixed text and escapes", `${"a".repeat(64)}\\n`, true],
	])("does not re-search for the closer for each of the %s", (_label, unit, countOnlyClosers) => {
		const src = `"${unit.repeat(4096)}${"x".repeat(64)}"`;
		const value = JSON.parse(src) as string;
		let progress: unknown;
		const searches = countSearches(() => {
			progress = new JsonLexer(src, "strict").string(QUOTE);
		});
		expect(searches.filter(needle => !countOnlyClosers || needle === '"').length).toBeLessThan(16);
		expect(progress).toEqual({ value, complete: true, stableLen: value.length });
	});

	it("keeps escape-dense strings linear", () => {
		const src = `"${"a\\\\".repeat(4096)}"`;
		const read = countCharsRead(() => new JsonLexer(src, "strict").string(QUOTE));
		// Fewer reads than characters would mean that the scan no longer goes through the counted methods.
		expect(read).toBeGreaterThanOrEqual(src.length);
		// Rescanning the remaining string per unit would read about 2,000 times its length.
		expect(read).toBeLessThan(4 * src.length);
	});

	it("shares one backslash search across escape-free sibling strings", () => {
		// Without a backslash, each string's search runs to the end of the
		// document; repeating it per sibling string is quadratic in the object.
		const entries = Array.from({ length: 512 }, (_, k) => [`key${k}`, `value number ${k}`] as const);
		const json = JSON.stringify(Object.fromEntries(entries));
		// Drop the closing `}` so the lexer parses it, not the JSON.parse fast path.
		const partial = json.slice(0, -1);
		let parsed: unknown;
		const searches = countSearches(() => {
			parsed = parseStreamingJson(partial);
		});

		expect(searches.filter(needle => needle === "\\").length).toBeLessThan(4);
		expect(parsed).toEqual(Object.fromEntries(entries));
	});

	it("re-searches backslashes when the cursor moves before the cached range", () => {
		const first = '"a\\nb"';
		const src = `${first} "${"x".repeat(64)}"`;
		const lexer = new JsonLexer(src, "strict", first.length + 1);
		expect(lexer.string(QUOTE).value).toBe("x".repeat(64));

		lexer.pos = 0;
		expect(lexer.string(QUOTE)).toEqual({ value: "a\nb", complete: true, stableLen: 3 });
	});

	it("decodes long mixed runs of text and escapes", () => {
		const body = 'C:\\\\Users\\\\me\\\\file \\"quoted\\" \\n line \\u00e9 '.repeat(400);
		const src = `"${body}"`;
		expect(new JsonLexer(src, "strict").string(QUOTE).value).toBe(JSON.parse(src));
	});

	it("keeps a trailing split escape unstable after skipping a long run", () => {
		const prefix = "x".repeat(128);
		expect(new JsonLexer(`"${prefix}\\uD83D`, "incoming").string(QUOTE)).toEqual({
			value: `${prefix}\ud83d`,
			stableLen: prefix.length,
			complete: false,
		});
		// No closing `"}`: complete JSON would take the JSON.parse fast path.
		expect(parseStreamingJson<{ text: string }>(`{"text":"${prefix}\\uD83D\\uDE00`)).toEqual({
			text: `${prefix}😀`,
		});
	});

	it("preserves inner quote recovery and following fields after a long run", () => {
		const prefix = "x".repeat(128);
		expect(
			parseStreamingJson<{ text: string; next: number }>(`{"text":"${prefix}say "hello" again", "next": 1}`),
		).toEqual({
			text: `${prefix}say "hello" again`,
			next: 1,
		});
	});
});
