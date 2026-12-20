import type { AssistantMessage, AssistantMessageEvent, Usage } from "@lina-agent-runtime/ai/types";
import { AssistantMessageEventStream } from "@lina-agent-runtime/ai/utils/event-stream";

// ── Assistant messages and event streams ────────────────────────────────────

export function usage(overrides: Partial<Usage> = {}): Usage {
	return {
		input: 0,
		output: 0,
		cacheRead: 0,
		cacheWrite: 0,
		totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
		...overrides,
	};
}

export function assistant(
	content: AssistantMessage["content"] = [],
	overrides: Partial<AssistantMessage> = {},
): AssistantMessage {
	return {
		role: "assistant",
		content,
		api: "anthropic-messages",
		provider: "anthropic",
		model: "m",
		usage: usage(),
		stopReason: "stop",
		timestamp: 0,
		...overrides,
	};
}

/**
 * The events a provider emits for `message`: start, one start/delta/end triple
 * per text, thinking, or tool-call block (other blocks emit nothing), then the
 * terminal event. Every event carries `message` as its partial. Tool calls
 * stream their JSON arguments as one delta unless `argumentDeltas` is false.
 */
export function eventsFor(message: AssistantMessage, { argumentDeltas = true } = {}): AssistantMessageEvent[] {
	const partial = message;
	const events: AssistantMessageEvent[] = [{ type: "start", partial }];
	message.content.forEach((block, contentIndex) => {
		if (block.type === "text") {
			events.push(
				{ type: "text_start", contentIndex, partial },
				{ type: "text_delta", contentIndex, delta: block.text, partial },
				{ type: "text_end", contentIndex, content: block.text, partial },
			);
		} else if (block.type === "thinking") {
			events.push(
				{ type: "thinking_start", contentIndex, partial },
				{ type: "thinking_delta", contentIndex, delta: block.thinking, partial },
				{ type: "thinking_end", contentIndex, content: block.thinking, partial },
			);
		} else if (block.type === "toolCall") {
			events.push({ type: "toolcall_start", contentIndex, partial });
			if (argumentDeltas) {
				events.push({ type: "toolcall_delta", contentIndex, delta: JSON.stringify(block.arguments), partial });
			}
			events.push({ type: "toolcall_end", contentIndex, toolCall: block, partial });
		}
	});
	const reason = message.stopReason;
	events.push(
		reason === "error" || reason === "aborted"
			? { type: "error", reason, error: message }
			: { type: "done", reason, message },
	);
	return events;
}

/** A real event stream that replays `events` on the next microtask. */
export function streamOf(events: AssistantMessageEvent[]): AssistantMessageEventStream {
	const stream = new AssistantMessageEventStream();
	queueMicrotask(() => {
		for (const event of events) stream.push(event);
		stream.end();
	});
	return stream;
}

/** An event stream backed by `source` verbatim, bypassing the real stream's terminal handling. */
export function rawStream(
	source: AsyncIterable<AssistantMessageEvent>,
	final: AssistantMessage,
): AssistantMessageEventStream {
	return Object.assign(source, { result: async () => final }) as unknown as AssistantMessageEventStream;
}

export interface SseFrame {
	event: string;
	/** The raw `data:` payload. */
	raw: string;
	/** The parsed payload; empty for `[DONE]`. */
	data: Record<string, unknown>;
}

/** Decodes an SSE body into frames, skipping comment frames. */
export async function readSse(stream: ReadableStream<Uint8Array>): Promise<SseFrame[]> {
	const text = await new Response(stream).text();
	return text
		.split("\n\n")
		.filter(chunk => chunk.trim() && !chunk.startsWith(":"))
		.map(chunk => {
			let event = "";
			let raw = "";
			for (const line of chunk.split("\n")) {
				if (line.startsWith("event: ")) event = line.slice(7);
				else if (line.startsWith("data: ")) raw = line.slice(6);
			}
			return { event, raw, data: raw === "[DONE]" ? {} : (JSON.parse(raw) as Record<string, unknown>) };
		});
}
