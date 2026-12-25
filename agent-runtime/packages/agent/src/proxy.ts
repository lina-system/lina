/**
 * Proxy stream function routing LLM calls through a server that strips `partial`
 * from delta events; we reconstruct the partial message client-side.
 */
import {
	type AssistantMessage,
	type AssistantMessageEvent,
	type Context,
	EventStream,
	type FetchImpl,
	type ImageContent,
	type Model,
	type SimpleStreamOptions,
	type StopReason,
	type ToolCall,
} from "@lina-agent-runtime/ai";
import {
	clearStreamingPartialJson,
	kStreamingPartialJson,
	type StreamingPartialJsonCarrier,
	setStreamingPartialJson,
} from "@lina-agent-runtime/ai/utils/block-symbols";
import { parseToolCallArguments } from "@lina-agent-runtime/ai/utils/tool-call-arguments";
import { parseStreamingJsonThrottled, readSseJson } from "@lina-agent-runtime/utils";

export class ProxyMessageEventStream extends EventStream<AssistantMessageEvent, AssistantMessage> {
	constructor() {
		super(
			event => event.type === "done" || event.type === "error",
			event => {
				if (event.type === "done") return event.message;
				if (event.type === "error") return event.error;
				throw new Error("Unexpected event type");
			},
		);
	}
}

export type ProxyAssistantMessageEvent =
	| { type: "start" }
	| { type: "text_start"; contentIndex: number }
	| { type: "text_delta"; contentIndex: number; delta: string }
	| { type: "text_end"; contentIndex: number; contentSignature?: string }
	| { type: "thinking_start"; contentIndex: number }
	| { type: "thinking_delta"; contentIndex: number; delta: string }
	| { type: "thinking_end"; contentIndex: number; contentSignature?: string }
	| { type: "image_end"; contentIndex: number; content: ImageContent }
	| { type: "toolcall_start"; contentIndex: number; id: string; toolName: string }
	| { type: "toolcall_delta"; contentIndex: number; delta: string }
	| { type: "toolcall_end"; contentIndex: number }
	| {
			type: "done";
			reason: Extract<StopReason, "stop" | "length" | "toolUse">;
			usage: AssistantMessage["usage"];
			content?: AssistantMessage["content"];
	  }
	| {
			type: "error";
			reason: Extract<StopReason, "aborted" | "error">;
			errorMessage?: string;
			usage: AssistantMessage["usage"];
			content?: AssistantMessage["content"];
	  };

export interface ProxyStreamOptions extends SimpleStreamOptions {
	authToken: string;
	proxyUrl: string;
	fetch?: FetchImpl;
}

function emptyUsage(): AssistantMessage["usage"] {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
}

function finalizeBuffered(partial: AssistantMessage, jsonByIndex: Map<number, string>): void {
	for (const [index, acc] of jsonByIndex) {
		if (!acc) continue;
		const block = partial.content[index];
		if (block?.type === "toolCall") block.arguments = parseToolCallArguments(acc) || {};
	}
	for (const block of partial.content) {
		if (block?.type === "toolCall") clearStreamingPartialJson(block);
	}
}

export function streamProxy(model: Model, context: Context, options: ProxyStreamOptions): ProxyMessageEventStream {
	const stream = new ProxyMessageEventStream();
	(async () => {
		const partial: AssistantMessage = {
			role: "assistant",
			stopReason: "stop",
			content: [],
			api: model.api,
			provider: model.provider,
			model: model.id,
			usage: emptyUsage(),
			timestamp: Date.now(),
		};
		let response: Response | null = null;
		const jsonByIndex = new Map<number, string>();
		const parsedLenByIndex = new Map<number, number>();
		const onAbort = () => void response?.body?.cancel("Request aborted by user").catch(() => {});
		options.signal?.addEventListener("abort", onAbort, { once: true });

		try {
			response = await (options.fetch ?? fetch)(`${options.proxyUrl}/api/stream`, {
				method: "POST",
				headers: { Authorization: `Bearer ${options.authToken}`, "Content-Type": "application/json" },
				body: JSON.stringify({
					model,
					context,
					options: {
						temperature: options.temperature,
						topP: options.topP,
						topK: options.topK,
						minP: options.minP,
						presencePenalty: options.presencePenalty,
						repetitionPenalty: options.repetitionPenalty,
						maxTokens: options.maxTokens,
						reasoning: options.reasoning,
					},
				}),
				signal: options.signal,
			});
			if (!response.ok) {
				let msg = `Proxy error: ${response.status} ${response.statusText}`;
				try {
					const err = (await response.json()) as { error?: string };
					if (err.error) msg = `Proxy error: ${err.error}`;
				} catch {
					// keep HTTP status text
				}
				throw new Error(msg);
			}
			let sawTerminal = false;
			for await (const ev of readSseJson<ProxyAssistantMessageEvent>(
				response.body as ReadableStream<Uint8Array>,
				options.signal,
			)) {
				const parsed = processEvent(ev, partial, jsonByIndex, parsedLenByIndex);
				if (!parsed) continue;
				if (parsed.type === "done" || parsed.type === "error") sawTerminal = true;
				stream.push(parsed);
			}
			if (!sawTerminal) {
				if (options.signal?.aborted) {
					const r = options.signal.reason;
					throw r instanceof Error ? r : new Error(String(r ?? "Request aborted"));
				}
				throw new Error("Proxy stream ended without a terminal event (done or error)");
			}
			stream.end();
		} catch (error) {
			const reason = options.signal?.aborted ? "aborted" : "error";
			partial.stopReason = reason;
			partial.errorMessage = error instanceof Error ? error.message : String(error);
			finalizeBuffered(partial, jsonByIndex);
			stream.push({ type: "error", reason, error: partial });
			stream.end();
		} finally {
			options.signal?.removeEventListener("abort", onAbort);
		}
	})();
	return stream;
}

