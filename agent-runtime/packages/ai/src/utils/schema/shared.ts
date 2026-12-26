import { parseLocalRefPointer } from "@lina-agent-runtime/schema";
import { isJsonObject, type JsonObject } from "./types";

/** Schema keywords whose value is a single subschema (draft 2020-12 + legacy `additionalItems`). */
export const SCHEMA_VALUE_KEYS: Record<string, true> = {
	items: true,
	additionalItems: true,
	unevaluatedItems: true,
	not: true,
	if: true,
	// oxlint-disable-next-line unicorn/no-thenable -- JSON Schema keyword
	then: true,
	else: true,
	contains: true,
	propertyNames: true,
	contentSchema: true,
};

/** Schema keywords whose value is either a boolean literal or an object subschema. */
export const BOOLEAN_OR_SCHEMA_KEYS: Record<string, true> = {
	additionalProperties: true,
	unevaluatedProperties: true,
};

/** Schema keywords whose value is a `{ name: Schema }` map. */
export const SCHEMA_MAP_KEYS: Record<string, true> = {
	properties: true,
	patternProperties: true,
	dependencies: true,
	dependentSchemas: true,
	$defs: true,
	definitions: true,
};

/** Schema keywords whose value is an array of subschemas. */
export const SCHEMA_ARRAY_KEYS: Record<string, true> = {
	anyOf: true,
	oneOf: true,
	allOf: true,
	prefixItems: true,
};

export const SCHEMA_TYPE_NAMES: Record<string, true> = {
	string: true,
	number: true,
	integer: true,
	boolean: true,
	object: true,
	array: true,
	null: true,
};

export function jsonValueMatchesType(value: unknown, type: string, finiteNumber = false): boolean {
	switch (type) {
		case "string":
			return typeof value === "string";
		case "number":
			return typeof value === "number" && (!finiteNumber || Number.isFinite(value));
		case "integer":
			return typeof value === "number" && Number.isInteger(value);
		case "boolean":
			return typeof value === "boolean";
		case "null":
			return value === null;
		case "object":
			return isJsonObject(value);
		case "array":
			return Array.isArray(value);
		default:
			return false;
	}
}

export function inferJsonType(value: unknown): string | undefined {
	if (value === null) return "null";
	if (Array.isArray(value)) return "array";
	switch (typeof value) {
		case "string":
		case "number":
		case "boolean":
		case "object":
			return typeof value;
		default:
			return undefined;
	}
}

export function inferScalarEnumType(values: readonly unknown[], allowNumberOnly = true): string | undefined {
	if (values.length === 0) return undefined;
	let inferred: string | undefined;
	for (const value of values) {
		const t = typeof value;
		if (t !== "string" && t !== "boolean" && (t !== "number" || !allowNumberOnly)) return undefined;
		if (inferred === undefined) inferred = t;
		else if (inferred !== t) return undefined;
	}
	return inferred;
}

/** Resolve a `#/path/to/node` local JSON Pointer against `root`. */
export function resolveLocalSchemaRef(root: unknown, ref: string): unknown | undefined {
	const pointer = parseLocalRefPointer(ref);
	if (pointer === undefined) return undefined;
	let current: unknown = root;
	for (const token of pointer) {
		if (!isJsonObject(current) && !Array.isArray(current)) return undefined;
		current = (current as Record<string, unknown>)[token];
	}
	return current;
}

/** Maps `items` through `fn`, returning `items` itself when nothing changed. */
export function mapArrayIfChanged(items: unknown[], fn: (item: unknown) => unknown): unknown[] {
	let output: unknown[] | undefined;
	for (let i = 0; i < items.length; i++) {
		const item = items[i];
		const next = fn(item);
		if (output !== undefined) output.push(next);
		else if (next !== item) {
			output = items.slice(0, i);
			output.push(next);
		}
	}
	return output ?? items;
}

/** Maps a map object's own values through `fn`, returning `map` itself when nothing changed. */
export function mapValuesIfChanged(map: JsonObject, fn: (value: unknown) => unknown): JsonObject {
	let changed = false;
	const output: JsonObject = {};
	for (const key in map) {
		if (!Object.hasOwn(map, key)) continue;
		const value = map[key];
		const next = fn(value);
		if (next !== value) changed = true;
		output[key] = next;
	}
	return changed ? output : map;
}

/** Keys inspected when traversing schema-valued object positions (excluding data keywords). */
export const ALL_SCHEMA_VALUE_KEYS = [
	"additionalProperties",
	"unevaluatedProperties",
	"unevaluatedItems",
	"items",
	"contains",
	"propertyNames",
	"if",
	"then",
	"else",
	"not",
] as const;

export const ALL_SCHEMA_MAP_KEYS = ["properties", "patternProperties", "$defs", "definitions"] as const;
export const ALL_SCHEMA_ARRAY_KEYS = ["anyOf", "oneOf", "allOf", "prefixItems"] as const;

/** Visit every schema-valued descendant of `obj` (skipping `default`/`const`/`enum`/`examples`). */
export function forEachSchemaChild(obj: JsonObject, visit: (child: unknown) => void): void {
	for (const key of ALL_SCHEMA_VALUE_KEYS) {
		if (Object.hasOwn(obj, key)) visit(obj[key]);
	}
	for (const mapKey of ALL_SCHEMA_MAP_KEYS) {
		const map = obj[mapKey];
		if (!isJsonObject(map)) continue;
		for (const key in map) visit(map[key]);
	}
	for (const arrKey of ALL_SCHEMA_ARRAY_KEYS) {
		const arr = obj[arrKey];
		if (Array.isArray(arr)) for (const child of arr) visit(child);
	}
}
