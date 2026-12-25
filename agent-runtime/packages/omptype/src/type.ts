/**
 * The public `type()` parser and `Type` schema surface — an ArkType-compatible
 * validator with a lazy JIT:
 *
 * - calls 1-2 run the tree-walking interpreter (near-zero setup cost, so
 *   schemas built per-request or validated once stay cheap)
 * - the third call compiles a specialized validator via `new Function` and
 *   swaps it in; hot schemas validate in tens of nanoseconds
 *
 * Cold ArkType DSL operations live in `./ark-extras` (lazily required) and
 * pure TypeScript type definitions live in `./type-defs` (erased at runtime).
 */
import type * as ArkExtrasFile from "./ark-extras";
import { compile, compileAllows } from "./compile";
import { type ErrorConfig, OmpErrors, OmpTypeError, TraversalError } from "./errors";
import type { InferDef, InferDefIn } from "./infer";
import { walk } from "./interp";
import {
	type AliasResolver,
	type Constructor,
	type Def,
	distributeFilter,
	embed,
	expectedOf,
	hasMorph,
	type IR,
	IR_BRAND,
	isSimpleIR,
	keyOf,
	keywordIR,
	markThisOnlyResolver,
	needsNormalizeIR,
	type ObjectIR,
	parseDef,
	withLengthBound,
	withNumericBound,
} from "./ir";
import type * as JsonSchemaFile from "./json-schema";
import type { JsonSchemaOptions } from "./json-schema";
import type * as KeywordsFile from "./keywords";
import type * as TD from "./type-defs";

export type * from "./type-defs";

let jsonSchemaMod: typeof JsonSchemaFile | undefined;
const emitJsonSchema = (ir: IR, options?: JsonSchemaOptions): Record<string, unknown> =>
	(jsonSchemaMod ??= require("./json-schema") as typeof JsonSchemaFile).irToJsonSchema(ir, options);

let typeKeywordsMod: typeof KeywordsFile | undefined;
const loadTypeKeywords = (): typeof KeywordsFile => (typeKeywordsMod ??= require("./keywords") as typeof KeywordsFile);

let extrasMod: typeof ArkExtrasFile | undefined;
function loadArkExtras(): typeof ArkExtrasFile {
	if (extrasMod !== undefined) return extrasMod;
	const mod = require("./ark-extras") as typeof ArkExtrasFile;
	mod.initArkExtras({
		stepsOf: (schema: InternalType) => schema[kSteps],
		EMPTY_STEPS,
		EMPTY_META,
		typeMethods,
		type,
		makeType,
		appendPipes,
		metaOf,
		inheritScope,
		keywordSchema,
		parseRootDef,
	});
	return (extrasMod = mod);
}

export interface Step {
	kind: "pipe" | "narrow" | "filter";
	fn: (data: unknown, ctx: TD.NarrowContext) => unknown;
	/** Convert thrown callback exceptions into validation errors. */
	try?: boolean;
	/** Output IR when the step validates its output; drives public `.out`. */
	out?: IR;
}

/** A compiled schema: callable validator plus composition methods. */
export interface Type<out t = unknown, i = t> {
	(data: unknown): t | OmpErrors;
	readonly [IR_BRAND]: true;
	readonly ir: IR;
	readonly hasSteps: boolean;
	readonly hasDefault: boolean;
	readonly defaultValue?: unknown;
	readonly description?: string;
	readonly expression: string;
	readonly json: unknown;
	readonly run: (data: unknown) => unknown;
	readonly t: t;
	readonly $: TD.TypeScope | { readonly internal: { readonly name: "ark" } };
	readonly infer: t;
	readonly in: TD.FluentType<i>;
	readonly out: TD.FluentType<t>;
	readonly inferIn: i;
	allows(data: unknown): data is i;
	assert(data: unknown): t;
	from(data: i): t;
	toJsonSchema(options?: TD.ToJsonSchemaOptions): Record<string, unknown>;
	readonly "~standard": TD.StandardSchemaV1.Props<i, t>;
}

/** Runtime constructor-like value used by ArkType-compatible `instanceof Type` checks. */
export const Type = Object.defineProperty(function Type(): void {}, Symbol.hasInstance, {
	value: (value: unknown): boolean =>
		(typeof value === "function" || (typeof value === "object" && value !== null)) && IR_BRAND in value,
});

export interface TypeMeta {
	description?: string;
	defaultValue?: unknown;
	hasDefault?: boolean;
	defaultOutput?: unknown;
	hasDefaultOutput?: boolean;
	errorConfig?: ErrorConfig;
	clone?: false | ((input: unknown) => unknown);
}

function descriptionOf(ir: IR, seen = new Set<IR>()): string {
	if (ir.desc !== undefined) return ir.desc;
	if (seen.has(ir)) return ir.k === "alias" ? ir.name : expectedOf(ir);
	seen.add(ir);
	if (ir.k === "alias") return descriptionOf(ir.resolve(), seen);
	if (ir.k === "object")
		return `{ ${ir.props.map(p => `${String(p.key)}${p.opt ? "?" : ""}: ${descriptionOf(p.val, seen)}`).join(", ")} }`;
	return expectedOf(ir);
}

const EMPTY_PATH: readonly PropertyKey[] = Object.freeze([]);

class Ctx implements TD.NarrowContext {
	expectation: string | undefined;
	errors: OmpErrors | undefined;
	readonly path: readonly PropertyKey[];
	_data: unknown;

	constructor(data: unknown, path?: readonly PropertyKey[]) {
		this._data = data;
		this.path =
			path === undefined || path.length === 0
				? EMPTY_PATH
				: path.map(key => (typeof key === "symbol" ? String(key) : key));
	}

	error(input: string | TD.NarrowErrorInput): OmpErrors {
		const detail = typeof input === "string" ? { expected: input } : input;
		const error = OmpErrors.single([...(detail.path ?? detail.relativePath ?? [])], detail.expected, this._data, {
			preserveActual: true,
			...(Object.hasOwn(detail, "actual") ? { actual: String(detail.actual) } : {}),
		});
		this.errors = this.errors ? this.errors.append(error) : error;
		return error;
	}

	mustBe(expectation: string): false {
		this.expectation = expectation;
		return false;
	}

	reject(input: string | TD.NarrowErrorInput): OmpErrors | false {
		if (typeof input === "string") this.expectation = input;
		else this.error(input);
		return false;
	}
}

