/**
 * Cold ArkType DSL & algebraic IR operations, lazily required by `type.ts` and `ir.ts`
 * so plain `import { type }` and simple tool schemas never parse or evaluate this module.
 */
import { type ErrorConfig, OmpErrors, OmpTypeError, TraversalError } from "./errors";
import { walk } from "./interp";
import {
	type AliasResolver,
	type EmbeddableSchema,
	embed,
	expectedOf,
	hasMorph,
	type IR,
	IR_BRAND,
	isSimpleIR,
	mergeObjects,
	type ObjectIR,
	type PropIR,
	parseDef,
	type TupleIR,
} from "./ir";
import type * as TypeFile from "./type";
import type { InternalType, Step, TypeMeta } from "./type";
import type {
	Base64Keyword,
	BaseType,
	ConfigureSelector,
	DateStringKeyword,
	FluentType,
	FnParser,
	Generic,
	GenericArguments,
	IpKeyword,
	MatchDefault,
	Matcher,
	MatchParser,
	NormalizeKeyword,
	ParsedStringKeyword,
	PreformattedKeyword,
	SchemaConfig,
	ScopedBuilder,
	ScopeOptions,
	SelectedNode,
	StringKeyword,
	TypedFunction,
	TypeKeywordsNamespace,
	TypeProperty,
	TypeScope,
	UuidKeyword,
} from "./type-defs";

export interface TypeRuntime {
	stepsOf(schema: InternalType): Step[];
	readonly EMPTY_STEPS: Step[];
	readonly EMPTY_META: TypeMeta;
	readonly typeMethods: object;
	readonly type: typeof TypeFile.type;
	makeType(ir: IR, steps: Step[], meta: TypeMeta): InternalType;
	appendPipes(
		source: InternalType,
		pipes: readonly unknown[],
		catchErrors: boolean,
		forcePipeline?: boolean,
	): InternalType;
	metaOf(schema: InternalType): TypeMeta;
	inheritScope(source: InternalType, target: InternalType): InternalType;
	keywordSchema<output = string, input = output>(name: string): FluentType<output, input>;
	parseRootDef(definition: unknown, outer?: AliasResolver): IR;
}

const SIMPLE_KINDS = new Set<IR["k"]>(["null", "undefined", "boolean", "bigint", "symbol", "anyobject"]);

/** Shared structural child-visitor for IR analyses (defaults, morphs, select). */
function visitChildren(ir: IR, visit: (node: IR) => void): void {
	switch (ir.k) {
		case "alias":
			visit(ir.resolve());
			break;
		case "sub":
			visit(ir.schema.ir);
			break;
		case "array":
			visit(ir.el);
			break;
		case "tuple":
			for (const item of ir.prefix) visit(item.val);
			if (ir.variadic !== undefined) visit(ir.variadic);
			for (const item of ir.postfix) visit(item);
			break;
		case "object":
			for (const prop of ir.props) visit(prop.val);
			if (ir.index !== undefined) visit(ir.index);
			if (ir.symbolIndex !== undefined) visit(ir.symbolIndex);
			for (const p of ir.patternIndexes ?? []) {
				visit(p.key);
				visit(p.val);
			}
			break;
		case "union":
		case "intersection":
			for (const member of ir.members) visit(member);
			break;
		case "refine":
			visit(ir.base);
			break;
		case "morph":
			visit(ir.input);
			if (ir.out !== undefined) visit(ir.out);
			break;
	}
}

/** Shared structural child-mapper for IR rewrites (configure, extras, normalize). */
function mapChildren(ir: IR, fn: (node: IR) => IR, keepIdentity = false): IR {
	let dirty = !keepIdentity;
	const sub = (node: IR): IR => {
		const next = fn(node);
		if (next !== node || node.k === "alias") dirty = true;
		return next;
	};
	switch (ir.k) {
		case "array": {
			const el = sub(ir.el);
			return dirty ? { ...ir, el } : ir;
		}
		case "tuple": {
			const prefix = ir.prefix.map(item => {
				const val = sub(item.val);
				return val === item.val ? item : { ...item, val };
			});
			const variadic = ir.variadic === undefined ? undefined : sub(ir.variadic);
			const postfix = ir.postfix.map(sub);
			return dirty ? { ...ir, prefix, variadic, postfix } : ir;
		}
		case "object": {
			const props = ir.props.map(prop => {
				const val = sub(prop.val);
				return val === prop.val ? prop : { ...prop, val };
			});
			const index = ir.index === undefined ? undefined : sub(ir.index);
			const symbolIndex = ir.symbolIndex === undefined ? undefined : sub(ir.symbolIndex);
			const patternIndexes = ir.patternIndexes?.map(p => {
				const key = sub(p.key);
				const val = sub(p.val);
				return key === p.key && val === p.val ? p : { key, val };
			});
			return dirty ? { ...ir, props, index, symbolIndex, patternIndexes } : ir;
		}
		case "union":
		case "intersection": {
			const members = ir.members.map(sub);
			return dirty ? { ...ir, members } : ir;
		}
		case "refine": {
			const base = sub(ir.base);
			return dirty ? { ...ir, base } : ir;
		}
		case "morph": {
			const input = sub(ir.input);
			const out = ir.out === undefined ? undefined : sub(ir.out);
			return dirty ? { ...ir, input, out } : ir;
		}
		default:
			return ir;
	}
}

function domainOf(ir: IR): string | undefined {
	switch (ir.k) {
		case "null":
		case "undefined":
		case "boolean":
		case "bigint":
		case "symbol":
		case "string":
		case "number":
			return ir.k;
		case "array":
		case "tuple":
			return "array";
		case "object":
		case "anyobject":
		case "instance":
			return "object";
		case "lit":
			return ir.v === null ? "null" : Array.isArray(ir.v) ? "array" : typeof ir.v;
		case "refine":
			return domainOf(ir.base);
		case "morph":
			return domainOf(ir.input);
		case "sub":
			return domainOf(ir.schema.ir);
		case "alias":
			return domainOf(ir.resolve());
		case "union":
		case "intersection": {
			const first = domainOf(ir.members[0] ?? { k: "never" });
			return ir.members.every(m => domainOf(m) === first) ? first : undefined;
		}
		default:
			return undefined;
	}
}

function boundWithin(
	src: number | undefined,
	srcEx: boolean | undefined,
	tgt: number | undefined,
	tgtEx: boolean | undefined,
	upper: boolean,
): boolean {
	if (tgt === undefined) return true;
	if (src === undefined || (upper ? src > tgt : src < tgt)) return false;
	return src !== tgt || tgtEx !== true || srcEx === true;
}

function lengthWithin(src: { min?: number; max?: number }, tgt: { min?: number; max?: number }): boolean {
	return (
		(tgt.min === undefined || (src.min !== undefined && src.min >= tgt.min)) &&
		(tgt.max === undefined || (src.max !== undefined && src.max <= tgt.max))
	);
}

function expectedTuple(tuple: TupleIR): string {
	return JSON.stringify({
		prefix: tuple.prefix.map(item => [item.opt, item.hasDefault, expectedOf(item.val)]),
		variadic: tuple.variadic === undefined ? undefined : expectedOf(tuple.variadic),
		postfix: tuple.postfix.map(expectedOf),
	});
}

