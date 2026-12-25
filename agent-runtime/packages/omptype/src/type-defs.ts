/**
 * TypeScript type surface for `omptype` (`type.ts` re-exports via `export type *`).
 * Separated from runtime code so Bun skips parsing type-only declarations on import.
 */
import type { ErrorConfig, OmpErrors } from "./errors";
import type { InferDef, InferDefIn, InferObjectLiteral, InferObjectLiteralIn, InferString } from "./infer";
import type { Def, IR, IR_BRAND } from "./ir";
import type { JsonSchemaOptions } from "./json-schema";
import type { Type, type as typeFn } from "./type";

export interface NarrowErrorInput {
	readonly expected: string;
	readonly actual?: unknown;
	readonly path?: readonly PropertyKey[];
	readonly relativePath?: readonly PropertyKey[];
}

/** Context passed to `.narrow()` / `.pipe()` callbacks. */
export interface NarrowContext {
	readonly path: readonly PropertyKey[];
	error(error: string | NarrowErrorInput): OmpErrors;
	mustBe(expectation: string): false;
	reject(problem: string | NarrowErrorInput): OmpErrors | false;
}

/** Schema metadata and validation-message overrides accepted by `.configure()`. */
export interface SchemaConfig extends ErrorConfig {
	readonly description?: string;
}

/** Options accepted by `Type.toJsonSchema`. */
export interface ToJsonSchemaOptions extends JsonSchemaOptions {}

declare const brand: unique symbol;

/** Inference-only nominal brand attached by `.brand(name)`. */
export type Brand<t, name extends string> = t & { readonly [brand]: name };

export interface SchemaInference<out t, i = t> {
	readonly [IR_BRAND]: true;
	readonly infer: t;
	readonly inferIn: i;
}

/** Property descriptor exposed by object schemas and consumed by `.map()`. */
export interface TypeProperty {
	readonly kind: "required" | "optional";
	readonly key: PropertyKey;
	readonly value: FluentType<unknown>;
	readonly default?: unknown;
	readonly meta: Readonly<Record<string, unknown>>;
}

/** Structural node returned by `.select()`. */
export interface SelectedNode {
	readonly kind: string;
	readonly node: IR;
	readonly unit?: unknown;
}

/** Standard Schema V1 (https://standardschema.dev) — inlined per the spec; no dependency. */
export interface StandardSchemaV1<Input = unknown, Output = Input> {
	readonly "~standard": StandardSchemaV1.Props<Input, Output>;
}

export namespace StandardSchemaV1 {
	export interface Props<Input = unknown, Output = Input> {
		readonly version: 1;
		readonly vendor: string;
		readonly validate: (value: unknown) => Result<Output> | Promise<Result<Output>>;
		readonly types?: Types<Input, Output> | undefined;
		readonly jsonSchema: {
			readonly input: (options: StandardJsonSchemaOptions) => Record<string, unknown>;
			readonly output: (options: StandardJsonSchemaOptions) => Record<string, unknown>;
		};
	}
	export type Result<Output> = SuccessResult<Output> | FailureResult;
	export interface SuccessResult<Output> {
		readonly value: Output;
		readonly issues?: undefined;
	}
	export interface FailureResult {
		readonly issues: readonly Issue[];
	}
	export interface Issue {
		readonly message: string;
		readonly path?: readonly PropertyKey[] | undefined;
	}
	export interface Types<Input = unknown, Output = Input> {
		readonly input: Input;
		readonly output: Output;
	}
}

export interface StandardJsonSchemaOptions {
	readonly target: "draft-2020-12" | "draft-07" | string;
	readonly libraryOptions?: {
		readonly dialect?: string | null;
		readonly fallback?: JsonSchemaOptions["fallback"];
	};
}

export interface ConfigureSelector {
	readonly kind?: string;
	readonly where?: (node: { readonly domain?: string; readonly kind: string }) => boolean;
}

export type MergeTypes<left, right> = left extends object
	? right extends object
		? Omit<left, keyof right> & right
		: right
	: right;

type SimplifyNary<t> = t extends object ? { [key in keyof t]: t[key] } : t;
type UnionToIntersection<union> = (union extends unknown ? (value: union) => void : never) extends (
	value: infer intersection,
) => void
	? intersection
	: never;

