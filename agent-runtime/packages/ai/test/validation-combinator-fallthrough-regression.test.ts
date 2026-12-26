import { describe, expect, test } from "bun:test";
import type { Tool } from "@lina-agent-runtime/ai/types";
import { validateToolArguments } from "@lina-agent-runtime/ai/utils/validation";

const S = { type: "string" } as const;
const N = { type: "number" } as const;

function runValidate(parameters: Record<string, unknown>, args: Record<string, unknown>) {
	const tool: Tool = { name: "t", description: "d", parameters };
	return validateToolArguments(tool, {
		type: "toolCall",
		id: "1",
		name: "t",
		arguments: structuredClone(args),
	});
}

describe("validation combinator fall-through regression", () => {
	test("anyOf required + sibling properties strips optional null", () => {
		const schema = {
			type: "object",
			properties: { a: S, b: S, n: N },
			anyOf: [{ required: ["a"] }, { required: ["b"] }],
		};
		expect(runValidate(schema, { a: "x", n: null })).toEqual({ a: "x" });
	});

	test("anyOf required + sibling properties trims enum whitespace", () => {
		const schema = {
			type: "object",
			properties: { a: S, m: { enum: ["r", "w"] } },
			anyOf: [{ required: ["a"] }, { required: ["m"] }],
		};
		expect(runValidate(schema, { a: "x", m: " r " })).toEqual({ a: "x", m: "r" });
	});

	test("oneOf required + sibling properties strips empty optional number", () => {
		const schema = {
			type: "object",
			properties: { a: S, b: S, n: N },
			oneOf: [{ required: ["a"] }, { required: ["b"] }],
		};
		expect(runValidate(schema, { a: "x", n: "" })).toEqual({ a: "x" });
	});

	test("anyOf + allOf falls through to allOf properties to strip optional null", () => {
		const schema = {
			type: "object",
			anyOf: [{ required: ["a"] }],
			allOf: [{ type: "object", properties: { a: S, n: N } }],
		};
		expect(runValidate(schema, { a: "x", n: null })).toEqual({ a: "x" });
	});

	test("required null with default beside anyOf substitutes default", () => {
		const schema = {
			type: "object",
			properties: { a: S, d: { type: "number", default: 5 } },
			required: ["d"],
			anyOf: [{ required: ["a"] }, { required: ["d"] }],
		};
		expect(runValidate(schema, { a: "x", d: null })).toEqual({ a: "x", d: 5 });
	});

	test("no combinator strips optional null", () => {
		const schema = {
			type: "object",
			properties: { a: S, n: N },
		};
		expect(runValidate(schema, { a: "x", n: null })).toEqual({ a: "x" });
	});

	test("anyOf + oneOf matching without change still falls through to sibling properties", () => {
		const schema = {
			type: "object",
			properties: { a: S, b: S, m: { enum: ["r", "w"] }, n: N },
			anyOf: [{ required: ["a"] }],
			oneOf: [{ required: ["a"] }, { required: ["b"] }],
		};
		expect(runValidate(schema, { a: "x", m: " w ", n: null })).toEqual({ a: "x", m: "w" });
	});
});
