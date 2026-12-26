import { describe, expect, test } from "bun:test";
import { sanitizeSchemaForStrictMode, tryEnforceStrictSchema } from "@lina-agent-runtime/ai/utils/schema/normalize";

describe("strict schema empty-pointer root $ref regression", () => {
	test("sanitizeSchemaForStrictMode keeps root $ref '#' when paired with sibling keywords", () => {
		expect(sanitizeSchemaForStrictMode({ minLength: 3, $ref: "#" })).toEqual({ $ref: "#" });
		expect(sanitizeSchemaForStrictMode({ $ref: "#", description: "self" })).toEqual({
			$ref: "#",
			description: "self",
		});
	});

	test("tryEnforceStrictSchema stays strict on root $ref '#' with sibling keywords", () => {
		expect(tryEnforceStrictSchema({ minLength: 3, $ref: "#" })).toEqual({
			schema: { $ref: "#" },
			strict: true,
		});
		expect(tryEnforceStrictSchema({ $ref: "#", description: "self" })).toEqual({
			schema: { $ref: "#", description: "self" },
			strict: true,
		});
	});

	test("recursive object schema with child {'$ref':'#', description} stays strict without stack overflow", () => {
		const schema = {
			type: "object",
			properties: {
				name: { type: "string" },
				next: { $ref: "#", description: "recursive child" },
			},
			required: ["name", "next"],
			additionalProperties: false,
		};
		expect(tryEnforceStrictSchema(schema)).toEqual({
			schema: {
				type: "object",
				properties: {
					name: { type: "string" },
					next: { $ref: "#", description: "recursive child" },
				},
				required: ["name", "next"],
				additionalProperties: false,
			},
			strict: true,
		});
	});

	test("non-empty object $ref with sibling still inlines, while array-step $ref does not", () => {
		const inlineable = {
			type: "object",
			$defs: { node: { type: "string", description: "base" } },
			properties: {
				item: { $ref: "#/$defs/node", description: "override" },
			},
			required: ["item"],
			additionalProperties: false,
		};
		expect(sanitizeSchemaForStrictMode(inlineable)).toEqual({
			type: "object",
			$defs: { node: { type: "string", description: "base" } },
			properties: {
				item: { type: "string", description: "override" },
			},
			required: ["item"],
		});

		const throughArray = {
			anyOf: [{ type: "string" }],
			properties: {
				item: { $ref: "#/anyOf/0", description: "keep ref" },
			},
		};
		expect(sanitizeSchemaForStrictMode(throughArray)).toEqual({
			type: "object",
			anyOf: [{ type: "string" }],
			properties: {
				item: { $ref: "#/anyOf/0", description: "keep ref" },
			},
		});
	});
});
