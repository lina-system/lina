/**
 * Inline local `$ref` (`#/$defs/*`, `#/definitions/*`) and strip `$defs`/`definitions`.
 * Non-local refs pass through; circular refs break to `{}`.
 */
import { parseLocalRefPointer } from "@lina-agent-runtime/schema";
import { BOOLEAN_OR_SCHEMA_KEYS, SCHEMA_ARRAY_KEYS, SCHEMA_VALUE_KEYS } from "./shared";
import { isJsonObject, type JsonObject } from "./types";

const DEREF_MAP_KEYS: Record<string, true> = {
	properties: true,
	patternProperties: true,
	dependencies: true,
	dependentSchemas: true,
};

function dereferenceKeyword(key: string, value: unknown, root: JsonObject, visiting: Set<string>): unknown {
	if (Object.hasOwn(DEREF_MAP_KEYS, key) && isJsonObject(value)) {
		const result: JsonObject = {};
		for (const name in value) result[name] = dereferenceNode(value[name], root, visiting);
		return result;
	}
	if ((Object.hasOwn(SCHEMA_ARRAY_KEYS, key) || key === "items") && Array.isArray(value)) {
		return value.map(item => dereferenceNode(item, root, visiting));
	}
	if (Object.hasOwn(SCHEMA_VALUE_KEYS, key) || Object.hasOwn(BOOLEAN_OR_SCHEMA_KEYS, key)) {
		return dereferenceNode(value, root, visiting);
	}
	return value;
}

function resolveDef(ref: string, root: JsonObject): JsonObject | undefined {
	const pointer = parseLocalRefPointer(ref);
	if (pointer === undefined || pointer.length !== 2) return undefined;
	const defsKey = pointer[0];
	if (defsKey !== "$defs" && defsKey !== "definitions") return undefined;
	const defs = root[defsKey];
	if (!isJsonObject(defs)) return undefined;
	const resolved = defs[pointer[1]!];
	return isJsonObject(resolved) ? resolved : undefined;
}

function dereferenceNode(node: unknown, root: JsonObject, visiting: Set<string>): unknown {
	if (!isJsonObject(node)) return node;
	const ref = node.$ref;
	if (typeof ref === "string") {
		if (visiting.has(ref)) return {};
		const resolved = resolveDef(ref, root);
		if (!resolved) return node;
		visiting.add(ref);
		const inlined = dereferenceNode(resolved, root, visiting);
		visiting.delete(ref);

		let hasSiblings = false;
		for (const k in node) {
			if (k !== "$ref" && k !== "$defs" && k !== "definitions") {
				hasSiblings = true;
				break;
			}
		}
		if (!hasSiblings || !isJsonObject(inlined)) return inlined;
		const merged: JsonObject = { ...inlined };
		for (const key in node) {
			if (key !== "$ref" && key !== "$defs" && key !== "definitions") {
				merged[key] = dereferenceKeyword(key, node[key], root, visiting);
			}
		}
		return merged;
	}

	const result: JsonObject = {};
	for (const key in node) {
		if (key !== "$defs" && key !== "definitions") {
			result[key] = dereferenceKeyword(key, node[key], root, visiting);
		}
	}
	return result;
}

export function dereferenceJsonSchema(schema: unknown): unknown {
	if (!isJsonObject(schema)) return schema;
	if (schema.$defs === undefined && schema.definitions === undefined) return schema;
	return dereferenceNode(schema, schema, new Set());
}