/** Structural assignability check (exported standalone for lazy `ir.ts` Extract/Exclude). */
export function isSubtype(source: IR, target: IR, seen = new WeakMap<IR, Set<IR>>()): boolean {
	if (source === target || target.k === "unknown" || source.k === "never") return true;
	let targets = seen.get(source);
	if (targets?.has(target)) return true;
	if (targets === undefined) seen.set(source, (targets = new Set()));
	targets.add(target);
	if (source.k === "alias") return isSubtype(source.resolve(), target, seen);
	if (target.k === "alias") return isSubtype(source, target.resolve(), seen);
	if (source.k === "union") return source.members.every(m => isSubtype(m, target, seen));
	if (target.k === "union") return target.members.some(m => isSubtype(source, m, seen));
	if (target.k === "intersection") return target.members.every(m => isSubtype(source, m, seen));
	if (source.k === "intersection") return source.members.some(m => isSubtype(m, target, seen));
	if (source.k === "lit") {
		if (target.k === "null") return source.v === null;
		if (target.k === "undefined") return source.v === undefined;
		if (target.k === "lit" && (target.v === null || (typeof target.v !== "object" && typeof target.v !== "function")))
			return source.v === target.v;
		return !(walk(target, source.v) instanceof OmpErrors);
	}
	if (source.k === "refine") return isSubtype(source.base, target, seen);
	if (source.k === "morph") return isSubtype(source.out ?? source.input, target, seen);
	if (source.k === "sub") return isSubtype(source.schema.ir, target, seen);
	if (target.k === "refine" || target.k === "morph" || target.k === "sub") return false;
	if (source.k === "string" && target.k === "string")
		return lengthWithin(source, target) && (!target.url || source.url === true);
	if (source.k === "number" && target.k === "number") {
		return (
			boundWithin(source.min, source.xmin, target.min, target.xmin, false) &&
			boundWithin(source.max, source.xmax, target.max, target.xmax, true) &&
			(!target.int || source.int === true) &&
			(target.divisor === undefined || (source.divisor !== undefined && source.divisor % target.divisor === 0))
		);
	}
	if (source.k === "array" && target.k === "array")
		return lengthWithin(source, target) && isSubtype(source.el, target.el, seen);
	if (source.k === "object" && target.k === "object") {
		for (const tp of target.props) {
			const sp = source.props.find(p => p.key === tp.key);
			if (sp === undefined) {
				if (!tp.opt) return false;
				continue;
			}
			if ((!tp.opt && sp.opt) || !isSubtype(sp.val, tp.val, seen)) return false;
		}
		if (target.extras === "reject") {
			if (source.extras !== "reject") return false;
			if (target.index === undefined && source.props.some(sp => !target.props.some(tp => tp.key === sp.key)))
				return false;
		}
		return true;
	}
	if (source.k === "instance" && target.k === "instance")
		return source.ctor === target.ctor || source.ctor.prototype instanceof target.ctor;
	if ((source.k === "object" || source.k === "instance") && target.k === "anyobject") return true;
	if (source.k === "tuple" && target.k === "array") {
		return (
			source.prefix.every(item => isSubtype(item.val, target.el, seen)) &&
			source.postfix.every(item => isSubtype(item, target.el, seen)) &&
			(source.variadic === undefined || isSubtype(source.variadic, target.el, seen))
		);
	}
	if (source.k !== target.k) return false;
	if (source.k === "tuple") return expectedTuple(source) === expectedTuple(target as TupleIR);
	return SIMPLE_KINDS.has(source.k);
}

export function errorConfigOf(config: SchemaConfig): ErrorConfig {
	const expected = config.expected ?? config.description;
	return {
		...(expected === undefined ? {} : { expected }),
		...(config.actual === undefined ? {} : { actual: config.actual }),
		...(config.problem === undefined ? {} : { problem: config.problem }),
		...(config.message === undefined ? {} : { message: config.message }),
	};
}

export function configureNode(ir: IR, config: SchemaConfig): IR {
	return {
		...ir,
		cfg: { ...ir.cfg, ...errorConfigOf(config) },
		...(config.description === undefined ? {} : { desc: config.description }),
	};
}

export function configureSelected(ir: IR, config: SchemaConfig, selector: ConfigureSelector): IR {
	const rawDomain = domainOf(ir);
	const domain =
		rawDomain === "array" ? "object" : rawDomain === "null" || rawDomain === "undefined" ? undefined : rawDomain;
	const kind = ir.k === "number" && ir.divisor !== undefined ? "divisor" : "domain";
	if (
		(selector.kind === undefined || selector.kind === kind) &&
		(selector.where === undefined || selector.where({ kind, domain }))
	) {
		return configureNode(ir, config);
	}
	return mapChildren(ir, child => configureSelected(child, config, selector));
}

function projectField<T extends { opt?: boolean; hasDefault?: boolean; val: IR }>(item: T, io: "in" | "out"): T {
	return {
		...item,
		opt: io === "in" ? item.opt || item.hasDefault === true : item.opt && !item.hasDefault,
		val: projectIO(item.val, io),
		hasDefault: false,
		def: undefined,
		defFactory: false,
		defValidated: false,
	};
}

export function projectIO(ir: IR, io: "in" | "out"): IR {
	switch (ir.k) {
		case "morph":
			return projectIO(io === "in" || ir.out === undefined ? ir.input : ir.out, io);
		case "sub":
			if (io === "out" && ir.schema.opaqueOutput) return { k: "unknown" };
			return projectIO(io === "out" ? (ir.schema.stepOut ?? ir.schema.ir) : ir.schema.ir, io);
		case "tuple":
			return {
				...ir,
				prefix: ir.prefix.map(item => projectField(item, io)),
				variadic: ir.variadic === undefined ? undefined : projectIO(ir.variadic, io),
				postfix: ir.postfix.map(item => projectIO(item, io)),
			};
		case "object":
			return {
				...ir,
				props: ir.props.map(prop => projectField(prop, io)),
				index: ir.index === undefined ? undefined : projectIO(ir.index, io),
				symbolIndex: ir.symbolIndex === undefined ? undefined : projectIO(ir.symbolIndex, io),
				patternIndexes: ir.patternIndexes?.map(p => ({ key: projectIO(p.key, io), val: projectIO(p.val, io) })),
				extras: ir.extras === "delete" ? (io === "in" ? "keep" : "reject") : ir.extras,
			};
		case "alias":
			return { ...ir, resolve: () => projectIO(ir.resolve(), io) };
		default:
			return mapChildren(ir, child => projectIO(child, io));
	}
}

function formatExpr(ir: IR, forFn: boolean, ancestors = new Set<IR>()): string {
	if (!forFn && ancestors.has(ir)) return ir.k === "alias" ? ir.name : ir.k;
	const next = forFn ? ancestors : new Set(ancestors).add(ir);
	const child = (node: IR): string => formatExpr(node, forFn, next);
	switch (ir.k) {
		case "alias":
			return child(ir.resolve());
		case "sub":
			return forFn && ir.schema.hasSteps
				? `(In: ${child(ir.schema.ir)}) => To<${child(ir.schema.stepOut ?? { k: "unknown" })}>`
				: child(ir.schema.ir);
		case "anyobject":
			return "object";
		case "number":
			return forFn
				? "number"
				: ir.divisor !== undefined
					? `number % ${ir.divisor}`
					: ir.int
						? "number % 1"
						: "number";
		case "lit":
			return typeof ir.v === "string" ? JSON.stringify(ir.v) : String(ir.v);
		case "array": {
			if (forFn && ir.el.k === "unknown") return "Array";
			const el = child(ir.el);
			const wrap = forFn ? el.includes(" | ") : ir.el.k === "union" || ir.el.k === "intersection";
			return `${wrap ? `(${el})` : el}[]`;
		}
		case "tuple": {
			const items = ir.prefix.map(item =>
				item.hasDefault
					? `${child(item.val)} = ${forFn ? String(item.def) : child({ k: "lit", v: item.def })}`
					: `${child(item.val)}${item.opt ? "?" : ""}`,
			);
			if (ir.variadic !== undefined)
				items.push(`...${forFn ? child({ k: "array", el: ir.variadic }) : `${child(ir.variadic)}[]`}`);
			items.push(...ir.postfix.map(child));
			return `[${items.join(", ")}]`;
		}
		case "object": {
			const props = ir.props.map(p => `${String(p.key)}${p.opt ? "?" : ""}: ${child(p.val)}`);
			if (!forFn) {
				if (ir.index !== undefined) props.unshift(`[string]: ${child(ir.index)}`);
				if (ir.symbolIndex !== undefined) props.unshift(`[symbol]: ${child(ir.symbolIndex)}`);
			}
			return `{ ${props.join(", ")} }`;
		}
		case "union": {
			const parts = ir.members.map(child);
			return (forFn ? parts : [...new Set(parts)]).join(" | ");
		}
		case "intersection":
			return ir.members.map(child).join(" & ");
		case "refine":
			return child(ir.base);
		case "morph":
			return `(In: ${child(ir.input)}) => ${forFn ? "To" : "Out"}<${child(ir.out ?? { k: "unknown" })}>`;
		case "instance":
			return ir.ctor.name || "object";
		default:
			return ir.k;
	}
}

export const expressionOf = (ir: IR): string => formatExpr(ir, false);

export function arkJsonOf(ir: IR, ancestors = new Set<IR>()): unknown {
	if (ancestors.has(ir)) return ir.k === "alias" ? { alias: ir.name } : { cyclic: ir.k };
	const next = new Set(ancestors).add(ir);
	const child = (node: IR): unknown => arkJsonOf(node, next);
	switch (ir.k) {
		case "alias":
			return child(ir.resolve());
		case "sub":
			return child(ir.schema.ir);
		case "lit":
			return { unit: ir.v === undefined ? "undefined" : typeof ir.v === "bigint" ? `${ir.v}n` : ir.v };
		case "null":
			return { unit: null };
		case "undefined":
			return { unit: "undefined" };
		case "boolean":
			return [{ unit: false }, { unit: true }];
		case "union":
		case "intersection":
			return ir.members.map(child);
		case "array":
			return { proto: "Array", sequence: child(ir.el) };
		case "tuple":
			return {
				proto: "Array",
				sequence: {
					prefix: ir.prefix.map(item => child(item.val)),
					...(ir.variadic === undefined ? {} : { variadic: child(ir.variadic) }),
					...(ir.postfix.length === 0 ? {} : { postfix: ir.postfix.map(child) }),
				},
			};
		case "object":
			return {
				domain: "object",
				required: ir.props.filter(p => !p.opt && !p.hasDefault).map(p => ({ key: p.key, value: child(p.val) })),
				optional: ir.props
					.filter(p => p.opt || p.hasDefault)
					.map(p => ({
						key: p.key,
						value: child(p.val),
						...(p.hasDefault
							? {
									default:
										p.defFactory && typeof p.def === "function" ? `$ark.${p.def.name || "default"}` : p.def,
								}
							: {}),
					})),
			};
		case "refine":
			return child(ir.base);
		case "morph":
			return { in: child(ir.input), ...(ir.out === undefined ? {} : { declaredOut: child(ir.out) }) };
		case "instance":
			return { proto: ir.ctor.name };
		case "anyobject":
			return { domain: "object" };
		default:
			return ir.k;
	}
}

