/**
 * Detects tool schemas that pass structural validation yet make OpenAI-style
 * providers 400 — `enum`/`const` values incompatible with `type`, and (when
 * `rejectRootObjectUnion` is set) leftover object-root unions for xAI.
 */
import {
	ALL_SCHEMA_ARRAY_KEYS,
	ALL_SCHEMA_MAP_KEYS,
	ALL_SCHEMA_VALUE_KEYS,
	jsonValueMatchesType,
	SCHEMA_TYPE_NAMES,
} from "./shared";
import { isJsonObject, type JsonObject } from "./types";

export interface FindStrictToolSchemaViolationOptions {
	/** Reject leftover object-root unions; xAI (paid + OAuth) 400s the whole turn when they remain. */
	rejectRootObjectUnion?: boolean;
}

const CHILD_MAP_KEYS = [...ALL_SCHEMA_MAP_KEYS, "dependentSchemas"] as const;

function declaredTypes(node: JsonObject): string[] {
	const t = node.type;
	if (typeof t === "string") return Object.hasOwn(SCHEMA_TYPE_NAMES, t) ? [t] : [];
	if (Array.isArray(t))
		return t.filter((x): x is string => typeof x === "string" && Object.hasOwn(SCHEMA_TYPE_NAMES, x));
	return [];
}

function matchesDeclared(value: unknown, type: string): boolean {
	// Unknown type keyword passes for forward compatibility.
	return !Object.hasOwn(SCHEMA_TYPE_NAMES, type) || jsonValueMatchesType(value, type);
}

/** Return a JSON-pointer-ish path to the first violation, or `null` when safe. */
export function findStrictToolSchemaViolation(
	schema: unknown,
	path = "#",
	options?: FindStrictToolSchemaViolationOptions,
): string | null {
	if (Array.isArray(schema)) {
		for (let i = 0; i < schema.length; i++) {
			const hit = findStrictToolSchemaViolation(schema[i], `${path}/${i}`, options);
			if (hit) return hit;
		}
		return null;
	}
	if (!isJsonObject(schema)) return null;

	const types = declaredTypes(schema);
	if (types.length > 0) {
		if (Array.isArray(schema.enum) && schema.enum.some(v => !types.some(t => matchesDeclared(v, t)))) {
			return `${path}/enum`;
		}
		if ("const" in schema && !types.some(t => matchesDeclared(schema.const, t))) {
			return `${path}/const`;
		}
	}

	if (
		options?.rejectRootObjectUnion &&
		path === "#" &&
		(types.includes("object") || (schema.properties !== undefined && typeof schema.properties === "object"))
	) {
		for (const key of ["anyOf", "oneOf"] as const) {
			const arr = schema[key];
			if (!Array.isArray(arr) || arr.length === 0) continue;
			if (arr.some(branch => !isJsonObject(branch) || !declaredTypes(branch).includes("object"))) {
				return `${path}/${key}`;
			}
		}
	}

	for (const key of CHILD_MAP_KEYS) {
		const sub = schema[key];
		if (!isJsonObject(sub)) continue;
		for (const k in sub) {
			const hit = findStrictToolSchemaViolation(sub[k], `${path}/${key}/${k}`, options);
			if (hit) return hit;
		}
	}
	for (const key of ALL_SCHEMA_VALUE_KEYS) {
		if (key in schema) {
			const hit = findStrictToolSchemaViolation(schema[key], `${path}/${key}`, options);
			if (hit) return hit;
		}
	}
	for (const key of ALL_SCHEMA_ARRAY_KEYS) {
		const arr = schema[key];
		if (Array.isArray(arr)) {
			const hit = findStrictToolSchemaViolation(arr, `${path}/${key}`, options);
			if (hit) return hit;
		}
	}
	return null;
}
