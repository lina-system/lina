import { describe, expect, test } from "bun:test";
import { ThinkingLevel } from "@lina-agent-runtime/agent-core";
import {
	type CompactionSettings,
	compact,
	generateSummary,
	type SummaryOptions,
} from "@lina-agent-runtime/agent-core/compaction";
import { type AssistantMessage, Effort, type Model } from "@lina-agent-runtime/ai";
import * as AIError from "@lina-agent-runtime/ai/error";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { createAssistantMessage } from "./helpers";
import { makePreparation, sonnet, textReply } from "./helpers/tagent2";

// The short summary is a display-only field: its failure modes must not discard a
// completed full summary, while cancellation still cancels the whole compaction.

const FULL_SUMMARY = "HISTORY SUMMARY TEXT";
const SHORT = "I fixed the thing.";

/** `compact()` requests the full summary first, then the short summary; only the second call gets `shortReply`. */
function completeWith(shortReply: () => AssistantMessage): SummaryOptions["completeImpl"] {
	let calls = 0;
	return async () => (++calls === 1 ? textReply(FULL_SUMMARY) : shortReply());
}

const run = (
	options: SummaryOptions,
	model: Model = sonnet(),
	signal?: AbortSignal,
	remote: Partial<CompactionSettings> = {},
) => compact(makePreparation({}, remote), model, "key", undefined, signal, { oneshotRetry: false, ...options });

async function expectKeepsFullSummaryOnly(
	options: SummaryOptions,
	model?: Model,
	remote?: Partial<CompactionSettings>,
) {
	const result = await run(options, model, undefined, remote);
	expect(result.summary.startsWith(FULL_SUMMARY)).toBe(true);
	expect("shortSummary" in result).toBe(false);
}

async function expectAbort(
	options: SummaryOptions,
	controller?: AbortController,
	model?: Model,
	remote?: Partial<CompactionSettings>,
) {
	const error = await run(options, model, controller?.signal, remote).catch(err => err);
	expect(error).toBeInstanceOf(Error);
	expect((error as Error).name).toBe("AbortError");
}

describe("compaction short summary isolation", () => {
	test("keeps the short summary, disabling reasoning only for it", async () => {
		const seen: { reasoning: string | undefined; disableReasoning: boolean | undefined }[] = [];
		const result = await run({
			completeImpl: async (_model, _ctx, options) => {
				seen.push({ reasoning: options.reasoning, disableReasoning: options.disableReasoning });
				return textReply(seen.length === 1 ? FULL_SUMMARY : SHORT);
			},
			thinkingLevel: ThinkingLevel.High,
		});

		expect(result.summary.startsWith(FULL_SUMMARY)).toBe(true);
		expect(result.shortSummary).toBe(SHORT);
		expect(seen).toEqual([
			{ reasoning: Effort.High, disableReasoning: undefined },
			{ reasoning: undefined, disableReasoning: true },
		]);
	});

	test.each([
		[
			"failed",
			() => ({ ...createAssistantMessage([], "error"), errorMessage: "thought-only response without output" }),
		],
		["answerless", () => createAssistantMessage([{ type: "thinking", thinking: "..." }])],
		["truncated", () => textReply("I fixed the thing and", "length")],
	])("a %s short summary keeps the full summary and omits shortSummary", async (_name, reply) => {
		await expectKeepsFullSummaryOnly({ completeImpl: completeWith(reply) });
	});

	test("an aborted short-summary response cancels the compaction", async () => {
		const aborted = { ...createAssistantMessage([], "aborted"), errorMessage: "Request was aborted" };
		await expectAbort({ completeImpl: completeWith(() => aborted) });
	});

	test("caller cancellation during the short summary cancels the compaction", async () => {
		const controller = new AbortController();
		const completeImpl = completeWith(() => {
			controller.abort();
			return textReply(SHORT);
		});
		await expectAbort({ completeImpl }, controller);
	});

	test("a thrown AbortError with a live caller signal keeps the full summary and omits shortSummary", async () => {
		const controller = new AbortController();
		let calls = 0;
		const result = await run(
			{
				completeImpl: async () => {
					if (++calls === 1) return textReply(FULL_SUMMARY);
					throw new AIError.AbortError("inner timeout abort");
				},
			},
			sonnet(),
			controller.signal,
		);
		expect(controller.signal.aborted).toBe(false);
		expect(result.summary.startsWith(FULL_SUMMARY)).toBe(true);
		expect("shortSummary" in result).toBe(false);
	});

	test("an empty previousSummary falls back to No prior history. when nothing is summarized", async () => {
		const result = await compact(
			{ ...makePreparation({}), messagesToSummarize: [], previousSummary: "" },
			sonnet(),
			"key",
			undefined,
			undefined,
			{ oneshotRetry: false, completeImpl: async () => textReply(SHORT) },
		);
		expect(result.summary).toBe("No prior history.");
	});

	test("an empty promptOverride falls back to the default summarization prompt", async () => {
		let captured = "";
		await generateSummary(
			[{ role: "user", content: "hello", timestamp: 1 }],
			sonnet(),
			2048,
			"key",
			undefined,
			undefined,
			undefined,
			{
				promptOverride: "",
				oneshotRetry: false,
				completeImpl: async (_model, ctx) => {
					const block = ctx.messages[0]?.content?.[0];
					captured = block && typeof block === "object" && "text" in block ? String(block.text) : "";
					return textReply("ok");
				},
			},
		);
		expect(captured).toContain("You MUST summarize the conversation");
	});
});

describe("compaction short summary isolation on a remote summarization endpoint", () => {
	const remote = { remoteEnabled: true, remoteEndpoint: "https://remote.invalid/compact" };
	const remoteModel = getBundledModel("google", "gemini-2.5-flash");

	/** The remote endpoint serves the full summary first, then the short summary via `shortResponse`. */
	function remoteFetch(shortResponse: () => Response): SummaryOptions["fetch"] {
		let calls = 0;
		return async () => (++calls === 1 ? Response.json({ summary: FULL_SUMMARY }) : shortResponse());
	}

	test("a failed remote short summary keeps the full summary and omits shortSummary", async () => {
		const fetch = remoteFetch(() => new Response("upstream down", { status: 503 }));
		await expectKeepsFullSummaryOnly({ fetch }, remoteModel, remote);
	});

	test("caller cancellation during a remote short summary cancels the compaction", async () => {
		const controller = new AbortController();
		const fetch = remoteFetch(() => {
			controller.abort();
			throw new DOMException("The operation was aborted.", "AbortError");
		});
		await expectAbort({ fetch }, controller, remoteModel, remote);
	});
});