function unionOf(members: IR[]): IR {
	const flattened = members.flatMap(m => (m.k === "union" ? m.members : [m]));
	return flattened.length === 1 ? flattened[0] : { k: "union", members: flattened };
}

export function requireObject(ir: IR, operation: string): ObjectIR {
	if (ir.k !== "object") throw new OmpTypeError(`${operation} requires an object schema`);
	return ir;
}

export function selectObjectProps(
	ir: IR,
	keys: readonly PropertyKey[],
	keepSelected: boolean,
	operation: string,
): ObjectIR {
	const object = requireObject(ir, operation);
	const selected = new Set(keys);
	for (const key of selected)
		if (!object.props.some(p => p.key === key)) throw new OmpTypeError(`key ${String(key)} does not exist`);
	return { ...object, props: object.props.filter(p => selected.has(p.key) === keepSelected) };
}

export function setObjectOptionality(ir: IR, optional: boolean, operation: string): ObjectIR {
	const object = requireObject(ir, operation);
	return { ...object, props: object.props.map(p => ({ ...p, opt: optional })) };
}

export const mergeObjectDefinition = (ir: IR, definition: unknown, resolve?: AliasResolver): ObjectIR =>
	mergeObjects(requireObject(ir, "merge"), requireObject(parseDef(definition, resolve), "merge"));

const acceptsDateIR = (ir: IR): boolean =>
	ir.k === "instance"
		? ir.ctor === Date
		: ir.k === "refine"
			? acceptsDateIR(ir.base)
			: ir.k === "union" && ir.members.every(acceptsDateIR);

export function selectNodes(root: IR, kind: string): readonly SelectedNode[] {
	const selected: SelectedNode[] = [];
	const seen = new Set<IR>();
	const visit = (node: IR): void => {
		if (seen.has(node)) return;
		seen.add(node);
		const nodeKind = node.k === "lit" ? "unit" : node.k;
		if (kind === nodeKind || kind === node.k)
			selected.push(node.k === "lit" ? { kind: nodeKind, node, unit: node.v } : { kind: nodeKind, node });
		visitChildren(node, visit);
	};
	visit(root);
	return selected;
}

export function withShallowExtras(ir: IR, extras: ObjectIR["extras"]): IR {
	if (ir.k === "object") return { ...ir, extras };
	if (ir.k === "union") return { ...ir, members: ir.members.map(m => withShallowExtras(m, extras)) };
	if (ir.k === "alias") return withShallowExtras(ir.resolve(), extras);
	throw new OmpTypeError("onUndeclaredKey requires an object schema");
}

export function withDeepExtras(ir: IR, extras: ObjectIR["extras"]): IR {
	const next = mapChildren(ir, child => withDeepExtras(child, extras));
	return next.k === "object" ? { ...next, extras } : next;
}

export const irEquals = (left: IR, right: IR): boolean => isSubtype(left, right) && isSubtype(right, left);

const boundOpt = (a: number | undefined, b: number | undefined, pickMax: boolean): number | undefined =>
	a === undefined ? b : b === undefined ? a : pickMax ? Math.max(a, b) : Math.min(a, b);

function intersectLengthBounds(
	a: { min?: number; max?: number },
	b: { min?: number; max?: number },
	kind: "string" | "array",
): { min: number | undefined; max: number | undefined } {
	const min = boundOpt(a.min, b.min, true);
	const max = boundOpt(a.max, b.max, false);
	if (min !== undefined && max !== undefined && min > max)
		throw new OmpTypeError(`${kind} length intersection is unsatisfiable`);
	return { min, max };
}

function hasDisjointStringTags(members: IR[]): boolean {
	const first = members[0];
	if (first?.k !== "object" || first.props.length === 0) return false;
	const key = first.props[0].key;
	const tags = new Set<string>();
	for (const member of members) {
		if (member.k !== "object") return false;
		const prop = member.props[0];
		if (prop === undefined || prop.key !== key || prop.opt) return false;
		const vals = prop.val.k === "union" && prop.val.members.length !== 0 ? prop.val.members : [prop.val];
		for (const tag of vals) {
			if (tag.k !== "lit" || typeof tag.v !== "string" || tags.has(tag.v)) return false;
			tags.add(tag.v);
		}
	}
	return true;
}

function keepUnionMember(member: IR, index: number, members: IR[]): boolean {
	if (members.length < 2 || hasMorph(member)) return true;
	for (let i = 0; i < members.length; i++) {
		if (i === index || hasMorph(members[i]) || !isSubtype(member, members[i])) continue;
		if (!isSubtype(members[i], member) || i < index) return false;
	}
	return true;
}

export interface GenericParameter {
	readonly name: string;
	readonly constraintDef?: unknown;
}

interface GenericMeta {
	readonly parameters: readonly GenericParameter[];
	instantiateIR(arguments_: readonly IR[]): IR;
}

const GENERIC_META = Symbol("omptype.generic");
interface RuntimeGeneric extends Generic {
	readonly [GENERIC_META]: GenericMeta;
}

export function validateGenericParameters(parameters: readonly GenericParameter[]): void {
	const names = new Set<string>();
	for (const p of parameters) {
		if (!/^[A-Za-z_$]\w*$/.test(p.name)) throw new OmpTypeError(`invalid generic parameter "${p.name}"`);
		if (names.has(p.name)) throw new OmpTypeError(`duplicate generic parameter "${p.name}"`);
		names.add(p.name);
	}
	if (parameters.length === 0) throw new OmpTypeError("generic declarations require at least one parameter");
}

export function parseGenericParameters(source: string): GenericParameter[] {
	const trimmed = source.trim();
	const body = trimmed.startsWith("<") && trimmed.endsWith(">") ? trimmed.slice(1, -1) : trimmed;
	const parts: string[] = [];
	let start = 0;
	let depth = 0;
	let quote = "";
	for (let i = 0; i < body.length; i++) {
		const ch = body[i];
		if (quote !== "") {
			if (ch === quote && body[i - 1] !== "\\") quote = "";
		} else if (ch === "'" || ch === '"' || ch === "`") quote = ch;
		else if (ch === "<" || ch === "(" || ch === "[") depth++;
		else if (ch === ">" || ch === ")" || ch === "]") depth = Math.max(0, depth - 1);
		else if (ch === "," && depth === 0) {
			parts.push(body.slice(start, i).trim());
			start = i + 1;
		}
	}
	parts.push(body.slice(start).trim());
	const params = parts.map(part => {
		const m = part.match(/^([A-Za-z_$]\w*)\s+extends\s+(.+)$/s);
		return m === null ? { name: part } : { name: m[1], constraintDef: m[2].trim() };
	});
	validateGenericParameters(params);
	return params;
}

function parseGenericDeclaration(source: string): { name: string; parameters: GenericParameter[] } | undefined {
	const m = source.trim().match(/^([A-Za-z_$]\w*)\s*(<.*>)$/s);
	return m === null ? undefined : { name: m[1], parameters: parseGenericParameters(m[2]) };
}

const isRuntimeGeneric = (value: unknown): value is RuntimeGeneric =>
	typeof value === "function" && GENERIC_META in value;

const isTypeValue = (value: unknown): value is InternalType =>
	(typeof value === "function" || (typeof value === "object" && value !== null)) && IR_BRAND in value;

function resolveAlias(ir: IR): IR {
	const seen = new Set<IR>();
	let cur = ir;
	while (cur.k === "alias" && !seen.has(cur)) {
		seen.add(cur);
		cur = cur.resolve();
	}
	return cur;
}

function sameUnionMember(left: IR, right: IR): boolean {
	const a = resolveAlias(left);
	const b = resolveAlias(right);
	if (a.k === "lit" && b.k === "lit") return Object.is(a.v, b.v);
	return a.k === b.k && (SIMPLE_KINDS.has(a.k) || a.k === "unknown" || a.k === "never");
}

