/**
 * Plan interpreter: validates values directly against a {@link Plan} graph,
 * supporting fast boolean checks (`sink === undefined`), explain mode (`sink`),
 * and annotation tracking (`ann`) for `unevaluatedProperties`/`unevaluatedItems`.
 */
import { MISSING } from "../errors";
import {
	F_APPLICATORS,
	F_ARRAY,
	F_CONST,
	F_DEPENDENT,
	F_ENUM,
	F_KEYS,
	F_NUMBER,
	F_PROPERTIES,
	F_REFS,
	F_STRING,
	F_UNEVALUATED,
	type Plan,
	T_ANY,
	T_ARRAY,
	T_BOOLEAN,
	T_INTEGER,
	T_NULL,
	T_NUMBER,
	T_OBJECT,
	T_STRING,
} from "./plan";

export interface Issue {
	readonly path: PropertyKey[];
	readonly expected: string;
	readonly data: unknown;
}

export class Sink {
	readonly issues: Issue[] = [];
	add(expected: string, data: unknown, key?: PropertyKey): void {
		this.issues.push({ path: key === undefined ? [] : [key], expected, data });
	}
	prefix(from: number, key: PropertyKey): void {
		for (let i = from; i < this.issues.length; i++) this.issues[i].path.unshift(key);
	}
}

export interface Ann {
	props: Set<string> | true | undefined;
	items: number;
	contained: Set<number> | undefined;
}

const hasOwn = Object.hasOwn;
const isArray = Array.isArray;
const newAnn = (): Ann => ({ props: undefined, items: 0, contained: undefined });
const isObject = (value: unknown): value is Record<string, unknown> =>
	typeof value === "object" && value !== null && !isArray(value);
const ownValue = (object: Record<string, unknown>, key: string, inherited: boolean): unknown =>
	inherited && !hasOwn(object, key) ? undefined : object[key];
const isPrimitive = (value: unknown): boolean =>
	value === null || (typeof value !== "object" && typeof value !== "function");

function jsonEqual(a: unknown, b: unknown): boolean {
	if (a === b) return true;
	if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
	const array = isArray(a);
	if (array !== isArray(b)) return false;
	if (array) {
		const l = a as unknown[];
		const r = b as unknown[];
		return l.length === r.length && l.every((v, i) => jsonEqual(v, r[i]));
	}
	const l = a as Record<string, unknown>;
	const r = b as Record<string, unknown>;
	let count = 0;
	for (const k in l) {
		if (!hasOwn(l, k)) continue;
		if (!hasOwn(r, k) || !jsonEqual(l[k], r[k])) return false;
		count++;
	}
	for (const k in r) if (hasOwn(r, k)) count--;
	return count === 0;
}

function uniqueItems(items: readonly unknown[]): boolean {
	const n = items.length;
	if (n < 2) return true;
	const primitive = items.every(x => typeof x !== "object" || x === null);
	// SameValueZero matches JSON equality for primitives (0 equals -0).
	if (primitive && n > 16) return new Set(items).size === n;
	for (let i = 1; i < n; i++)
		for (let j = 0; j < i; j++) if (primitive ? items[i] === items[j] : jsonEqual(items[i], items[j])) return false;
	return true;
}

/** Float-tolerant `multipleOf`: e.g. `0.0075` is a multiple of `0.0001` despite IEEE drift. */
function isMultipleOf(value: number, divisor: number): boolean {
	const q = value / divisor;
	if (Number.isInteger(q)) return true;
	if (!Number.isFinite(q)) return Number.isInteger(value) && Number.isInteger(1 / divisor);
	return Math.abs(q - Math.round(q)) <= Number.EPSILON * Math.abs(q);
}

function codePointLength(value: string): number {
	let len = value.length;
	for (let i = 0; i < value.length - 1; i++) {
		const hi = value.charCodeAt(i);
		if (hi >= 0xd800 && hi <= 0xdbff) {
			const lo = value.charCodeAt(i + 1);
			if (lo >= 0xdc00 && lo <= 0xdfff) {
				len--;
				i++;
			}
		}
	}
	return len;
}

function mergeAnn(into: Ann, from: Ann): void {
	if (from.props === true) into.props = true;
	else if (from.props !== undefined && into.props !== true) {
		if (into.props === undefined) into.props = new Set(from.props);
		else for (const key of from.props) into.props.add(key);
	}
	if (from.items > into.items) into.items = from.items;
	if (from.contained !== undefined) {
		if (into.contained === undefined) into.contained = new Set(from.contained);
		else for (const index of from.contained) into.contained.add(index);
	}
}