function predicateStepErrors(
	result: unknown,
	ctx: Ctx,
	predicate: { readonly name: string },
	value: unknown,
	fallbackExpectation: string,
	errorConfig: ErrorConfig | undefined,
): OmpErrors | undefined {
	if (result instanceof OmpErrors) return errorConfig === undefined ? result : result.configure(errorConfig);
	if (ctx.errors) return errorConfig === undefined ? ctx.errors : ctx.errors.configure(errorConfig);
	if (result) return undefined;
	const fnName = ctx.expectation === undefined ? predicate.name : undefined;
	return new OmpErrors(
		undefined,
		ctx.expectation ?? (fnName ? `valid according to ${fnName}` : fallbackExpectation),
		value,
		errorConfig,
	);
}

type Validator = (data: unknown, path?: readonly PropertyKey[]) => unknown;
type Allows = (data: unknown) => data is unknown;

const kBase = Symbol("omptype.base");
const kSteps = Symbol("omptype.steps");
const EMPTY_STEPS: Step[] = [];
const EMPTY_META: TypeMeta = {};
const ARK_COMPAT_SCOPE = Object.freeze({ internal: Object.freeze({ name: "ark" as const }) });

export interface InternalType
	extends
		Type<unknown, unknown>,
		TD.FluentMethods<unknown, unknown>,
		TD.ObjectMethods<Record<PropertyKey, unknown>, unknown> {
	(data: unknown): unknown;
	[IR_BRAND]: true;
	[kBase]: Validator;
	[kSteps]: Step[];
	clone?: false | ((input: unknown) => unknown);
	allows: Allows;
	ir: IR;
	hasSteps: boolean;
	hasDefault: boolean;
	stepOut?: IR;
	opaqueOutput?: boolean;
	defaultValue?: unknown;
	defaultOutput?: unknown;
	hasDefaultOutput?: boolean;
	description?: string;
	errorConfig?: ErrorConfig;
	$: typeof ARK_COMPAT_SCOPE;
	resolver?: AliasResolver;
	run: Validator;
}

/** Calls before the JIT compiles a schema (first two run the interpreter). */
const JIT_THRESHOLD = 3;

const metaOf = (s: InternalType): TypeMeta => ({
	description: s.description,
	defaultValue: s.defaultValue,
	hasDefault: s.hasDefault,
	defaultOutput: s.defaultOutput,
	hasDefaultOutput: s.hasDefaultOutput,
	errorConfig: s.errorConfig,
	clone: s.clone,
});

function inheritScope(source: InternalType, target: InternalType): InternalType {
	if (source.resolver !== undefined) {
		target.resolver = source.resolver;
		Reflect.set(target, "$", source.$);
	}
	return target;
}

function invalidDefault(label: string, errors: OmpErrors): never {
	const error = errors[0];
	let heading = label;
	for (let i = 0; i < error.path.length; i++) {
		const seg = error.path[i];
		if (typeof seg === "number") {
			if (label === "Default" && i === 0) heading = "Default value";
			heading += ` at [${seg}]`;
		} else heading += label === "Default" && i === 0 ? ` ${String(seg)}` : `.${String(seg)}`;
	}
	throw new OmpTypeError(`ParseError: ${heading} ${error.problem}`);
}

function rejectMutableStaticDefault(value: unknown): void {
	if (value !== null && typeof value === "object" && !(value instanceof Date))
		throw new OmpTypeError("ParseError: A mutable default value must be specified as a factory");
}

function validateDefaultEntry(
	entry: { val: IR; hasDefault?: boolean; defValidated?: boolean; defFactory?: boolean; def?: unknown },
	label: string,
): void {
	if (!entry.hasDefault || entry.defValidated) return;
	const factory = entry.defFactory === true && typeof entry.def === "function";
	const candidate = factory ? (entry.def as () => unknown)() : (rejectMutableStaticDefault(entry.def), entry.def);
	const output = walk(entry.val, candidate);
	if (output instanceof OmpErrors) invalidDefault(label, output);
	if (!factory) entry.def = output;
	entry.defValidated = true;
}

function normalizeDefaults(ir: IR, seen?: WeakSet<object>): void {
	if (seen?.has(ir)) return;
	switch (ir.k) {
		case "object":
			seen?.add(ir);
			for (const prop of ir.props) {
				normalizeDefaults(prop.val, seen);
				validateDefaultEntry(prop, `Default for ${String(prop.key)}`);
			}
			if (ir.index) normalizeDefaults(ir.index, seen);
			if (ir.symbolIndex) normalizeDefaults(ir.symbolIndex, seen);
			for (const p of ir.patternIndexes ?? []) {
				normalizeDefaults(p.key, seen);
				normalizeDefaults(p.val, seen);
			}
			return;
		case "tuple":
			seen?.add(ir);
			for (let i = 0; i < ir.prefix.length; i++) {
				normalizeDefaults(ir.prefix[i].val, seen);
				validateDefaultEntry(ir.prefix[i], `Default for [${i}]`);
			}
			if (ir.variadic) normalizeDefaults(ir.variadic, seen);
			for (const item of ir.postfix) normalizeDefaults(item, seen);
			return;
		case "array":
			normalizeDefaults(ir.el, seen);
			return;
		case "union":
		case "intersection":
			seen?.add(ir);
			for (const m of ir.members) normalizeDefaults(m, seen);
			return;
		case "refine":
			normalizeDefaults(ir.base, seen);
			return;
		case "morph":
			normalizeDefaults(ir.input, seen);
			if (ir.out) normalizeDefaults(ir.out, seen);
			return;
	}
}

const OPAQUE_OUTPUT_IR: IR = { k: "unknown" };

function assertImpl(this: InternalType, data: unknown): unknown {
	const out = this.run(data);
	if (out instanceof OmpErrors) throw new TraversalError(out);
	return out;
}

function allowsImpl(this: InternalType, data: unknown): data is unknown {
	const steps = this[kSteps];
	if (!steps.some(step => step.kind !== "pipe")) {
		const allows = compileAllows(this.ir);
		this.allows = allows;
		return allows(data);
	}
	for (const step of steps) if (step.kind === "filter" && !step.fn(data, new Ctx(data))) return false;
	const out = this[kBase](data);
	if (out instanceof OmpErrors) return false;
	for (const step of steps) if (step.kind === "narrow" && !step.fn(out, new Ctx(out))) return false;
	return true;
}