const kIntersections = Symbol("omptype.intersections");
interface AliasIntersections {
	[kIntersections]?: WeakMap<IR, IR>;
}

const MODULE_SCOPE = Symbol("omptype.moduleScope");
interface RuntimeModule extends Record<string, BaseType | RuntimeModule> {
	readonly [MODULE_SCOPE]: TypeScope;
}
const isRuntimeModule = (value: unknown): value is RuntimeModule =>
	typeof value === "object" && value !== null && MODULE_SCOPE in value;

interface MatchBranch {
	readonly definition: unknown;
	readonly schema: BaseType;
	readonly resolve: (input: unknown, ...args: readonly unknown[]) => unknown;
}
interface MatchState {
	readonly parse: (definition: unknown) => BaseType;
	readonly branches: readonly MatchBranch[];
	readonly input?: BaseType;
	readonly key?: PropertyKey;
}

function caseResolver(value: unknown): (input: unknown, ...args: readonly unknown[]) => unknown {
	if (typeof value !== "function") throw new OmpTypeError("match case values must be functions");
	return (input, ...args) => Reflect.apply(value, undefined, [input, ...args]);
}

function normalizeFnParameter(definition: unknown): unknown {
	if (typeof definition !== "string") return definition;
	const opt = definition.match(/^(.*[^\s])\?$/);
	if (opt) return [opt[1], "?"];
	const def = definition.match(/^(.*?)\s*=\s*(.+)$/);
	if (!def) return definition;
	const src = def[2];
	const val =
		src === "true"
			? true
			: src === "false"
				? false
				: src === "null"
					? null
					: Number.isNaN(Number(src))
						? src
						: Number(src);
	return [def[1], "=", val];
}

let rt!: TypeRuntime;
export function initArkExtras(runtime: TypeRuntime): void {
	rt = runtime;
}

function intersectTupleWithArray(tuple: TupleIR, array: Extract<IR, { k: "array" }>): IR {
	if (array.min !== undefined || array.max !== undefined) return { k: "intersection", members: [tuple, array] };
	return {
		...tuple,
		prefix: tuple.prefix.map(item => ({ ...item, val: intersect(item.val, array.el) })),
		variadic: tuple.variadic === undefined ? undefined : intersect(tuple.variadic, array.el),
		postfix: tuple.postfix.map(item => intersect(item, array.el)),
	};
}

function intersectTuples(left: TupleIR, right: TupleIR): IR {
	if (
		left.postfix.length !== 0 ||
		right.postfix.length !== 0 ||
		left.prefix.some(i => i.hasDefault) ||
		right.prefix.some(i => i.hasDefault)
	) {
		return { k: "intersection", members: [left, right] };
	}
	const min = Math.max(left.prefix.filter(i => !i.opt).length, right.prefix.filter(i => !i.opt).length);
	const leftMax = left.variadic === undefined ? left.prefix.length : Infinity;
	const rightMax = right.variadic === undefined ? right.prefix.length : Infinity;
	const max = Math.min(leftMax, rightMax);
	if (min > max) throw new OmpTypeError("tuple length intersection is unsatisfiable");
	const prefixLen = Number.isFinite(max) ? max : Math.max(left.prefix.length, right.prefix.length);
	const prefix: TupleIR["prefix"] = [];
	for (let i = 0; i < prefixLen; i++) {
		const li = left.prefix[i];
		const ri = right.prefix[i];
		const ln = li?.val ?? left.variadic;
		const rn = ri?.val ?? right.variadic;
		if (ln === undefined || rn === undefined) break;
		const required = (li !== undefined && !li.opt) || (ri !== undefined && !ri.opt);
		try {
			prefix.push({ val: intersect(ln, rn), opt: !required });
		} catch (error) {
			if (required || !(error instanceof OmpTypeError)) throw error;
			break;
		}
	}
	const variadic =
		leftMax === Infinity && rightMax === Infinity ? intersect(left.variadic!, right.variadic!) : undefined;
	return { k: "tuple", prefix, variadic, postfix: [] };
}

export function intersect(a: IR, b: IR): IR {
	if (a.k === "alias" || b.k === "alias") {
		// Defer through a lazy alias so cyclic references terminate on revisit.
		const cache = ((a as IR & AliasIntersections)[kIntersections] ??= new WeakMap<IR, IR>());
		const existing = cache.get(b);
		if (existing !== undefined) return existing;
		let resolved: IR | undefined;
		const ref: IR = {
			k: "alias",
			name: a.k === "alias" ? a.name : b.k === "alias" ? b.name : "intersection",
			resolve: () =>
				(resolved ??= intersectResolved(a.k === "alias" ? a.resolve() : a, b.k === "alias" ? b.resolve() : b)),
		};
		cache.set(b, ref);
		return ref;
	}
	return intersectResolved(a, b);
}

function intersectResolved(a: IR, b: IR): IR {
	if (a.k === "never" || b.k === "never") throw new OmpTypeError("intersection with never is unsatisfiable");
	if (a.k === "unknown") return b;
	if (b.k === "unknown" || a === b) return a;
	if (a.k === "morph" && b.k === "morph") {
		if (a.fn !== b.fn || a.out !== b.out) throw new OmpTypeError("intersection of distinct morphs is indeterminate");
		return { ...a, input: intersect(a.input, b.input) };
	}
	if (a.k === "morph") return { ...a, input: intersect(a.input, b) };
	if (b.k === "morph") return { ...b, input: intersect(a, b.input) };
	if (a.k === "sub" && a.schema.hasSteps) {
		if (b.k === "sub" && b.schema.hasSteps) {
			if (a.schema === b.schema) return a;
			throw new OmpTypeError("intersection of distinct morphs is indeterminate");
		}
		const schema = a.schema as InternalType;
		return embed(rt.makeType(intersect(schema.ir, b), rt.stepsOf(schema), rt.metaOf(schema)));
	}
	if (b.k === "sub" && b.schema.hasSteps) return intersect(b, a);
	if (a.k === "union" || b.k === "union") {
		const [union, other] = a.k === "union" ? [a, b] : [b as Extract<IR, { k: "union" }>, a];
		const members: IR[] = [];
		for (const branch of union.members) {
			try {
				members.push(intersect(branch, other));
			} catch (error) {
				if (!(error instanceof OmpTypeError)) throw error;
			}
		}
		if (members.length === 0) throw new OmpTypeError("intersection has no satisfiable branches");
		return members.length === 1 ? members[0] : { k: "union", members };
	}
	if (a.k === "lit") {
		if (walk(b, a.v) instanceof OmpErrors) throw new OmpTypeError("literal is excluded by the intersection");
		return a;
	}
	if (b.k === "lit") return intersect(b, a);
	if (a.k === "object" && b.k === "object") {
		const props = [...a.props];
		for (const bp of b.props) {
			const idx = props.findIndex(p => p.key === bp.key);
			if (idx < 0) props.push(bp);
			else {
				const ap = props[idx];
				const required = (!ap.opt && !ap.hasDefault) || (!bp.opt && !bp.hasDefault);
				if (ap.hasDefault && bp.hasDefault && !Object.is(ap.def, bp.def))
					throw new OmpTypeError(
						`ParseError: Invalid intersection of default values ${String(ap.def)} & ${String(bp.def)}`,
					);
				const d = required ? undefined : ap.hasDefault ? ap : bp.hasDefault ? bp : undefined;
				props[idx] = {
					key: ap.key,
					opt: ap.opt && bp.opt,
					val: intersect(ap.val, bp.val),
					...(d ? { def: d.def, defFactory: d.defFactory, hasDefault: true, defValidated: d.defValidated } : {}),
				};
			}
		}
		const extras =
			a.extras === "reject" || b.extras === "reject"
				? "reject"
				: a.extras === "delete" || b.extras === "delete"
					? "delete"
					: "keep";
		return {
			k: "object",
			props,
			index: a.index && b.index ? intersect(a.index, b.index) : (a.index ?? b.index),
			extras,
		};
	}
	if (a.k === "string" && b.k === "string")
		return { k: "string", ...intersectLengthBounds(a, b, "string"), url: a.url || b.url };
	if (a.k === "number" && b.k === "number") {
		const min = boundOpt(a.min, b.min, true);
		const max = boundOpt(a.max, b.max, false);
		const xmin = min !== undefined && ((a.min === min && a.xmin === true) || (b.min === min && b.xmin === true));
		const xmax = max !== undefined && ((a.max === max && a.xmax === true) || (b.max === max && b.xmax === true));
		if (min !== undefined && max !== undefined && (min > max || (min === max && (xmin || xmax))))
			throw new OmpTypeError("numeric range intersection is unsatisfiable");
		if (a.divisor !== undefined && b.divisor !== undefined && a.divisor !== b.divisor)
			return { k: "intersection", members: [a, b] };
		return { k: "number", int: a.int || b.int, divisor: a.divisor ?? b.divisor, min, max, xmin, xmax };
	}
	if (a.k === "array" && b.k === "array")
		return { k: "array", el: intersect(a.el, b.el), ...intersectLengthBounds(a, b, "array") };
	if (a.k === "tuple" && b.k === "tuple") return intersectTuples(a, b);
	if (a.k === "tuple" && b.k === "array") return intersectTupleWithArray(a, b);
	if (a.k === "array" && b.k === "tuple") return intersectTupleWithArray(b, a);
	if (a.k === "instance" && b.k === "instance") {
		if (a.ctor === b.ctor || a.ctor.prototype instanceof b.ctor) return a;
		if (b.ctor.prototype instanceof a.ctor) return b;
		throw new OmpTypeError(`intersection of ${a.expected} and ${b.expected} is unsatisfiable`);
	}
	if (a.k === b.k && SIMPLE_KINDS.has(a.k)) return a;
	if (
		(a.k === "object" && (b.k === "array" || b.k === "tuple")) ||
		(b.k === "object" && (a.k === "array" || a.k === "tuple"))
	)
		return { k: "intersection", members: [a, b] };
	const ld = domainOf(a);
	const rd = domainOf(b);
	if (ld !== undefined && rd !== undefined && ld !== rd)
		throw new OmpTypeError(`intersection of ${ld} and ${rd} is unsatisfiable`);
	if (a.k === "anyobject" && rd === "object") return b;
	if (b.k === "anyobject" && ld === "object") return a;
	return {
		k: "intersection",
		members: [...(a.k === "intersection" ? a.members : [a]), ...(b.k === "intersection" ? b.members : [b])],
	};
}

