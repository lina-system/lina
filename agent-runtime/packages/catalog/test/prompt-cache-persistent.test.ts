import { expect, test } from "bun:test";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { isPromptCachePersistent } from "@lina-agent-runtime/catalog/compat/prompt-cache-persistent";
import { spec } from "./helpers/ucatalog2";

test("only the logged-in Codex endpoint keeps prompt caches indefinitely", () => {
	const codex = buildModel(
		spec("openai-codex-responses", "openai-codex", "gpt-5.5", {
			baseUrl: "https://chatgpt.com/backend-api",
			reasoning: true,
		}),
	);
	const api = buildModel(
		spec("openai-responses", "openai", "gpt-5.5", { baseUrl: "https://api.openai.com/v1", reasoning: true }),
	);
	expect(isPromptCachePersistent(codex)).toBe(true);
	expect(isPromptCachePersistent({ ...codex, baseUrl: "https://codex-proxy.example/backend-api" })).toBe(false);
	expect(isPromptCachePersistent(api)).toBe(false);
});