const typeMethods: Record<PropertyKey, unknown> = {
	describe(this: InternalType, description: string): InternalType {
		return makeType({ ...this.ir, desc: description, cfg: { ...this.ir.cfg, expected: description } }, this[kSteps], {
			...metaOf(this),
			description,
		});
	},
	configure(
		this: InternalType,
		config: TD.SchemaConfig,
		selector: "self" | TD.ConfigureSelector = "self",
	): InternalType {
		const ex = loadArkExtras();
		return makeType(
			selector === "self" ? ex.configureNode(this.ir, config) : ex.configureSelected(this.ir, config, selector),
			this[kSteps],
			{
				...metaOf(this),
				errorConfig: { ...this.errorConfig, ...ex.errorConfigOf(config) },
				...(config.description === undefined ? {} : { description: config.description }),
			},
		);
	},
	default(this: InternalType, value: unknown): InternalType {
		const factory = typeof value === "function";
		if (!factory) rejectMutableStaticDefault(value);
		const output = this.run(factory ? value() : value);
		if (output instanceof OmpErrors) invalidDefault("Default", output);
		return makeType(this.ir, this[kSteps], {
			...metaOf(this),
			defaultValue: value,
			hasDefault: true,
			...(factory ? {} : { defaultOutput: output, hasDefaultOutput: true }),
		});
	},
	optional(this: InternalType): readonly [InternalType, "?"] {
		return [this, "?"];
	},
	or(this: InternalType, def: Def): InternalType {
		const other = parseDef(def, this.resolver);
		const a = embed(this);
		const members = [...(a.k === "union" ? a.members : [a]), ...(other.k === "union" ? other.members : [other])];
		return inheritScope(this, makeType({ k: "union", members }, EMPTY_STEPS, EMPTY_META));
	},
	equals(this: InternalType, def: Def): boolean {
		return loadArkExtras().irEquals(embed(this), parseDef(def, this.resolver));
	},
	ifEquals(this: InternalType, def: Def): InternalType | undefined {
		return loadArkExtras().irEquals(embed(this), parseDef(def, this.resolver)) ? this : undefined;
	},
	ifExtends(this: InternalType, def: Def): InternalType | undefined {
		return loadArkExtras().isSubtype(embed(this), parseDef(def, this.resolver)) ? this : undefined;
	},
	extends(this: InternalType, def: Def): boolean {
		return loadArkExtras().isSubtype(embed(this), parseDef(def, this.resolver));
	},
	overlaps(this: InternalType, def: Def): boolean {
		try {
			loadArkExtras().intersect(embed(this), parseDef(def, this.resolver));
			return true;
		} catch (error) {
			if (error instanceof OmpTypeError) return false;
			throw error;
		}
	},
	distribute(
		this: InternalType,
		mapper: (branch: TD.BaseType) => InternalType,
		reducer?: (branches: readonly InternalType[]) => InternalType,
	): InternalType {
		const branches = this.ir.k === "union" ? this.ir.members : [embed(this)];
		const mapped = branches.map(branch =>
			mapper(makeType(branch, EMPTY_STEPS, EMPTY_META) as unknown as TD.BaseType),
		);
		if (reducer !== undefined) return reducer(mapped);
		const members = mapped.map(embed);
		return makeType(members.length === 1 ? members[0] : { k: "union", members }, EMPTY_STEPS, EMPTY_META);
	},
	select(this: InternalType, kind: string): readonly TD.SelectedNode[] {
		return loadArkExtras().selectNodes(this.ir, kind);
	},
	and(this: InternalType, def: Def): InternalType {
		return inheritScope(
			this,
			makeType(loadArkExtras().intersect(embed(this), parseDef(def, this.resolver)), EMPTY_STEPS, EMPTY_META),
		);
	},
	array(this: InternalType): InternalType {
		return inheritScope(this, makeType({ k: "array", el: embed(this) }, EMPTY_STEPS, EMPTY_META));
	},
	exactlyLength(this: InternalType, bound: number): InternalType {
		return makeType(
			withLengthBound(withLengthBound(this.ir, "min", bound), "max", bound),
			this[kSteps],
			metaOf(this),
		);
	},
	divisibleBy(this: InternalType, divisor: number): InternalType {
		if (this.ir.k !== "number") throw new OmpTypeError(`cannot apply divisibility to ${this.ir.k}`);
		if (!Number.isFinite(divisor) || divisor === 0) throw new OmpTypeError("divisor must be non-zero");
		return makeType({ ...this.ir, divisor }, this[kSteps], metaOf(this));
	},
	matching(this: InternalType, pattern: RegExp): InternalType {
		return makeType(
			loadArkExtras().intersect(this.ir, loadTypeKeywords().patternIR(pattern)),
			this[kSteps],
			metaOf(this),
		);
	},
	to(this: InternalType, def: unknown): InternalType {
		return appendPipes(this, [makeType(parseDef(def, this.resolver), EMPTY_STEPS, EMPTY_META)], false, true);
	},
	filter(this: InternalType, fn: Step["fn"]): InternalType {
		return makeType(this.ir, [{ kind: "filter", fn }, ...this[kSteps]], metaOf(this));
	},
	narrow(this: InternalType, fn: Step["fn"]): InternalType {
		return makeType(this.ir, [...this[kSteps], { kind: "narrow", fn }], metaOf(this));
	},
	keyof(this: InternalType): InternalType {
		return makeType(keyOf(this.ir), EMPTY_STEPS, EMPTY_META);
	},
	get(this: InternalType, ...path: PropertyKey[]): InternalType {
		if (path.length === 0) return this;
		const ex = loadArkExtras();
		let result = this.ir;
		for (const key of path) result = ex.getPathIR(result, key);
		return makeType(result, EMPTY_STEPS, EMPTY_META);
	},
	map(
		this: InternalType,
		mapper: (property: TD.TypeProperty) => TD.TypeProperty | readonly TD.TypeProperty[],
	): InternalType {
		const ex = loadArkExtras();
		const object = ex.requireObject(this.ir, "map");
		const props = object.props.flatMap(prop => {
			const original = ex.propertyFromIR(prop);
			const mapped = mapper(original);
			return (Array.isArray(mapped) ? mapped : [mapped]).map(property =>
				ex.propertyToIR(
					(property.kind === "required" || property.kind === "optional"
						? property
						: { ...property, kind: original.kind }) as TD.TypeProperty,
				),
			);
		});
		return makeType({ ...object, props }, EMPTY_STEPS, EMPTY_META);
	},
	merge(this: InternalType, def: unknown): InternalType {
		return inheritScope(
			this,
			makeType(loadArkExtras().mergeObjectDefinition(this.ir, def, this.resolver), EMPTY_STEPS, EMPTY_META),
		);
	},
	onUndeclaredKey(this: InternalType, behavior: "ignore" | "reject" | "delete"): InternalType {
		const ex = loadArkExtras();
		const extras = behavior === "ignore" ? "keep" : behavior;
		const ir = ex.withShallowExtras(this.ir, extras);
		if (extras === "delete" && ir.k === "union") {
			const objects = ir.members.filter((m): m is ObjectIR => m.k === "object");
			for (let l = 0; l < objects.length; l++) {
				for (let r = l + 1; r < objects.length; r++) {
					if (!objects[l].props.some(lp => !lp.opt && objects[r].props.some(rp => !rp.opt && rp.key === lp.key))) {
						throw new OmpTypeError(
							`ParseError: An unordered union of a type including a morph and a type with overlapping input is indeterminate:\nLeft: ${ex.expressionOf(objects[l]).replace(/ }$/, ", + (undeclared): delete }")}\nRight: ${ex.expressionOf(objects[r]).replace(/ }$/, ", + (undeclared): delete }")}`,
						);
					}
				}
			}
		}
		return makeType(ir, this[kSteps], metaOf(this));
	},
	onDeepUndeclaredKey(this: InternalType, behavior: "ignore" | "reject" | "delete"): InternalType {
		return makeType(
			loadArkExtras().withDeepExtras(this.ir, behavior === "ignore" ? "keep" : behavior),
			this[kSteps],
			metaOf(this),
		);
	},
	toJsonSchema(this: InternalType, options?: TD.ToJsonSchemaOptions): Record<string, unknown> {
		const ir =
			options?.io === "output" ? (this.opaqueOutput ? OPAQUE_OUTPUT_IR : (this.stepOut ?? this.ir)) : this.ir;
		const description = options?.description ?? this.ir.desc;
		return description === undefined ? emitJsonSchema(ir, options) : emitJsonSchema(ir, { ...options, description });
	},
};