export function normalizeIR(ir: IR): IR {
	if (ir.k === "intersection") {
		const members = ir.members.map(normalizeIR);
		return members.length === 0 ? { k: "unknown" } : members.slice(1).reduce(intersect, members[0]);
	}
	if (ir.k === "union") {
		if (isSimpleIR(ir)) return ir;
		const members: IR[] = [];
		let changed = false;
		for (const orig of ir.members) {
			const m = normalizeIR(orig);
			changed ||= m !== orig;
			if (m.k === "union") {
				members.push(...m.members);
				changed = true;
			} else if (m.k === "never") changed = true;
			else if (m.k === "unknown") return { k: "unknown" };
			else members.push(m);
		}
		let pruned: IR[];
		if (
			members.every(
				(m): m is Extract<IR, { k: "lit" }> =>
					m.k === "lit" && (m.v === null || (typeof m.v !== "object" && typeof m.v !== "function")),
			)
		) {
			pruned = [];
			const values = new Set<unknown>();
			for (const m of members) {
				if (!Number.isNaN(m.v) && values.has(m.v)) changed = true;
				else {
					values.add(m.v);
					pruned.push(m);
				}
			}
		} else {
			pruned = hasDisjointStringTags(members) ? members : members.filter(keepUnionMember);
		}
		if (pruned.length === 0) return { k: "never" };
		if (pruned.length === 1) return pruned[0];
		if (pruned.length === 2 && pruned.every(m => m.k === "lit" && typeof m.v === "boolean")) return { k: "boolean" };
		return !changed && pruned.length === ir.members.length && !pruned.some(m => m.k === "alias")
			? ir
			: { ...ir, members: pruned };
	}
	return mapChildren(ir, normalizeIR, true);
}

function morphIdentities(ir: IR, identities: unknown[] = [], seen = new Set<IR>()): unknown[] {
	if (seen.has(ir)) return identities;
	seen.add(ir);
	if (ir.k === "morph") {
		identities.push(
			ir.out === undefined
				? ir.fn
				: `declared:${expressionOf(projectIO(ir.input, "in"))}=>${expressionOf(projectIO(ir.out, "out"))}`,
		);
	} else if (ir.k === "sub") {
		for (const step of rt.stepsOf(ir.schema as InternalType)) if (step.kind === "pipe") identities.push(step.fn);
	} else if (ir.k === "object" && ir.extras === "delete") {
		identities.push(ir);
	}
	visitChildren(ir, child => morphIdentities(child, identities, seen));
	return identities;
}

export function assertDeterminateMorphUnions(ir: IR, seen = new Set<IR>()): void {
	if (seen.has(ir)) return;
	seen.add(ir);
	if (ir.k === "union") {
		for (let i = 0; i < ir.members.length; i++) {
			const left = ir.members[i];
			const leftMorphs = morphIdentities(left);
			for (let j = i + 1; j < ir.members.length; j++) {
				const right = ir.members[j];
				const rightMorphs = morphIdentities(right);
				if (leftMorphs.length === 0 && rightMorphs.length === 0) continue;
				if (leftMorphs.length === rightMorphs.length && leftMorphs.every((id, k) => id === rightMorphs[k]))
					continue;
				const li = resolveAlias(projectIO(left, "in"));
				const ri = resolveAlias(projectIO(right, "in"));
				if (li.k === "object" && ri.k === "object") {
					const lKeys = new Set(li.props.map(p => p.key));
					const rKeys = new Set(ri.props.map(p => p.key));
					if (
						(li.extras === "reject" && ri.props.some(p => !p.opt && !p.hasDefault && !lKeys.has(p.key))) ||
						(ri.extras === "reject" && li.props.some(p => !p.opt && !p.hasDefault && !rKeys.has(p.key)))
					)
						continue;
				}
				try {
					intersect(li, ri);
				} catch (error) {
					if (error instanceof OmpTypeError) continue;
					throw error;
				}
				throw new OmpTypeError("an unordered union with overlapping morph inputs is indeterminate");
			}
		}
	}
	visitChildren(ir, child => assertDeterminateMorphUnions(child, seen));
}

export function getPathIR(ir: IR, requestedKey: unknown): IR {
	let key = requestedKey;
	if (isTypeValue(key)) {
		if (key.ir.k === "symbol") key = Symbol.for("omptype.index");
		else if ((key as unknown) === rt.type.arrayIndex) key = 0;
		else
			throw new OmpTypeError(
				`${key.expression} is not allowed as an array or object index; use a concrete property key`,
			);
	}
	if (typeof key !== "string" && typeof key !== "number" && typeof key !== "symbol")
		throw new OmpTypeError("get keys must be strings, numbers, or symbols");
	if (ir.k === "alias") return getPathIR(ir.resolve(), key);
	if (ir.k === "sub") return getPathIR(ir.schema.ir, key);
	if (ir.k === "union") return unionOf(ir.members.map(m => getPathIR(m, key)));
	if (ir.k === "array" || ir.k === "tuple") {
		const idx = typeof key === "number" ? key : typeof key === "string" && /^\d+$/.test(key) ? Number(key) : -1;
		if (!Number.isSafeInteger(idx) || idx < 0) throw new OmpTypeError(`key ${String(key)} is not declared`);
		if (ir.k === "array") return unionOf([ir.el, { k: "undefined" }]);
		if (idx < ir.prefix.length) {
			const item = ir.prefix[idx];
			return item.opt ? unionOf([{ k: "undefined" }, item.val]) : item.val;
		}
		if (ir.variadic === undefined) throw new OmpTypeError(`key ${String(key)} is not declared`);
		return unionOf([{ k: "undefined" }, ir.variadic, ...ir.postfix]);
	}
	if (ir.k === "undefined") return ir;
	if (ir.k !== "object") throw new OmpTypeError("get requires an object schema");
	const matches: IR[] = [];
	const prop = ir.props.find(c => c.key === String(key));
	if (prop !== undefined) matches.push(prop.val);
	if (typeof key === "string") {
		if (ir.index !== undefined) matches.push(ir.index);
		for (const p of ir.patternIndexes ?? []) if (!(walk(p.key, key) instanceof OmpErrors)) matches.push(p.val);
	} else if (typeof key === "symbol" && ir.symbolIndex !== undefined) matches.push(ir.symbolIndex);
	if (matches.length === 0) throw new OmpTypeError(`key ${String(key)} is not declared`);
	const value = matches.reduce((l, r) => intersect(l, r));
	return prop !== undefined && !prop.opt ? value : unionOf([value, { k: "undefined" }]);
}

export function propertyFromIR(prop: PropIR): TypeProperty {
	return {
		kind: prop.opt ? "optional" : "required",
		key: prop.key,
		value: rt.makeType(prop.val, rt.EMPTY_STEPS, rt.EMPTY_META) as unknown as FluentType<unknown>,
		...(prop.hasDefault ? { default: prop.def } : {}),
		meta: {},
	};
}

export function propertyToIR(property: TypeProperty): PropIR {
	if (property.kind !== "required" && property.kind !== "optional")
		throw new OmpTypeError(`mapped property ${String(property.key)} has invalid kind`);
	if (!(IR_BRAND in property.value))
		throw new OmpTypeError(`mapped property ${String(property.key)} must contain a schema value`);
	return {
		key: property.key,
		opt: property.kind === "optional",
		val: embed(property.value),
		...(Object.hasOwn(property, "default")
			? { def: property.default, defFactory: typeof property.default === "function", hasDefault: true }
			: {}),
	};
}

