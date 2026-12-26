/**
 * Provider-specific JSON Schema normalization for the request hot path.
 * One option-driven core handles Google, Moonshot (MFJS), and MCP; dedicated
 * projections cover Cursor, Ollama, grammar-constrained backends, OpenAI
 * Responses, and OpenAI strict mode.
 */
import { parseLocalRefPointer } from "@lina-agent-runtime/schema";
import * as AIError from "../../error";
import { dereferenceJsonSchema } from "./dereference";
import { upgradeJsonSchemaTo202012 } from "./draft";
import { areJsonValuesEqual } from "./equality";
import {
	ALL_TYPE_SPECIFIC_SCHEMA_KEYS,
	COMBINATOR_KEYS,
	LIFTABLE_TO_DESCRIPTION_FIELDS,
	NON_STRUCTURAL_SCHEMA_KEYS,
	TYPE_SPECIFIC_SCHEMA_KEYS,
	UNSUPPORTED_SCHEMA_FIELDS,
} from "./fields";
import {
	BOOLEAN_OR_SCHEMA_KEYS,
	inferJsonType,
	jsonValueMatchesType,
	mapArrayIfChanged,
	mapValuesIfChanged,
	SCHEMA_ARRAY_KEYS,
	SCHEMA_MAP_KEYS,
	SCHEMA_VALUE_KEYS,
} from "./shared";
import { type DescriptionSpillFormat, spillToDescription } from "./spill";
import { enter, epochNext, exit, once, stamp } from "./stamps";
import { isJsonObject, isJsonObjectEmpty, type JsonObject } from "./types";

export interface NormalizeSchemaOptions {
	coerceBooleanSubschemas?: "standard" | "permissive";
	unsupportedFields: (key: string) => boolean;
	normalizeFieldNames: boolean;
	collapseNullFields: boolean;
	scalarizeTypeArrays: boolean;
	stripNullableKeyword: boolean;
	autoPropertyOrdering: boolean;
	ensureObjectProperties: boolean;
	liftStrippedToDescription: false | { keys?: (key: string) => boolean; format?: DescriptionSpillFormat };
	inferTypeForBareEnum: boolean;
	foldOneOfIntoAnyOf: boolean;
	dropNonScalarEnum: boolean;
	stringEnumsOnly?: boolean;
}

interface WalkOptions extends NormalizeSchemaOptions {
	insideSchemaMap: boolean;
	booleanIsSubschema: boolean;
}

const SNAKE_TO_CAMEL_RENAMES = new Map<string, string>([
	["additional_properties", "additionalProperties"],
	["any_of", "anyOf"],
	["prefix_items", "prefixItems"],
	["property_ordering", "propertyOrdering"],
]);
const JSON_SCHEMA_COMBINERS = ["anyOf", "oneOf"] as const;

const kStrictSchema = Symbol("omp.schema.strict");

const OPEN_SUBSCHEMA_WIDENING = Object.freeze({
	anyOf: [
		{ type: "string" },
		{ type: "number" },
		{ type: "boolean" },
		{ type: "object" },
		{ type: "array" },
		{ type: "null" },
	],
});
const OPENAI_UNSUPPORTED_LOOKAROUNDS = new Set(["=", "!", "<=", "<!"]);
const OPENAI_PATTERN_FALLBACK = ".*";

function classifySchemaChild(key: string, value: unknown, insideSchemaMap: boolean): "schema" | "map" | undefined {
	if (insideSchemaMap) return "schema";
	const k = SNAKE_TO_CAMEL_RENAMES.get(key) ?? key;
	if (Object.hasOwn(SCHEMA_MAP_KEYS, k)) return "map";
	if (Object.hasOwn(SCHEMA_VALUE_KEYS, k) || Object.hasOwn(SCHEMA_ARRAY_KEYS, k)) return "schema";
	if (Object.hasOwn(BOOLEAN_OR_SCHEMA_KEYS, k) && isJsonObject(value)) return "schema";
	return undefined;
}

function hasUnrepresentableGoogleEnum(value: unknown, insideSchemaMap = false, seen = new Set<object>()): boolean {
	if (Array.isArray(value)) {
		if (seen.has(value)) return false;
		seen.add(value);
		return value.some(entry => hasUnrepresentableGoogleEnum(entry, false, seen));
	}
	if (!isJsonObject(value) || seen.has(value)) return false;
	seen.add(value);
	if (insideSchemaMap) {
		for (const key in value) {
			if (Object.hasOwn(value, key) && hasUnrepresentableGoogleEnum(value[key], false, seen)) return true;
		}
		return false;
	}
	if (Array.isArray(value.enum) && (value.enum.length === 0 || value.enum.some(v => typeof v !== "string")))
		return true;
	if (Object.hasOwn(value, "const") && typeof value.const !== "string") return true;
	for (const key in value) {
		if (!Object.hasOwn(value, key)) continue;
		const kind = classifySchemaChild(key, value[key], false);
		if (kind && hasUnrepresentableGoogleEnum(value[key], kind === "map", seen)) return true;
	}
	return false;
}

