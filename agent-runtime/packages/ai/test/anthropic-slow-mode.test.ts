import { describe, expect, it } from "bun:test";
import { type AnthropicOptions, streamAnthropic } from "@lina-agent-runtime/ai/providers/anthropic";
import {
	type AnthropicSlowModeFailure,
	type AnthropicSlowModeRetry,
	type AnthropicSlowModeSignal,
	parseAnthropicSlowModeHeaders,
} from "@lina-agent-runtime/ai/providers/anthropic-slow-mode";
import { withOfficialAnthropicEndpoint } from "./helpers";
import { textEvents } from "./helpers/tai10-anthropic";
import { testModel } from "./helpers/uai2";

withOfficialAnthropicEndpoint();

const MODEL = testModel("anthropic-messages", "anthropic", "claude-sonnet-4-5", {
	baseUrl: "https://api.anthropic.com",
	reasoning: false,
});

/** `anthropic-ratelimit-unified-*` headers from their suffixes. */
function unified(headers: Record<string, string>): Record<string, string> {
	const out: Record<string, string> = {};
	for (const suffix in headers) out[`anthropic-ratelimit-unified-${suffix}`] = headers[suffix]!;
	return out;
}

function successResponse(headers: Record<string, string> = {}): Response {
	const body = textEvents("Hello")
		.map(event => `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`)
		.join("");
	return new Response(body, { headers: { "content-type": "text/event-stream", ...headers } });
}

function rateLimited(headers: Record<string, string>): Response {
	return Response.json(
		{ type: "error", error: { type: "rate_limit_error", message: "rate_limit_error test" } },
		{ status: 429, headers: unified(headers) },
	);
}

/**
 * Streams one turn whose fetch serves `responses` in order (the last repeats) under slow-mode hooks.
 * Returns the result, the `anthropic-usage-limit` header of each attempt, and what the hooks saw.
 */
async function runSlowMode(
	responses: Array<() => Response>,
	active: () => boolean,
	decide: (failure: AnthropicSlowModeFailure) => AnthropicSlowModeRetry | undefined = () => undefined,
	options: AnthropicOptions = {},
) {
	const usageLimitHeaders: (string | null)[] = [];
	const observed: AnthropicSlowModeSignal[] = [];
	const failures: AnthropicSlowModeFailure[] = [];
	const result = await streamAnthropic(
		MODEL,
		{ messages: [{ role: "user", content: "hello", timestamp: 0 }] },
		{
			apiKey: "sk-ant-oat-test",
			fetch: async (_input, init) => {
				usageLimitHeaders.push(new Headers(init?.headers).get("anthropic-usage-limit"));
				return responses[Math.min(usageLimitHeaders.length, responses.length) - 1]!();
			},
			anthropicSlowMode: {
				isActive: active,
				observe: signal => void observed.push(signal),
				onFailure: failure => {
					failures.push(failure);
					return decide(failure);
				},
			},
			...options,
		},
	).result();
	return { result, usageLimitHeaders, observed, failures };
}

describe("parseAnthropicSlowModeHeaders", () => {
	it("converts server seconds to milliseconds and keeps known statuses", () => {
		const signal = parseAnthropicSlowModeHeaders(
			unified({
				"slow-offer": "treatment",
				"slow-status": "slot_busy",
				"slow-retry-after": "15",
				"slow-max-wait": "600",
				"slow-budget-utilization": "0.25",
				reset: "1780405800",
				"representative-claim": "five_hour",
			}),
		);
		expect(signal).toEqual({
			offer: "treatment",
			status: "slot_busy",
			retryAfterMs: 15_000,
			maxWaitMs: 600_000,
			budgetUtilization: 0.25,
			unifiedResetAtSec: 1780405800,
			unifiedLimitClaim: true,
			overageInUse: false,
		});
	});

	it("maps an unknown status to `unrecognized` and ignores a non-experiment offer value", () => {
		const signal = parseAnthropicSlowModeHeaders(
			new Headers(unified({ "slow-offer": "holdout", "slow-status": "paused_for_maintenance" })),
		);
		expect(signal?.offer).toBeUndefined();
		expect(signal?.status).toBe("unrecognized");
	});

	it("reads wrap-up utilization only from unified-status responses, keeping zero readings", () => {
		const inWindow = parseAnthropicSlowModeHeaders(
			unified({
				status: "allowed",
				"grace-5h-utilization": "0.4",
				"grace-7d-utilization": "garbage",
				"overage-status": "allowed_warning",
			}),
		);
		expect(inWindow).toMatchObject({ graceUtilization: { fiveHour: 0.4, sevenDay: 0 }, overageAllowed: true });
		// The closing response carries no other slow facts but must still reach the controller.
		expect(parseAnthropicSlowModeHeaders(unified({ status: "allowed" }))?.graceUtilization).toEqual({
			fiveHour: 0,
			sevenDay: 0,
		});
		const noStatus = unified({ "grace-5h-utilization": "0.4", "5h-reset": "1780405800" });
		expect(parseAnthropicSlowModeHeaders(noStatus)?.graceUtilization).toBeUndefined();
	});

	it("returns undefined when a response carries no slow-lane or unified-limit facts", () => {
		expect(parseAnthropicSlowModeHeaders({ "content-type": "text/event-stream" })).toBeUndefined();
		expect(parseAnthropicSlowModeHeaders(undefined)).toBeUndefined();
	});
});

describe("Anthropic provider slow mode", () => {
	// API-key requests are outside the subscription lane even when the caller is active.
	it.each([
		["sk-ant-oat-test", false, null],
		["sk-ant-api03-test", true, null],
	])("stamps `anthropic-usage-limit: slow` for %s with active=%p: %p", async (apiKey, active, header) => {
		const run = await runSlowMode([() => successResponse()], () => active, undefined, { apiKey });
		expect(run.usageLimitHeaders).toEqual([header]);
	});
});