const annotateProp = (ann: Ann, key: string): void => {
	if (ann.props === true) return;
	if (ann.props === undefined) ann.props = new Set();
	ann.props.add(key);
};

const TYPE_NAMES: [number, string][] = [
	[T_OBJECT, "an object"],
	[T_ARRAY, "an array"],
	[T_STRING, "a string"],
	[T_NUMBER, "a number"],
	[T_INTEGER, "an integer"],
	[T_BOOLEAN, "boolean"],
	[T_NULL, "null"],
];

export function describeTypes(types: number): string {
	if (types === 0) return "never";
	return TYPE_NAMES.filter(([f]) => types & f && !(f === T_INTEGER && types & T_NUMBER))
		.map(([, name]) => name)
		.join(" or ");
}

const describeValue = (value: unknown): string => JSON.stringify(value) ?? String(value);

function expectedOf(schema: Plan): string {
	const plan = unwrapRef(schema);
	if (plan.hasConst) return describeValue(plan.constValue);
	if (plan.enumValues !== undefined) return plan.enumValues.map(describeValue).join(" or ");
	return plan.types !== T_ANY ? describeTypes(plan.types) : "present";
}

function matchesTypes(value: unknown, types: number): boolean {
	switch (typeof value) {
		case "string":
			return (types & T_STRING) !== 0;
		case "number":
			return (types & T_NUMBER) !== 0
				? Number.isFinite(value)
				: (types & T_INTEGER) !== 0 && Number.isInteger(value);
		case "boolean":
			return (types & T_BOOLEAN) !== 0;
		case "object":
			return value === null ? (types & T_NULL) !== 0 : (types & (isArray(value) ? T_ARRAY : T_OBJECT)) !== 0;
		default:
			return false;
	}
}

export interface Discriminator {
	readonly key: string;
	readonly branches: Map<unknown, number>;
}

export const isRefOnly = (plan: Plan): boolean => plan.flags === F_REFS && plan.types === T_ANY;

export function unwrapRef(plan: Plan): Plan {
	let current = plan;
	for (let depth = 0; depth < 32 && current.refs?.length === 1 && isRefOnly(current); depth++)
		current = current.refs[0];
	return current;
}

const tagValues = (plan: Plan): unknown[] | undefined =>
	plan.hasConst
		? isPrimitive(plan.constValue)
			? [plan.constValue]
			: undefined
		: plan.enumValues !== undefined && plan.enumValues.every(isPrimitive)
			? [...plan.enumValues]
			: undefined;

export function findDiscriminator(branches: readonly Plan[]): Discriminator | undefined {
	if (branches.length < 2) return undefined;
	const plans = branches.map(unwrapRef);
	const first = plans[0];
	if (first.types !== T_OBJECT || first.properties === undefined || first.required === undefined) return undefined;
	for (const candidate of first.properties) {
		if (candidate.inherited) continue;
		const key = candidate.key;
		const map = new Map<unknown, number>();
		let ok = true;
		for (let i = 0; i < plans.length && ok; i++) {
			const p = plans[i];
			const prop =
				p.types === T_OBJECT && p.required?.includes(key) ? p.properties?.find(e => e.key === key) : undefined;
			const values = prop === undefined ? undefined : tagValues(unwrapRef(prop.plan));
			if (values === undefined) {
				ok = false;
				break;
			}
			for (const v of values) {
				if (map.has(v)) {
					ok = false;
					break;
				}
				map.set(v, i);
			}
		}
		if (ok) return { key, branches: map };
	}
	return undefined;
}

const kAnyOf = Symbol("omptype.jsonschema.anyOfTag");
const kOneOf = Symbol("omptype.jsonschema.oneOfTag");
interface TaggedPlan extends Plan {
	[kAnyOf]?: Discriminator | null;
	[kOneOf]?: Discriminator | null;
}

function checkChild(sub: Plan, val: unknown, key: PropertyKey, sink: Sink | undefined): boolean {
	if (sink === undefined) return validate(sub, val);
	const from = sink.issues.length;
	if (validate(sub, val, sink)) return true;
	sink.prefix(from, key);
	return false;
}

function validateAll(plans: readonly Plan[], value: unknown, sink: Sink | undefined, ann: Ann | undefined): boolean {
	let ok = true;
	for (const p of plans) {
		if (!validate(p, value, sink, ann)) {
			if (!sink) return false;
			ok = false;
		}
	}
	return ok;
}