export type NaryOrOutput<definitions extends readonly unknown[]> = InferDef<definitions[number]>;
export type NaryOrInput<definitions extends readonly unknown[]> = InferDefIn<definitions[number]>;
export type NaryAndOutput<definitions extends readonly unknown[]> = definitions extends readonly []
	? unknown
	: SimplifyNary<UnionToIntersection<InferDef<definitions[number]>>>;
export type NaryAndInput<definitions extends readonly unknown[]> = definitions extends readonly []
	? unknown
	: SimplifyNary<UnionToIntersection<InferDefIn<definitions[number]>>>;
type ReduceNaryMergeOutput<definitions extends readonly unknown[], result = {}> = definitions extends readonly [
	infer head,
	...infer tail,
]
	? ReduceNaryMergeOutput<tail, SimplifyNary<MergeTypes<result, InferDef<head>>>>
	: definitions extends readonly []
		? result
		: {};
type ReduceNaryMergeInput<definitions extends readonly unknown[], result = {}> = definitions extends readonly [
	infer head,
	...infer tail,
]
	? ReduceNaryMergeInput<tail, SimplifyNary<MergeTypes<result, InferDefIn<head>>>>
	: definitions extends readonly []
		? result
		: {};
export type NaryMergeOutput<definitions extends readonly unknown[]> = definitions extends readonly []
	? object
	: ReduceNaryMergeOutput<definitions>;
export type NaryMergeInput<definitions extends readonly unknown[]> = definitions extends readonly []
	? object
	: ReduceNaryMergeInput<definitions>;

type PipeItemOutput<item> =
	item extends SchemaInference<infer output, unknown>
		? output
		: item extends (data: never, ...arguments_: never[]) => infer output
			? Exclude<output, OmpErrors>
			: InferDef<item>;
export type NaryPipeOutput<items extends readonly unknown[]> = items extends readonly [
	...(readonly unknown[]),
	infer last,
]
	? PipeItemOutput<last>
	: unknown;
export type NaryPipeInput<items extends readonly unknown[]> = items extends readonly [
	infer first,
	...(readonly unknown[]),
]
	? first extends SchemaInference<unknown, infer input>
		? input
		: first extends (data: infer input, ...arguments_: never[]) => unknown
			? input
			: InferDefIn<first>
	: unknown;

