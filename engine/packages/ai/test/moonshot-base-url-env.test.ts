import { expect, test } from "bun:test";
import { resolveOpenAIRequestSetup } from "@lina-agent-runtime/ai/providers/openai-shared";
import { withEnv } from "./helpers";
import { expectBearerProbe, loginAttempt } from "./helpers/uai9";

const china = "https://api.moonshot.cn/v1";
const international = "https://api.moonshot.ai/v1";

test.each([
	["moonshot", "kimi-k2.7-code", international, china, china],
	["moonshot", "kimi-k2.7-code", international, undefined, international],
	["openai", "gpt-5.5", "https://api.openai.com/v1", china, "https://api.openai.com/v1"],
] as const)(
	"routes %s/%s when MOONSHOT_BASE_URL is set or absent",
	async (provider, id, baseUrl, override, expected) => {
		await withEnv({ MOONSHOT_BASE_URL: override }, () => {
			const model = {
				provider,
				id,
				baseUrl,
				api: "openai-completions",
				reasoning: provider === "moonshot",
			} as const;
			expect(resolveOpenAIRequestSetup(model, { apiKey: "test-key", messages: [] }).baseUrl).toBe(expected);
		});
	},
);