function applySnakeCaseRenames(obj: JsonObject): JsonObject {
	let needs = false;
	for (const k in obj) {
		if (Object.hasOwn(obj, k) && SNAKE_TO_CAMEL_RENAMES.has(k)) {
			needs = true;
			break;
		}
	}
	if (!needs) return obj;
	const out: JsonObject = {};
	for (const k in obj) {
		if (!Object.hasOwn(obj, k)) continue;
		const renamed = SNAKE_TO_CAMEL_RENAMES.get(k);
		// Snake_case wins over an existing camelCase sibling (matches python-genai).
		if (renamed !== undefined) out[renamed] = obj[k];
		else if (!Object.hasOwn(out, k)) out[k] = obj[k];
	}
	return out;
}

function preHandleNullFields(obj: JsonObject): JsonObject {
	if (obj.type === "null") {
		const out: JsonObject = {};
		for (const k in obj) if (Object.hasOwn(obj, k) && k !== "type") out[k] = obj[k];
		out.nullable = true;
		return out;
	}
	if (!Array.isArray(obj.anyOf)) return obj;
	let sawNull = false;
	const kept: unknown[] = [];
	for (const v of obj.anyOf) {
		if (isJsonObject(v) && v.type === "null") sawNull = true;
		else kept.push(v);
	}
	if (!sawNull) return obj;
	const out: JsonObject = { ...obj, nullable: true };
	if (kept.length === 0) delete out.anyOf;
	else if (kept.length === 1 && isJsonObject(kept[0])) {
		delete out.anyOf;
		for (const k in kept[0]) if (Object.hasOwn(kept[0], k) && !Object.hasOwn(out, k)) out[k] = kept[0][k];
	} else out.anyOf = kept;
	return out;
}

function splitTypeArrayIntoAnyOf(obj: JsonObject): JsonObject {
	if (!Array.isArray(obj.type) || Array.isArray(obj.anyOf)) return obj;
	const types: string[] = [];
	for (const t of obj.type) if (typeof t === "string" && t !== "null" && !types.includes(t)) types.push(t);
	if (types.length < 2) return obj;
	const branches = types.map(type => ({
		schema: { type } as JsonObject,
		keys: Object.hasOwn(TYPE_SPECIFIC_SCHEMA_KEYS, type) ? TYPE_SPECIFIC_SCHEMA_KEYS[type] : {},
	}));
	const out: JsonObject = {};
	for (const key in obj) {
		if (!Object.hasOwn(obj, key) || key === "type") continue;
		if (!Object.hasOwn(ALL_TYPE_SPECIFIC_SCHEMA_KEYS, key)) out[key] = obj[key];
		else for (const b of branches) if (Object.hasOwn(b.keys, key)) b.schema[key] = obj[key];
	}
	if (obj.type.includes("null")) out.nullable = true;
	out.anyOf = branches.map(b => b.schema);
	return out;
}

function pushEnumValue(values: unknown[], value: unknown): void {
	if (!values.some(existing => areJsonValuesEqual(existing, value))) values.push(value);
}

function pushSpill(
	spill: Array<[string, unknown]> | undefined,
	key: string,
	value: unknown,
	options: WalkOptions,
): Array<[string, unknown]> | undefined {
	const lift = options.liftStrippedToDescription;
	if (!lift || !(lift.keys ?? (k => Object.hasOwn(LIFTABLE_TO_DESCRIPTION_FIELDS, k)))(key)) return spill;
	(spill ??= []).push([key, value]);
	return spill;
}

function copyKeyword(
	result: JsonObject,
	key: string,
	entry: unknown,
	spill: Array<[string, unknown]> | undefined,
	options: WalkOptions,
): Array<[string, unknown]> | undefined {
	if (!options.insideSchemaMap && options.unsupportedFields(key)) return pushSpill(spill, key, entry, options);
	if (options.stripNullableKeyword && key === "nullable") return spill;
	if (options.stringEnumsOnly && !options.insideSchemaMap && key === "not" && hasUnrepresentableGoogleEnum(entry)) {
		return spill;
	}
	const kind = classifySchemaChild(key, entry, options.insideSchemaMap);
	result[key] = kind
		? normalizeNode(entry, { ...options, insideSchemaMap: kind === "map", booleanIsSubschema: kind === "schema" })
		: entry;
	return spill;
}

function applyPostProcessing(schema: JsonObject, options: WalkOptions): JsonObject {
	let current = schema;
	if (options.foldOneOfIntoAnyOf && Array.isArray(current.oneOf)) {
		const rest = copySchemaWithout(current, "oneOf");
		rest.anyOf = [...(Array.isArray(rest.anyOf) ? rest.anyOf : []), ...current.oneOf];
		current = rest;
	}
	if (
		options.dropNonScalarEnum &&
		Array.isArray(current.enum) &&
		!current.enum.every(v => typeof v === "string" || typeof v === "number")
	) {
		current = copySchemaWithout(current, "enum");
	}
	if (
		options.stringEnumsOnly &&
		options.booleanIsSubschema &&
		Array.isArray(current.enum) &&
		(current.enum.length === 0 || !current.enum.every(v => typeof v === "string"))
	) {
		current = copySchemaWithout(current, "enum");
	}
	return current;
}

