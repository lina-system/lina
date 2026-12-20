/** Framing tests for `sendFrame` JSON-lines escaping of Unicode line separators. */
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as fsp from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { type EngineFrame, sendFrame, sendFramesTo } from "../frames";

const UNICODE_LINE_BOUNDARIES = /\r\n|[\n\r\v\f\x1c\x1d\x1e\u0085\u2028\u2029]/;
const RAW_UNICODE_LINE_SEPARATORS = /[\u0085\u2028\u2029]/;

async function captureFrameBytes(frame: EngineFrame): Promise<Uint8Array> {
	const dir = await fsp.mkdtemp(path.join(os.tmpdir(), "lina-send-frame-"));
	const file = path.join(dir, "frame.jsonl");
	const fd = fs.openSync(file, "w");
	try {
		sendFramesTo(fd);
		sendFrame(frame);
	} finally {
		sendFramesTo(1);
		fs.closeSync(fd);
	}
	try {
		return await Bun.file(file).bytes();
	} finally {
		await fsp.rm(dir, { recursive: true, force: true });
	}
}

function assertSingleJsonLine(rawBytes: Uint8Array, expected: unknown): void {
	const lfCount = rawBytes.filter(byte => byte === 0x0a).length;
	expect(lfCount).toBe(1);
	expect(rawBytes[rawBytes.length - 1]).toBe(0x0a);

	const text = new TextDecoder("utf-8", { fatal: true }).decode(rawBytes);
	expect(RAW_UNICODE_LINE_SEPARATORS.test(text)).toBe(false);

	const parts = text.split(UNICODE_LINE_BOUNDARIES);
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

describe("sendFrame", () => {
	test.each(CASES)("emits one record and round-trips %s", async (_label, payload) => {
		const frame: EngineFrame = { type: "line", line: payload };
		const rawBytes = await captureFrameBytes(frame);
		assertSingleJsonLine(rawBytes, frame);
	});
});
