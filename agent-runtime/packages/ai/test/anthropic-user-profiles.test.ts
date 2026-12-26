import { expect, it } from "bun:test";
import { AnthropicApiError, AnthropicHttpClient } from "@lina-agent-runtime/ai/providers/anthropic-client";

const baseURL = "https://api.anthropic.com";
const apiKey = "sk-test";

it("maps a profile API rejection to AnthropicApiError with its status and message", async () => {
	const client = new AnthropicHttpClient({
		apiKey,
		baseURL,
		fetch: async () =>
			Response.json(
				{ type: "error", error: { type: "not_found_error", message: "Unknown user profile" } },
				{ status: 404 },
			),
	});
	const error = await client.request("GET", "/v1/user_profiles/uprof_missing").catch(error => error);
	expect(error).toBeInstanceOf(AnthropicApiError);
	expect(error).toMatchObject({ status: 404, message: expect.stringContaining("Unknown user profile") });
});
