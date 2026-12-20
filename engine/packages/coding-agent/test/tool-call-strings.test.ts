import { describe, expect, it } from "bun:test";
import type { AssistantMessage } from "@lina-agent-runtime/ai";
import { replaceToolCallStrings, toolCallStrings } from "@lina-agent-runtime/coding-agent/secrets/message-transform";

function assistant(content: AssistantMessage["content"], extra: Partial<AssistantMessage> = {}): AssistantMessage {
	return {
		role: "assistant",
		content,
		api: "openai-responses",
		provider: "openai",
		model: "test-model",
		usage: {
			input: 0,
			output: 0,
			cacheRead: 0,
			cacheWrite: 0,
			totalTokens: 0,
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
		},
		stopReason: "toolUse",
		timestamp: 1,
		...extra,
	};
}

const written = {
	command: "print RAW-1",
	count: 3,
	flag: false,
	none: null,
	list: ["RAW-2", 4, "plain"],
	nested: { note: "plain text" },
};
const masked = (texts: readonly string[]) => new Map(texts.map(text => [text, text.replaceAll("RAW", "MASKED")]));

describe("tool-call strings", () => {
	it("are the string values of every call, each once", () => {
		const message = assistant([
			{ type: "text", text: "RAW in the answer" },
			{ type: "toolCall", id: "call-1", name: "probe", arguments: written },
			{ type: "toolCall", id: "call-2", name: "probe", arguments: { again: "RAW-1" } },
		]);
		expect(toolCallStrings(message).sort()).toEqual(["RAW-1", "RAW-2", "plain", "plain text", "print RAW-1"].sort());
	});

	it("are replaced in the arguments and the replayed call, and nothing else changes", () => {
		const items = [
			{ type: "message", role: "assistant", content: [{ type: "output_text", text: "RAW in the answer" }] },
			{ type: "function_call", call_id: "call-1", name: "probe", arguments: JSON.stringify(written) },
		];
		const message = assistant(
			[
				{ type: "text", text: "RAW in the answer" },
				{
					type: "toolCall",
					id: "call-1",
					name: "probe",
					arguments: written,
					rawBlock: "probe(print RAW-1)",
					// What a provider may leave of the streamed JSON.
					...{ partialArgs: JSON.stringify(written), streamIndex: 0 },
				},
			],
			{ providerPayload: { type: "openaiResponsesHistory", provider: "openai", items } },
		);
		replaceToolCallStrings(message, masked(toolCallStrings(message)));

		const expected = {
			command: "print MASKED-1",
			count: 3,
			flag: false,
			none: null,
			list: ["MASKED-2", 4, "plain"],
			nested: { note: "plain text" },
		};
		expect(message.content).toEqual([
			{ type: "text", text: "RAW in the answer" },
			{ type: "toolCall", id: "call-1", name: "probe", arguments: expected },
		]);
		const payload = message.providerPayload;
		if (payload?.type !== "openaiResponsesHistory") throw new Error("the replay payload is gone");
		expect(payload.items[0]).toEqual(items[0]!);
		expect(JSON.parse(String(payload.items[1]!.arguments))).toEqual(expected);
	});

	it("drop a payload that copies the turn byte for byte once a call changes", () => {
		const content: AssistantMessage["content"] = [
			{ type: "toolCall", id: "call-1", name: "probe", arguments: { command: "print RAW-1" } },
		];
		const gemini = {
			type: "geminiNativeContent" as const,
			digest: "d",
			content: { role: "model", parts: [{ functionCall: { name: "probe", args: { command: "print RAW-1" } } }] },
		};
		const message = assistant(structuredClone(content), { providerPayload: gemini });
		replaceToolCallStrings(message, masked(toolCallStrings(message)));
		expect(message.providerPayload).toBeUndefined();

		const clean = assistant([{ type: "toolCall", id: "call-1", name: "probe", arguments: { command: "ls" } }], {
			providerPayload: gemini,
		});
		replaceToolCallStrings(clean, masked(toolCallStrings(clean)));
		expect(clean.providerPayload).toBe(gemini);
	});
});
