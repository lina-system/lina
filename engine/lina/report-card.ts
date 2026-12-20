import type { AssistantMessage, AssistantMessageEvent } from "@lina-agent-runtime/ai";
import { getStreamingPartialJson } from "@lina-agent-runtime/ai/utils/block-symbols";
import { parseStreamingJson, STREAMING_JSON_PARSE_MIN_GROWTH } from "@lina-agent-runtime/utils/json-parse";
import type { EngineFrame } from "./frames";

type Draft = Extract<EngineFrame, { type: "report_card" }>;

export class ReportCards {
	readonly #send: (frame: Draft) => void;
	readonly #draftsByContentIndex = new Map<number, Draft>();
	#answer: number | undefined;

	constructor(send: (frame: Draft) => void) {
		this.#send = send;
	}

	stream(event: AssistantMessageEvent): void {
		if (event.type !== "toolcall_start" && event.type !== "toolcall_delta" && event.type !== "toolcall_end") return;
		if (this.#answer !== event.partial.timestamp) {
			this.#draftsByContentIndex.clear();
			this.#answer = event.partial.timestamp;
		}
		const call = event.type === "toolcall_end" ? event.toolCall : event.partial.content[event.contentIndex];
		if (call?.type !== "toolCall" || call.name !== "report" || !call.id.trim()) return;
		const partial = event.type === "toolcall_delta" && getStreamingPartialJson(call);
		const args =
			partial && partial.length <= STREAMING_JSON_PARSE_MIN_GROWTH ? parseStreamingJson(partial) : call.arguments;
		this.#update(event.contentIndex, call.id, args);
	}

	reconcileCallIds(message: AssistantMessage): void {
		if (message.timestamp === this.#answer && message.stopReason !== "error" && message.stopReason !== "aborted") {
			for (const [index, draft] of this.#draftsByContentIndex) {
				const call = message.content[index];
				if (call?.type === "toolCall" && call.name === "report" && call.id !== draft.call) {
					this.#update(index, call.id, call.arguments);
				}
			}
		}
		this.#draftsByContentIndex.clear();
		this.#answer = undefined;
	}

	#update(index: number, call: string, args: Record<string, unknown>): void {
		let draft = this.#draftsByContentIndex.get(index);
		if (draft?.call !== call) {
			const previous = draft?.call;
			draft = { type: "report_card", call, title: "", line: "" };
			this.#draftsByContentIndex.set(index, draft);
			this.#send(previous ? { ...draft, previous_call: previous } : draft);
		}
		const title = typeof args?.title === "string" ? args.title.toWellFormed() : draft.title;
		const line = typeof args?.line === "string" ? args.line.toWellFormed() : draft.line;
		if (title === draft.title && line === draft.line) return;
		const next = { ...draft, title, line };
		this.#draftsByContentIndex.set(index, next);
		this.#send(next);
	}
}