for (const [name, side, delta] of [
	["atLeastLength", "min", 0],
	["atMostLength", "max", 0],
	["moreThanLength", "min", 1],
	["lessThanLength", "max", -1],
] as const) {
	typeMethods[name] = function (this: InternalType, bound: number): InternalType {
		return makeType(withLengthBound(this.ir, side, bound + delta), this[kSteps], metaOf(this));
	};
}
for (const [name, side, ex, fixed] of [
	["atLeast", "min", false, undefined],
	["atMost", "max", false, undefined],
	["moreThan", "min", true, undefined],
	["lessThan", "max", true, undefined],
	["positive", "min", true, 0],
	["negative", "max", true, 0],
	["nonNegative", "min", false, 0],
	["nonPositive", "max", false, 0],
] as const) {
	typeMethods[name] = function (this: InternalType, bound?: number): InternalType {
		return makeType(withNumericBound(this.ir, side, fixed ?? bound!, ex), this[kSteps], metaOf(this));
	};
}
for (const [name, label, pred] of [
	["atOrAfter", "at or after", (v: number, ts: number) => v >= ts],
	["atOrBefore", "at or before", (v: number, ts: number) => v <= ts],
	["laterThan", "later than", (v: number, ts: number) => v > ts],
	["earlierThan", "earlier than", (v: number, ts: number) => v < ts],
] as const) {
	typeMethods[name] = function (this: InternalType, bound: Date | number): InternalType {
		const ts = bound instanceof Date ? bound.valueOf() : bound;
		return loadArkExtras().dateRefinement(this, ts, label, v => pred(v, ts));
	};
}
for (const name of ["brand", "as", "readonly"] as const) {
	typeMethods[name] = function (this: InternalType): InternalType {
		return this;
	};
}
for (const [name, keep] of [
	["pick", true],
	["omit", false],
] as const) {
	typeMethods[name] = function (this: InternalType, ...keys: PropertyKey[]): InternalType {
		return makeType(loadArkExtras().selectObjectProps(this.ir, keys, keep, name), EMPTY_STEPS, EMPTY_META);
	};
}
for (const [name, opt] of [
	["partial", true],
	["required", false],
] as const) {
	typeMethods[name] = function (this: InternalType): InternalType {
		return makeType(loadArkExtras().setObjectOptionality(this.ir, opt, name), EMPTY_STEPS, EMPTY_META);
	};
}
for (const [name, keep] of [
	["extract", true],
	["exclude", false],
] as const) {
	typeMethods[name] = function (this: InternalType, def: unknown): InternalType {
		return inheritScope(
			this,
			makeType(distributeFilter(this.ir, parseDef(def, this.resolver), keep), EMPTY_STEPS, EMPTY_META),
		);
	};
}