function finishSpill(result: JsonObject, spill: Array<[string, unknown]> | undefined, options: WalkOptions): void {
	if (options.liftStrippedToDescription && spill !== undefined) {
		spillToDescription(result, spill, options.liftStrippedToDescription.format ?? "spill");
	}
}

function normalizeNode(value: unknown, options: WalkOptions): unknown {
	if (Array.isArray(value)) {
		if (!enter(value)) return [];
		try {
			return value.map(entry => normalizeNode(entry, options));
		} finally {
			exit(value);
		}
	}
	if (typeof value === "boolean") {
		if (!options.coerceBooleanSubschemas || !options.booleanIsSubschema) return value;
		return value || options.coerceBooleanSubschemas === "permissive" ? {} : { not: {} };
	}
	if (!isJsonObject(value)) return value;
	if (!enter(value)) return {};
	try {
		return normalizeObjectNode(value, options);
	} finally {
		exit(value);
	}
}

function normalizeObjectNode(value: JsonObject, options: WalkOptions): JsonObject {
	let obj = options.normalizeFieldNames && !options.insideSchemaMap ? applySnakeCaseRenames(value) : value;
	if (options.scalarizeTypeArrays && !options.insideSchemaMap) obj = splitTypeArrayIntoAnyOf(obj);
	if (options.collapseNullFields && !options.insideSchemaMap) obj = preHandleNullFields(obj);

	const result: JsonObject = {};
	let spill: Array<[string, unknown]> | undefined;

	for (const combiner of JSON_SCHEMA_COMBINERS) {
		const variants = obj[combiner];
		if (!Array.isArray(variants) || variants.length === 0) continue;
		if (!variants.every(v => isJsonObject(v) && "const" in v)) continue;

		const dedupedEnum: unknown[] = [];
		for (const variant of variants as JsonObject[]) pushEnumValue(dedupedEnum, variant.const);
		result.enum = dedupedEnum;

		const explicitTypes = (variants as JsonObject[])
			.map(v => v.type)
			.filter((t): t is string => typeof t === "string");
		if (explicitTypes.length === variants.length && explicitTypes.every(t => t === explicitTypes[0])) {
			result.type = explicitTypes[0];
		} else {
			const inferred = dedupedEnum.map(inferJsonType).filter((t): t is string => t !== undefined);
			const inferredSet = new Set(inferred);
			if (inferredSet.size === 1) result.type = inferred[0];
			else {
				const nonNull = inferred.filter(t => t !== "null");
				if (inferred.includes("null") && new Set(nonNull).size === 1) {
					result.type = nonNull[0];
					if (!options.stripNullableKeyword) result.nullable = true;
				}
			}
		}
		for (const key in obj) {
			if (!Object.hasOwn(obj, key) || key === combiner || Object.hasOwn(result, key)) continue;
			spill = copyKeyword(result, key, obj[key], spill, options);
		}
		finishSpill(result, spill, options);
		return applyPostProcessing(result, options);
	}

	let hasConst = false;
	let constValue: unknown;
	for (const key in obj) {
		if (!Object.hasOwn(obj, key)) continue;
		if (key === "const") {
			if (options.insideSchemaMap || !options.unsupportedFields(key)) {
				hasConst = true;
				constValue = obj[key];
			} else {
				spill = pushSpill(spill, key, obj[key], options);
			}
			continue;
		}
		spill = copyKeyword(result, key, obj[key], spill, options);
	}

	if (options.scalarizeTypeArrays && Array.isArray(result.type)) {
		const types = result.type.filter((t): t is string => typeof t === "string");
		const nonNull = types.filter(t => t !== "null");
		if (types.includes("null") && !options.stripNullableKeyword) result.nullable = true;
		result.type = nonNull[0] ?? types[0];
		if (typeof result.type === "string") {
			const allowed = Object.hasOwn(TYPE_SPECIFIC_SCHEMA_KEYS, result.type)
				? TYPE_SPECIFIC_SCHEMA_KEYS[result.type]
				: {};
			for (const key in result) {
				if (Object.hasOwn(ALL_TYPE_SPECIFIC_SCHEMA_KEYS, key) && !Object.hasOwn(allowed, key)) delete result[key];
			}
		}
	}
	if (hasConst && constValue !== undefined) {
		// Copy before pushing so caller's `enum` array is never mutated in place.
		const nextEnum = Array.isArray(result.enum) ? [...result.enum] : [];
		pushEnumValue(nextEnum, constValue);
		result.enum = nextEnum;
		if (!result.type) result.type = inferJsonType(constValue);
	}
	if (
		options.inferTypeForBareEnum &&
		!result.type &&
		!Array.isArray(result.anyOf) &&
		!Array.isArray(result.oneOf) &&
		Array.isArray(result.enum) &&
		result.enum.length > 0
	) {
		const enumTypes = result.enum.map(inferJsonType);
		if (enumTypes.every((t): t is string => typeof t === "string") && new Set(enumTypes).size === 1) {
			result.type = enumTypes[0];
		}
	}
	if (options.collapseNullFields && result.type === "null") {
		delete result.type;
		if (!options.stripNullableKeyword) result.nullable = true;
	}
	if (
		options.autoPropertyOrdering &&
		result.type === "object" &&
		!Object.hasOwn(result, "propertyOrdering") &&
		isJsonObject(result.properties)
	) {
		const keys = Object.keys(result.properties);
		if (keys.length > 1) result.propertyOrdering = keys;
	}
	if (options.ensureObjectProperties && result.type === "object" && !Object.hasOwn(result, "properties")) {
		result.properties = {};
	}
	finishSpill(result, spill, options);
	return applyPostProcessing(result, options);
}