export function dateRefinement(
	schema: InternalType,
	timestamp: number,
	relation: string,
	predicate: (value: number) => boolean,
): InternalType {
	if (!Number.isFinite(timestamp)) throw new OmpTypeError("date bound must be valid");
	if (!acceptsDateIR(schema.ir)) throw new OmpTypeError("date bounds require a Date type");
	const bound = new Date(timestamp);
	return rt.makeType(
		{
			k: "refine",
			base: schema.ir,
			pred: value => value instanceof Date && predicate(value.valueOf()),
			expected: `a Date ${relation} ${bound.toISOString()}`,
			json: relation.includes("after") ? { minimum: bound.toISOString() } : { maximum: bound.toISOString() },
		},
		rt.stepsOf(schema),
		rt.metaOf(schema),
	);
}

function genericBodyIR(
	parameters: readonly GenericParameter[],
	definition: unknown,
	args: readonly IR[],
	outer?: AliasResolver,
): IR {
	const byName = new Map(parameters.map((p, i) => [p.name, args[i]]));
	const resolve = Object.assign((name: string) => byName.get(name) ?? outer?.(name), {
		hasGeneric: outer?.hasGeneric,
		generic: outer?.generic,
	}) as AliasResolver;
	const body =
		typeof definition === "function" && !(IR_BRAND in definition)
			? definition(
					Object.fromEntries(
						parameters.map((p, i) => [
							p.name,
							rt.makeType(args[i], rt.EMPTY_STEPS, rt.EMPTY_META) as unknown as BaseType,
						]),
					) as unknown as GenericArguments,
				)
			: definition;
	return parseDef(body, resolve);
}

export function createRuntimeGeneric(
	parameters: readonly GenericParameter[],
	definition: unknown,
	outer?: AliasResolver,
	validateBody = true,
): RuntimeGeneric {
	const constraintResolve = Object.assign((name: string) => outer?.(name), {
		hasGeneric: outer?.hasGeneric,
		generic: outer?.generic,
	}) as AliasResolver;
	validateGenericParameters(parameters);
	if (validateBody) {
		const placeholders = parameters.map(p =>
			p.constraintDef === undefined ? ({ k: "unknown" } as IR) : parseDef(p.constraintDef, constraintResolve),
		);
		genericBodyIR(parameters, definition, placeholders, outer);
	}
	const meta: GenericMeta = {
		parameters,
		instantiateIR(args) {
			if (args.length !== parameters.length)
				throw new OmpTypeError(`generic expects ${parameters.length} arguments (received ${args.length})`);
			for (let i = 0; i < parameters.length; i++) {
				const c = parameters[i].constraintDef;
				if (c !== undefined && !isSubtype(args[i], parseDef(c, constraintResolve)))
					throw new OmpTypeError(`${parameters[i].name} must be assignable to its constraint`);
			}
			return genericBodyIR(parameters, definition, args, outer);
		},
	};
	const generic = Object.assign(
		(...args: readonly unknown[]) =>
			rt.makeType(meta.instantiateIR(args.map(a => rt.parseRootDef(a, outer))), rt.EMPTY_STEPS, rt.EMPTY_META),
		{ [GENERIC_META]: meta },
	);
	return Object.defineProperty(generic, GENERIC_META, { value: meta });
}

function publicMatcher<input, output>(
	state: MatchState,
	fallback: MatchDefault<input, output>,
): Matcher<input, output> {
	const fallbackResolver = typeof fallback === "function" ? caseResolver(fallback) : undefined;
	let casesSchema: BaseType;
	if (state.key === undefined || state.branches.length === 0) {
		const members = state.branches.map(b => b.schema.ir);
		const casesIR: IR =
			members.length === 0 ? { k: "never" } : members.length === 1 ? members[0] : { k: "union", members };
		casesSchema =
			state.key === undefined
				? (rt.makeType(casesIR, rt.EMPTY_STEPS, rt.EMPTY_META) as unknown as BaseType)
				: state.parse({ [state.key]: "never" });
	} else {
		const first = state.branches[0].schema.ir;
		if (first.k !== "object") throw new OmpTypeError("match.at cases must define object schemas");
		const propertyKey = String(state.key);
		const values = state.branches.map(branch => {
			if (branch.schema.ir.k !== "object") throw new OmpTypeError("match.at cases must define object schemas");
			const prop = branch.schema.ir.props.find(c => c.key === propertyKey);
			if (prop === undefined) throw new OmpTypeError(`match.at case is missing ${propertyKey}`);
			return prop.val;
		});
		const value = values.length === 1 ? values[0] : { k: "union" as const, members: values };
		casesSchema = rt.makeType(
			{ ...first, props: first.props.map(p => (p.key === propertyKey ? { ...p, val: value } : p)) },
			rt.EMPTY_STEPS,
			rt.EMPTY_META,
		) as unknown as BaseType;
	}
	const execute = (input: unknown, args: readonly unknown[]): unknown => {
		let matchedInput = input;
		if (state.input !== undefined) {
			const validated = state.input.run(input);
			if (validated instanceof OmpErrors) return validated;
			matchedInput = validated;
		}
		for (const branch of state.branches) {
			const matched = branch.schema.run(matchedInput);
			if (!(matched instanceof OmpErrors)) return branch.resolve(matched, ...args);
		}
		return fallbackResolver !== undefined ? fallbackResolver(matchedInput, ...args) : casesSchema.run(matchedInput);
	};
	const schema = rt.makeType({ k: "unknown" }, [{ kind: "pipe", fn: input => execute(input, []) }], rt.EMPTY_META);
	const callable = ((value: unknown, ...args: readonly unknown[]): unknown => {
		const result = execute(value, args);
		if ((fallback === "assert" || fallback === "never") && result instanceof OmpErrors)
			throw new TraversalError(result);
		return result;
	}) as unknown as InternalType;
	Object.setPrototypeOf(Object.assign(callable, schema), rt.typeMethods);
	return callable as unknown as Matcher<input, output>;
}

function addMatchCases(state: MatchState, cases: Record<PropertyKey, unknown>): MatchParser {
	const branches = [...state.branches];
	let fallback: MatchDefault | undefined;
	for (const rawDef of Reflect.ownKeys(cases)) {
		const value = Reflect.get(cases, rawDef);
		if (rawDef === "default") {
			if (value !== "assert" && value !== "never" && value !== "reject" && typeof value !== "function")
				throw new OmpTypeError('match default must be "assert", "never", "reject" or a function');
			fallback = value as MatchDefault;
			continue;
		}
		const definition = typeof rawDef === "symbol" ? rawDef : String(rawDef);
		branches.push({
			definition,
			schema: state.parse(state.key === undefined ? definition : { [state.key]: definition }),
			resolve: caseResolver(value),
		});
	}
	const next = { ...state, branches };
	return fallback === undefined ? createMatchParser(next) : (publicMatcher(next, fallback) as unknown as MatchParser);
}

export function createMatchParser(state: MatchState): MatchParser {
	const parser = ((cases: Record<PropertyKey, unknown>) => addMatchCases(state, cases)) as MatchParser;
	parser.case = (definition, resolver) =>
		createMatchParser({
			...state,
			branches: [
				...state.branches,
				{
					definition,
					schema: state.parse(state.key === undefined ? definition : { [state.key]: definition }),
					resolve: caseResolver(resolver),
				},
			],
		});
	parser.match = cases => addMatchCases(state, cases);
	parser.default = fallback => publicMatcher(state, fallback);
	parser.at = ((key: PropertyKey, cases?: Record<PropertyKey, unknown>) => {
		if (state.key !== undefined) throw new OmpTypeError("match.at may only be specified once");
		const next = createMatchParser({ ...state, key });
		return cases === undefined ? next : next.match(cases);
	}) as MatchParser["at"];
	parser.strings = cases => {
		if (state.key === undefined) throw new OmpTypeError("match.strings requires match.at(key)");
		const defs: Record<PropertyKey, unknown> = {};
		for (const key of Reflect.ownKeys(cases))
			defs[key === "default" ? key : JSON.stringify(String(key))] = Reflect.get(cases, key);
		return addMatchCases(state, defs);
	};
	parser.in = (...args: unknown[]) => {
		if (state.input !== undefined) throw new OmpTypeError("match.in may only be specified once");
		return createMatchParser({ ...state, ...(args.length === 0 ? {} : { input: state.parse(args[0]) }) });
	};
	return parser;
}

