/** Wire-frame timing helpers keep durations and retry delays as non-negative integers for the core's `u64` decoder. */
import { describe, expect, test } from "bun:test";
import { extractRetryHint } from "../../packages/utils/src/fetch-retry";
import { nonNegativeMs, retryAfterMs, type SettledError, type UsageFrame } from "../frames";

function isNonNegativeInteger(value: unknown): boolean {
	return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

describe("wire frame timing", () => {
	test.each([
		['"retryDelay": "34.074824224s"', 34_075],
		["Please retry in 1.5005s", 1_501],
		["Please retry in 0.2ms", 1],
		["retry-after: 0", 0],
	])("extractRetryHint(%s) rounds up to non-negative integer %i ms", (message, expectedMs) => {
		const raw = extractRetryHint(undefined, message);
		expect(raw).toBeDefined();
		const rounded = retryAfterMs(raw!);
		expect(rounded).toBe(expectedMs);
		expect(isNonNegativeInteger(rounded)).toBe(true);

		const error: SettledError = { message, status: 429, retry_after_ms: rounded };
		const parsed = JSON.parse(JSON.stringify({ type: "settled", says: 1, outcome: "failed", error })) as {
			error: { retry_after_ms: unknown };
		};
		expect(parsed.error.retry_after_ms).toBe(expectedMs);
		expect(isNonNegativeInteger(parsed.error.retry_after_ms)).toBe(true);
	});

	test.each([
		[-50, 0],
		[-0.4, 0],
		[0, 0],
		[12.4, 12],
		[12.6, 13],
		[Number.NaN, 0],
	])("nonNegativeMs(%p) clamps and rounds to %i", (input, expected) => {
		const clamped = nonNegativeMs(input);
		expect(clamped).toBe(expected);
		expect(Object.is(clamped, expected)).toBe(true);
		expect(isNonNegativeInteger(clamped)).toBe(true);
	});

	test.each([
		[-10, 0],
		[-0.1, 0],
		[0, 0],
		[0.1, 1],
		[Number.NaN, 0],
	])("retryAfterMs(%p) clamps and ceils to %i", (input, expected) => {
		const clamped = retryAfterMs(input);
		expect(clamped).toBe(expected);
		expect(Object.is(clamped, expected)).toBe(true);
		expect(isNonNegativeInteger(clamped)).toBe(true);
	});

	test("backward clock deltas on usage frames serialize as 0", () => {
		const usage: UsageFrame = {
			type: "usage",
			model: "recorded-model",
			input: 10,
			output: 5,
			cache_read: 0,
			cache_write: 0,
			started_at: 1_700_000_000_000,
			duration_ms: nonNegativeMs(-50),
			first_token_ms: nonNegativeMs(-12.3),
			failed: false,
		};
		const parsed = JSON.parse(JSON.stringify(usage)) as { duration_ms: unknown; first_token_ms: unknown };
		expect(parsed.duration_ms).toBe(0);
		expect(parsed.first_token_ms).toBe(0);
		expect(isNonNegativeInteger(parsed.duration_ms)).toBe(true);
		expect(isNonNegativeInteger(parsed.first_token_ms)).toBe(true);
	});
});