export interface FluentMethods<t, i> {
	describe(description: string): FluentType<t, i>;
	configure(config: SchemaConfig, selector?: "self" | ConfigureSelector): FluentType<t, i>;
	default(value: i | (() => i)): FluentType<t, i | undefined>;
	optional(): readonly [SchemaInference<t, i>, "?"];
	or<r, ri>(def: SchemaInference<r, ri>): FluentType<t | r, i | ri>;
	or<const def extends string>(def: def): FluentType<t | InferString<def>, i | InferString<def>>;
	or<const def extends Record<string, unknown>>(
		def: def,
	): FluentType<t | InferObjectLiteral<def>, i | InferObjectLiteralIn<def>>;
	or(def: Def): FluentType<unknown>;
	and<r, ri>(def: SchemaInference<r, ri>): FluentType<t & r, i & ri>;
	and<const def extends Record<string, unknown>>(
		def: def,
	): FluentType<t & InferObjectLiteral<def>, i & InferObjectLiteralIn<def>>;
	and(def: Def): FluentType<unknown>;
	equals(def: Def): boolean;
	ifEquals(def: Def): FluentType<t, i> | undefined;
	ifExtends(def: Def): FluentType<t, i> | undefined;
	extends(def: Def): boolean;
	overlaps(def: Def): boolean;
	distribute<r>(
		mapper: (branch: FluentType<unknown>) => SchemaInference<r>,
		reducer?: (branches: readonly SchemaInference<r>[]) => SchemaInference<unknown>,
	): FluentType<r>;
	select(kind: string): readonly SelectedNode[];
	array(): FluentType<t[], i[]>;
	atLeastLength(bound: number): FluentType<t, i>;
	atMostLength(bound: number): FluentType<t, i>;
	moreThanLength(bound: number): FluentType<t, i>;
	lessThanLength(bound: number): FluentType<t, i>;
	exactlyLength(bound: number): FluentType<t, i>;
	atLeast(bound: number): FluentType<t, i>;
	atMost(bound: number): FluentType<t, i>;
	moreThan(bound: number): FluentType<t, i>;
	lessThan(bound: number): FluentType<t, i>;
	divisibleBy(divisor: number): FluentType<t, i>;
	positive(): FluentType<t, i>;
	negative(): FluentType<t, i>;
	nonNegative(): FluentType<t, i>;
	nonPositive(): FluentType<t, i>;
	matching(pattern: RegExp): FluentType<t, i>;
	atOrAfter(bound: Date | number): FluentType<t, i>;
	atOrBefore(bound: Date | number): FluentType<t, i>;
	laterThan(bound: Date | number): FluentType<t, i>;
	earlierThan(bound: Date | number): FluentType<t, i>;
	readonly pipe: PipeMethod<t, i>;
	to<const def>(def: def): FluentType<InferDef<def>, i>;
	filter<narrowed extends i>(fn: (data: i, ctx: NarrowContext) => data is narrowed): FluentType<t, narrowed>;
	filter(fn: (data: i, ctx: NarrowContext) => boolean | OmpErrors): FluentType<t, i>;
	narrow<narrowed extends t>(fn: (data: t, ctx: NarrowContext) => data is narrowed): FluentType<narrowed, i>;
	narrow(fn: (data: t, ctx: NarrowContext) => boolean | OmpErrors): FluentType<t, i>;
	brand<const name extends string>(name: name): FluentType<Brand<t, name>, i>;
	as<castTo>(): FluentType<castTo, i>;
	readonly(): FluentType<Readonly<t>, i>;
	extract<r, ri>(def: SchemaInference<r, ri>): FluentType<Extract<t, r>, Extract<i, ri>>;
	extract<const def extends string>(def: def): FluentType<Extract<t, InferString<def>>, Extract<i, InferString<def>>>;
	extract(def: Def): FluentType<unknown>;
	exclude<r, ri>(def: SchemaInference<r, ri>): FluentType<Exclude<t, r>, Exclude<i, ri>>;
	exclude<const def extends string>(def: def): FluentType<Exclude<t, InferString<def>>, Exclude<i, InferString<def>>>;
	exclude(def: Def): FluentType<unknown>;
	onUndeclaredKey(behavior: "ignore" | "reject" | "delete"): FluentType<t, i>;
	onDeepUndeclaredKey(behavior: "ignore" | "reject" | "delete"): FluentType<t, i>;
}

interface PipeMethod<t, i> {
	<r>(fn: (data: t, ctx: NarrowContext) => r): FluentType<Exclude<r, OmpErrors>, i>;
	<r, ri>(schema: SchemaInference<r, ri>): FluentType<r, i>;
	(...steps: readonly unknown[]): FluentType<unknown, i>;
	readonly try: {
		<r>(fn: (data: t, ctx: NarrowContext) => r): FluentType<Exclude<r, OmpErrors>, i>;
		(...steps: readonly unknown[]): FluentType<unknown, i>;
	};
}

export type InputObject<i> = i extends object ? i : object;

export interface ObjectMethods<t extends object, i> {
	readonly props: readonly TypeProperty[];
	map(
		mapper: (property: TypeProperty) => TypeProperty | readonly TypeProperty[],
	): FluentType<Record<PropertyKey, unknown>>;
	keyof(): FluentType<Extract<keyof t, PropertyKey>, Extract<keyof InputObject<i>, PropertyKey>>;
	get<const path extends readonly PropertyKey[]>(...path: path): FluentType<unknown>;
	pick<const keys extends readonly (keyof t)[]>(
		...keys: keys
	): FluentType<Pick<t, keys[number]>, Pick<InputObject<i>, Extract<keys[number], keyof InputObject<i>>>>;
	omit<const keys extends readonly (keyof t)[]>(
		...keys: keys
	): FluentType<Omit<t, keys[number]>, Omit<InputObject<i>, Extract<keys[number], keyof InputObject<i>>>>;
	partial(): FluentType<Partial<t>, Partial<InputObject<i>>>;
	required(): FluentType<Required<t>, Required<InputObject<i>>>;
	merge<r, ri>(def: SchemaInference<r, ri>): FluentType<MergeTypes<t, r>, MergeTypes<i, ri>>;
	merge<const def extends Record<string, unknown>>(
		def: def,
	): FluentType<MergeTypes<t, InferObjectLiteral<def>>, MergeTypes<i, InferObjectLiteralIn<def>>>;
	merge(def: Def): FluentType<unknown>;
}

