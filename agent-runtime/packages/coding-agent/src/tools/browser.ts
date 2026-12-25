import type { AgentToolResult } from "@lina-agent-runtime/agent-core";
import type { ImageContent, TSchema } from "@lina-agent-runtime/ai";
import type { CustomTool } from "../extensibility/custom-tools/types";
import browserDescription from "../prompts/tools/browser-host.md" with { type: "text" };
import { NOT_SHOWN } from "./streaming-output";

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
	"close_profile",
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
	"desktop_tree",
	"desktop_do",
	"desktop_set_text",
	"desktop_focus",
	"desktop_key",
	"desktop_type",
	"desktop_click",
	"hand_off",
	"approve",
] as const;

/** Actions that change no page (`approve` only asks a person); the rest change a page, a tab, or something on a server. */
const LOOKING: ReadonlySet<string> = new Set([
	"tabs",
	"snapshot",
	"read_text",
	"wait_for_text",
	"screenshot",
	"downloads",
	"desktop_tree",
	"approve",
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
		base_revision: string,
		ref: string,
		role: string,
		name: string,
		persistent: boolean,
		item: string,
		node: string,
		window: string,
		do: string,
		reason: string,
		act: string,
		detail: string,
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
/** A hand-off or an approval waits for a person, who may take a long time. */
const PERSON_TIMEOUT_MS = 30 * 60_000;
/** Actions that may wait for a person: the host asks for approval itself before it types into a sensitive field,
 * follows an OAuth authorization, or keeps a download one of them started. A shorter wait would report a failure
 * while the host goes on and acts once the person approves, and a retry would act twice. */
const PERSON_WAITS: ReadonlySet<string> = new Set([
	"hand_off",
	"approve",
	"open",
	"goto",
	"click",
	"click_at",
	"fill",
	"select",
	"press",
]);

interface HostResult {
	text: string;
	image?: { mime: string; data: string };
}

const failure = (text: string): AgentToolResult<undefined> => ({
	content: [{ type: "text", text }],
	isError: true,
	details: undefined,
});

/** Actions that look at a page, except a screenshot saved to a file, which writes one. */
const looks = (params: { action?: unknown; save?: unknown } | undefined) =>
	LOOKING.has(String(params?.action)) &&
	!(params?.action === "screenshot" && params.save !== undefined && params.save !== null);

/** The JSON object a host answer holds, or undefined when the body is not one. */
function hostObject(text: string): Record<string, unknown> | undefined {
	try {
		const body: unknown = JSON.parse(text);
		return typeof body === "object" && body !== null && !Array.isArray(body)
			? (body as Record<string, unknown>)
			: undefined;
	} catch {
		return undefined;
	}
}

function timeoutFor(params: Record<string, unknown>): number {
	if (PERSON_WAITS.has(String(params.action))) return PERSON_TIMEOUT_MS;
	if (params.action !== "wait_for_text") return CALL_TIMEOUT_MS;
	const asked = typeof params.timeout_ms === "number" && params.timeout_ms > 0 ? params.timeout_ms : undefined;
	return asked === undefined ? WAIT_FOR_TEXT_DEFAULT_MS : asked + WAIT_FOR_TEXT_MARGIN_MS;
}

/**
 * The `browser` tool of a session: each call is sent to the host as the JSON the model wrote. `keep` masks a text the
 * tool shortens.
 */
export function createBrowserTool(
	host: BrowserHost,
	keep: (text: string) => Promise<string | undefined> = async text => text,
): CustomTool {
	// A run id may hold "/", so it travels as one encoded path segment.
	const base = new URL(host.url);
	if (!base.pathname.endsWith("/")) base.pathname += "/";
	const endpoint = new URL(`v1/runs/${encodeURIComponent(host.run)}/call`, base);
	return {
		name: "browser",
		label: "browser",
		description: browserDescription.trim(),
		parameters: BROWSER_PARAMETERS,
		approval: params => (looks(params as { action?: unknown; save?: unknown } | undefined) ? "read" : "write"),
		strict: false,
		refuseUnknownArgs: true,
		loadMode: "essential",
		async execute(_toolCallId, params, _onUpdate, _ctx, signal) {
			const body = params as unknown as Record<string, unknown>;
			const timeout = AbortSignal.timeout(timeoutFor(body));
			let status: number;
			let text: string;
			try {
				const response = await fetch(endpoint, {
					method: "POST",
					headers: { "content-type": "application/json" },
					body: JSON.stringify(body),
					signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
				});
				status = response.status;
				text = await response.text();
			} catch (error) {
				signal?.throwIfAborted();
				const why = timeout.aborted
					? "it did not answer in time"
					: String(error instanceof Error ? error.message : error);
				return failure(`The browser host failed: ${why}.`);
			}
			if (status === 200) {
				const body = hostObject(text);
				if (typeof body?.text !== "string") return failure("The browser host failed: its answer was not a result.");
				const result = body as unknown as HostResult;
				const image: ImageContent[] = result.image
					? [{ type: "image", data: result.image.data, mimeType: result.image.mime }]
					: [];
				return { content: [{ type: "text", text: result.text }, ...image], details: undefined };
			}
			if (status === 422) {
				const error = hostObject(text)?.error;
				return failure(
					typeof error === "string" ? error : "The browser host failed: its refusal was not readable.",
				);
			}
			const said = (await keep(text).catch(() => undefined)) ?? NOT_SHOWN;
			return failure(`The browser host failed with status ${status}: ${said.slice(0, 500)}`);
		},
	};
}