/** Copy all keys from a schema except `combiner`. */
export function copySchemaWithout(schema: JsonObject, combiner: string): JsonObject {
	const { [combiner]: _, ...rest } = schema;
	return rest;
}

export function normalizeSchema(value: unknown, options: NormalizeSchemaOptions): unknown {
	const dereferenced = dereferenceJsonSchema(upgradeJsonSchemaTo202012(value));
	return normalizeNode(dereferenced, { ...options, insideSchemaMap: false, booleanIsSubschema: true });
}

const GOOGLE_OPTIONS: NormalizeSchemaOptions = {
	coerceBooleanSubschemas: "standard",
	unsupportedFields: key => Object.hasOwn(UNSUPPORTED_SCHEMA_FIELDS, key),
	normalizeFieldNames: true,
	collapseNullFields: true,
	scalarizeTypeArrays: true,
	stripNullableKeyword: false,
	autoPropertyOrdering: true,
	ensureObjectProperties: true,
	liftStrippedToDescription: { format: "spill" },
	inferTypeForBareEnum: true,
	dropNonScalarEnum: false,
	stringEnumsOnly: true,
	foldOneOfIntoAnyOf: false,
};

const MCP_OPTIONS: NormalizeSchemaOptions = {
	unsupportedFields: key => key === "$schema",
	normalizeFieldNames: false,
	collapseNullFields: false,
	scalarizeTypeArrays: false,
	foldOneOfIntoAnyOf: false,
	stripNullableKeyword: true,
	autoPropertyOrdering: false,
	ensureObjectProperties: false,
	liftStrippedToDescription: false,
	inferTypeForBareEnum: false,
	dropNonScalarEnum: false,
};

const MOONSHOT_OPTIONS: NormalizeSchemaOptions = {
	coerceBooleanSubschemas: "permissive",
	// `default` is MFJS metadata and stays; other validators and `prefixItems` are rejected.
	unsupportedFields: key =>
		key !== "default" && (Object.hasOwn(NON_STRUCTURAL_SCHEMA_KEYS, key) || key === "prefixItems"),
	normalizeFieldNames: false,
	collapseNullFields: false,
	scalarizeTypeArrays: true,
	stripNullableKeyword: true,
	autoPropertyOrdering: false,
	ensureObjectProperties: false,
	liftStrippedToDescription: { format: "spill" },
	inferTypeForBareEnum: true,
	dropNonScalarEnum: true,
	foldOneOfIntoAnyOf: true,
};

export function normalizeSchemaForGoogle(value: unknown): unknown {
	return normalizeSchema(value, GOOGLE_OPTIONS);
}

export function normalizeSchemaForMCP(value: unknown): unknown {
	return normalizeSchema(value, MCP_OPTIONS);
}

export function normalizeSchemaForMoonshot(value: unknown): unknown {
	return normalizeSchema(value, MOONSHOT_OPTIONS);
}

/** Rewrite bare boolean subschemas for grammar-constrained backends (llama.cpp/LM Studio/vLLM). */
export function sanitizeSchemaForGrammar(schema: JsonObject): JsonObject {
	const walk = (value: unknown, isSubschema: boolean): unknown => {
		if (value === true) return isSubschema ? OPEN_SUBSCHEMA_WIDENING : value;
		if (value === false) return isSubschema ? { not: OPEN_SUBSCHEMA_WIDENING } : value;
		if (Array.isArray(value)) return mapArrayIfChanged(value, item => walk(item, isSubschema));
		if (!isJsonObject(value)) return value;

		let changed = false;
		const output: JsonObject = {};
		for (const key in value) {
			if (!Object.hasOwn(value, key)) continue;
			const child = value[key];
			let next = child;
			if (Object.hasOwn(SCHEMA_MAP_KEYS, key) && isJsonObject(child)) {
				next = mapValuesIfChanged(child, entry => walk(entry, true));
			} else if (Object.hasOwn(SCHEMA_ARRAY_KEYS, key) && Array.isArray(child)) {
				next = mapArrayIfChanged(child, item => walk(item, true));
			} else if (Object.hasOwn(SCHEMA_VALUE_KEYS, key)) {
				next = walk(child, true);
			} else if (Object.hasOwn(BOOLEAN_OR_SCHEMA_KEYS, key) && typeof child !== "boolean") {
				// Grammar mode preserves boolean additional/unevaluatedProperties as closed/open semantics.
				next = walk(child, true);
			}
			if (next !== child) changed = true;
			output[key] = next;
		}
		return changed ? output : value;
	};
	return walk(schema, true) as JsonObject;
}