type ObjectMethodsFor<t, i> = [t] extends [never]
	? unknown
	: [t] extends [readonly unknown[]]
		? unknown
		: [t] extends [object]
			? ObjectMethods<t & object, i>
			: unknown;

export interface FluentBase<t = unknown, i = t> extends Type<t, i>, FluentMethods<t, i> {}

/** Callable schema with fluent methods specialized to its output and input. */
export type FluentType<t = unknown, i = t> = FluentBase<t, i> & ObjectMethodsFor<t, i>;

type FnDefinition = Def | SchemaInference<unknown, unknown>;

/** Function returned by `type.fn`: arguments and an optional return are validated at every call. */
export type TypedFunction<
	parameters extends readonly unknown[] = readonly unknown[],
	returns = unknown,
	declaredReturns = returns,
> = ((...arguments_: parameters) => returns) & {
	readonly params: FluentType<parameters>;
	readonly returns: FluentType<declaredReturns>;
	readonly expression: string;
	readonly raw: (...arguments_: parameters) => returns;
};

type InferFnDefinition<definition> =
	definition extends SchemaInference<infer output, unknown> ? output : InferDef<definition>;

type InferFnParameters<
	definitions extends readonly unknown[],
	accumulator extends readonly unknown[] = [],
> = definitions extends readonly [infer head, ...infer tail]
	? head extends ":"
		? accumulator
		: InferFnParameters<tail, readonly [...accumulator, InferFnDefinition<head>]>
	: accumulator;

type InferFnReturn<definitions extends readonly unknown[], inferred> = definitions extends readonly [
	...(readonly unknown[]),
	":",
	infer returns,
]
	? InferFnDefinition<returns>
	: inferred;

type DeclaredFnReturn<definitions extends readonly unknown[]> = definitions extends readonly [
	...(readonly unknown[]),
	":",
	infer returns,
]
	? InferFnDefinition<returns>
	: unknown;

type FnFactory<definitions extends readonly FnDefinition[]> = <result>(
	implementation: (...arguments_: InferFnParameters<definitions>) => InferFnReturn<definitions, result>,
) => TypedFunction<InferFnParameters<definitions>, InferFnReturn<definitions, result>, DeclaredFnReturn<definitions>>;

/** Parses function parameter schemas and validates calls and declared returns. */
export interface FnParser {
	<const definitions extends readonly FnDefinition[]>(...definitions: definitions): FnFactory<definitions>;
	raw<const definitions extends readonly FnDefinition[]>(...definitions: definitions): FnFactory<definitions>;
}

/** Callable runtime generic returned by `type("<t>", def)` and `type.generic(...)`. */
export type Generic = (...arguments_: readonly unknown[]) => BaseType;

/** Schema arguments passed to a callback-bodied runtime generic. */
export interface GenericArguments {
	readonly [name: string]: BaseType;
}

export interface GenericBuilder {
	(definition: (arguments_: GenericArguments) => unknown, hkt?: unknown): Generic;
	(definition: unknown, hkt?: unknown): Generic;
}

export interface ParsedStringKeyword<parsed> extends FluentType<string> {
	readonly parse: FluentType<parsed, string>;
}

export interface PreformattedKeyword extends FluentType<string, string> {
	readonly preformatted: FluentType<string>;
}

export interface Base64Keyword extends FluentType<string> {
	readonly url: FluentType<string>;
}

export interface DateStringKeyword extends ParsedStringKeyword<Date> {
	readonly iso: ParsedStringKeyword<Date>;
	readonly epoch: ParsedStringKeyword<Date>;
}

export interface IpKeyword extends FluentType<string> {
	readonly v4: FluentType<string>;
	readonly v6: FluentType<string>;
}

export type UuidKeyword = FluentType<string> &
	Readonly<Record<`v${1 | 2 | 3 | 4 | 5 | 6 | 7 | 8}`, FluentType<string>>>;

