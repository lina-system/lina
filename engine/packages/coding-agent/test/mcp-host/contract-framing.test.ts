import { describe, expect, it } from "bun:test";
import { encodeJsonLine } from "@lina-agent-runtime/coding-agent/mcp/host/contract";

const UNICODE_LINE_BOUNDARIES = /\r\n|[\n\r\v\f\x1c\x1d\x1e\u0085\u2028\u2029]/;
const RAW_UNICODE_LINE_SEPARATORS = /[\u0085\u2028\u2029]/;

function assertSingleJsonLine(encoded: string, expected: unknown): void {
	const rawBytes = new TextEncoder().encode(encoded);
	const lfCount = rawBytes.filter(byte => byte === 0x0a).length;
	expect(lfCount).toBe(1);
	expect(rawBytes[rawBytes.length - 1]).toBe(0x0a);
	expect(RAW_UNICODE_LINE_SEPARATORS.test(encoded)).toBe(false);

	const parts = encoded.split(UNICODE_LINE_BOUNDARIES);
	expect(parts).toHaveLength(2);
	expect(parts[1]).toBe("");
	expect(JSON.parse(parts[0]!)).toEqual(expected);
}

const CASES: ReadonlyArray<readonly [string, string]> = [
	["U+0085 (NEL)", "before\u0085after"],
	["U+2028 (LINE SEPARATOR)", "before\u2028after"],
	["U+2029 (PARAGRAPH SEPARATOR)", "before\u2029after"],
	["all three Unicode line separators", "nel:\u0085 ls:\u2028 ps:\u2029"],
	["literal backslash escapes", "literal \\u0085 \\u2028 \\u2029"],
	[
		"literal escapes mixed with raw separators and preceding backslashes",
		"mix \\u0085 \u0085 \\u2028 \u2028 \\u2029 \u2029 \\\u0085 \\\u2028 \\\u2029",
	],
];

describe("encodeJsonLine", () => {
	it.each(CASES)("emits one record and round-trips %s", (_label, payload) => {
		const message = {
			jsonrpc: "2.0",
			id: 1,
			method: "tools/call",
			params: {
				name: "echo",
				arguments: { text: payload },
			},
		};
		const encoded = encodeJsonLine(message);
		assertSingleJsonLine(encoded, message);
	});

	it("escapes Unicode line separators in object keys as well as values", () => {
		const message = {
			jsonrpc: "2.0",
			id: 2,
			result: {
				"k\u0085": "v1",
				"k\u2028": "v2",
				"k\u2029": "v3",
			},
		};
		const encoded = encodeJsonLine(message);
		assertSingleJsonLine(encoded, message);
	});
});