function isOpenAIUnsupportedRegex(pattern: string): boolean {
	let inClass = false;
	for (let i = 0; i < pattern.length; i++) {
		const char = pattern[i];
		if (char === "\\") i++;
		else if (inClass) {
			if (char === "]") inClass = false;
			else if (char === "[") return true;
		} else if (char === "[") inClass = true;
		else if (char === "(" && pattern[i + 1] === "?") {
			const op = pattern[i + 2] === "<" ? pattern.slice(i + 2, i + 4) : pattern[i + 2];
			if (OPENAI_UNSUPPORTED_LOOKAROUNDS.has(op)) return true;
		}
	}
	return false;
}

function declaresObjectType(type: unknown): boolean {
	return type === "object" || (Array.isArray(type) && type.includes("object"));
}

function isBareOpenObject(schema: Record<string, unknown>): boolean {
	return (
		declaresObjectType(schema.type) &&
		!isJsonObject(schema.properties) &&
		!Object.hasOwn(schema, "additionalProperties") &&
		!Object.hasOwn(schema, "$ref") &&
		!COMBINATOR_KEYS.some(key => Array.isArray(schema[key]))
	);
}

function containsUnevaluatedItems(value: unknown, epoch = epochNext()): boolean {
	if (Array.isArray(value)) return once(value, epoch) && value.some(entry => containsUnevaluatedItems(entry, epoch));
	if (!isJsonObject(value) || !once(value, epoch)) return false;
	if (Object.hasOwn(value, "unevaluatedItems")) return true;
	for (const key in value) {
		if (!Object.hasOwn(value, key)) continue;
		const child = value[key];
		if (Object.hasOwn(SCHEMA_MAP_KEYS, key) && isJsonObject(child)) {
			for (const name in child)
				if (Object.hasOwn(child, name) && containsUnevaluatedItems(child[name], epoch)) return true;
		} else if (
			(Object.hasOwn(SCHEMA_ARRAY_KEYS, key) && Array.isArray(child)) ||
			Object.hasOwn(SCHEMA_VALUE_KEYS, key) ||
			Object.hasOwn(BOOLEAN_OR_SCHEMA_KEYS, key)
		) {
			if (containsUnevaluatedItems(child, epoch)) return true;
		}
	}
	return false;
}

function assignSafe(target: JsonObject, key: string, value: unknown): void {
	if (key === "__proto__") {
		Object.defineProperty(target, key, { value, enumerable: true, writable: true, configurable: true });
	} else {
		target[key] = value;
	}
}

function normalizeOpenAIResponsesNode(
	value: unknown,
	cache: WeakMap<JsonObject, unknown>,
	repairArrayItems: boolean,
): unknown {
	if (!isJsonObject(value)) return value;
	if (isJsonObjectEmpty(value)) return true;
	const cached = cache.get(value);
	if (cached) return cached;

	const output: JsonObject = {};
	cache.set(value, output);
	let changed = false;

	for (const key in value) {
		if (!Object.hasOwn(value, key)) continue;
		if (key === "oneOf" && Array.isArray(value.oneOf)) {
			changed = true;
			continue;
		}
		if (key === "pattern" && typeof value.pattern === "string" && isOpenAIUnsupportedRegex(value.pattern)) {
			changed = true;
			continue;
		}
		const child = value[key];
		let next: unknown = child;
		if (Object.hasOwn(SCHEMA_MAP_KEYS, key) && isJsonObject(child)) {
			const stripRegex = key === "patternProperties";
			let mapChanged = false;
			const mapOut: JsonObject = {};
			for (const mk in child) {
				if (!Object.hasOwn(child, mk)) continue;
				const mNext = normalizeOpenAIResponsesNode(child[mk], cache, repairArrayItems);
				if (mNext !== child[mk]) mapChanged = true;
				if (stripRegex && isOpenAIUnsupportedRegex(mk)) {
					mapChanged = true;
					const existing = mapOut[OPENAI_PATTERN_FALLBACK];
					if (existing === undefined) mapOut[OPENAI_PATTERN_FALLBACK] = mNext;
					else if (isJsonObject(existing) && Array.isArray(existing.anyOf) && Object.keys(existing).length === 1) {
						existing.anyOf = [...existing.anyOf, mNext];
					} else {
						mapOut[OPENAI_PATTERN_FALLBACK] = { anyOf: [existing, mNext] };
					}
					continue;
				}
				assignSafe(mapOut, mk, mNext);
			}
			next = mapChanged ? mapOut : child;
		} else if (Object.hasOwn(SCHEMA_ARRAY_KEYS, key) && Array.isArray(child)) {
			next = mapArrayIfChanged(child, item => normalizeOpenAIResponsesNode(item, cache, repairArrayItems));
		} else if (
			(Object.hasOwn(SCHEMA_VALUE_KEYS, key) || Object.hasOwn(BOOLEAN_OR_SCHEMA_KEYS, key)) &&
			isJsonObject(child)
		) {
			next = normalizeOpenAIResponsesNode(child, cache, repairArrayItems);
		}
		if (next !== child) changed = true;
		assignSafe(output, key, next);
	}

	if (Array.isArray(value.oneOf)) {
		const rewritten = mapArrayIfChanged(value.oneOf, item =>
			normalizeOpenAIResponsesNode(item, cache, repairArrayItems),
		);
		output.anyOf = Array.isArray(output.anyOf) ? [...output.anyOf, ...rewritten] : rewritten;
	}
	if (declaresObjectType(value.type) && !Object.hasOwn(value, "properties")) {
		output.properties = {};
		if (isBareOpenObject(value)) output.additionalProperties = true;
		changed = true;
	}
	if (
		repairArrayItems &&
		(value.type === "array" ||
			(Array.isArray(value.type) && value.type.includes("array")) ||
			(value.type === undefined && Array.isArray(value.prefixItems))) &&
		value.items === undefined
	) {
		output.items = true;
		changed = true;
	}
	const result = changed ? (isJsonObjectEmpty(output) ? true : output) : value;
	cache.set(value, result);
	return result;
}

