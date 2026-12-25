/**
 * Planner: lowers JSON Schema documents into a draft-independent {@link Plan} graph.
 * Applies dialect differences, vocabularies, `$ref`, and `$dynamicRef` once at plan time.
 */
import { OmpTypeError } from "../errors";
import {
	type Location,
	type Registry,
	type Resource,
	VOCAB_APPLICATOR,
	VOCAB_UNEVALUATED,
	VOCAB_VALIDATION,
} from "./resolve";

export type FormatCheck = (value: string) => boolean;

export const T_NULL = 1;
export const T_BOOLEAN = 2;
export const T_INTEGER = 4;
export const T_NUMBER = 8;
export const T_STRING = 16;
export const T_ARRAY = 32;
export const T_OBJECT = 64;
export const T_ANY = 127;
export const T_NUMERIC = T_NUMBER | T_INTEGER;

const TYPE_FLAGS: Record<string, number> = {
	null: T_NULL,
	boolean: T_BOOLEAN,
	integer: T_INTEGER,
	number: T_NUMERIC,
	string: T_STRING,
	array: T_ARRAY,
	object: T_OBJECT,
};

export interface KeyPlan {
	readonly key: string;
	readonly plan: Plan;
	readonly inherited: boolean;
}
export interface PatternPlan {
	readonly pattern: RegExp;
	readonly plan: Plan;
}
export interface DependentRequired {
	readonly key: string;
	readonly required: readonly string[];
}
export interface PropertyDefault {
	readonly key: string;
	readonly value: unknown;
}

export interface Plan {
	types: number;
	empty: boolean;
	flags: number;
	refs?: Plan[];
	hasConst?: boolean;
	constValue?: unknown;
	enumValues?: readonly unknown[];
	multipleOf?: number;
	minimum?: number;
	maximum?: number;
	exclusiveMinimum?: number;
	exclusiveMaximum?: number;
	minLength?: number;
	maxLength?: number;
	pattern?: RegExp;
	formatName?: string;
	format?: FormatCheck;
	minItems?: number;
	maxItems?: number;
	uniqueItems?: boolean;
	prefixItems?: Plan[];
	items?: Plan;
	contains?: Plan;
	minContains?: number;
	maxContains?: number;
	unevaluatedItems?: Plan;
	minProperties?: number;
	maxProperties?: number;
	required?: string[];
	properties?: KeyPlan[];
	patternProperties?: PatternPlan[];
	additionalProperties?: Plan;
	propertyNames?: Plan;
	dependentRequired?: DependentRequired[];
	dependentSchemas?: KeyPlan[];
	unevaluatedProperties?: Plan;
	allOf?: Plan[];
	anyOf?: Plan[];
	oneOf?: Plan[];
	not?: Plan;
	if?: Plan;
	ifThen?: Plan;
	ifElse?: Plan;
	defaults?: PropertyDefault[];
}

export const TRUE_PLAN: Plan = { types: T_ANY, empty: true, flags: 0 };
export const FALSE_PLAN: Plan = { types: 0, empty: false, flags: 0 };

export const F_CONST = 1;
export const F_ENUM = 2;
export const F_NUMBER = 4;
export const F_STRING = 8;
export const F_ARRAY = 16;
export const F_PROPERTIES = 32;
export const F_KEYS = 64;
export const F_DEPENDENT = 128;
export const F_REFS = 256;
export const F_APPLICATORS = 512;
export const F_UNEVALUATED = 1024;

interface Scope {
	readonly key: string;
	readonly anchors: ReadonlyMap<string, Resource>;
}
const EMPTY_SCOPE: Scope = { key: "", anchors: new Map() };

function enter(scope: Scope, resource: Resource): Scope {
	if (resource.dynamicAnchors.size === 0) return scope;
	let anchors: Map<string, Resource> | undefined;
	for (const name of resource.dynamicAnchors.keys())
		if (!scope.anchors.has(name)) (anchors ??= new Map(scope.anchors)).set(name, resource);
	if (anchors === undefined) return scope;
	const key = [...anchors]
		.map(([name, owner]) => `${name}\u0001${owner.uri}`)
		.sort()
		.join("\u0002");
	return { key, anchors };
}

type Node = Record<string, unknown>;
const isNode = (v: unknown): v is Node => typeof v === "object" && v !== null && !Array.isArray(v);
const isInheritedName = (key: string): boolean => key in Object.prototype;
const stringList = (v: unknown): string[] | undefined =>
	Array.isArray(v) && v.every(item => typeof item === "string") ? (v as string[]) : undefined;

export class Planner {
	readonly #registry: Registry;
	readonly #formats: Readonly<Record<string, FormatCheck>> | undefined;
	readonly #memo = new Map<object, Plan>();
	readonly #scoped = new Map<string, Map<object, Plan>>();
	sawDefaults = false;

	constructor(registry: Registry, formats: Readonly<Record<string, FormatCheck>> | undefined) {
		this.#registry = registry;
		this.#formats = formats;
	}