Object.setPrototypeOf(typeMethods, Function.prototype);
Object.defineProperties(typeMethods, {
	bind: { value: undefined },
	[IR_BRAND]: { value: true },
	hasSteps: { value: false, writable: true, configurable: true },
	hasDefault: { value: false, writable: true, configurable: true },
	hasDefaultOutput: { value: false, writable: true, configurable: true },
	$: { value: ARK_COMPAT_SCOPE, writable: true, configurable: true },
	description: {
		get(this: InternalType): string {
			return descriptionOf(this.ir);
		},
	},
	expression: {
		get(this: InternalType): string {
			const ex = loadArkExtras();
			const input = ex.expressionOf(this.ir);
			if (!this.hasSteps) return input;
			return this.opaqueOutput
				? `(In: ${input}) => Out<unknown>`
				: `(In: ${input}) => To<${ex.expressionOf(this.stepOut ?? this.ir)}>`;
		},
	},
	json: {
		get(this: InternalType): unknown {
			return loadArkExtras().arkJsonOf(this.ir);
		},
	},
	props: {
		get(this: InternalType): readonly TD.TypeProperty[] {
			const ex = loadArkExtras();
			return ex.requireObject(this.ir, "props").props.map(p => ex.propertyFromIR(p));
		},
	},
	"~standard": {
		get(this: InternalType): TD.StandardSchemaV1.Props {
			const jsonSchema = (io: "input" | "output", options: TD.StandardJsonSchemaOptions) => {
				if (options.target !== "draft-2020-12" && options.target !== "draft-07")
					throw new OmpTypeError(
						`JSONSchema target '${options.target}' is not supported (must be "draft-2020-12" or "draft-07")`,
					);
				return this.toJsonSchema({ ...options.libraryOptions, target: options.target, io });
			};
			return {
				version: 1,
				vendor: "omptype",
				validate: (value: unknown): TD.StandardSchemaV1.Result<unknown> => {
					const out = this.run(value);
					return out instanceof OmpErrors
						? { issues: out as unknown as readonly TD.StandardSchemaV1.Issue[] }
						: { value: out };
				},
				jsonSchema: { input: o => jsonSchema("input", o), output: o => jsonSchema("output", o) },
			};
		},
	},
	in: {
		get(this: InternalType): InternalType {
			return makeType(loadArkExtras().projectIO(this.ir, "in"), EMPTY_STEPS, EMPTY_META);
		},
	},
	out: {
		get(this: InternalType): InternalType {
			return makeType(
				this.opaqueOutput ? { k: "unknown" } : loadArkExtras().projectIO(this.stepOut ?? this.ir, "out"),
				EMPTY_STEPS,
				EMPTY_META,
			);
		},
	},
	allows: {
		get(this: InternalType): Allows {
			const allows = (data: unknown): data is unknown => allowsImpl.call(this, data);
			Object.defineProperty(this, "allows", { value: allows, writable: true });
			return allows;
		},
	},
	assert: {
		get(this: InternalType): Validator {
			const fn = assertImpl.bind(this);
			Object.defineProperty(this, "assert", { value: fn });
			return fn;
		},
	},
	from: {
		get(this: InternalType): Validator {
			const fn = assertImpl.bind(this);
			Object.defineProperty(this, "from", { value: fn });
			return fn;
		},
	},
	pipe: {
		get(this: InternalType) {
			const pipe = Object.assign((...pipes: readonly unknown[]): InternalType => appendPipes(this, pipes, false), {
				try: (...pipes: readonly unknown[]): InternalType => appendPipes(this, pipes, true),
			});
			Object.defineProperty(this, "pipe", { value: pipe });
			return pipe;
		},
	},
});

function makeType(ir: IR, steps: Step[], meta: TypeMeta): InternalType;
function makeType<t = unknown, i = t>(ir: IR, steps: Step[], meta: TypeMeta): TD.FluentType<t, i>;
function makeType(ir: IR, steps: Step[], meta: TypeMeta): unknown {
	let morph = false;
	if (!isSimpleIR(ir)) {
		const needsNorm = needsNormalizeIR(ir);
		if (needsNorm) ir = loadArkExtras().normalizeIR(ir);
		morph = hasMorph(ir);
		if (morph) {
			if (
				needsNorm ||
				ir.k !== "object" ||
				ir.props.some(p => (p.hasDefault && !p.defValidated) || !isSimpleIR(p.val)) ||
				(ir.index !== undefined && !isSimpleIR(ir.index)) ||
				(ir.symbolIndex !== undefined && !isSimpleIR(ir.symbolIndex)) ||
				(ir.patternIndexes !== undefined && ir.patternIndexes.some(p => !isSimpleIR(p.key) || !isSimpleIR(p.val)))
			) {
				normalizeDefaults(ir, needsNorm ? new WeakSet() : undefined);
			}
			if (needsNorm) loadArkExtras().assertDeterminateMorphUnions(ir);
		}
	}
	let calls = 0;
	let impl: Validator | undefined;
	const base: Validator = (data: unknown): unknown => {
		if (impl !== undefined) return impl(data);
		if (++calls >= JIT_THRESHOLD) return (impl = compile(ir))(data);
		return walk(ir, data);
	};
	if (steps.length === 0 && meta === EMPTY_META && ir.cfg === undefined) {
		const self = base as InternalType;
		self[IR_BRAND] = true;
		self[kBase] = base;
		self[kSteps] = EMPTY_STEPS;
		self.ir = ir;
		self.run = base;
		Object.setPrototypeOf(self, typeMethods);
		return self;
	}
	const errorConfig = meta.errorConfig ?? ir.cfg;
	const filterInput = steps.some(step => step.kind === "filter") ? loadArkExtras().projectIO(ir, "in") : undefined;
	const postSteps = filterInput === undefined ? steps : steps.filter(step => step.kind !== "filter");
	const validate: Validator =
		steps.length === 0
			? base
			: (data: unknown, contextPath?: readonly PropertyKey[]): unknown => {
					if (filterInput !== undefined) {
						const inputResult = walk(filterInput, data);
						if (inputResult instanceof OmpErrors) return inputResult;
						for (let i = 0; i < steps.length; i++) {
							const step = steps[i];
							if (step.kind !== "filter") continue;
							const ctx = new Ctx(data, contextPath);
							const errors = predicateStepErrors(
								step.fn(data, ctx),
								ctx,
								step.fn,
								data,
								"valid (input predicate failed)",
								errorConfig,
							);
							if (errors) return errors;
						}
					}
					let out = base(data);
					if (out instanceof OmpErrors) return out;
					for (let i = 0; i < postSteps.length; i++) {
						const step = postSteps[i];
						const ctx = new Ctx(out, contextPath);
						if (step.kind === "narrow") {
							const errors = predicateStepErrors(
								step.fn(out, ctx),
								ctx,
								step.fn,
								out,
								"valid (narrow predicate failed)",
								errorConfig,
							);
							if (errors) return errors;
						} else {
							try {
								out = step.fn(out, ctx);
							} catch (error) {
								if (!step.try) throw error;
								const detail = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
								return new OmpErrors(undefined, `valid (morph threw ${detail})`, out, errorConfig);
							}
							if (out instanceof OmpErrors) return errorConfig === undefined ? out : out.configure(errorConfig);
						}
					}
					return out;
				};

	const needsClone = morph || steps.some(step => step.kind === "pipe");
	const clone = meta.clone;
	let callable: Validator = validate;
	if (needsClone && clone !== undefined) {
		callable =
			clone === false
				? (data: unknown, path?: readonly PropertyKey[]): unknown => {
						const out = validate(data, path);
						if (
							out instanceof OmpErrors ||
							out === data ||
							typeof data !== "object" ||
							data === null ||
							typeof out !== "object" ||
							out === null
						)
							return out;
						if (Array.isArray(data) && Array.isArray(out)) data.splice(0, data.length, ...out);
						else {
							const target = data as Record<PropertyKey, unknown>;
							const source = out as Record<PropertyKey, unknown>;
							for (const key of Reflect.ownKeys(target))
								if (!Object.hasOwn(source, key)) Reflect.deleteProperty(target, key);
							for (const key of Reflect.ownKeys(source)) target[key] = source[key];
						}
						return data;
					}
				: (data: unknown, path?: readonly PropertyKey[]): unknown => validate(clone(data), path);
	}

	// Root defaults materialize for absent input on direct calls and Standard Schema validation.
	if (meta.hasDefault === true) {
		const inner = callable;
		const value = meta.defaultValue;
		callable = (data: unknown, path?: readonly PropertyKey[]): unknown => {
			if (data !== undefined) return inner(data, path);
			if (meta.hasDefaultOutput === true) return meta.defaultOutput;
			return inner(typeof value === "function" ? (value as () => unknown)() : value, path);
		};
	}

	const self = callable as InternalType;
	self[IR_BRAND] = true;
	self[kBase] = base;
	self[kSteps] = steps;
	self.ir = ir;
	self.run = callable;
	if (steps.length > 0) {
		self.hasSteps = true;
		for (let i = steps.length - 1; i >= 0; i--) {
			if (steps[i].kind !== "pipe") continue;
			self.stepOut = steps[i].out;
			self.opaqueOutput = steps[i].out === undefined;
			break;
		}
	}
	if (meta.hasDefault === true) {
		self.hasDefault = true;
		self.defaultValue = meta.defaultValue;
		if (meta.hasDefaultOutput === true) {
			self.hasDefaultOutput = true;
			self.defaultOutput = meta.defaultOutput;
		}
	}
	if (errorConfig !== undefined) self.errorConfig = errorConfig;
	if (meta.clone !== undefined) self.clone = meta.clone;
	Object.setPrototypeOf(self, typeMethods);
	return self;
}

