import type { AgentToolResult } from "@lina-engine/agent-core";
import type { ImageContent, TSchema } from "@lina-engine/ai";
import type { CustomTool } from "../extensibility/custom-tools/types";
import browserDescription from "../prompts/tools/browser-host.md" with { type: "text" };

/** The browser host a session drives: its base URL and the id of this session's run on it. */
export interface BrowserHost {
	url: string;
	run: string;
}

/** Every action of the host's `Call` union (services/browser/src/protocol.ts). */
export const BROWSER_ACTIONS = [
	"open",
	"goto",
	"tabs",
	"use",
	"close",
	"keep",
	"profile",
	"sign_in",
	"snapshot",
	"read_text",
	"wait_for_text",
	"click",
	"fill",
	"select",
	"press",
	"upload",
	"screenshot",
	"click_at",
	"downloads",
	"request",
] as const;

/** Actions that only look; the rest change a page, a tab, or something on a server. */
const LOOKING: ReadonlySet<string> = new Set([
	"tabs",
	"snapshot",
	"read_text",
	"wait_for_text",
	"screenshot",
	"downloads",
]);

const string = { type: "string" },
	boolean = { type: "boolean" },
	number = { type: "number" };
const BROWSER_PARAMETERS = {
	type: "object",
	properties: {
		action: { type: "string", enum: [...BROWSER_ACTIONS] },
		url: string,
		background: boolean,
		tab: string,
		scope: string,
		interactive: boolean,
		diff: boolean,
		ref: string,
		role: string,
		name: string,
		item: string,
		value: string,
		key: string,
		files: { type: "array", items: string },
		text: string,
		timeout_ms: number,
		full_page: boolean,
		annotate: boolean,
		save: string,
		x: number,
		y: number,
		method: { type: "string", enum: ["GET", "POST", "PUT", "PATCH", "DELETE"] },
		body: {},
	},
	required: ["action"],
	additionalProperties: false,
} as unknown as TSchema;

const CALL_TIMEOUT_MS = 60_000;
/** The host waits `timeout_ms` for the text itself, so the request outlives that. */
const WAIT_FOR_TEXT_MARGIN_MS = 15_000;
const WAIT_FOR_TEXT_DEFAULT_MS = 120_000;

interface HostResult {
	text: string;
	image?: { mime: string; data: string };
}

const failure = (text: string): AgentToolResult<undefined> => ({
	content: [{ type: "text", text }],
	isError: true,
	details: undefined,
});

function timeoutFor(params: Record<string, unknown>): number {
	if (params.action !== "wait_for_text") return CALL_TIMEOUT_MS;
	const asked = typeof params.timeout_ms === "number" && params.timeout_ms > 0 ? params.timeout_ms : undefined;
	return asked === undefined ? WAIT_FOR_TEXT_DEFAULT_MS : asked + WAIT_FOR_TEXT_MARGIN_MS;
}

/** The `browser` tool of a session: each call is sent to the host as the JSON the model wrote. */
export function createBrowserTool(host: BrowserHost): CustomTool {
	// A run id may hold "/", so it travels as one encoded path segment.
	const endpoint = `${host.url.replace(/\/+$/, "")}/v1/runs/${encodeURIComponent(host.run)}/call`;
	return {
		name: "browser",
		label: "browser",
		description: browserDescription.trim(),
		parameters: BROWSER_PARAMETERS,
		approval: params =>
			LOOKING.has(String((params as { action?: unknown } | undefined)?.action)) ? "read" : "write",
		strict: false,
		refuseUnknownArgs: true,
		loadMode: "essential",
		async execute(_toolCallId, params, _onUpdate, _ctx, signal) {
			const body = params as unknown as Record<string, unknown>;
			const timeout = AbortSignal.timeout(timeoutFor(body));
			let response: Response;
			try {
				response = await fetch(endpoint, {
					method: "POST",
					headers: { "content-type": "application/json" },
					body: JSON.stringify(body),
					signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
				});
			} catch (error) {
				signal?.throwIfAborted();
				const why = timeout.aborted
					? "it did not answer in time"
					: String(error instanceof Error ? error.message : error);
				return failure(`The browser host failed: ${why}.`);
			}
			if (response.status === 200) {
				const result = (await response.json()) as HostResult;
				const image: ImageContent[] = result.image
					? [{ type: "image", data: result.image.data, mimeType: result.image.mime }]
					: [];
				return { content: [{ type: "text", text: result.text }, ...image], details: undefined };
			}
			const text = await response.text();
			if (response.status === 422) {
				const message = (JSON.parse(text) as { error: string }).error;
				return failure(message);
			}
			return failure(`The browser host failed with status ${response.status}: ${text.slice(0, 500)}`);
		},
	};
}
