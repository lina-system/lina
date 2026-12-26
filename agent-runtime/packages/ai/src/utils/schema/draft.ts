import { formatLocalRefPointer, parseLocalRefPointer } from "@lina-agent-runtime/schema";
import { areJsonValuesEqual } from "./equality";
import { epochNext, once } from "./stamps";
import { isJsonObject, type JsonObject } from "./types";

export const JSON_SCHEMA_DRAFT_2020_12_URI = "https://json-schema.org/draft/2020-12/schema";

const DRAFT_07_SCHEMA_URIS: Record<string, true> = {
	"http://json-schema.org/draft-07/schema#": true,
	"https://json-schema.org/draft-07/schema#": true,
	"http://json-schema.org/draft-07/schema": true,
	"https://json-schema.org/draft-07/schema": true,
};

const SCHEMA_MAP_KEYS: Record<string, true> = { properties: true, patternProperties: true, dependentSchemas: true };
const NON_SCHEMA_VALUE_KEYS: Record<string, true> = {
	const: true,
	default: true,
	enum: true,
	example: true,
	examples: true,
	required: true,
	dependentRequired: true,
	type: true,
};

function convertRef(value: string): string {
	const pointer = parseLocalRefPointer(value);
	if (pointer === undefined || pointer[0] !== "definitions") return value;
	return formatLocalRefPointer(["$defs", ...pointer.slice(1)]);
}

function getObjectMap(target: JsonObject, key: string): JsonObject {
	const existing = target[key];
	if (isJsonObject(existing)) return existing;
	const next: JsonObject = {};
	target[key] = next;
	return next;
}

function mergeSchemaMap(target: JsonObject, key: string, value: JsonObject, cache: WeakMap<object, unknown>): void {
	const map = getObjectMap(target, key);
	for (const name in value) map[name] = upgradeImpl(value[name], cache);
}

function combineSchemas(left: unknown, right: unknown): unknown {
	if (left === undefined || left === true) return right;
	if (right === undefined || right === true) return left;
	if (left === false || right === false) return false;
	return areJsonValuesEqual(left, right) ? left : { allOf: [left, right] };
}

function mergePrefixItems(existing: unknown, convertedItems: unknown[]): unknown[] {
	if (!Array.isArray(existing)) return convertedItems;
	const merged = [...existing];
	for (let i = 0; i < convertedItems.length; i++) {
		merged[i] = i in merged ? combineSchemas(merged[i], convertedItems[i]) : convertedItems[i];
	}
	return merged;
}

function convertDependencies(source: JsonObject, target: JsonObject, cache: WeakMap<object, unknown>): void {
	const dependencies = source.dependencies;
	if (!isJsonObject(dependencies)) return;
	for (const key in dependencies) {
		const converted = upgradeImpl(dependencies[key], cache);
		if (Array.isArray(converted)) {
			const dependentRequired = getObjectMap(target, "dependentRequired");
			const existing = dependentRequired[key];
			if (existing === undefined) dependentRequired[key] = converted;
			else if (Array.isArray(existing)) {
				const merged = [...existing];
				for (const value of converted) {
					if (!merged.some(item => areJsonValuesEqual(item, value))) merged.push(value);
				}
				dependentRequired[key] = merged;
			}
		} else {
			const dependentSchemas = getObjectMap(target, "dependentSchemas");
			dependentSchemas[key] = combineSchemas(dependentSchemas[key], converted);
		}
	}
}

function makeNullable(schema: JsonObject): JsonObject {
	const type = schema.type;
	if (typeof type === "string") {
		if (type !== "null") schema.type = [type, "null"];
		return schema;
	}
	if (Array.isArray(type)) {
		if (!type.includes("null")) schema.type = [...type, "null"];
		return schema;
	}
	if (Array.isArray(schema.anyOf)) {
		const hasNull = schema.anyOf.some(
			v => isJsonObject(v) && (v.type === "null" || (Array.isArray(v.type) && v.type.includes("null"))),
		);
		if (!hasNull) schema.anyOf = [...schema.anyOf, { type: "null" }];
		return schema;
	}
	return { anyOf: [schema, { type: "null" }] };
}

