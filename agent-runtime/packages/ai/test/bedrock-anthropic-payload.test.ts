import { expect, it } from "bun:test";
import { fitBedrockAnthropicPayload } from "@lina-agent-runtime/ai/providers/bedrock-anthropic";

it("strips tool strict flags and narrows metadata.user_id to its session id for Bedrock", () => {
	const payload = fitBedrockAnthropicPayload({
		tools: [{ name: "ping", input_schema: { type: "object" }, strict: true }],
		metadata: { user_id: '{"device_id":"abc","session_id":"sess-123"}' },
	});
	expect(payload.tools[0]).not.toHaveProperty("strict");
	expect(payload.metadata).toEqual({ user_id: "sess-123" });
});

it("drops metadata when user_id cannot fit Bedrock's request-metadata pattern", () => {
	const payload = fitBedrockAnthropicPayload({
		metadata: { user_id: '{"device_id":"abc"}' },
	});
	expect(payload).not.toHaveProperty("metadata");
});
