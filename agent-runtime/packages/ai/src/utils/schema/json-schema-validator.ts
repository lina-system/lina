/**
 * Single-pass, synchronous in-tree JSON Schema validator (replaces AJV).
 * Treats `unevaluatedProperties` / `unevaluatedItems` as permissive with a one-shot warning.
 */
import { isRecord, logger } from "@lina-agent-runtime/utils";
import { areJsonValuesEqual } from "./equality";
import { jsonValueMatchesType, resolveLocalSchemaRef } from "./shared";
import { stamp } from "./stamps";

export interface JsonSchemaValidationIssue {
	path: PropertyKey[];
	message: string;
	expectedTypes?: string[];
	keyword?: string;
	/** Marks issues guessed from a failed non-discriminated `anyOf`/`oneOf` branch. */
	fromUnionBranch?: boolean;
}

export interface JsonSchemaValidationResult {
	success: boolean;
	issues: JsonSchemaValidationIssue[];
}

interface ValidationContext {
	root: unknown;
	seenPairs: Set<string>;
	objectIds: WeakMap<object, number>;
	nextObjectId: number;
	refDepth: number;
}

const MAX_REF_DEPTH = 64;
const kDefinesPropertyCache = Symbol("ai.schemaDefinesPropertyCache");
let seenUnevaluatedWarning = false;

function getValueIdentity(ctx: ValidationContext, value: object): number {
	let id = ctx.objectIds.get(value);
	if (id === undefined) {
		id = ctx.nextObjectId++;
		ctx.objectIds.set(value, id);
	}
	return id;
}

function isTagSelectedBranch(branch: unknown, value: unknown): boolean {
	if (!isRecord(branch) || !isRecord(value) || !isRecord(branch.properties)) return false;
	let matched = false;
	for (const key in branch.properties) {
		const prop = branch.properties[key];
		if (!isRecord(prop)) continue;
		const hasConst = Object.hasOwn(prop, "const");
		const enumValues = Array.isArray(prop.enum) ? prop.enum : undefined;
		if (!hasConst && !enumValues) continue;
		if (!Object.hasOwn(value, key)) return false;
		const candidate = value[key];
		if (hasConst) {
			if (!areJsonValuesEqual(candidate, prop.const)) return false;
		} else if (!enumValues!.some(entry => areJsonValuesEqual(entry, candidate))) {
			return false;
		}
		matched = true;
	}
	return matched;
}

/** Unique discriminator-selected branch, or undefined when ambiguous/absent. */
export function getTagSelectedUnionBranch(branches: readonly unknown[], value: unknown): unknown {
	let selected: unknown;
	for (const branch of branches) {
		if (!isTagSelectedBranch(branch, value)) continue;
		if (selected !== undefined) return undefined;
		selected = branch;
	}
	return selected;
}

function pushIssue(
	issues: JsonSchemaValidationIssue[],
	path: readonly PropertyKey[],
	message: string,
	options: { expectedTypes?: string[]; keyword?: string } = {},
): void {
	issues.push({ path: [...path], message, ...options });
}

function typeOfJsonValue(value: unknown): string {
	if (value === null) return "null";
	if (Array.isArray(value)) return "array";
	return typeof value === "number" && Number.isInteger(value) ? "integer" : typeof value;
}

/** Whether `value` satisfies any JSON-Schema `type` entry (`integer` refines `number`). */
export function matchesJsonSchemaTypes(value: unknown, types: readonly string[]): boolean {
	return types.some(type => jsonValueMatchesType(value, type, true));
}

function schemaTypes(schema: Record<string, unknown>): string[] {
	const raw = schema.type;
	const types =
		typeof raw === "string"
			? [raw]
			: Array.isArray(raw)
				? raw.filter((entry): entry is string => typeof entry === "string")
				: [];
	return schema.nullable === true && !types.includes("null") ? [...types, "null"] : types;
}

function requiresOnlyPropertyPresence(schema: unknown, key: string, root: unknown, depth = 0): boolean {
	if (!isRecord(schema) || depth >= MAX_REF_DEPTH) return false;
	for (const kw of Object.keys(schema)) {
		if (
			kw !== "required" &&
			kw !== "type" &&
			kw !== "$ref" &&
			kw !== "description" &&
			kw !== "title" &&
			kw !== "$comment"
		) {
			return false;
		}
	}
	if ("$ref" in schema) {
		if (typeof schema.$ref !== "string" || schema.required !== undefined || schema.type !== undefined) return false;
		return requiresOnlyPropertyPresence(resolveLocalSchemaRef(root, schema.$ref), key, root, depth + 1);
	}
	return (
		(schema.type === undefined || schema.type === "object") &&
		Array.isArray(schema.required) &&
		schema.required.includes(key) &&
		schema.required.every(entry => typeof entry === "string")
	);
}