export function makeFn(resolve?: AliasResolver): FnParser {
	function parser(...definitions: readonly unknown[]): unknown {
		const marker = definitions.indexOf(":");
		if (marker !== -1 && (marker !== definitions.length - 2 || definitions.lastIndexOf(":") !== marker))
			throw new OmpTypeError(
				'":" must be followed by exactly one return type e.g:\nfn("string", ":", "number")(s => s.length)',
			);
		const spreads = definitions.flatMap((d, i) => (d === "..." ? [i] : []));
		if (spreads.length > 1) {
			const second = definitions[spreads[1] + 1];
			if (Array.isArray(second) && second.some(e => typeof e === "string" && (e.endsWith("?") || e.includes("="))))
				throw new OmpTypeError("An optional element may not follow a variadic element");
			throw new OmpTypeError("A tuple may have at most one variadic element");
		}
		if (
			spreads.length === 1 &&
			spreads[0] + 2 < (marker === -1 ? definitions.length : marker) &&
			definitions.slice(0, spreads[0]).some(e => typeof e === "string" && (e.endsWith("?") || /\s=\s/.test(e)))
		) {
			throw new OmpTypeError("A postfix required element cannot follow an optional or defaultable element");
		}
		const paramDefs = (marker === -1 ? definitions : definitions.slice(0, marker)).map(normalizeFnParameter);
		const params = rt.makeType(parseDef(paramDefs, resolve), rt.EMPTY_STEPS, rt.EMPTY_META);
		const returns = rt.makeType(
			marker === -1 ? { k: "unknown" } : parseDef(definitions[marker + 1], resolve),
			rt.EMPTY_STEPS,
			rt.EMPTY_META,
		);
		const expression = `(${formatExpr(params.ir, true).slice(1, -1)}) => ${formatExpr(returns.ir, true)}`;
		return (implementation: (...args: readonly unknown[]) => unknown) => {
			if (typeof implementation !== "function") throw new OmpTypeError("type.fn requires a function implementation");
			const typed = ((...args: readonly unknown[]): unknown =>
				returns.assert(Reflect.apply(implementation, undefined, params.assert(args) as readonly unknown[]))).bind(
				undefined,
			) as TypedFunction<readonly unknown[], unknown>;
			return Object.defineProperties(typed, {
				name: { value: `bound typed ${implementation.name}`, configurable: true },
				raw: { value: implementation, enumerable: true },
				params: { value: params, enumerable: true },
				returns: { value: returns, enumerable: true },
				expression: { value: expression, enumerable: true },
			});
		};
	}
	return Object.assign(parser, { raw: parser }) as unknown as FnParser;
}

export function buildOr(definitions: readonly unknown[], resolve?: AliasResolver): InternalType {
	const members: IR[] = [];
	const add = (candidate: IR): boolean => {
		const resolved = resolveAlias(candidate);
		if (resolved.k === "unknown") {
			members.splice(0, members.length, resolved);
			return false;
		}
		if (resolved.k === "never") return true;
		if (resolved.k === "union") return resolved.members.every(add);
		if (!members.some(m => sameUnionMember(m, candidate))) members.push(candidate);
		return true;
	};
	for (const def of definitions) if (!add(parseDef(def, resolve))) break;
	return rt.makeType(
		members.length === 0 ? { k: "never" } : members.length === 1 ? members[0] : { k: "union", members },
		rt.EMPTY_STEPS,
		rt.EMPTY_META,
	);
}

export function buildAnd(definitions: readonly unknown[], resolve?: AliasResolver): InternalType {
	if (definitions.length === 0) return rt.makeType({ k: "unknown" }, rt.EMPTY_STEPS, rt.EMPTY_META);
	let ir = parseDef(definitions[0], resolve);
	for (let i = 1; i < definitions.length; i++) ir = intersect(ir, parseDef(definitions[i], resolve));
	return rt.makeType(ir, rt.EMPTY_STEPS, rt.EMPTY_META);
}

export function buildMerge(definitions: readonly unknown[], resolve?: AliasResolver): InternalType {
	if (definitions.length === 0) return rt.makeType({ k: "anyobject" }, rt.EMPTY_STEPS, rt.EMPTY_META);
	const reqObj = (def: unknown): ObjectIR => requireObject(resolveAlias(parseDef(def, resolve)), "merge");
	let obj = reqObj(definitions[0]);
	for (let i = 1; i < definitions.length; i++) obj = mergeObjects(obj, reqObj(definitions[i]));
	return rt.makeType(obj, rt.EMPTY_STEPS, rt.EMPTY_META);
}

export function buildPipe(definitions: readonly unknown[], resolve?: AliasResolver): InternalType {
	if (definitions.length === 0) return rt.makeType({ k: "unknown" }, rt.EMPTY_STEPS, rt.EMPTY_META);
	const toStep = (def: unknown) =>
		(typeof def === "function" && !isTypeValue(def)) || isTypeValue(def)
			? def
			: rt.makeType(parseDef(def, resolve), rt.EMPTY_STEPS, rt.EMPTY_META);
	const first = definitions[0];
	let schema =
		typeof first === "function" && !isTypeValue(first)
			? rt.appendPipes(rt.makeType({ k: "unknown" }, rt.EMPTY_STEPS, rt.EMPTY_META), [first], false, true)
			: (toStep(first) as InternalType);
	for (let i = 1; i < definitions.length; i++) schema = rt.appendPipes(schema, [toStep(definitions[i])], false, true);
	return schema;
}

const parsedKeyword = <parsed>(name: string): ParsedStringKeyword<parsed> =>
	Object.assign(rt.keywordSchema<string>(name), { parse: rt.keywordSchema<parsed, string>(`${name}.parse`) });

const preformattedKeyword = (name: string): PreformattedKeyword =>
	Object.assign(rt.keywordSchema<string, string>(name), { preformatted: rt.keywordSchema(`${name}.preformatted`) });

export function buildStringKeyword(): StringKeyword {
	const kw = rt.keywordSchema;
	const mapKeys = <T>(prefix: string, keys: readonly string[], fn: (n: string) => T) =>
		Object.fromEntries(keys.map(k => [k, fn(`${prefix}.${k}`)]));
	return Object.defineProperties(
		rt.makeType({ k: "string" }, rt.EMPTY_STEPS, rt.EMPTY_META),
		Object.getOwnPropertyDescriptors({
			...mapKeys("string", ["alpha", "alphanumeric", "creditCard", "digits", "email", "hex", "regex", "semver"], kw),
			...mapKeys("string", ["capitalize", "lower", "trim", "upper"], preformattedKeyword),
			base64: Object.assign(kw("string.base64"), { url: kw("string.base64.url") }) as unknown as Base64Keyword,
			date: Object.assign(
				parsedKeyword<Date>("string.date"),
				mapKeys("string.date", ["iso", "epoch"], n => parsedKeyword<Date>(n)),
			) as unknown as DateStringKeyword,
			integer: parsedKeyword<number>("string.integer"),
			ip: Object.assign(kw("string.ip"), mapKeys("string.ip", ["v4", "v6"], kw)) as unknown as IpKeyword,
			json: parsedKeyword<unknown>("string.json"),
			normalize: Object.assign(rt.keywordSchema<string, string>("string.normalize"), {
				preformatted: kw("string.normalize.NFC.preformatted"),
				...mapKeys("string.normalize", ["NFC", "NFD", "NFKC", "NFKD"], preformattedKeyword),
			}) as NormalizeKeyword,
			numeric: parsedKeyword<number>("string.numeric"),
			url: parsedKeyword<URL>("string.url"),
			uuid: Object.assign(
				kw("string.uuid"),
				mapKeys("string.uuid", ["v1", "v2", "v3", "v4", "v5", "v6", "v7", "v8"], kw),
			) as unknown as UuidKeyword,
		}),
	) as unknown as StringKeyword;
}

export function buildKeywordsNamespace(): TypeKeywordsNamespace {
	const kw = rt.keywordSchema;
	const wrap = (ir: IR) => rt.makeType(ir, rt.EMPTY_STEPS, rt.EMPTY_META) as never;
	return {
		number: { integer: rt.type.number.integer },
		Map: kw<Map<unknown, unknown>>("Map"),
		Set: kw<Set<unknown>>("Set"),
		RegExp: kw<RegExp>("RegExp"),
		File: kw<File>("File"),
		Error: kw<Error>("Error"),
		Function: kw<Function>("Function"),
		Array: {
			liftFrom(definition) {
				const el = parseDef(definition);
				const array: IR = { k: "array", el, desc: "an object" };
				return wrap({
					k: "morph",
					input: { k: "union", members: [el, array] },
					fn: value => (globalThis.Array.isArray(value) ? value : [value]),
					out: array,
				});
			},
		},
		Record(key, value) {
			const keyIR = parseDef(key);
			if (keyIR.k !== "string" && keyIR.k !== "symbol")
				throw new OmpTypeError("Record key must be assignable to string or symbol");
			const valueIR = parseDef(value);
			return wrap(
				keyIR.k === "symbol"
					? { k: "object", props: [], symbolIndex: valueIR, extras: "keep" }
					: { k: "object", props: [], index: valueIR, extras: "keep" },
			);
		},
		Partial: def => wrap(setObjectOptionality(parseDef(def), true, "partial")),
		Required: def => wrap(setObjectOptionality(parseDef(def), false, "required")),
		Pick: (def, ...keys) => wrap(selectObjectProps(parseDef(def), keys, true, "pick")),
		Omit: (def, ...keys) => wrap(selectObjectProps(parseDef(def), keys, false, "omit")),
		Merge: (left, right) => wrap(mergeObjectDefinition(parseDef(left), right)),
		object: {
			json: Object.defineProperties(kw<unknown>("object.json"), {
				stringify: { value: kw<string, unknown>("object.json.stringify"), enumerable: true },
			}) as FluentType<unknown> & { readonly stringify: FluentType<string, unknown> },
		},
		unknown: { any: kw<unknown>("unknown.any") },
	};
}