function processEvent(
	ev: ProxyAssistantMessageEvent,
	partial: AssistantMessage,
	jsonByIndex: Map<number, string>,
	parsedLenByIndex: Map<number, number>,
): AssistantMessageEvent | undefined {
	switch (ev.type) {
		case "start":
			partial.content.length = 0;
			partial.usage = emptyUsage();
			partial.errorMessage = undefined;
			partial.errorId = undefined;
			partial.duration = undefined;
			(partial as { stopReason?: string }).stopReason = undefined;
			return { type: "start", partial };
		case "text_start":
			partial.content[ev.contentIndex] = { type: "text", text: "" };
			return { type: "text_start", contentIndex: ev.contentIndex, partial };
		case "text_delta": {
			const b = partial.content[ev.contentIndex];
			if (b?.type !== "text") throw new Error("Received text_delta for non-text content");
			b.text += ev.delta;
			return { type: "text_delta", contentIndex: ev.contentIndex, delta: ev.delta, partial };
		}
		case "text_end": {
			const b = partial.content[ev.contentIndex];
			if (b?.type !== "text") throw new Error("Received text_end for non-text content");
			b.textSignature = ev.contentSignature;
			return { type: "text_end", contentIndex: ev.contentIndex, content: b.text, partial };
		}
		case "thinking_start":
			partial.content[ev.contentIndex] = { type: "thinking", thinking: "" };
			return { type: "thinking_start", contentIndex: ev.contentIndex, partial };
		case "thinking_delta": {
			const b = partial.content[ev.contentIndex];
			if (b?.type !== "thinking") throw new Error("Received thinking_delta for non-thinking content");
			b.thinking += ev.delta;
			return { type: "thinking_delta", contentIndex: ev.contentIndex, delta: ev.delta, partial };
		}
		case "thinking_end": {
			const b = partial.content[ev.contentIndex];
			if (b?.type !== "thinking") throw new Error("Received thinking_end for non-thinking content");
			b.thinkingSignature = ev.contentSignature;
			return { type: "thinking_end", contentIndex: ev.contentIndex, content: b.thinking, partial };
		}
		case "image_end":
			partial.content[ev.contentIndex] = ev.content;
			return { type: "image_end", contentIndex: ev.contentIndex, content: ev.content, partial };
		case "toolcall_start":
			partial.content[ev.contentIndex] = {
				type: "toolCall",
				id: ev.id,
				name: ev.toolName,
				arguments: {},
				[kStreamingPartialJson]: "",
			} as ToolCall & StreamingPartialJsonCarrier;
			jsonByIndex.set(ev.contentIndex, "");
			parsedLenByIndex.set(ev.contentIndex, 0);
			return { type: "toolcall_start", contentIndex: ev.contentIndex, partial };
		case "toolcall_delta": {
			const b = partial.content[ev.contentIndex];
			if (b?.type !== "toolCall") throw new Error("Received toolcall_delta for non-toolCall content");
			const acc = (jsonByIndex.get(ev.contentIndex) ?? "") + ev.delta;
			jsonByIndex.set(ev.contentIndex, acc);
			const parsed = parseStreamingJsonThrottled(acc, parsedLenByIndex.get(ev.contentIndex) ?? 0);
			if (parsed !== null) {
				b.arguments = parsed.value || {};
				parsedLenByIndex.set(ev.contentIndex, parsed.parsedLen);
			}
			setStreamingPartialJson(b, acc);
			partial.content[ev.contentIndex] = { ...b };
			return { type: "toolcall_delta", contentIndex: ev.contentIndex, delta: ev.delta, partial };
		}
		case "toolcall_end": {
			const b = partial.content[ev.contentIndex];
			if (b?.type !== "toolCall") return undefined;
			const acc = jsonByIndex.get(ev.contentIndex);
			if (acc) b.arguments = parseToolCallArguments(acc) || {};
			jsonByIndex.delete(ev.contentIndex);
			parsedLenByIndex.delete(ev.contentIndex);
			clearStreamingPartialJson(b);
			return { type: "toolcall_end", contentIndex: ev.contentIndex, toolCall: b, partial };
		}
		case "done":
		case "error":
			partial.stopReason = ev.reason;
			partial.usage = ev.usage;
			if (ev.type === "error") partial.errorMessage = ev.errorMessage;
			if (ev.content !== undefined) partial.content = ev.content;
			else finalizeBuffered(partial, jsonByIndex);
			if (ev.content !== undefined) {
				for (const b of partial.content) if (b?.type === "toolCall") clearStreamingPartialJson(b);
			}
			jsonByIndex.clear();
			parsedLenByIndex.clear();
			return ev.type === "done"
				? { type: "done", reason: ev.reason, message: partial }
				: { type: "error", reason: ev.reason, error: partial };
	}
}