/** Whether any same-instance schema declaration or constraint owns `key` (memoized per root identity). */
export function schemaDefinesProperty(schema: unknown, key: string): boolean {
	if (!isRecord(schema)) return false;
	const cache = stamp(schema, kDefinesPropertyCache, () => new Map<string, boolean>());
	const cached = cache.get(key);
	if (cached !== undefined) return cached;
	const result = computeSchemaDefinesProperty(schema, key);
	cache.set(key, result);
	return result;
}

function computeSchemaDefinesProperty(schema: unknown, key: string): boolean {
	const visited = new WeakMap<object, number>();
	const visit = (node: unknown, ctx: "positive" | "negative" | "predicate" = "positive"): boolean => {
		if (!isRecord(node)) return false;
		const bit = ctx === "positive" ? 1 : ctx === "negative" ? 2 : 4;
		const prev = visited.get(node) ?? 0;
		if (prev & bit) return false;
		visited.set(node, prev | bit);
		if (isRecord(node.const) && Object.hasOwn(node.const, key)) return true;
		if (Array.isArray(node.enum) && node.enum.some(v => isRecord(v) && Object.hasOwn(v, key))) return true;
		if (isRecord(node.properties) && Object.hasOwn(node.properties, key)) {
			return node.properties[key] !== false || ctx !== "positive";
		}
		if (Array.isArray(node.required) && node.required.includes(key)) return true;
		if (
			node.propertyNames !== undefined &&
			node.additionalProperties !== false &&
			validateSchemaValueInRoot(node.propertyNames, key, schema).success
		) {
			return true;
		}
		if (isRecord(node.patternProperties)) {
			for (const [pattern, patSchema] of Object.entries(node.patternProperties)) {
				try {
					if (new RegExp(pattern).test(key) && patSchema !== false) return true;
				} catch {
					// Invalid patterns cannot declare ownership.
				}
			}
		}
		if (isRecord(node.unevaluatedProperties) || isRecord(node.additionalProperties)) return true;
		for (const kw of ["anyOf", "oneOf", "allOf"] as const) {
			if (Array.isArray(node[kw]) && node[kw].some(b => visit(b, ctx))) return true;
		}
		if (visit(node.if, "predicate") || visit(node.then, ctx) || visit(node.else, ctx)) return true;
		// `not: { required: [key] }` forbids the name rather than declaring it.
		if (
			(ctx !== "positive" || !requiresOnlyPropertyPresence(node.not, key, schema)) &&
			visit(node.not, ctx === "predicate" ? "predicate" : ctx === "positive" ? "negative" : "positive")
		) {
			return true;
		}
		if (isRecord(node.dependentSchemas)) {
			if (Object.hasOwn(node.dependentSchemas, key) || Object.values(node.dependentSchemas).some(d => visit(d, ctx)))
				return true;
		}
		for (const mapKey of ["dependentRequired", "dependencies"] as const) {
			const map = node[mapKey];
			if (!isRecord(map)) continue;
			if (Object.hasOwn(map, key)) return true;
			for (const dep of Object.values(map)) {
				if (Array.isArray(dep) && dep.includes(key)) return true;
				if (mapKey === "dependencies" && visit(dep, ctx)) return true;
			}
		}
		if (typeof node.$ref === "string") {
			const resolved = resolveLocalSchemaRef(schema, node.$ref);
			if (resolved !== undefined && visit(resolved, ctx)) return true;
		}
		return false;
	};
	return visit(schema);
}

