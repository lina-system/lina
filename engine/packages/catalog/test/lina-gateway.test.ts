import { describe, expect, it } from "bun:test";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { THINKING_EFFORTS } from "@lina-agent-runtime/catalog/effort";
import { fixtureModel } from "./helpers/ucatalog1";

// The LINA engine registers each model the core opens under `lina-<index>`, typed `lina`.
function linaModel(id: string) {
	return buildModel(
		fixtureModel(id, "openai-completions", "lina-0", {
			baseUrl: "https://gateway.example/v1",
			reasoning: true,
			providerType: "lina",
		}),
	);
}

describe("the LINA gateway contract", () => {
	// An unclassified id and a lineage with a ladder of its own both take the gateway's.
	for (const id of ["undocumented-chat-model", "claude-opus-5-5"]) {
		it(`${id} takes every effort as reasoning_effort, none turning it off, with nothing to probe`, () => {
			const model = linaModel(id);
			expect(model.thinking?.mode).toBe("effort");
			expect(model.thinking?.efforts).toEqual([...THINKING_EFFORTS]);
			expect(model.thinking?.unverified).toBeUndefined();
			expect(model.thinking?.dialectUnverified).toBeUndefined();
			expect(model.compat?.thinkingFormat).toBe("openai");
			expect(model.compat?.reasoningDisableMode).toBe("none-effort");
		});
	}

	it("names the conversation in session-id, which turns the generic x-session-id off", () => {
		expect(linaModel("undocumented-chat-model").compat?.sessionHeader).toBe("session-id");
	});
});