export function validate(plan: Plan, value: unknown, sink?: Sink, ann?: Ann): boolean {
	if (plan.empty) return true;
	if (plan.types !== T_ANY && !matchesTypes(value, plan.types)) {
		sink?.add(describeTypes(plan.types), value);
		return false;
	}
	if (plan.flags === 0) return true;
	return plan.flags & F_UNEVALUATED
		? validateUnevaluated(plan, value, sink, ann)
		: validateKeywords(plan, plan.flags, value, sink, ann);
}

function validateKeywords(
	plan: Plan,
	flags: number,
	value: unknown,
	sink: Sink | undefined,
	ann: Ann | undefined,
): boolean {
	let ok = true;
	const record = (passed: boolean): boolean => passed || (sink !== undefined && ((ok = false), true));
	const fail = (exp: string): boolean => (sink === undefined ? false : (sink.add(exp, value), (ok = false), true));
	if (
		flags & F_CONST &&
		!(isPrimitive(plan.constValue) ? value === plan.constValue : jsonEqual(value, plan.constValue)) &&
		!fail(describeValue(plan.constValue))
	)
		return false;
	if (flags & F_ENUM) {
		const values = plan.enumValues!;
		if (
			!(isPrimitive(value) ? values.includes(value) : values.some(c => jsonEqual(c, value))) &&
			!fail(values.map(describeValue).join(" or "))
		)
			return false;
	}
	if (typeof value === "number") {
		if (flags & F_NUMBER) {
			const { minimum, maximum, exclusiveMinimum, exclusiveMaximum, multipleOf } = plan;
			if (minimum !== undefined && value < minimum && !fail(`at least ${minimum}`)) return false;
			if (exclusiveMinimum !== undefined && value <= exclusiveMinimum && !fail(`more than ${exclusiveMinimum}`))
				return false;
			if (maximum !== undefined && value > maximum && !fail(`at most ${maximum}`)) return false;
			if (exclusiveMaximum !== undefined && value >= exclusiveMaximum && !fail(`less than ${exclusiveMaximum}`))
				return false;
			if (multipleOf !== undefined && !isMultipleOf(value, multipleOf) && !fail(`divisible by ${multipleOf}`))
				return false;
		}
	} else if (typeof value === "string") {
		if (flags & F_STRING) {
			const { minLength, maxLength, pattern, format } = plan;
			if (
				minLength !== undefined &&
				value.length < minLength * 2 &&
				codePointLength(value) < minLength &&
				!fail(`at least length ${minLength}`)
			)
				return false;
			if (
				maxLength !== undefined &&
				value.length > maxLength &&
				codePointLength(value) > maxLength &&
				!fail(`at most length ${maxLength}`)
			)
				return false;
			if (pattern !== undefined && !pattern.test(value) && !fail(`matching /${pattern.source}/`)) return false;
			if (format !== undefined && !format(value) && !fail(`a string in ${plan.formatName} format`)) return false;
		}
	} else if (typeof value === "object" && value !== null) {
		if (isArray(value)) {
			if (flags & F_ARRAY && !record(validateArray(plan, value, sink, ann))) return false;
		} else if (
			flags & (F_PROPERTIES | F_KEYS | F_DEPENDENT) &&
			!record(validateObject(plan, flags, value as Record<string, unknown>, sink, ann))
		)
			return false;
	}
	if (flags & F_REFS && !record(validateAll(plan.refs!, value, sink, ann))) return false;
	if (!(flags & F_APPLICATORS)) return ok;
	if (plan.allOf !== undefined && !record(validateAll(plan.allOf, value, sink, ann))) return false;
	if (plan.anyOf !== undefined && !record(validateUnion(plan, plan.anyOf, false, value, sink, ann))) return false;
	if (plan.oneOf !== undefined && !record(validateUnion(plan, plan.oneOf, true, value, sink, ann))) return false;
	if (plan.not !== undefined && validate(plan.not, value) && !fail("not matching the negated schema")) return false;
	if (plan.if !== undefined && !record(validateConditional(plan, plan.if, value, sink, ann))) return false;
	return ok;
}

