import { expect, it } from "bun:test";
import { adaptSchemaForStrict, normalizeSchemaForGoogle } from "@lina-agent-runtime/ai/utils/schema";
import { validateSchemaCompatibility, validateStrictSchemaEnforcement } from "./helpers/schema-compatibility";

it.each([
	[
		"allows strict normalization",
		{ requiredText: { type: "string" }, optionalCount: { type: "number" } },
		["requiredText"],
		true,
	],
	["falls back for an untyped array item", { broken: { type: "array", items: {} } }, ["broken"], false],
] as const)("%s and validates the enforcement decision", (_label, properties, required, strict) => {
	const schema = { type: "object", properties, required: [...required] };
	const enforced = adaptSchemaForStrict(schema, true);
	expect(enforced.strict).toBe(strict);
	const result = strict
		? validateSchemaCompatibility(enforced.schema, "openai-strict")
		: validateStrictSchemaEnforcement(schema, enforced);
	expect(result).toMatchObject({ compatible: true, violations: [] });
});

it("accepts a Google schema after removing incompatibilities", () => {
	const normalized = normalizeSchemaForGoogle({
		type: "object",
		additionalProperties: false,
		required: ["status"],
		properties: {
			pattern: { type: "string", description: "property name that matches schema keyword" },
			status: { type: ["string", "null"], const: "active" },
		},
	});
	expect(validateSchemaCompatibility(normalized, "google")).toMatchObject({ compatible: true, violations: [] });
});
