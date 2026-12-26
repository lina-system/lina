/**
 * Compute the draft 2020-12 wire (JSON Schema) representation of tool parameters.
 * Tools may supply ArkType schemas, ArkType JSON ASTs, or plain JSON Schema.
 */
import type { Type } from "@lina-agent-runtime/schema";
import { isRecord, structuredCloneJSON } from "@lina-agent-runtime/utils";
import type { Tool, TSchema } from "../../types";
import { upgradeJsonSchemaTo202012 } from "./draft";
import {
	ALL_SCHEMA_ARRAY_KEYS,
	ALL_SCHEMA_MAP_KEYS,
	ALL_SCHEMA_VALUE_KEYS,
	forEachSchemaChild,
	inferScalarEnumType,
} from "./shared";
import { stamp } from "./stamps";
import { isJsonObject, isJsonObjectEmpty, type JsonObject } from "./types";

const kJsonWireSchema = Symbol("omp.schema.json.wire");
const kArkWireSchema = Symbol("omp.schema.ark.wire");
const kStrippedSchema = Symbol("omp.schema.descriptions.stripped");

const NULLABLE_SCALAR_TYPES = new Set(["string", "number", "integer", "boolean"]);
const SCHEMA_DEFINING_SIBLING_KEYS = new Set([
	"$ref",
	"additionalProperties",
	"allOf",
	"anyOf",
	"const",
	"contains",
	"enum",
	"if",
	"items",
	"not",
	"oneOf",
	"patternProperties",
	"prefixItems",
	"properties",
	"propertyNames",
	"then",
	"else",
	"unevaluatedItems",
	"unevaluatedProperties",
]);

/** True when `value` is a live ArkType schema instance. */
export function isArkSchema(value: unknown): value is Type {
	return (
		typeof value === "function" &&
		typeof (value as { toJsonSchema?: unknown }).toJsonSchema === "function" &&
		typeof (value as { assert?: unknown }).assert === "function"
	);
}

function isArkJsonAst(value: unknown): boolean {
	if (Array.isArray(value)) return value.some(isArkJsonAst);
	if (!isRecord(value)) return false;
	if (typeof value.domain === "string" || Object.hasOwn(value, "unit")) return true;
	if (value.proto === "Array" && Object.hasOwn(value, "sequence")) return true;
	return (
		Array.isArray(value.required) &&
		value.required.some(entry => isRecord(entry) && typeof entry.key === "string" && "value" in entry)
	);
}

function parseArkObjectKey(key: string): { name: string; description?: string } {
	const match = /^(.*?)\s*\/\*\*\s*([\s\S]*?)\s*\*\/\s*$/.exec(key);
	return match ? { name: match[1].trim(), description: match[2].trim() } : { name: key };
}

function withArkKeyDescription(schema: unknown, description: string | undefined): unknown {
	if (!description) return schema;
	if (isRecord(schema)) {
		if (typeof schema.description !== "string") schema.description = description;
		return schema;
	}
	return { anyOf: [schema], description };
}

function arkJsonAstToWire(value: unknown): unknown {
	if (typeof value === "string") {
		switch (value) {
			case "string":
			case "number":
			case "integer":
			case "boolean":
			case "object":
				return { type: value };
			default:
				return {};
		}
	}
	if (Array.isArray(value)) {
		if (value.every(item => isRecord(item) && Object.hasOwn(item, "unit"))) {
			return { enum: value.map(item => (item as { unit: unknown }).unit) };
		}
		return { anyOf: value.map(arkJsonAstToWire) };
	}
	if (!isRecord(value)) return {};
	if (Object.hasOwn(value, "unit")) return { const: value.unit };
	if (value.proto === "Array" && Object.hasOwn(value, "sequence")) {
		return { type: "array", items: arkJsonAstToWire(value.sequence) };
	}
	if (value.domain === "object") {
		const properties: Record<string, unknown> = {};
		const required: string[] = [];
		const addEntry = (entry: unknown, isRequired: boolean): void => {
			if (!isRecord(entry) || typeof entry.key !== "string" || !("value" in entry)) return;
			const key = parseArkObjectKey(entry.key);
			properties[key.name] = withArkKeyDescription(arkJsonAstToWire(entry.value), key.description);
			if (isRequired) required.push(key.name);
		};
		if (Array.isArray(value.required)) for (const entry of value.required) addEntry(entry, true);
		if (Array.isArray(value.optional)) for (const entry of value.optional) addEntry(entry, false);
		return required.length > 0 ? { type: "object", properties, required } : { type: "object", properties };
	}
	return typeof value.domain === "string" ? { type: value.domain } : {};
}