function appendPipes(
	source: InternalType,
	pipes: readonly unknown[],
	catchErrors: boolean,
	forcePipeline = false,
): InternalType {
	let schema = source;
	for (const candidate of pipes) {
		if (
			(typeof candidate === "function" || (typeof candidate === "object" && candidate !== null)) &&
			IR_BRAND in candidate
		) {
			const target = candidate as InternalType;
			if (
				!forcePipeline &&
				schema[kSteps].length === 0 &&
				!target.hasSteps &&
				!hasMorph(schema.ir) &&
				!hasMorph(target.ir)
			) {
				schema = makeType(loadArkExtras().intersect(schema.ir, target.ir), EMPTY_STEPS, metaOf(schema));
				continue;
			}
			const out = target.opaqueOutput ? undefined : (target.stepOut ?? target.ir);
			schema = makeType(
				schema.ir,
				[...schema[kSteps], { kind: "pipe", fn: v => target.run(v), out, try: catchErrors }],
				metaOf(schema),
			);
			continue;
		}
		if (typeof candidate !== "function") throw new OmpTypeError("pipe operands must be functions or Types");
		schema = makeType(
			schema.ir,
			[...schema[kSteps], { kind: "pipe", fn: candidate as Step["fn"], try: catchErrors }],
			metaOf(schema),
		);
	}
	return inheritScope(source, schema);
}

function parseRootDef(definition: unknown, outer?: AliasResolver): IR {
	if (outer === undefined) {
		try {
			return parseDef(definition);
		} catch (error) {
			if (!(error instanceof OmpTypeError) || !error.message.includes('unknown keyword "this"')) throw error;
		}
	}
	const root: { current?: IR } = {};
	const self: IR = {
		k: "alias",
		name: "this",
		resolve: () => {
			if (root.current === undefined || root.current === self)
				throw new OmpTypeError('"this" cannot be used as a root definition');
			return root.current;
		},
	};
	const resolve = ((name: string) => (name === "this" ? self : outer?.(name))) as AliasResolver;
	if (outer !== undefined) {
		resolve.hasGeneric = outer.hasGeneric;
		resolve.generic = outer.generic;
	} else markThisOnlyResolver(resolve);
	root.current = parseDef(definition, resolve);
	if (root.current === self) throw new OmpTypeError('"this" cannot be used as a root definition');
	return root.current;
}

function keywordSchema<output = string, input = output>(name: string): TD.FluentType<output, input> {
	const ir = keywordIR(name);
	if (ir === undefined) throw new OmpTypeError(`missing built-in keyword ${name}`);
	return makeType<output, input>(ir, EMPTY_STEPS, EMPTY_META);
}

export function type<const definition>(parameters: `<${string}>`, definition: definition): TD.Generic;
export function type<const def>(def: def): TD.FluentType<InferDef<def>, InferDefIn<def>>;
export function type<input, output>(
	def: TD.SchemaInference<input> | string,
	operator: "=>",
	morph: (data: input, ctx: TD.NarrowContext) => output,
): TD.FluentType<Exclude<output, OmpErrors>, input>;
export function type<const input, const output>(
	def: input,
	operator: "|>",
	out: output,
): TD.FluentType<InferDef<output>, InferDefIn<input>>;
export function type<const expression extends readonly unknown[]>(
	...definition: expression
): TD.FluentType<InferDef<expression>, InferDefIn<expression>>;
export function type(first?: unknown): TD.FluentType<unknown> | TD.Generic {
	const count = arguments.length;
	if (count === 2 && typeof first === "string" && first.trimStart().startsWith("<")) {
		const ex = loadArkExtras();
		return ex.createRuntimeGeneric(ex.parseGenericParameters(first), arguments[1]);
	}
	let definition: unknown = first;
	if (count !== 1) {
		// oxlint-disable-next-line unicorn/no-new-array -- length preallocation
		const expression: unknown[] = new Array(count);
		for (let i = 0; i < count; i++) expression[i] = arguments[i];
		definition = expression;
	}
	return makeType<unknown>(parseRootDef(definition), EMPTY_STEPS, EMPTY_META);
}