function validateSchemaNode(
	schema: unknown,
	value: unknown,
	path: readonly PropertyKey[],
	ctx: ValidationContext,
	issues: JsonSchemaValidationIssue[],
): boolean {
	if (schema === true) return true;
	if (schema === false) {
		pushIssue(issues, path, "must not match false schema", { keyword: "false" });
		return false;
	}
	if (!isRecord(schema)) {
		pushIssue(issues, path, "schema must be an object or boolean", { keyword: "schema" });
		return false;
	}

	if (typeof schema.$ref === "string") {
		const resolved = resolveLocalSchemaRef(ctx.root, schema.$ref);
		if (resolved === undefined) {
			pushIssue(issues, path, `unresolved reference ${schema.$ref}`, { keyword: "$ref" });
			return false;
		}
		// Track (ref, value identity) for objects so recursive schemas still validate distinct children.
		let pairKey: string | undefined;
		if (value !== null && typeof value === "object") {
			pairKey = `${schema.$ref}:${getValueIdentity(ctx, value)}`;
			if (ctx.seenPairs.has(pairKey)) return true;
			ctx.seenPairs.add(pairKey);
		} else {
			if (ctx.refDepth >= MAX_REF_DEPTH) {
				pushIssue(issues, path, "reference depth exceeded", { keyword: "$ref" });
				return false;
			}
			ctx.refDepth += 1;
		}
		const ok = validateSchemaNode(resolved, value, path, ctx, issues);
		if (pairKey !== undefined) ctx.seenPairs.delete(pairKey);
		else ctx.refDepth -= 1;
		return ok;
	}

	if (value === null && schema.nullable === true) return true;

	let valid = true;
	const types = schemaTypes(schema);
	if (types.length > 0 && !matchesJsonSchemaTypes(value, types)) {
		pushIssue(issues, path, `expected ${types.join(" or ")}, received ${typeOfJsonValue(value)}`, {
			keyword: "type",
			expectedTypes: types,
		});
		return false;
	}
	if ("const" in schema && !areJsonValuesEqual(value, schema.const)) {
		pushIssue(issues, path, "must equal const value", { keyword: "const" });
		valid = false;
	}
	if (Array.isArray(schema.enum) && !schema.enum.some(entry => areJsonValuesEqual(entry, value))) {
		pushIssue(issues, path, "must be one of the allowed enum values", { keyword: "enum" });
		valid = false;
	}

	for (const kw of ["anyOf", "oneOf", "allOf"] as const) {
		const branches = schema[kw];
		if (!Array.isArray(branches)) continue;
		if (kw === "allOf") {
			for (const branch of branches) valid = validateSchemaNode(branch, value, path, ctx, issues) && valid;
			continue;
		}
		let matches = 0;
		let firstIssues: JsonSchemaValidationIssue[] | undefined;
		let selectedIssues: JsonSchemaValidationIssue[] | undefined;
		const selected = getTagSelectedUnionBranch(branches, value);
		for (const branch of branches) {
			const branchIssues: JsonSchemaValidationIssue[] = [];
			if (validateSchemaNode(branch, value, path, ctx, branchIssues)) matches += 1;
			else {
				firstIssues ??= branchIssues;
				if (branch === selected) selectedIssues = branchIssues;
			}
		}
		if (kw === "anyOf" ? matches > 0 : matches === 1) continue;
		if (matches === 0 && selectedIssues?.length) {
			issues.push(...selectedIssues);
		} else if (matches === 0 && firstIssues?.length) {
			for (const bi of firstIssues) issues.push(bi.fromUnionBranch ? bi : { ...bi, fromUnionBranch: true });
		} else {
			pushIssue(issues, path, kw === "anyOf" ? "must match at least one schema" : "must match exactly one schema", {
				keyword: kw,
			});
		}
		valid = false;
	}

	if ("not" in schema && validateSchemaNode(schema.not, value, path, ctx, [])) {
		pushIssue(issues, path, "must not match excluded schema", { keyword: "not" });
		valid = false;
	}
	if ("if" in schema) {
		const branch = validateSchemaNode(schema.if, value, path, ctx, []) ? schema.then : schema.else;
		if (branch !== undefined) valid = validateSchemaNode(branch, value, path, ctx, issues) && valid;
	}
	if (("unevaluatedProperties" in schema || "unevaluatedItems" in schema) && !seenUnevaluatedWarning) {
		seenUnevaluatedWarning = true;
		logger.warn(
			"JSON Schema unevaluatedProperties/unevaluatedItems are not enforced by the in-tree validator; treating as permissive",
		);
	}
	if (isRecord(value)) valid = validateObjectKeywords(schema, value, path, ctx, issues) && valid;
	if (Array.isArray(value)) valid = validateArrayKeywords(schema, value, path, ctx, issues) && valid;
	if (typeof value === "string") valid = validateStringKeywords(schema, value, path, issues) && valid;
	if (typeof value === "number" && Number.isFinite(value))
		valid = validateNumberKeywords(schema, value, path, issues) && valid;
	return valid;
}