function validateArray(plan: Plan, value: unknown[], sink: Sink | undefined, ann: Ann | undefined): boolean {
	const { minItems, maxItems, prefixItems, items, contains, maxContains } = plan;
	const n = value.length;
	let ok = true;
	const fail = (exp: string): boolean => (sink === undefined ? false : (sink.add(exp, value), (ok = false), true));
	if (minItems !== undefined && n < minItems && !fail(`an array of at least length ${minItems}`)) return false;
	if (maxItems !== undefined && n > maxItems && !fail(`an array of at most length ${maxItems}`)) return false;
	const prefixLen = prefixItems?.length ?? 0;
	if (prefixItems !== undefined) {
		const end = Math.min(n, prefixLen);
		for (let i = 0; i < end; i++)
			if (!checkChild(prefixItems[i], value[i], i, sink)) {
				if (!sink) return false;
				ok = false;
			}
		if (ann !== undefined && end > ann.items) ann.items = end;
	}
	if (items !== undefined) {
		if (!items.empty)
			for (let i = prefixLen; i < n; i++)
				if (!checkChild(items, value[i], i, sink)) {
					if (!sink) return false;
					ok = false;
				}
		if (ann !== undefined) ann.items = Infinity;
	}
	if (contains !== undefined) {
		const atLeast = plan.minContains ?? 1;
		let count = 0;
		for (let i = 0; i < n; i++) {
			if (!validate(contains, value[i])) continue;
			count++;
			if (ann !== undefined) (ann.contained ??= new Set()).add(i);
			else if (count >= atLeast && maxContains === undefined) break;
		}
		if (count < atLeast && !fail(`an array containing at least ${atLeast} matching item${atLeast === 1 ? "" : "s"}`))
			return false;
		if (
			maxContains !== undefined &&
			count > maxContains &&
			!fail(`an array containing at most ${maxContains} matching items`)
		)
			return false;
	}
	if (plan.uniqueItems && !uniqueItems(value) && !fail("an array of unique items")) return false;
	return ok;
}

function validateObject(
	plan: Plan,
	flags: number,
	object: Record<string, unknown>,
	sink: Sink | undefined,
	ann: Ann | undefined,
): boolean {
	let ok = true;
	const record = (passed: boolean): boolean => passed || (sink !== undefined && ((ok = false), true));
	const { required, properties } = plan;
	if (required !== undefined) {
		for (const key of required) {
			if (object[key] !== undefined && hasOwn(object, key)) continue;
			if (!sink) return false;
			const prop = properties?.find(e => e.key === key);
			sink.add(prop === undefined ? "present" : expectedOf(prop.plan), MISSING, key);
			ok = false;
		}
	}
	if (properties !== undefined) {
		for (const { key, plan: propPlan, inherited } of properties) {
			const item = ownValue(object, key, inherited);
			if (item === undefined) continue;
			if (ann !== undefined) annotateProp(ann, key);
			if (!record(checkChild(propPlan, item, key, sink))) return false;
		}
	}
	if (flags & F_KEYS) {
		const { patternProperties, additionalProperties, propertyNames, minProperties, maxProperties } = plan;
		let count = 0;
		for (const key in object) {
			count++;
			if (propertyNames !== undefined && !record(checkChild(propertyNames, key, key, sink))) return false;
			if (patternProperties === undefined && additionalProperties === undefined) continue;
			let matched = properties !== undefined && properties.some(p => p.key === key);
			if (patternProperties !== undefined) {
				for (const { pattern, plan: patPlan } of patternProperties) {
					if (!pattern.test(key)) continue;
					matched = true;
					if (ann !== undefined) annotateProp(ann, key);
					if (!record(checkChild(patPlan, object[key], key, sink))) return false;
				}
			}
			if (matched || additionalProperties === undefined) continue;
			if (additionalProperties.types === 0) {
				if (!sink) return false;
				sink.add("removed", object[key], key);
				ok = false;
			} else if (!record(checkChild(additionalProperties, object[key], key, sink))) return false;
		}
		if (additionalProperties !== undefined && ann !== undefined) ann.props = true;
		if (minProperties !== undefined && count < minProperties) {
			if (!sink) return false;
			sink.add(`an object with at least ${minProperties} properties`, object);
			ok = false;
		}
		if (maxProperties !== undefined && count > maxProperties) {
			if (!sink) return false;
			sink.add(`an object with at most ${maxProperties} properties`, object);
			ok = false;
		}
	}
	if (!(flags & F_DEPENDENT)) return ok;
	if (plan.dependentRequired !== undefined) {
		for (const dep of plan.dependentRequired) {
			if (object[dep.key] === undefined || !hasOwn(object, dep.key)) continue;
			for (const key of dep.required) {
				if (object[key] !== undefined && hasOwn(object, key)) continue;
				if (!sink) return false;
				sink.add(`present when ${dep.key} is present`, MISSING, key);
				ok = false;
			}
		}
	}
	if (plan.dependentSchemas !== undefined) {
		for (const { key, plan: depPlan, inherited } of plan.dependentSchemas)
			if (ownValue(object, key, inherited) !== undefined && !record(validate(depPlan, object, sink, ann)))
				return false;
	}
	return ok;
}