function needsUpgradeImpl(value: unknown, epoch: number): boolean {
	if (Array.isArray(value)) {
		return once(value, epoch) && value.some(entry => needsUpgradeImpl(entry, epoch));
	}
	if (!isJsonObject(value) || !once(value, epoch)) return false;

	for (const key in value) {
		const entry = value[key];
		if (key === "$schema") {
			if (typeof entry === "string" && Object.hasOwn(DRAFT_07_SCHEMA_URIS, entry)) return true;
			continue;
		}
		if (key === "definitions" || key === "dependencies" || key === "additionalItems" || key === "nullable") {
			return true;
		}
		if (key === "$ref") {
			if (typeof entry === "string" && entry.startsWith("#/definitions/")) return true;
			continue;
		}
		if (key === "items" && Array.isArray(entry)) return true;
		if (key === "$defs" || Object.hasOwn(SCHEMA_MAP_KEYS, key)) {
			if (isJsonObject(entry)) {
				for (const name in entry) {
					if (needsUpgradeImpl(entry[name], epoch)) return true;
				}
			}
			continue;
		}
		if (Object.hasOwn(NON_SCHEMA_VALUE_KEYS, key)) continue;
		if (needsUpgradeImpl(entry, epoch)) return true;
	}
	return false;
}

function upgradeImpl(value: unknown, cache: WeakMap<object, unknown>): unknown {
	if (Array.isArray(value)) {
		const cached = cache.get(value);
		if (cached !== undefined) return cached;
		const result: unknown[] = [];
		cache.set(value, result);
		for (const entry of value) result.push(upgradeImpl(entry, cache));
		return result;
	}
	if (!isJsonObject(value)) return value;
	const cached = cache.get(value);
	if (cached !== undefined) return cached;

	const result: JsonObject = {};
	// Seed cache before recursing so back-edges in cyclic graphs resolve.
	cache.set(value, result);
	for (const key in value) {
		const entry = value[key];
		if (key === "definitions" || key === "$defs") {
			if (isJsonObject(entry)) mergeSchemaMap(result, "$defs", entry, cache);
			continue;
		}
		if (Object.hasOwn(SCHEMA_MAP_KEYS, key)) {
			if (isJsonObject(entry)) mergeSchemaMap(result, key, entry, cache);
			else result[key] = entry;
			continue;
		}
		if (Object.hasOwn(NON_SCHEMA_VALUE_KEYS, key)) {
			result[key] = entry;
			continue;
		}
		if (key === "dependencies" || key === "additionalItems" || key === "nullable") continue;
		if (key === "$schema") {
			result.$schema =
				typeof entry === "string" && Object.hasOwn(DRAFT_07_SCHEMA_URIS, entry)
					? JSON_SCHEMA_DRAFT_2020_12_URI
					: entry;
			continue;
		}
		if (key === "$ref" && typeof entry === "string") {
			result.$ref = convertRef(entry);
			continue;
		}
		if (key === "items" && Array.isArray(entry)) continue;
		result[key] = upgradeImpl(entry, cache);
	}

	if (Array.isArray(value.items)) {
		result.prefixItems = mergePrefixItems(result.prefixItems, upgradeImpl(value.items, cache) as unknown[]);
		if (value.additionalItems !== undefined && value.additionalItems !== true) {
			result.items = upgradeImpl(value.additionalItems, cache);
		} else {
			delete result.items;
		}
	}
	convertDependencies(value, result, cache);
	if (value.nullable === true) {
		const nullable = makeNullable(result);
		if (nullable !== result) cache.set(value, nullable);
		return nullable;
	}
	return result;
}

/** Pre-check entrypoint. Exposed so callers can decide whether to take the upgrade path at all. */
export function schemaNeedsDraft202012Upgrade(schema: unknown): boolean {
	return needsUpgradeImpl(schema, epochNext());
}

/**
 * Upgrade legacy JSON Schema shapes (draft-07 tuples/dependencies/defs, OpenAPI nullable)
 * to draft 2020-12.
 */
// `WeakMap` is intentional: this cache is per-call and seeded *before* recursion
// (see `cache.set(value, result)` in `upgradeImpl`) so cyclic graphs resolve
// to a knot-tied reference. A symbol stamp would either cache across calls
// (unsafe under input mutation) or require an epoch indirection.
export function upgradeJsonSchemaTo202012(schema: unknown): unknown {
	if (!needsUpgradeImpl(schema, epochNext())) return schema;
	return upgradeImpl(schema, new WeakMap<object, unknown>());
}