function validateObjectKeywords(
	schema: Record<string, unknown>,
	value: Record<string, unknown>,
	path: readonly PropertyKey[],
	ctx: ValidationContext,
	issues: JsonSchemaValidationIssue[],
): boolean {
	let valid = true;
	const properties = isRecord(schema.properties) ? schema.properties : {};
	if (Array.isArray(schema.required) && schema.required.every(entry => typeof entry === "string")) {
		for (const key of schema.required) {
			if (!(key in value)) {
				pushIssue(issues, [...path, key], "is required", { keyword: "required" });
				valid = false;
			}
		}
	}
	for (const key in properties) {
		if (key in value) valid = validateSchemaNode(properties[key], value[key], [...path, key], ctx, issues) && valid;
	}
	if (schema.propertyNames !== undefined) {
		for (const key of Object.keys(value)) {
			valid = validateSchemaNode(schema.propertyNames, key, [...path, key], ctx, issues) && valid;
		}
	}
	const known = new Set(Object.keys(properties));
	if (isRecord(schema.patternProperties)) {
		for (const pattern in schema.patternProperties) {
			let re: RegExp;
			try {
				re = new RegExp(pattern);
			} catch {
				pushIssue(issues, path, `invalid patternProperties regex ${pattern}`, { keyword: "patternProperties" });
				valid = false;
				continue;
			}
			for (const key in value) {
				if (!re.test(key)) continue;
				known.add(key);
				valid =
					validateSchemaNode(schema.patternProperties[pattern], value[key], [...path, key], ctx, issues) && valid;
			}
		}
	}
	if (isRecord(schema.dependentRequired)) {
		for (const key in schema.dependentRequired) {
			const deps = schema.dependentRequired[key];
			if (!(key in value) || !Array.isArray(deps)) continue;
			for (const dep of deps) {
				if (typeof dep === "string" && !(dep in value)) {
					pushIssue(issues, [...path, dep], `is required when "${key}" is present`, {
						keyword: "dependentRequired",
					});
					valid = false;
				}
			}
		}
	}
	if (isRecord(schema.dependentSchemas)) {
		for (const key in schema.dependentSchemas) {
			if (key in value) valid = validateSchemaNode(schema.dependentSchemas[key], value, path, ctx, issues) && valid;
		}
	}
	const additional = schema.additionalProperties;
	if (additional === false) {
		for (const key of Object.keys(value)) {
			if (known.has(key)) continue;
			pushIssue(issues, [...path, key], "must not be present", { keyword: "additionalProperties" });
			valid = false;
		}
	} else if (additional !== undefined && additional !== true) {
		for (const key of Object.keys(value)) {
			if (known.has(key)) continue;
			valid = validateSchemaNode(additional, value[key], [...path, key], ctx, issues) && valid;
		}
	}
	const keyCount = Object.keys(value).length;
	if (typeof schema.minProperties === "number" && keyCount < schema.minProperties) {
		pushIssue(issues, path, `must have at least ${schema.minProperties} properties`, { keyword: "minProperties" });
		valid = false;
	}
	if (typeof schema.maxProperties === "number" && keyCount > schema.maxProperties) {
		pushIssue(issues, path, `must have at most ${schema.maxProperties} properties`, { keyword: "maxProperties" });
		valid = false;
	}
	return valid;
}

function validateArrayKeywords(
	schema: Record<string, unknown>,
	value: unknown[],
	path: readonly PropertyKey[],
	ctx: ValidationContext,
	issues: JsonSchemaValidationIssue[],
): boolean {
	let valid = true;
	if (typeof schema.minItems === "number" && value.length < schema.minItems) {
		pushIssue(issues, path, `must have at least ${schema.minItems} items`, { keyword: "minItems" });
		valid = false;
	}
	if (typeof schema.maxItems === "number" && value.length > schema.maxItems) {
		pushIssue(issues, path, `must have at most ${schema.maxItems} items`, { keyword: "maxItems" });
		valid = false;
	}
	if (schema.uniqueItems === true) {
		for (let i = 0; i < value.length; i++) {
			for (let j = i + 1; j < value.length; j++) {
				if (areJsonValuesEqual(value[i], value[j])) {
					pushIssue(issues, [...path, j], "must be unique", { keyword: "uniqueItems" });
					valid = false;
				}
			}
		}
	}
	const prefixItems = Array.isArray(schema.prefixItems) ? schema.prefixItems : undefined;
	const items = schema.items;
	if (Array.isArray(items)) {
		pushIssue(issues, path, "array-valued items is not valid in JSON Schema 2020-12; use prefixItems", {
			keyword: "items",
		});
		valid = false;
	} else if (prefixItems) {
		const limit = Math.min(prefixItems.length, value.length);
		for (let i = 0; i < limit; i++)
			valid = validateSchemaNode(prefixItems[i], value[i], [...path, i], ctx, issues) && valid;
		if (items !== undefined) {
			for (let i = prefixItems.length; i < value.length; i++)
				valid = validateSchemaNode(items, value[i], [...path, i], ctx, issues) && valid;
		}
	} else if (items !== undefined) {
		for (let i = 0; i < value.length; i++)
			valid = validateSchemaNode(items, value[i], [...path, i], ctx, issues) && valid;
	}
	if (schema.contains !== undefined) {
		const minC = typeof schema.minContains === "number" ? schema.minContains : 1;
		const maxC = typeof schema.maxContains === "number" ? schema.maxContains : Infinity;
		let count = 0;
		for (let i = 0; i < value.length; i++) {
			if (validateSchemaNode(schema.contains, value[i], [...path, i], ctx, [])) count += 1;
		}
		if (count < minC) {
			pushIssue(issues, path, `must contain at least ${minC} matching item(s)`, { keyword: "contains" });
			valid = false;
		}
		if (count > maxC) {
			pushIssue(issues, path, `must contain at most ${maxC} matching item(s)`, { keyword: "maxContains" });
			valid = false;
		}
	}
	return valid;
}