/** Identity-preserving OpenAI Responses schema normalization (`oneOf`->`anyOf`, object `properties`, regex check). */
export function sanitizeSchemaForOpenAIResponses(
	schema: JsonObject,
	options?: { repairArrayItems?: boolean },
): JsonObject {
	const repairArrayItems = options?.repairArrayItems === true && !containsUnevaluatedItems(schema);
	return normalizeOpenAIResponsesNode(schema, new WeakMap(), repairArrayItems) as JsonObject;
}

function inferStrictPrimitiveType(node: Record<string, unknown>): string | undefined {
	const values: unknown[] = Array.isArray(node.enum) ? node.enum : Object.hasOwn(node, "const") ? [node.const] : [];
	if (values.length === 0) return undefined;
	let inferred: string | undefined;
	for (const v of values) {
		const t = v === null ? "null" : typeof v;
		if (t !== "null" && t !== "string" && t !== "number" && t !== "boolean") return undefined;
		if (inferred === undefined) inferred = t;
		else if (inferred !== t) return undefined;
	}
	return inferred;
}

const isUnrepresentableStrictBranch = (v: unknown): boolean =>
	typeof v === "boolean" || (isJsonObject(v) && isJsonObjectEmpty(v));

function hasUnrepresentableStrictObjectMap(schema: Record<string, unknown>, epoch = epochNext()): boolean {
	if (!once(schema, epoch)) return false;
	if (isJsonObject(schema.patternProperties) && !isJsonObjectEmpty(schema.patternProperties)) return true;
	if (schema.additionalProperties === true || isJsonObject(schema.additionalProperties)) return true;
	if (isBareOpenObject(schema)) return true;

	const checkChild = (child: unknown): boolean =>
		isUnrepresentableStrictBranch(child) || (isJsonObject(child) && hasUnrepresentableStrictObjectMap(child, epoch));

	if (isJsonObject(schema.properties)) {
		for (const k in schema.properties) if (checkChild(schema.properties[k])) return true;
	}
	if (Array.isArray(schema.items)) {
		for (const item of schema.items) if (checkChild(item)) return true;
	} else if (checkChild(schema.items)) {
		return true;
	}
	if (Array.isArray(schema.prefixItems)) {
		for (const item of schema.prefixItems) if (checkChild(item)) return true;
	}
	for (const key of COMBINATOR_KEYS) {
		if (Array.isArray(schema[key])) for (const v of schema[key]) if (checkChild(v)) return true;
	}
	for (const defsKey of ["$defs", "definitions"] as const) {
		const defs = schema[defsKey];
		if (isJsonObject(defs)) for (const k in defs) if (checkChild(defs[k])) return true;
	}
	return false;
}

type SchemaCombiner = (typeof COMBINATOR_KEYS)[number];