let rootMatch: TD.MatchParser | undefined;
const getRootMatch = (): TD.MatchParser =>
	(rootMatch ??= loadArkExtras().createMatchParser({ parse: def => type.raw(def), branches: [] }));

/** Lazy first-match dispatcher; loads `./ark-extras` only when invoked. */
export const match: TD.MatchParser = Object.assign((cases: Record<PropertyKey, unknown>) => getRootMatch()(cases), {
	case: (def: unknown, resolver: (...args: readonly unknown[]) => unknown) =>
		getRootMatch().case(def, resolver as never),
	match: (cases: Record<PropertyKey, unknown>) => getRootMatch().match(cases),
	default: (fallback: TD.MatchDefault) => getRootMatch().default(fallback),
	at: (key: PropertyKey, cases?: Record<PropertyKey, unknown>) =>
		cases === undefined ? getRootMatch().at(key) : getRootMatch().at(key, cases),
	strings: (cases: Record<PropertyKey, unknown>) => getRootMatch().strings(cases),
	in: (...args: unknown[]) => (args.length === 0 ? getRootMatch().in() : getRootMatch().in(args[0])),
}) as TD.MatchParser;

export function declare<declared, _options = {}>(): TD.DeclaredParser<declared> {
	return { type: definition => type(definition) as unknown as TD.FluentType<declared, InferDefIn<typeof definition>> };
}

export namespace type {
	export const errors = OmpErrors;
	export type errors = OmpErrors;

	export function or<const definitions extends readonly unknown[]>(
		...definitions: definitions
	): TD.FluentType<TD.NaryOrOutput<definitions>, TD.NaryOrInput<definitions>> {
		return loadArkExtras().buildOr(definitions) as unknown as TD.FluentType<
			TD.NaryOrOutput<definitions>,
			TD.NaryOrInput<definitions>
		>;
	}
	export function array<const definition>(
		definition: definition,
	): TD.FluentType<InferDef<definition>[], InferDefIn<definition>[]> {
		return type(definition).array();
	}
	export function union<const definitions extends readonly unknown[]>(
		definitions: definitions,
	): TD.FluentType<TD.NaryOrOutput<definitions>, TD.NaryOrInput<definitions>> {
		return loadArkExtras().buildOr(definitions) as unknown as TD.FluentType<
			TD.NaryOrOutput<definitions>,
			TD.NaryOrInput<definitions>
		>;
	}
	export function tuple<const definitions extends readonly unknown[]>(
		definitions: definitions,
	): TD.FluentType<InferDef<definitions>, InferDefIn<definitions>> {
		return type(definitions);
	}
	export function record<const key, const value>(
		key: key,
		value: value,
	): TD.FluentType<
		Record<Extract<InferDef<key>, PropertyKey>, InferDef<value>>,
		Record<Extract<InferDefIn<key>, PropertyKey>, InferDefIn<value>>
	> {
		return keywords.Record(key, value);
	}
	export function and<const definitions extends readonly unknown[]>(
		...definitions: definitions
	): TD.FluentType<TD.NaryAndOutput<definitions>, TD.NaryAndInput<definitions>> {
		return loadArkExtras().buildAnd(definitions) as unknown as TD.FluentType<
			TD.NaryAndOutput<definitions>,
			TD.NaryAndInput<definitions>
		>;
	}
	export function merge<const definitions extends readonly unknown[]>(
		...definitions: definitions
	): TD.FluentType<TD.NaryMergeOutput<definitions>, TD.NaryMergeInput<definitions>> {
		return loadArkExtras().buildMerge(definitions) as unknown as TD.FluentType<
			TD.NaryMergeOutput<definitions>,
			TD.NaryMergeInput<definitions>
		>;
	}
	export function pipe<const definitions extends readonly unknown[]>(
		...definitions: definitions
	): TD.FluentType<TD.NaryPipeOutput<definitions>, TD.NaryPipeInput<definitions>> {
		return loadArkExtras().buildPipe(definitions) as unknown as TD.FluentType<
			TD.NaryPipeOutput<definitions>,
			TD.NaryPipeInput<definitions>
		>;
	}
	export function instanceOf<const ctor extends Constructor>(ctor: ctor): TD.FluentType<TD.Constructed<ctor>> {
		if (typeof ctor !== "function" || ctor.prototype === undefined)
			throw new OmpTypeError("instanceof operands must be constructors");
		const name = Reflect.get(ctor, "name");
		const expected =
			ctor.prototype === Error.prototype
				? "an Error"
				: typeof name === "string" && name.length > 0
					? `an instance of ${name}`
					: "an instance";
		return makeType<TD.Constructed<ctor>>({ k: "instance", ctor, expected }, EMPTY_STEPS, EMPTY_META);
	}
	export function unit<const value>(value: value): TD.FluentType<value> {
		return makeType<value>({ k: "lit", v: value }, EMPTY_STEPS, EMPTY_META);
	}
	export function enumerated<const values extends readonly unknown[]>(
		...values: values
	): TD.FluentType<values[number]> {
		const members: IR[] = values.map(v => ({ k: "lit", v }));
		return makeType<values[number]>(
			members.length === 0 ? { k: "never" } : members.length === 1 ? members[0] : { k: "union", members },
			EMPTY_STEPS,
			EMPTY_META,
		);
	}
	export function enumeration<const values extends readonly unknown[]>(values: values): TD.FluentType<values[number]> {
		return enumerated(...values);
	}
	export function valueOf<const values extends Record<PropertyKey, unknown>>(
		values: values,
	): TD.FluentType<values[keyof values]> {
		const members: IR[] = [];
		for (const key in values) if (!/^(?:0|[1-9]\d*)$/.test(key)) members.push({ k: "lit", v: values[key] });
		return makeType<values[keyof values]>(
			members.length === 0 ? { k: "never" } : members.length === 1 ? members[0] : { k: "union", members },
			EMPTY_STEPS,
			EMPTY_META,
		);
	}
	export function define<const definition>(definition: definition): definition {
		return definition;
	}
	export const declare = <declared, _options = {}>(): TD.DeclaredParser<declared> => ({
		type: definition => type(definition) as unknown as TD.FluentType<declared, InferDefIn<typeof definition>>,
	});
	export function scope(aliases: Record<string, unknown>, options?: TD.ScopeOptions): TD.TypeScope {
		return loadArkExtras().buildScope(aliases, options);
	}
	export function module<const definitions extends Record<string, unknown>>(
		definitions: definitions,
		options?: TD.ScopeOptions,
	): { [name in keyof definitions]: Type<InferDef<definitions[name]>, InferDefIn<definitions[name]>> } {
		return scope(definitions, options).export() as unknown as {
			[name in keyof definitions]: Type<InferDef<definitions[name]>, InferDefIn<definitions[name]>>;
		};
	}
	type GenericParameterSpec = string | readonly [name: string, constraint: unknown];
	export function generic<const definition>(parameters: `<${string}>`, definition: definition): TD.Generic;
	export function generic(...parameters: readonly GenericParameterSpec[]): TD.GenericBuilder;
	export function generic(...arguments_: readonly (GenericParameterSpec | unknown)[]): TD.Generic | TD.GenericBuilder {
		const ex = loadArkExtras();
		if (arguments_.length === 2 && typeof arguments_[0] === "string" && arguments_[0].trimStart().startsWith("<"))
			return ex.createRuntimeGeneric(ex.parseGenericParameters(arguments_[0]), arguments_[1]);
		const parameters = arguments_.map(p => {
			if (typeof p === "string") return { name: p.trim() };
			if (Array.isArray(p) && typeof p[0] === "string") return { name: p[0].trim(), constraintDef: p[1] };
			throw new OmpTypeError("generic parameters must be names or [name, constraint] pairs");
		});
		ex.validateGenericParameters(parameters);
		return (definition: unknown) => ex.createRuntimeGeneric(parameters, definition);
	}
	export function raw(def: unknown): TD.BaseType {
		return makeType(parseDef(def), EMPTY_STEPS, EMPTY_META) as unknown as TD.BaseType;
	}
	export function withJsonSchema<t, i = t>(schema: Type<t, i>, json: Record<string, unknown>): Type<t, i> {
		const internal = schema as unknown as InternalType;
		if (internal.hasDefault || hasMorph(internal.ir) || internal[kSteps].some(s => s.kind === "pipe"))
			throw new OmpTypeError("type.withJsonSchema cannot wrap schemas with defaults or output-changing morphs");
		return makeType<t, i>(
			{
				k: "refine",
				base: { k: "unknown" },
				pred: value => {
					const result = schema(value);
					return result instanceof OmpErrors ? result : true;
				},
				expected: schema.expression,
				json: { ...json },
			},
			EMPTY_STEPS,
			EMPTY_META,
		);
	}
}

