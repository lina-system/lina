import { isRecord } from "@lina-agent-runtime/utils";
import { areJsonValuesEqual } from "./equality";
import { SCHEMA_TYPE_NAMES } from "./shared";
import { epochNext, once } from "./stamps";

/**
 * Hand-rolled structural JSON Schema meta-validator for the draft 2020-12 subset
 * emitted and forwarded by this repo. Unknown keywords pass for forward compat.
 */

const NON_NEG_INT_KEYS = [
	"minLength",
	"maxLength",
	"minItems",
	"maxItems",
	"minProperties",
	"maxProperties",
	"minContains",
	"maxContains",
] as const;
const BOOLEAN_KEYS = ["uniqueItems", "nullable", "readOnly", "writeOnly", "deprecated"] as const;
const SUBSCHEMA_KEYS = ["not", "if", "then", "else", "propertyNames", "contains"] as const;
const COMBINATOR_OR_PREFIX_KEYS = ["anyOf", "oneOf", "allOf", "prefixItems"] as const;
const MAP_KEYS = ["properties", "patternProperties", "$defs", "definitions", "dependentSchemas"] as const;

function isNonNegativeInteger(value: unknown): boolean {
	return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

function hasUniqueStrings(value: unknown): boolean {
	if (!Array.isArray(value)) return false;
	const seen = new Set<string>();
	for (const entry of value) {
		if (typeof entry !== "string" || seen.has(entry)) return false;
		seen.add(entry);
	}
	return true;
}

function checkTypeKeyword(value: unknown): boolean {
	if (typeof value === "string") return Object.hasOwn(SCHEMA_TYPE_NAMES, value);
	if (!Array.isArray(value) || value.length === 0) return false;
	const seen = new Set<string>();
	for (const entry of value) {
		if (typeof entry !== "string" || !Object.hasOwn(SCHEMA_TYPE_NAMES, entry) || seen.has(entry)) return false;
		seen.add(entry);
	}
	return true;
}

function checkSchemaArray(value: unknown, epoch: number): boolean {
	return Array.isArray(value) && value.every(entry => checkNode(entry, epoch));
}

function checkSchemaMap(value: unknown, epoch: number): boolean {
	if (!isRecord(value)) return false;
	for (const k in value) if (!checkNode(value[k], epoch)) return false;
	return true;
}

function checkNode(node: unknown, epoch: number): boolean {
	if (node === true || node === false) return true;
	if (!isRecord(node)) return false;
	if (!once(node, epoch)) return true;

	if ("type" in node && !checkTypeKeyword(node.type)) return false;
	for (const key of COMBINATOR_OR_PREFIX_KEYS) if (key in node && !checkSchemaArray(node[key], epoch)) return false;
	for (const key of SUBSCHEMA_KEYS) if (key in node && !checkNode(node[key], epoch)) return false;
	for (const key of MAP_KEYS) if (key in node && !checkSchemaMap(node[key], epoch)) return false;
	if ("required" in node && !hasUniqueStrings(node.required)) return false;
	if ("items" in node && (Array.isArray(node.items) || !checkNode(node.items, epoch))) return false;
	// Legacy draft-07 tuple/dependency keywords are rejected in 2020-12 wire schemas.
	if ("additionalItems" in node || "dependencies" in node) return false;

	for (const key of ["additionalProperties", "unevaluatedProperties", "unevaluatedItems"] as const) {
		if (key in node && typeof node[key] !== "boolean" && !checkNode(node[key], epoch)) return false;
	}
	if ("dependentRequired" in node) {
		const value = node.dependentRequired;
		if (!isRecord(value)) return false;
		for (const k in value) {
			const entry = value[k];
			if (!Array.isArray(entry) || !entry.every(item => typeof item === "string")) return false;
		}
	}
	if ("enum" in node) {
		const values = node.enum;
		if (!Array.isArray(values) || values.length === 0) return false;
		for (let i = 0; i < values.length; i++) {
			for (let j = i + 1; j < values.length; j++) {
				if (areJsonValuesEqual(values[i], values[j])) return false;
			}
		}
	}
	for (const key of ["minimum", "maximum", "multipleOf"] as const) {
		if (key in node && typeof node[key] !== "number") return false;
	}
	if (typeof node.multipleOf === "number" && node.multipleOf <= 0) return false;
	for (const key of ["exclusiveMinimum", "exclusiveMaximum"] as const) {
		if (key in node && typeof node[key] !== "number" && typeof node[key] !== "boolean") return false;
	}
	for (const key of NON_NEG_INT_KEYS) if (key in node && !isNonNegativeInteger(node[key])) return false;
	for (const key of BOOLEAN_KEYS) if (key in node && typeof node[key] !== "boolean") return false;
	if ("pattern" in node) {
		if (typeof node.pattern !== "string") return false;
		try {
			new RegExp(node.pattern);
		} catch {
			return false;
		}
	}
	if ("format" in node && typeof node.format !== "string") return false;
	return true;
}

/** Validate that `schema` is structurally a valid JSON Schema (subset). */
export function isValidJsonSchema(schema: unknown): boolean {
	try {
		return checkNode(schema, epochNext());
	} catch {
		return false;
	}
}