function validateStringKeywords(
	schema: Record<string, unknown>,
	value: string,
	path: readonly PropertyKey[],
	issues: JsonSchemaValidationIssue[],
): boolean {
	let valid = true;
	if (typeof schema.minLength === "number" && value.length < schema.minLength) {
		pushIssue(issues, path, `must be at least ${schema.minLength} characters`, { keyword: "minLength" });
		valid = false;
	}
	if (typeof schema.maxLength === "number" && value.length > schema.maxLength) {
		pushIssue(issues, path, `must be at most ${schema.maxLength} characters`, { keyword: "maxLength" });
		valid = false;
	}
	if (typeof schema.pattern === "string") {
		try {
			if (!new RegExp(schema.pattern).test(value)) {
				pushIssue(issues, path, "must match pattern", { keyword: "pattern" });
				valid = false;
			}
		} catch {
			pushIssue(issues, path, "schema pattern is invalid", { keyword: "pattern" });
			valid = false;
		}
	}
	return valid;
}

function validateNumberKeywords(
	schema: Record<string, unknown>,
	value: number,
	path: readonly PropertyKey[],
	issues: JsonSchemaValidationIssue[],
): boolean {
	let valid = true;
	if (typeof schema.minimum === "number" && value < schema.minimum) {
		pushIssue(issues, path, `must be >= ${schema.minimum}`, { keyword: "minimum" });
		valid = false;
	}
	if (typeof schema.maximum === "number" && value > schema.maximum) {
		pushIssue(issues, path, `must be <= ${schema.maximum}`, { keyword: "maximum" });
		valid = false;
	}
	if (typeof schema.exclusiveMinimum === "number" && value <= schema.exclusiveMinimum) {
		pushIssue(issues, path, `must be > ${schema.exclusiveMinimum}`, { keyword: "exclusiveMinimum" });
		valid = false;
	}
	if (typeof schema.exclusiveMaximum === "number" && value >= schema.exclusiveMaximum) {
		pushIssue(issues, path, `must be < ${schema.exclusiveMaximum}`, { keyword: "exclusiveMaximum" });
		valid = false;
	}
	if (schema.exclusiveMinimum === true && typeof schema.minimum === "number" && value <= schema.minimum) {
		pushIssue(issues, path, `must be > ${schema.minimum}`, { keyword: "exclusiveMinimum" });
		valid = false;
	}
	if (schema.exclusiveMaximum === true && typeof schema.maximum === "number" && value >= schema.maximum) {
		pushIssue(issues, path, `must be < ${schema.maximum}`, { keyword: "exclusiveMaximum" });
		valid = false;
	}
	if (typeof schema.multipleOf === "number" && schema.multipleOf > 0) {
		const quotient = value / schema.multipleOf;
		if (Math.abs(quotient - Math.round(quotient)) > Number.EPSILON * 10) {
			pushIssue(issues, path, `must be a multiple of ${schema.multipleOf}`, { keyword: "multipleOf" });
			valid = false;
		}
	}
	return valid;
}

function validateSchemaValueInRoot(schema: unknown, value: unknown, root: unknown): JsonSchemaValidationResult {
	const issues: JsonSchemaValidationIssue[] = [];
	const success = validateSchemaNode(
		schema,
		value,
		[],
		{ root, seenPairs: new Set(), objectIds: new WeakMap(), nextObjectId: 0, refDepth: 0 },
		issues,
	);
	return { success, issues };
}

export function validateJsonSchemaValue(
	schema: unknown,
	value: unknown,
	root: unknown = schema,
): JsonSchemaValidationResult {
	return validateSchemaValueInRoot(schema, value, root);
}

/** Validate a subschema using its complete schema's local-reference context. */
export function isJsonSchemaValueValid(schema: unknown, value: unknown, root: unknown = schema): boolean {
	return validateSchemaValueInRoot(schema, value, root).success;
}