export type NormalizeKeyword = PreformattedKeyword &
	Readonly<Record<"NFC" | "NFD" | "NFKC" | "NFKD", PreformattedKeyword>>;

export interface ParseKeyword {
	readonly number: FluentType<number, string>;
	readonly integer: FluentType<number, string>;
	readonly json: FluentType<unknown, string>;
	readonly date: FluentType<Date, string>;
	readonly url: FluentType<URL, string>;
	readonly boolean: FluentType<boolean, string>;
	readonly bigint: FluentType<bigint, string>;
}

export type StringKeyword = FluentType<string> &
	Readonly<
		Record<
			"alpha" | "alphanumeric" | "creditCard" | "digits" | "email" | "hex" | "regex" | "semver",
			FluentType<string>
		> &
			Record<"capitalize" | "lower" | "trim" | "upper", PreformattedKeyword>
	> & {
		readonly base64: Base64Keyword;
		readonly date: DateStringKeyword;
		readonly integer: ParsedStringKeyword<number>;
		readonly ip: IpKeyword;
		readonly json: ParsedStringKeyword<unknown>;
		readonly normalize: NormalizeKeyword;
		readonly numeric: ParsedStringKeyword<number>;
		readonly url: ParsedStringKeyword<URL>;
		readonly uuid: UuidKeyword;
	};

export interface NumberKeyword extends FluentType<number> {
	readonly integer: FluentType<number>;
}

export type Constructed<ctor> = ctor extends abstract new (...args: never[]) => infer instance ? instance : never;

export type MatchDefault<input = unknown, output = unknown> =
	| "assert"
	| "never"
	| "reject"
	| ((input: input, ...args: readonly unknown[]) => output);

export type MatchCaseOutput<cases> = {
	[key in keyof cases]: cases[key] extends (...args: never[]) => infer output ? output : never;
}[keyof cases];

export type Matcher<input = unknown, output = unknown> = FluentType<output, input> &
	(<const value extends input>(value: value, ...args: readonly unknown[]) => output | OmpErrors);

export interface MatchParser<input = unknown, output = never> {
	<const cases extends Record<PropertyKey, unknown>>(
		cases: cases,
	): MatchParser<input, output | MatchCaseOutput<cases>> | Matcher<input, output | MatchCaseOutput<cases>>;
	case<const definition, result>(
		definition: definition,
		resolver: (value: InferDef<definition>, ...args: readonly unknown[]) => result,
	): MatchParser<input, output | result>;
	match<const cases extends Record<PropertyKey, unknown>>(
		cases: cases,
	): MatchParser<input, output | MatchCaseOutput<cases>> | Matcher<input, output | MatchCaseOutput<cases>>;
	default<const result>(fallback: MatchDefault<input, result>): Matcher<input, output | result>;
	at<const key extends PropertyKey>(key: key): MatchParser<input, output>;
	at<const key extends PropertyKey, cases extends Record<PropertyKey, unknown>>(
		key: key,
		cases: cases,
	): MatchParser<input, output | MatchCaseOutput<cases>> | Matcher<input, output | MatchCaseOutput<cases>>;
	strings<const cases extends Record<PropertyKey, unknown>>(
		cases: cases,
	): MatchParser<input, output | MatchCaseOutput<cases>> | Matcher<input, output | MatchCaseOutput<cases>>;
	in<narrowed>(): MatchParser<narrowed, output>;
	in<const definition>(definition: definition): MatchParser<InferDef<definition>, output>;
}

export interface DeclaredParser<declared> {
	type<const definition>(definition: definition): FluentType<declared, InferDefIn<definition>>;
}