function validateUnion(
	plan: Plan,
	branches: readonly Plan[],
	exclusive: boolean,
	value: unknown,
	sink: Sink | undefined,
	ann: Ann | undefined,
): boolean {
	const slot = exclusive ? kOneOf : kAnyOf;
	const discriminator = ((plan as TaggedPlan)[slot] ??= findDiscriminator(branches) ?? null);
	if (discriminator !== null) {
		if (!isObject(value)) {
			sink?.add("an object", value);
			return false;
		}
		const tag = value[discriminator.key];
		const idx = discriminator.branches.get(tag);
		if (idx !== undefined) return validate(branches[idx], value, sink, ann);
		sink?.add(
			[...discriminator.branches.keys()].map(describeValue).join(" or "),
			tag === undefined ? MISSING : tag,
			discriminator.key,
		);
		return false;
	}
	if (exclusive) {
		let matched = -1;
		let matchedAnn: Ann | undefined;
		for (let i = 0; i < branches.length; i++) {
			const local = ann === undefined ? undefined : newAnn();
			if (!validate(branches[i], value, undefined, local)) continue;
			if (matched >= 0) {
				sink?.add("exactly one matching oneOf schema", value);
				return false;
			}
			matched = i;
			matchedAnn = local;
		}
		if (matched >= 0) {
			if (ann !== undefined && matchedAnn !== undefined) mergeAnn(ann, matchedAnn);
			return true;
		}
	} else {
		let ok = false;
		for (const branch of branches) {
			const local = ann === undefined ? undefined : newAnn();
			if (!validate(branch, value, undefined, local)) continue;
			if (ann === undefined) return true;
			ok = true;
			mergeAnn(ann, local!);
		}
		if (ok) return true;
	}
	if (sink !== undefined) explainBranches(branches, value, sink);
	return false;
}

function validateConditional(
	plan: Plan,
	condition: Plan,
	value: unknown,
	sink: Sink | undefined,
	ann: Ann | undefined,
): boolean {
	const { ifThen: then, ifElse: otherwise } = plan;
	if (ann === undefined) {
		if (then === undefined && otherwise === undefined) return true;
		return validate(condition, value)
			? then === undefined || validate(then, value, sink)
			: otherwise === undefined || validate(otherwise, value, sink);
	}
	const local = newAnn();
	if (validate(condition, value, undefined, local)) {
		mergeAnn(ann, local);
		return then === undefined || validate(then, value, sink, ann);
	}
	return otherwise === undefined || validate(otherwise, value, sink, ann);
}

function validateUnevaluated(plan: Plan, value: unknown, sink: Sink | undefined, ann: Ann | undefined): boolean {
	const local = newAnn();
	let ok = validateKeywords(plan, plan.flags, value, sink, local);
	if (!ok && sink === undefined) return false;
	const props = plan.unevaluatedProperties;
	if (props !== undefined && isObject(value)) {
		if (local.props !== true) {
			for (const key in value) {
				if (local.props?.has(key) === true) continue;
				const from = sink === undefined ? 0 : sink.issues.length;
				if (validate(props, value[key], sink)) continue;
				if (!sink) return false;
				if (props.types === 0) {
					sink.issues.length = from;
					sink.add("removed", value[key], key);
				} else sink.prefix(from, key);
				ok = false;
			}
		}
		local.props = true;
	}
	const items = plan.unevaluatedItems;
	if (items !== undefined && isArray(value)) {
		for (let i = local.items; i < value.length; i++) {
			if (local.contained?.has(i) === true) continue;
			if (!checkChild(items, value[i], i, sink)) {
				if (!sink) return false;
				ok = false;
			}
		}
		local.items = Infinity;
	}
	if (ok && ann !== undefined) mergeAnn(ann, local);
	return ok;
}

function explainBranches(branches: readonly Plan[], value: unknown, sink: Sink): void {
	let best: Issue[] | undefined;
	let bestDepth = -1;
	const shallow: string[] = [];
	for (const branch of branches) {
		const local = new Sink();
		validate(branch, value, local);
		let depth = 0;
		for (const issue of local.issues) if (issue.path.length > depth) depth = issue.path.length;
		if (depth === 0)
			for (const issue of local.issues) if (!shallow.includes(issue.expected)) shallow.push(issue.expected);
		if (depth > bestDepth || (depth === bestDepth && best !== undefined && local.issues.length < best.length)) {
			best = local.issues;
			bestDepth = depth;
		}
	}
	if (bestDepth > 0 && best !== undefined) sink.issues.push(...best);
	else sink.add(shallow.length > 0 ? shallow.join(" or ") : "matching a union branch", value);
}