/** First pass of OpenAI strict-mode preparation (strip non-structural keys, rewrite type arrays/const/nullable). */
export function sanitizeSchemaForStrictMode(
	schema: Record<string, unknown>,
	epoch = epochNext(),
	cache: WeakMap<Record<string, unknown>, Record<string, unknown>> = new WeakMap(),
	root: Record<string, unknown> = schema,
): Record<string, unknown> {
	const cached = cache.get(schema);
	if (cached) return cached;
	if (!once(schema, epoch)) return {};

	if (typeof schema.$ref === "string") {
		let hasSibling = false;
		for (const k in schema) {
			if (k !== "$ref" && Object.hasOwn(schema, k)) {
				hasSibling = true;
				break;
			}
		}
		if (hasSibling) {
			const resolved = resolveStrictRef(root, schema.$ref);
			if (resolved !== undefined) {
				const merged: Record<string, unknown> = { ...resolved };
				for (const k in schema) if (k !== "$ref" && Object.hasOwn(schema, k)) merged[k] = schema[k];
				const result = sanitizeSchemaForStrictMode(merged, epoch, cache, root);
				cache.set(schema, result);
				return result;
			}
		}
	}

	if (Array.isArray(schema.allOf) && schema.allOf.length === 1 && isJsonObject(schema.allOf[0])) {
		const merged: Record<string, unknown> = { ...schema };
		delete merged.allOf;
		Object.assign(merged, schema.allOf[0]);
		const result = sanitizeSchemaForStrictMode(merged, epoch, cache, root);
		cache.set(schema, result);
		return result;
	}

	if (Array.isArray(schema.type)) {
		const typeVariants = schema.type.filter((entry): entry is string => typeof entry === "string");
		const withoutType = { ...schema };
		delete withoutType.type;
		const sanitizedBase = sanitizeSchemaForStrictMode(withoutType, epoch, cache, root);
		if (typeVariants.length === 0) {
			cache.set(schema, sanitizedBase);
			return sanitizedBase;
		}
		const { description, ...variantBase } = sanitizedBase;
		const variants: Record<string, unknown>[] = [];
		for (const variantType of typeVariants) {
			const variant: Record<string, unknown> = { ...variantBase, type: variantType };
			if (variantType !== "object") {
				delete variant.properties;
				delete variant.required;
				delete variant.additionalProperties;
			}
			if (variantType !== "array") delete variant.items;
			if (Array.isArray(variant.enum)) {
				const narrowed = variant.enum.filter(
					v => !Object.hasOwn(TYPE_SPECIFIC_SCHEMA_KEYS, variantType) || jsonValueMatchesType(v, variantType),
				);
				if (narrowed.length === 0) continue;
				if (narrowed.length !== variant.enum.length) variant.enum = narrowed;
			}
			variants.push(sanitizeSchemaForStrictMode(variant, epoch, cache, root));
		}
		if (variants.length === 0) {
			cache.set(schema, sanitizedBase);
			return sanitizedBase;
		}
		if (variants.length === 1) {
			if (description !== undefined && !Object.hasOwn(variants[0], "description"))
				variants[0].description = description;
			cache.set(schema, variants[0]);
			return variants[0];
		}
		const result: JsonObject = description !== undefined ? { anyOf: variants, description } : { anyOf: variants };
		cache.set(schema, result);
		return result;
	}

	const sanitized: Record<string, unknown> = {};
	cache.set(schema, sanitized);
	const recurse = (entry: unknown): unknown =>
		isJsonObject(entry) ? sanitizeSchemaForStrictMode(entry, epoch, cache, root) : entry;

	for (const key in schema) {
		const value = schema[key];
		if (
			Object.hasOwn(NON_STRUCTURAL_SCHEMA_KEYS, key) ||
			key === "type" ||
			key === "const" ||
			key === "nullable" ||
			key === "additionalProperties"
		) {
			continue;
		}
		if ((key === "properties" || key === "$defs" || key === "definitions") && isJsonObject(value)) {
			const map: Record<string, unknown> = {};
			for (const name in value) map[name] = recurse(value[name]);
			sanitized[key] = map;
		} else if (key === "items") {
			sanitized.items = Array.isArray(value) ? value.map(recurse) : recurse(value);
		} else if ((key === "prefixItems" || COMBINATOR_KEYS.includes(key as SchemaCombiner)) && Array.isArray(value)) {
			sanitized[key] = value.map(recurse);
		} else if (key === "description" && typeof value === "string" && schema.default !== undefined) {
			const formatted = typeof schema.default === "string" ? schema.default : JSON.stringify(schema.default);
			sanitized.description = value.includes("(default:") ? value : `${value} (default: ${formatted})`;
		} else {
			sanitized[key] = value;
		}
	}

	if (Object.hasOwn(schema, "const")) {
		const existingEnum = Array.isArray(sanitized.enum) ? [...sanitized.enum] : [];
		pushEnumValue(existingEnum, schema.const);
		sanitized.enum = existingEnum;
	}
	if (typeof schema.type === "string") sanitized.type = schema.type;
	if (sanitized.type === undefined && isJsonObject(sanitized.properties)) sanitized.type = "object";
	if (sanitized.type === undefined && (sanitized.items !== undefined || sanitized.prefixItems !== undefined)) {
		sanitized.type = "array";
	}
	if (sanitized.type === undefined) {
		const inferred = inferStrictPrimitiveType(sanitized);
		if (inferred !== undefined) sanitized.type = inferred;
	}
	if (schema.nullable === true) {
		const { nullable: _, description, ...withoutNullable } = sanitized;
		return description !== undefined
			? { anyOf: [withoutNullable, { type: "null" }], description }
			: { anyOf: [withoutNullable, { type: "null" }] };
	}
	return sanitized;
}