export interface TypeKeywordsNamespace {
	readonly number: { readonly integer: FluentType<number> };
	readonly Map: FluentType<Map<unknown, unknown>>;
	readonly Set: FluentType<Set<unknown>>;
	readonly RegExp: FluentType<RegExp>;
	readonly File: FluentType<File>;
	readonly Error: FluentType<Error>;
	readonly Function: FluentType<Function>;
	readonly Array: {
		liftFrom<const definition>(
			definition: definition,
		): FluentType<InferDef<definition>[], InferDefIn<definition> | InferDefIn<definition>[]>;
	};
	Record<const key, const value>(
		key: key,
		value: value,
	): FluentType<
		Record<Extract<InferDef<key>, PropertyKey>, InferDef<value>>,
		Record<Extract<InferDefIn<key>, PropertyKey>, InferDefIn<value>>
	>;
	Partial<const definition>(
		definition: definition,
	): FluentType<Partial<InferDef<definition>>, Partial<InputObject<InferDefIn<definition>>>>;
	Required<const definition>(
		definition: definition,
	): FluentType<Required<InferDef<definition>>, Required<InputObject<InferDefIn<definition>>>>;
	Pick<const definition, const keys extends readonly PropertyKey[]>(
		definition: definition,
		...keys: keys
	): FluentType<
		Pick<InferDef<definition>, Extract<keys[number], keyof InferDef<definition>>>,
		Pick<InputObject<InferDefIn<definition>>, Extract<keys[number], keyof InputObject<InferDefIn<definition>>>>
	>;
	Omit<const definition, const keys extends readonly PropertyKey[]>(
		definition: definition,
		...keys: keys
	): FluentType<
		Omit<InferDef<definition>, Extract<keys[number], keyof InferDef<definition>>>,
		Omit<InputObject<InferDefIn<definition>>, Extract<keys[number], keyof InputObject<InferDefIn<definition>>>>
	>;
	Merge<const left, const right>(
		left: left,
		right: right,
	): FluentType<MergeTypes<InferDef<left>, InferDef<right>>, MergeTypes<InferDefIn<left>, InferDefIn<right>>>;
	readonly object: {
		readonly json: FluentType<unknown> & { readonly stringify: FluentType<string, unknown> };
	};
	readonly unknown: { readonly any: FluentType<unknown> };
}

export interface ScopeOptions {
	jitless?: boolean;
	clone?: false | ((input: unknown) => unknown);
	divisor?: SchemaConfig;
}

export type ScopedBuilder = (<const definition>(
	definition: definition,
) => FluentType<InferDef<definition>, InferDefIn<definition>>) &
	typeof typeFn;

export interface TypeScope {
	readonly type: ScopedBuilder;
	readonly match: MatchParser;
	readonly json: Record<string, unknown>;
	define<const definition>(definition: definition): definition;
	resolve(name: string): BaseType;
	import(...names: readonly string[]): Record<string, unknown>;
	export(...names: readonly string[]): Record<string, BaseType>;
}

/** A schema whose output type is not statically known (`type.raw` results). */
export type BaseType = FluentType<unknown, unknown>;

/**
 * Minimal structural constraint matching any omptype schema.
 * Method syntax keeps parameter positions bivariant and avoids deep recursive instantiation.
 */
export interface AnyType {
	(data: unknown): unknown;
	readonly [IR_BRAND]: true;
	readonly ir: IR;
	readonly infer: unknown;
	readonly inferIn: unknown;
	readonly hasDefault: boolean;
	readonly description?: string;
	run(data: unknown): unknown;
	assert(data: unknown): unknown;
	allows(data: unknown): boolean;
	toJsonSchema(options?: ToJsonSchemaOptions): Record<string, unknown>;
	describe(description: string): AnyType;
	default(value: unknown): AnyType;
	or(def: Def): AnyType;
	and(def: Def): AnyType;
	pipe(fn: (data: never, ctx: NarrowContext) => unknown): AnyType;
	narrow(fn: (data: never, ctx: NarrowContext) => unknown): AnyType;
	array(): AnyType;
}

declare const submoduleType: unique symbol;

type BoundAlias<value> = value extends Submodule<infer aliases> ? Submodule<aliases> : FluentType<value>;

export type Module<aliases extends Record<string, unknown>> = {
	readonly [name in keyof aliases]: BoundAlias<aliases[name]>;
};

export type Submodule<aliases extends Record<string, unknown>> = {
	readonly [submoduleType]?: aliases;
} & {
	readonly [name in keyof aliases]: BoundAlias<aliases[name]>;
};

export type BoundModule<
	exports extends Record<string, unknown>,
	_allAliases extends Record<string, unknown> = exports,
> = Module<exports>;

export type Scope<aliases extends Record<string, unknown>> = TypeScope & {
	readonly t: aliases;
};
