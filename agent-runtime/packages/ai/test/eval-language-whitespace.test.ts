import { expect, it } from "bun:test";
import { type } from "@lina-agent-runtime/schema";
import { validateToolArguments } from "@lina-agent-runtime/ai/utils/validation";

it("trims a trailing newline on the ArkType-emitted eval language enum", () => {
	const parameters = type({
		language: type("'py' | 'js' | 'rb' | 'jl'").describe(""),
		code: type("string").describe(""),
		"title?": type("string").describe(""),
	});
	const args = { language: "js\n", code: "console.log('hi')", title: "smoke" };
	expect(
		validateToolArguments(
			{ name: "eval", description: "", parameters },
			{ type: "toolCall", id: "call-eval", name: "eval", arguments: args },
		),
	).toEqual({ ...args, language: "js" });
});