export function buildScope(aliases: Record<string, unknown>, options?: ScopeOptions): TypeScope {
	interface ScopeAlias {
		readonly name: string;
		readonly sourceName: string;
		readonly private: boolean;
		readonly genericParameters?: readonly GenericParameter[];
		definition: unknown;
		generic?: RuntimeGeneric;
		materialized: boolean;
	}
	const scopeMeta: TypeMeta = options?.clone === undefined ? rt.EMPTY_META : { clone: options.clone };
	const withScopeConfig = (ir: IR): IR =>
		options?.divisor === undefined ? ir : configureSelected(ir, options.divisor, { kind: "divisor" });
	const entries = new Map<string, ScopeAlias>();
	for (const sourceName in aliases) {
		const isPrivate = sourceName.startsWith("#");
		const visible = isPrivate ? sourceName.slice(1) : sourceName;
		const decl = parseGenericDeclaration(visible);
		const external = isRuntimeGeneric(aliases[sourceName]) ? aliases[sourceName] : undefined;
		const name = decl?.name ?? visible;
		if (entries.has(name)) throw new OmpTypeError(`alias "${name}" is declared as both public and private`);
		entries.set(name, {
			name,
			sourceName,
			private: isPrivate,
			genericParameters: decl?.parameters ?? external?.[GENERIC_META].parameters,
			definition: aliases[sourceName],
			generic: external,
			materialized: false,
		});
	}
	const references = new Map<string, IR>();
	const targets = new Map<string, IR>();
	const genericInsts = new Map<string, IR>();
	const scopeValue: { current?: TypeScope } = {};

	const materialize = (entry: ScopeAlias): unknown => {
		if (!entry.materialized) {
			entry.materialized = true;
			if (
				entry.genericParameters === undefined &&
				typeof entry.definition === "function" &&
				!(IR_BRAND in entry.definition)
			)
				entry.definition = Reflect.apply(entry.definition, undefined, []);
		}
		return entry.definition;
	};

	const moduleSchema = (mod: RuntimeModule, parts: readonly string[]): EmbeddableSchema | undefined => {
		let cur: BaseType | RuntimeModule = mod;
		for (const part of parts) {
			if (!isRuntimeModule(cur) || cur[part] === undefined) return undefined;
			cur = cur[part];
		}
		return isRuntimeModule(cur) ? (cur.root !== undefined && !isRuntimeModule(cur.root) ? cur.root : undefined) : cur;
	};

	const resolve = ((path: string): IR | undefined => {
		const [name, ...parts] = path.split(".");
		const entry = entries.get(name);
		if (entry === undefined || entry.genericParameters !== undefined) return undefined;
		const def = materialize(entry);
		if (isRuntimeModule(def)) {
			const schema = moduleSchema(def, parts);
			return schema === undefined ? undefined : embed(schema);
		}
		if (parts.length !== 0) return undefined;
		let ref = references.get(name);
		if (ref === undefined) {
			ref = {
				k: "alias",
				name,
				resolve: () => {
					let t = targets.get(name);
					if (t === undefined) targets.set(name, (t = parseDef(def, resolve)));
					return t;
				},
			};
			references.set(name, ref);
		}
		return ref;
	}) as AliasResolver;

	const genericFor = (entry: ScopeAlias): RuntimeGeneric => {
		if (entry.generic !== undefined) return entry.generic;
		if (entry.genericParameters === undefined) throw new OmpTypeError(`alias "${entry.name}" is not generic`);
		return (entry.generic = createRuntimeGeneric(entry.genericParameters, entry.definition, resolve, false));
	};
	resolve.hasGeneric = name => entries.get(name)?.genericParameters !== undefined;
	resolve.generic = (name, args) => {
		const entry = entries.get(name);
		if (entry === undefined || entry.genericParameters === undefined) return undefined;
		const key = `${name}<${args.map(expectedOf).join(",")}>`;
		const existing = genericInsts.get(key);
		if (existing !== undefined) return existing;
		let target: IR | undefined;
		const ref: IR = {
			k: "alias",
			name: key,
			resolve: () => (target ??= genericFor(entry)[GENERIC_META].instantiateIR(args)),
		};
		genericInsts.set(key, ref);
		target = genericFor(entry)[GENERIC_META].instantiateIR(args);
		return target;
	};

	const bind = (schema: InternalType): InternalType => {
		Reflect.set(schema, "$", scopeValue.current);
		Reflect.set(schema, "resolver", resolve);
		return schema;
	};
	const parseScoped = (def: unknown): InternalType =>
		bind(rt.makeType(withScopeConfig(parseDef(def, resolve)), rt.EMPTY_STEPS, scopeMeta));
	const scopedMatch = createMatchParser({ parse: def => parseScoped(def) as unknown as BaseType, branches: [] });
	const scoped = Object.assign((def: unknown) => parseScoped(def), rt.type, {
		fn: makeFn(resolve),
		match: scopedMatch,
		or: (...defs: readonly unknown[]) => buildOr(defs, resolve),
		and: (...defs: readonly unknown[]) => buildAnd(defs, resolve),
		merge: (...defs: readonly unknown[]) => buildMerge(defs, resolve),
		pipe: (...defs: readonly unknown[]) => buildPipe(defs, resolve),
	}) as unknown as ScopedBuilder;

	const targetFor = (name: string): IR => {
		const resolved = resolve(name);
		if (resolved === undefined) throw new OmpTypeError(`unknown alias "${name}"`);
		return resolved.k === "alias" ? resolved.resolve() : resolved;
	};
	const schemaFor = (name: string): BaseType =>
		bind(rt.makeType(withScopeConfig(targetFor(name)), rt.EMPTY_STEPS, scopeMeta)) as unknown as BaseType;

	const bindModule = (names: readonly string[]): RuntimeModule => {
		const mod = Object.defineProperty({} as RuntimeModule, MODULE_SCOPE, { value: scopeValue.current });
		for (const name of names) {
			const entry = entries.get(name);
			if (entry === undefined) continue;
			if (entry.genericParameters !== undefined) mod[name] = genericFor(entry) as unknown as BaseType;
			else {
				const def = materialize(entry);
				mod[name] = isRuntimeModule(def) ? def : schemaFor(name);
			}
		}
		return mod;
	};
	const publicEntries = () => [...entries.values()].filter(e => !e.private);

	return (scopeValue.current = {
		type: scoped,
		match: scopedMatch,
		define: def => def,
		resolve: schemaFor,
		import(...names: readonly string[]) {
			const selected =
				names.length === 0
					? publicEntries()
					: names.map(name => {
							const e = entries.get(name);
							if (e === undefined) throw new OmpTypeError(`unknown alias "${name}"`);
							return e;
						});
			const imported: Record<string, unknown> = {};
			for (const e of selected)
				imported[`#${e.sourceName.startsWith("#") ? e.sourceName.slice(1) : e.sourceName}`] =
					e.genericParameters === undefined ? schemaFor(e.name) : genericFor(e);
			return imported;
		},
		export(...names: readonly string[]) {
			const selected = names.length === 0 ? publicEntries().map(e => e.name) : names;
			for (const e of entries.values()) {
				if (e.genericParameters !== undefined) genericFor(e);
				else if (!isRuntimeModule(materialize(e))) targetFor(e.name);
			}
			return bindModule(selected) as unknown as Record<string, BaseType>;
		},
		get json() {
			const json: Record<string, unknown> = {};
			const add = (prefix: string, mod: RuntimeModule): void => {
				for (const name of Object.keys(mod)) {
					const v = mod[name];
					const path = prefix === "" ? name : `${prefix}.${name}`;
					if (isRuntimeModule(v)) add(path, v);
					else json[path] = Reflect.get(v, "json");
				}
			};
			add("", bindModule(publicEntries().map(e => e.name)));
			return json;
		},
	});
}