	root(schema: unknown): Plan {
		const target = this.#registry.addRoot(schema);
		return this.#build(target.schema, target.location, enter(EMPTY_SCOPE, target.location.resource));
	}

	#build(schema: unknown, location: Location, scope: Scope): Plan {
		if (schema === true) return TRUE_PLAN;
		if (schema === false) return FALSE_PLAN;
		if (!isNode(schema)) throw new OmpTypeError("JSON Schema nodes must be booleans or objects");
		let memo = this.#memo;
		if (scope.key !== "") {
			let scoped = this.#scoped.get(scope.key);
			if (scoped === undefined) this.#scoped.set(scope.key, (scoped = new Map()));
			memo = scoped;
		}
		const known = memo.get(schema);
		if (known !== undefined) return known;
		const plan: Plan = { types: T_ANY, empty: false, flags: 0 };
		memo.set(schema, plan);
		this.#fill(plan, schema, location, scope);
		if (plan.flags === 0) {
			const shared = typePlan(plan.types);
			memo.set(schema, shared);
			return shared;
		}
		return plan;
	}

	#child(schema: unknown, parent: Location, scope: Scope): Plan {
		if (!isNode(schema)) return this.#build(schema, parent, scope);
		const location = this.#registry.location(schema) ?? parent;
		return this.#build(
			schema,
			location,
			location.resource === parent.resource ? scope : enter(scope, location.resource),
		);
	}

	#ref(ref: string, location: Location, scope: Scope, dynamic = false): Plan {
		const target = this.#registry.resolve(ref, location.base);
		if (dynamic) {
			const hash = ref.indexOf("#");
			const name = hash < 0 ? "" : ref.slice(hash + 1);
			if (
				name !== "" &&
				name.charCodeAt(0) !== 47 &&
				isNode(target.schema) &&
				target.schema.$dynamicAnchor === name
			) {
				const outermost = scope.anchors.get(name);
				const dyn = outermost?.dynamicAnchors.get(name);
				if (outermost !== undefined && dyn !== undefined)
					return this.#build(
						dyn,
						this.#registry.location(dyn) ?? { base: outermost.uri, resource: outermost },
						enter(scope, outermost),
					);
			}
		}
		return this.#build(target.schema, target.location, enter(scope, target.location.resource));
	}

	#fill(plan: Plan, node: Node, location: Location, scope: Scope): void {
		const { draft, vocab } = location.resource;
		if (typeof node.$ref === "string") {
			plan.refs = [this.#ref(node.$ref, location, scope)];
			plan.flags |= F_REFS;
			if (draft === "7") return; // Draft 7: $ref overrides sibling keywords.
		}
		const validation = (vocab & VOCAB_VALIDATION) !== 0;
		const applicator = (vocab & VOCAB_APPLICATOR) !== 0;
		const unevaluated = draft !== "7" && (vocab & VOCAB_UNEVALUATED) !== 0;
		const child = (s: unknown): Plan => this.#child(s, location, scope);
		for (const key in node) {
			const value = node[key];
			switch (key) {
				case "$dynamicRef":
					if (draft === "2020-12" && typeof value === "string") {
						(plan.refs ??= []).push(this.#ref(value, location, scope, true));
						plan.flags |= F_REFS;
					}
					break;
				case "type":
					if (validation) plan.types = typeFlags(value);
					break;
				case "const":
					if (validation) {
						plan.hasConst = true;
						plan.constValue = value;
						plan.flags |= F_CONST;
					}
					break;
				case "enum":
					if (validation && Array.isArray(value)) {
						plan.enumValues = value;
						plan.flags |= F_ENUM;
					}
					break;
				case "multipleOf":
					if (validation && typeof value === "number" && value > 0) {
						plan.multipleOf = value;
						plan.flags |= F_NUMBER;
					}
					break;
				case "minimum":
				case "maximum":
				case "exclusiveMinimum":
				case "exclusiveMaximum":
					if (validation && typeof value === "number" && Number.isFinite(value)) {
						plan[key] = value;
						plan.flags |= F_NUMBER;
					}
					break;
				case "minLength":
				case "maxLength":
					if (validation && typeof value === "number" && value >= 0) {
						plan[key] = value;
						plan.flags |= F_STRING;
					}
					break;
				case "minItems":
				case "maxItems":
					if (validation && typeof value === "number" && value >= 0) {
						plan[key] = value;
						plan.flags |= F_ARRAY;
					}
					break;
				case "minProperties":
				case "maxProperties":
					if (validation && typeof value === "number" && value >= 0) {
						plan[key] = value;
						plan.flags |= F_KEYS;
					}
					break;
				case "minContains":
				case "maxContains":
					if (validation && draft !== "7" && typeof value === "number" && value >= 0) {
						plan[key] = value;
						plan.flags |= F_ARRAY;
					}
					break;
				case "pattern":
					if (validation && typeof value === "string") {
						plan.pattern = pattern(value);
						plan.flags |= F_STRING;
					}
					break;
				case "uniqueItems":
					if (validation && value === true) {
						plan.uniqueItems = true;
						plan.flags |= F_ARRAY;
					}
					break;
				case "required": {
					const req = validation ? stringList(value) : undefined;
					if (req !== undefined && req.length > 0) {
						plan.required = req;
						plan.flags |= F_PROPERTIES;
					}
					break;
				}
				case "dependentRequired":
				case "dependencies":
					if (!isNode(value)) break;
					for (const prop in value) {
						const dep = value[prop];
						if (Array.isArray(dep)) {
							const req = validation ? stringList(dep) : undefined;
							if (req !== undefined && req.length > 0) {
								(plan.dependentRequired ??= []).push({ key: prop, required: req });
								plan.flags |= F_DEPENDENT;
							}
						} else if (applicator && key === "dependencies" && (isNode(dep) || typeof dep === "boolean")) {
							(plan.dependentSchemas ??= []).push({
								key: prop,
								plan: child(dep),
								inherited: isInheritedName(prop),
							});
							plan.flags |= F_DEPENDENT;
						}
					}
					break;
				case "dependentSchemas":
					if (applicator && isNode(value)) {
						for (const prop in value) {
							(plan.dependentSchemas ??= []).push({
								key: prop,
								plan: child(value[prop]),
								inherited: isInheritedName(prop),
							});
							plan.flags |= F_DEPENDENT;
						}
					}
					break;
				case "format": {
					const check = typeof value === "string" ? this.#formats?.[value] : undefined;
					if (check !== undefined) {
						plan.format = check;
						plan.formatName = value as string;
						plan.flags |= F_STRING;
					}
					break;
				}
				case "allOf":
				case "anyOf":
				case "oneOf":
					if (applicator && Array.isArray(value) && value.length > 0) {
						plan[key] = value.map(child);
						plan.flags |= F_APPLICATORS;
					}
					break;
				case "not":
					if (applicator) {
						plan.not = child(value);
						plan.flags |= F_APPLICATORS;
					}
					break;
				case "if":
					if (!applicator) break;
					plan.if = child(value);
					if (node.then !== undefined) plan.ifThen = child(node.then);
					if (node.else !== undefined) plan.ifElse = child(node.else);
					plan.flags |= F_APPLICATORS;
					break;
				case "properties":
					if (applicator && isNode(value)) {
						const entries: KeyPlan[] = [];
						for (const p in value) {
							const v = value[p];
							entries.push({ key: p, plan: child(v), inherited: isInheritedName(p) });
							if (isNode(v) && "default" in v) {
								(plan.defaults ??= []).push({ key: p, value: v.default });
								this.sawDefaults = true;
							}
						}
						if (entries.length > 0) {
							plan.properties = entries;
							plan.flags |= F_PROPERTIES;
						}
					}
					break;
				case "patternProperties":
					if (applicator && isNode(value)) {
						for (const src in value) {
							(plan.patternProperties ??= []).push({ pattern: pattern(src), plan: child(value[src]) });
							plan.flags |= F_KEYS;
						}
					}
					break;
				case "additionalProperties":
				case "propertyNames":
					if (applicator) {
						plan[key] = child(value);
						plan.flags |= F_KEYS;
					}
					break;
				case "contains":
					if (applicator) {
						plan.contains = child(value);
						plan.flags |= F_ARRAY;
					}
					break;
				case "items":
					if (!applicator) break;
					if (Array.isArray(value)) {
						plan.prefixItems = value.map(child);
						if (node.additionalItems !== undefined) plan.items = child(node.additionalItems);
					} else plan.items = child(value);
					plan.flags |= F_ARRAY;
					break;
				case "prefixItems":
					if (applicator && draft === "2020-12" && Array.isArray(value) && !Array.isArray(node.items)) {
						plan.prefixItems = value.map(child);
						plan.flags |= F_ARRAY;
					}
					break;
				case "unevaluatedProperties":
				case "unevaluatedItems":
					if (unevaluated) {
						plan[key] = child(value);
						plan.flags |= F_UNEVALUATED;
					}
					break;
			}
		}
	}
}

const TYPE_PLANS = new Map<number, Plan>([
	[T_ANY, TRUE_PLAN],
	[0, FALSE_PLAN],
]);

function typePlan(types: number): Plan {
	let plan = TYPE_PLANS.get(types);
	if (plan === undefined) TYPE_PLANS.set(types, (plan = { types, empty: false, flags: 0 }));
	return plan;
}

function typeFlags(value: unknown): number {
	if (typeof value === "string") return TYPE_FLAGS[value] ?? T_ANY;
	if (!Array.isArray(value)) return T_ANY;
	let types = 0;
	for (const name of value) types |= typeof name === "string" ? (TYPE_FLAGS[name] ?? 0) : 0;
	return types;
}

const patterns = new Map<string, RegExp>();
function pattern(source: string): RegExp {
	let regex = patterns.get(source);
	if (regex !== undefined) return regex;
	try {
		try {
			regex = new RegExp(source, "u");
		} catch {
			regex = new RegExp(source);
		}
	} catch {
		throw new OmpTypeError(`invalid pattern: ${source}`);
	}
	if (patterns.size >= 1024) patterns.clear();
	patterns.set(source, regex);
	return regex;
}