function hasSchemaDefiningSibling(schema: JsonObject): boolean {
	for (const key in schema) {
		if (key !== "anyOf" && SCHEMA_DEFINING_SIBLING_KEYS.has(key)) return true;
	}
	return false;
}

function rewriteNullableScalarAnyOf(schema: JsonObject): void {
	if (hasSchemaDefiningSibling(schema)) return;
	const variants = schema.anyOf;
	if (!Array.isArray(variants) || variants.length !== 2) return;

	let scalarVariant: JsonObject | undefined;
	let scalarType: string | undefined;
	let sawNull = false;
	for (const variant of variants) {
		if (!isJsonObject(variant)) return;
		if (variant.type === "null" && Object.keys(variant).length === 1) {
			if (sawNull) return;
			sawNull = true;
			continue;
		}
		if (typeof variant.type !== "string" || !NULLABLE_SCALAR_TYPES.has(variant.type) || scalarVariant) return;
		scalarVariant = variant;
		scalarType = variant.type;
	}
	if (!sawNull || !scalarVariant || !scalarType) return;

	delete schema.anyOf;
	for (const key in scalarVariant) {
		if (key === "type" || key === "enum" || key === "const" || Object.hasOwn(schema, key)) continue;
		schema[key] = scalarVariant[key];
	}
	if (Object.hasOwn(scalarVariant, "const")) {
		schema.enum = [scalarVariant.const, null];
	} else if (Array.isArray(scalarVariant.enum)) {
		schema.enum = scalarVariant.enum.includes(null) ? scalarVariant.enum : [...scalarVariant.enum, null];
	}
	schema.type = [scalarType, "null"];
}

/**
 * Collapse a homogeneous bare `{ const, description? }` `anyOf` (ArkType's
 * encoding for described literal unions) into `{ type, enum, description }`.
 */
function collapseConstUnionAnyOf(obj: JsonObject): void {
	if (hasSchemaDefiningSibling(obj) || "type" in obj) return;
	const variants = obj.anyOf;
	if (!Array.isArray(variants) || variants.length < 2) return;

	const values: unknown[] = [];
	let branchDescription: string | undefined;
	let describedCount = 0;
	for (const variant of variants) {
		if (!isJsonObject(variant) || !Object.hasOwn(variant, "const")) return;
		for (const key in variant) if (key !== "const" && key !== "description") return;
		if (typeof variant.description === "string") {
			if (describedCount === 0) branchDescription = variant.description;
			else if (variant.description !== branchDescription) return;
			describedCount++;
		}
		values.push(variant.const);
	}
	if (describedCount !== 0 && describedCount !== variants.length) return;
	if (
		describedCount === variants.length &&
		typeof obj.description === "string" &&
		obj.description !== branchDescription
	) {
		return;
	}
	const scalarType = inferScalarEnumType(values);
	if (scalarType === undefined) return;

	delete obj.anyOf;
	obj.type = scalarType;
	obj.enum = values;
	if (typeof obj.description !== "string" && branchDescription !== undefined) obj.description = branchDescription;
}

function isExclusiveRequiredBranch(branch: unknown): boolean {
	if (!isJsonObject(branch) || Object.hasOwn(branch, "type")) return false;
	if (!Array.isArray(branch.required) || branch.required.length === 0) return false;
	if (!branch.required.every(name => typeof name === "string" && name.length > 0)) return false;
	for (const key in branch) {
		if (Object.hasOwn(branch, key) && key !== "required" && key !== "description" && key !== "title") return false;
	}
	return true;
}

/**
 * Return an xAI-compatible copy of an object-root schema whose union consists
 * only of typeless required-key fragments. Other providers retain the union.
 */
export function flattenExclusiveRequiredRootUnion(schema: Record<string, unknown>): Record<string, unknown> {
	const unionKey = Array.isArray(schema.anyOf) ? "anyOf" : Array.isArray(schema.oneOf) ? "oneOf" : undefined;
	if (!unionKey) return schema;
	const union = schema[unionKey];
	if (!Array.isArray(union) || union.length === 0) return schema;
	const typedObject = schema.type === "object" || (Array.isArray(schema.type) && schema.type.includes("object"));
	if (!typedObject && !isJsonObject(schema.properties)) return schema;
	if (!union.every(isExclusiveRequiredBranch)) return schema;
	const flattened = { ...schema };
	delete flattened[unionKey];
	return flattened;
}