export declare namespace type {
	export const string: TD.StringKeyword;
	export const parse: TD.ParseKeyword;
	export const number: TD.NumberKeyword;
	export const arrayIndex: TD.FluentType<string>;
	export const boolean: TD.FluentType<boolean>;
	export const bigint: TD.FluentType<bigint>;
	export const symbol: TD.FluentType<symbol>;
	export const object: TD.FluentType<object>;
	export const unknown: TD.FluentType<unknown>;
	export const any: TD.FluentType<unknown>;
	export const never: TD.FluentType<never>;
	export const keywords: TD.TypeKeywordsNamespace;
	export const Date: TD.FluentType<globalThis.Date>;
	export const match: TD.MatchParser;
	export const fn: TD.FnParser;
}

function defineLazy<V>(target: object, key: PropertyKey, create: () => V): void {
	Object.defineProperty(target, key, {
		configurable: true,
		enumerable: true,
		get() {
			const value = create();
			Object.defineProperty(target, key, { value, configurable: true, enumerable: true, writable: false });
			return value;
		},
	});
}

const STRING_SUBKEYWORDS =
	"alpha alphanumeric base64 capitalize creditCard date digits email hex integer ip json lower normalize numeric regex semver trim upper url uuid".split(
		" ",
	);

defineLazy(type, "string", () => {
	const base = makeType<string>({ k: "string" }, EMPTY_STEPS, EMPTY_META);
	let full: TD.StringKeyword | undefined;
	for (const key of STRING_SUBKEYWORDS)
		defineLazy(base, key, () => Reflect.get((full ??= loadArkExtras().buildStringKeyword()), key));
	return base as unknown as TD.StringKeyword;
});
defineLazy(
	type,
	"parse",
	(): TD.ParseKeyword =>
		Object.fromEntries(
			(["number", "integer", "json", "date", "url", "boolean", "bigint"] as const).map(k => [
				k,
				keywordSchema<unknown, string>(`parse.${k}`),
			]),
		) as unknown as TD.ParseKeyword,
);
defineLazy(type, "number", (): TD.NumberKeyword =>
	Object.assign(makeType<number>({ k: "number" }, EMPTY_STEPS, EMPTY_META), {
		integer: makeType<number>({ k: "number", int: true }, EMPTY_STEPS, EMPTY_META),
	}),
);
defineLazy(type, "arrayIndex", () =>
	makeType<string>(
		{
			k: "refine",
			base: { k: "string" },
			pred: v => typeof v === "string" && /^(?:0|[1-9]\d*)$/.test(v),
			expected: "a non-negative integer string",
		},
		EMPTY_STEPS,
		EMPTY_META,
	),
);
for (const [name, ir] of [
	["boolean", { k: "boolean" }],
	["bigint", { k: "bigint" }],
	["symbol", { k: "symbol" }],
	["object", { k: "anyobject" }],
	["unknown", { k: "unknown" }],
	["never", { k: "never" }],
	["null", { k: "null" }],
	["undefined", { k: "undefined" }],
	["true", { k: "lit", v: true }],
	["false", { k: "lit", v: false }],
] as const) {
	defineLazy(type, name, () => makeType(ir as IR, EMPTY_STEPS, EMPTY_META));
}
defineLazy(type, "any", () => type.unknown);
defineLazy(type, "keywords", () => loadArkExtras().buildKeywordsNamespace());
defineLazy(type, "Date", () =>
	makeType<globalThis.Date>({ k: "instance", ctor: globalThis.Date, expected: "a Date" }, EMPTY_STEPS, EMPTY_META),
);
defineLazy(type, "match", () => match);
defineLazy(type, "fn", () => loadArkExtras().makeFn());

export function scope(aliases: Record<string, unknown>, options?: TD.ScopeOptions): TD.TypeScope {
	return loadArkExtras().buildScope(aliases, options);
}

export namespace scope {
	export function define<const aliases>(definitions: aliases): aliases {
		return definitions;
	}
}

export { hasMorph };
