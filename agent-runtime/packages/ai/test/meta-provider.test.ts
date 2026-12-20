import { expect, test } from "bun:test";
import { streamOpenAIResponses } from "@lina-agent-runtime/ai/providers/openai-responses";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { Effort } from "@lina-agent-runtime/catalog/effort";
import { seedModels } from "@lina-agent-runtime/catalog/compat/providers";
import { expectBearerProbe, inspectPayload, loginAttempt, userContext } from "./helpers/uai9";

const model = buildModel(seedModels<"openai-responses">("meta")[0]!);

test.each([Effort.XHigh, Effort.Minimal])(
	"sends Meta native %s effort and requests encrypted replay state",
	async reasoning => {
		const { payload } = await inspectPayload<{ reasoning: unknown; include: unknown }>(observer =>
			streamOpenAIResponses(model, userContext("hello"), { ...observer, apiKey: "meta-test-key", reasoning }),
		);
		expect(payload.reasoning).toEqual({ effort: reasoning, summary: "auto" });
		expect(payload.include).toEqual(["reasoning.encrypted_content"]);
	},
);