function isEmptyObject(val: unknown): val is Record<string, never> {
	return isJsonObject(val) && isJsonObjectEmpty(val);
}

/**
 * Rewrite `{}` (empty schema) to `true` in every schema-valued slot (draft
 * 2020-12 §4.3.1). Grammar-constrained samplers often treat `{}` as "empty
 * object" rather than "any JSON value".
 */
export function normalizeEmptySchemas(node: unknown): void {
	if (Array.isArray(node)) {
		for (const child of node) normalizeEmptySchemas(child);
		return;
	}
	if (!isJsonObject(node)) return;

	for (const key of ALL_SCHEMA_VALUE_KEYS) {
		if (!Object.hasOwn(node, key)) continue;
		if (isEmptyObject(node[key])) node[key] = true;
		else normalizeEmptySchemas(node[key]);
	}
	for (const mapKey of ALL_SCHEMA_MAP_KEYS) {
		const map = node[mapKey];
		if (!isJsonObject(map)) continue;
		for (const k in map) {
			if (isEmptyObject(map[k])) map[k] = true;
			else normalizeEmptySchemas(map[k]);
		}
	}
	for (const arrKey of ALL_SCHEMA_ARRAY_KEYS) {
		const arr = node[arrKey];
		if (!Array.isArray(arr)) continue;
		for (let i = 0; i < arr.length; i++) {
			if (isEmptyObject(arr[i])) arr[i] = true;
			else normalizeEmptySchemas(arr[i]);
		}
	}
}

function walkUnionsAndBareEnums(node: unknown): void {
	if (Array.isArray(node)) {
		for (const child of node) walkUnionsAndBareEnums(child);
		return;
	}
	if (!isJsonObject(node)) return;
	rewriteNullableScalarAnyOf(node);
	if (!("type" in node) && Array.isArray(node.enum)) {
		const inferred = inferScalarEnumType(node.enum);
		if (inferred !== undefined) node.type = inferred;
	}
	collapseConstUnionAnyOf(node);
	for (const k in node) walkUnionsAndBareEnums(node[k]);
}

function normalizeArkPropertyComments(node: unknown): void {
	if (Array.isArray(node)) {
		for (const child of node) normalizeArkPropertyComments(child);
		return;
	}
	if (!isJsonObject(node)) return;

	const properties = node.properties;
	if (isJsonObject(properties)) {
		if (Array.isArray(node.required)) {
			node.required = node.required.map(key => (typeof key === "string" ? parseArkObjectKey(key).name : key));
		}
		for (const key of Object.keys(properties)) {
			const parsed = parseArkObjectKey(key);
			let propertySchema = properties[key];
			if (parsed.description) {
				propertySchema = withArkKeyDescription(propertySchema, parsed.description);
				delete properties[key];
				properties[parsed.name] = propertySchema;
			}
			normalizeArkPropertyComments(propertySchema);
		}
	}
	for (const key of ALL_SCHEMA_VALUE_KEYS) {
		if (Object.hasOwn(node, key)) normalizeArkPropertyComments(node[key]);
	}
	// `properties` entries were already visited above; skip the map key itself so a
	// property literally named `properties` is not descended into as a keyword map.
	for (const mapKey of ALL_SCHEMA_MAP_KEYS) {
		if (mapKey === "properties") continue;
		const map = node[mapKey];
		if (isJsonObject(map)) for (const key in map) normalizeArkPropertyComments(map[key]);
	}
	for (const arrKey of ALL_SCHEMA_ARRAY_KEYS) {
		const arr = node[arrKey];
		if (Array.isArray(arr)) for (const child of arr) normalizeArkPropertyComments(child);
	}
}

function closeDeclaredObjects(node: unknown): void {
	if (Array.isArray(node)) {
		for (const child of node) closeDeclaredObjects(child);
		return;
	}
	if (!isJsonObject(node)) return;
	const isObjectType = node.type === "object" || (Array.isArray(node.type) && node.type.includes("object"));
	if (
		isObjectType &&
		node.properties !== undefined &&
		!("additionalProperties" in node) &&
		!("patternProperties" in node)
	) {
		node.additionalProperties = false;
	}
	forEachSchemaChild(node, closeDeclaredObjects);
}