function isPureAnyOfNode(value: unknown): value is Record<string, unknown> & { anyOf: unknown[] } {
	if (!isJsonObject(value) || !Array.isArray(value.anyOf)) return false;
	for (const key in value) if (key !== "anyOf" && key !== "description") return false;
	return true;
}

/**
 * Recursively enforce OpenAI/Codex strict mode (`additionalProperties: false`,
 * every property in `required`, optional properties wrapped as nullable `anyOf`).
 */
export function enforceStrictSchema(
	schema: Record<string, unknown>,
	cache: WeakMap<Record<string, unknown>, Record<string, unknown>> = new WeakMap(),
): Record<string, unknown> {
	if (!enter(schema)) {
		throw new AIError.ValidationError("Schema contains a circular object graph — cannot enforce strict mode");
	}
	try {
		const cached = cache.get(schema);
		if (cached) return cached;
		const result: Record<string, unknown> = { ...schema };
		cache.set(schema, result);
		const recurse = (entry: unknown): unknown => (isJsonObject(entry) ? enforceStrictSchema(entry, cache) : entry);

		if (result.type === "object") {
			result.additionalProperties = false;
			const props = isJsonObject(result.properties) ? result.properties : {};
			const originalRequired = new Set<string>(
				Array.isArray(result.required) ? result.required.filter((v): v is string => typeof v === "string") : [],
			);
			const strictProps: Record<string, unknown> = {};
			for (const key in props) {
				const processed = recurse(props[key]);
				if (originalRequired.has(key)) {
					strictProps[key] = processed;
				} else if (
					isJsonObject(processed) &&
					Array.isArray(processed.anyOf) &&
					processed.anyOf.some(v => isJsonObject(v) && v.type === "null")
				) {
					strictProps[key] = processed;
				} else if (isPureAnyOfNode(processed)) {
					strictProps[key] = { ...processed, anyOf: [...processed.anyOf, { type: "null" }] };
				} else if (isJsonObject(processed) && typeof processed.description === "string") {
					const { description, ...rest } = processed;
					strictProps[key] = { anyOf: [rest, { type: "null" }], description };
				} else {
					strictProps[key] = { anyOf: [processed, { type: "null" }] };
				}
			}
			result.properties = strictProps;
			result.required = Object.keys(strictProps);
		}
		if (result.items != null && typeof result.items === "object") {
			result.items = Array.isArray(result.items) ? result.items.map(recurse) : recurse(result.items);
		}
		if (Array.isArray(result.prefixItems)) result.prefixItems = result.prefixItems.map(recurse);
		for (const key of COMBINATOR_KEYS) {
			if (Array.isArray(result[key])) result[key] = (result[key] as unknown[]).map(recurse);
		}
		if (Array.isArray(result.anyOf) && result.anyOf.some(isPureAnyOfNode)) {
			const flattened: unknown[] = [];
			for (const branch of result.anyOf) {
				if (!isPureAnyOfNode(branch)) flattened.push(branch);
				else {
					flattened.push(...branch.anyOf);
					if (typeof branch.description === "string" && result.description === undefined) {
						result.description = branch.description;
					}
				}
			}
			result.anyOf = flattened;
		}
		for (const defsKey of ["$defs", "definitions"] as const) {
			const defs = result[defsKey];
			if (!isJsonObject(defs)) continue;
			const nextDefs: Record<string, unknown> = {};
			for (const name in defs) nextDefs[name] = recurse(defs[name]);
			result[defsKey] = nextDefs;
		}
		if (result.type === undefined) {
			const inferred = inferStrictPrimitiveType(result);
			if (inferred !== undefined) result.type = inferred;
		}
		if (
			result.type === undefined &&
			result.$ref === undefined &&
			!COMBINATOR_KEYS.some(key => Array.isArray(result[key])) &&
			!isJsonObject(result.not)
		) {
			throw new AIError.ValidationError("Schema node has no type, combinator, or $ref — cannot enforce strict mode");
		}
		return result;
	} finally {
		exit(schema);
	}
}

export function tryEnforceStrictSchema(schema: Record<string, unknown>): {
	schema: Record<string, unknown>;
	strict: boolean;
} {
	return stamp(schema, kStrictSchema, s => {
		const upgraded = upgradeJsonSchemaTo202012(s) as Record<string, unknown>;
		if (hasUnrepresentableStrictObjectMap(upgraded)) return { schema: upgraded, strict: false };
		try {
			return {
				schema: enforceStrictSchema(sanitizeSchemaForStrictMode(upgraded)),
				strict: true,
			};
		} catch {
			return { schema: upgraded, strict: false };
		}
	});
}

function resolveStrictRef(root: Record<string, unknown>, ref: string): Record<string, unknown> | undefined {
	const pointer = parseLocalRefPointer(ref);
	if (pointer === undefined || pointer.length === 0) return undefined;
	let cursor: unknown = root;
	for (const segment of pointer) {
		if (!isJsonObject(cursor)) return undefined;
		cursor = cursor[segment];
	}
	return isJsonObject(cursor) ? cursor : undefined;
}