/**
 * ArkType-only: drop unconstrained `{}`/`true` branches emitted for `T | undefined`
 * so strict providers do not reject the union, while keeping `required` intact so
 * wire matches ArkType runtime validation (which still requires key presence).
 */
function pruneArkUndefinedUnionBranches(node: unknown): void {
	if (Array.isArray(node)) {
		for (const child of node) pruneArkUndefinedUnionBranches(child);
		return;
	}
	if (!isJsonObject(node)) return;

	const obj: JsonObject = node;
	for (const unionKey of ["anyOf", "oneOf"] as const) {
		const branches: unknown = obj[unionKey];
		if (!Array.isArray(branches)) continue;
		const concrete: unknown[] = branches.filter(branch => branch !== true && !isEmptyObject(branch));
		if (concrete.length === branches.length || concrete.length === 0) continue;
		const only: unknown = concrete[0];
		if (concrete.length === 1 && isJsonObject(only)) {
			delete obj[unionKey];
			for (const key in only) if (!(key in obj)) obj[key] = only[key];
		} else {
			obj[unionKey] = concrete;
		}
	}
	forEachSchemaChild(obj, pruneArkUndefinedUnionBranches);
}

function postProcessJsonSchema(schema: Record<string, unknown>): Record<string, unknown> {
	walkUnionsAndBareEnums(schema);
	normalizeArkPropertyComments(schema);
	normalizeEmptySchemas(schema);
	return schema;
}

/** Convert an ArkType schema into the JSON Schema shape providers consume. */
export function arkToWireSchema(schema: Type): Record<string, unknown> {
	return stamp(schema, kArkWireSchema, s => {
		const raw = s.toJsonSchema({ target: "draft-2020-12", fallback: ctx => ctx.base }) as Record<string, unknown>;
		delete raw.$schema;
		pruneArkUndefinedUnionBranches(raw);
		const upgraded = postProcessJsonSchema(upgradeJsonSchemaTo202012(raw) as Record<string, unknown>);
		closeDeclaredObjects(upgraded);
		return upgraded;
	});
}

/** Resolve a tool's parameters to a memoized draft 2020-12 wire JSON Schema. */
export function toolWireSchema(tool: Tool): Record<string, unknown> {
	const params: TSchema = tool.parameters;
	if (isArkSchema(params)) return arkToWireSchema(params);
	return stamp(params as Record<string, unknown>, kJsonWireSchema, p => {
		// Non-cloneable metadata (helper functions) is dropped just like wire JSON serialization.
		const raw = isArkJsonAst(p) ? arkJsonAstToWire(p) : structuredCloneJSON(p);
		return postProcessJsonSchema(upgradeJsonSchemaTo202012(raw) as Record<string, unknown>);
	});
}

const STRIP_SCHEMA_VALUE_KEYS = [
	...ALL_SCHEMA_VALUE_KEYS,
	"additionalItems",
	"contentSchema",
	...ALL_SCHEMA_ARRAY_KEYS,
] as const;
const STRIP_SCHEMA_MAP_KEYS = [...ALL_SCHEMA_MAP_KEYS, "dependentSchemas"] as const;

function stripSchemaDescriptionsInPlace(node: unknown): void {
	if (Array.isArray(node)) {
		for (const child of node) stripSchemaDescriptionsInPlace(child);
		return;
	}
	if (!isJsonObject(node)) return;
	delete node.description;
	for (const key of STRIP_SCHEMA_VALUE_KEYS) {
		if (Object.hasOwn(node, key)) stripSchemaDescriptionsInPlace(node[key]);
	}
	for (const mapKey of STRIP_SCHEMA_MAP_KEYS) {
		const map = node[mapKey];
		if (isJsonObject(map)) for (const key in map) stripSchemaDescriptionsInPlace(map[key]);
	}
}

/** Return a memoized deep clone of `schema` with every `description` removed. */
export function stripSchemaDescriptions(schema: Record<string, unknown>): Record<string, unknown> {
	return stamp(schema, kStrippedSchema, source => {
		const clone = structuredClone(source);
		stripSchemaDescriptionsInPlace(clone);
		return clone;
	});
}
