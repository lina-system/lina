/**
 * Schema IR and the ArkType-compatible definition parser.
 *
 * `parseDef` lowers string DSL, object literals, tuple expressions, and embedded
 * `Type` instances into a small IR tree consumed by `interp.ts`, `compile.ts`,
 * and `json-schema.ts`. Core primitive keywords are inlined here so plain `type()`
 * never loads `keywords.ts`.
 */
import type * as ArkExtrasMod from "./ark-extras";
import { type ErrorConfig, OmpErrors, OmpTypeError } from "./errors";
import type * as KeywordsMod from "./keywords";

let keywordsMod: typeof KeywordsMod | undefined;
const loadKeywords = (): typeof KeywordsMod => (keywordsMod ??= require("./keywords") as typeof KeywordsMod);
const patternIR = (regex: RegExp): IR => loadKeywords().patternIR(regex);
const templateIR = (source: string): IR => loadKeywords().templateIR(source);

/** Brand carried by `Type` instances so the parser can embed them in defs. */
export const IR_BRAND: unique symbol = Symbol("omptype.schema");

const kMorph: unique symbol = Symbol("omptype.hasMorph");
const kMorphOwner: unique symbol = Symbol("omptype.hasMorphOwner");
const kAlias: unique symbol = Symbol("omptype.hasAlias");
const kAliasOwner: unique symbol = Symbol("omptype.hasAliasOwner");
const kSimple: unique symbol = Symbol("omptype.simple");
const kSimpleOwner: unique symbol = Symbol("omptype.simpleOwner");

const simpleIR = <T extends IR>(ir: T): T => {
	ir[kSimple] = true;
	ir[kSimpleOwner] = ir;
	ir[kMorph] = false;
	ir[kMorphOwner] = ir;
	ir[kAlias] = false;
	ir[kAliasOwner] = ir;
	return ir;
};

const IR_STRING: IR = simpleIR({ k: "string" });
const IR_NUMBER: IR = simpleIR({ k: "number" });
const IR_INTEGER: IR = simpleIR({ k: "number", int: true });
const IR_BOOLEAN: IR = simpleIR({ k: "boolean" });
const IR_SYMBOL: IR = simpleIR({ k: "symbol" });
const IR_UNKNOWN: IR = simpleIR({ k: "unknown" });

const CORE_KEYWORDS: Record<string, IR> = Object.assign(Object.create(null), {
	string: IR_STRING,
	number: IR_NUMBER,
	"number.integer": IR_INTEGER,
	boolean: IR_BOOLEAN,
	bigint: simpleIR({ k: "bigint" }),
	symbol: IR_SYMBOL,
	never: simpleIR({ k: "never" }),
	null: simpleIR({ k: "null" }),
	undefined: simpleIR({ k: "undefined" }),
	unknown: IR_UNKNOWN,
	any: IR_UNKNOWN,
	"unknown.any": IR_UNKNOWN,
	object: simpleIR({ k: "anyobject" }),
	true: simpleIR({ k: "lit", v: true }),
	false: simpleIR({ k: "lit", v: false }),
	"string.url": simpleIR({ k: "string", url: true }),
	Date: simpleIR({ k: "instance", ctor: Date, expected: "a Date" }),
	Array: simpleIR({ k: "array", el: IR_UNKNOWN }),
	Key: simpleIR({ k: "union", members: [IR_STRING, IR_SYMBOL] }),
});

export function keywordIR(name: string): IR | undefined {
	return CORE_KEYWORDS[name] ?? loadKeywords().keywordIR(name);
}

interface IRAnalysis {
	[kMorph]?: boolean;
	[kMorphOwner]?: object;
	[kAlias]?: boolean;
	[kAliasOwner]?: object;
	[kSimple]?: boolean;
	[kSimpleOwner]?: object;
	cfg?: ErrorConfig;
	descAuto?: boolean;
}

export interface EmbeddableSchema {
	[IR_BRAND]: true;
	ir: IR;
	hasSteps: boolean;
	stepOut?: IR;
	opaqueOutput?: boolean;
	defaultValue?: unknown;
	hasDefault: boolean;
	defaultOutput?: unknown;
	hasDefaultOutput?: boolean;
	description?: string;
	run(value: unknown, path?: readonly PropertyKey[]): unknown;
}

export type Extras = "keep" | "reject" | "delete";
export type Constructor = abstract new (...args: never[]) => object;

export interface MorphContext {
	error(expectation: string): OmpErrors;
	reject(expectation: string): OmpErrors;
}

export interface TupleItemIR {
	val: IR;
	opt: boolean;
	def?: unknown;
	defFactory?: boolean;
	hasDefault?: boolean;
	defValidated?: boolean;
}

export type ObjectIR = Extract<IR, { k: "object" }>;

export interface TupleIR {
	k: "tuple";
	prefix: TupleItemIR[];
	variadic?: IR;
	postfix: IR[];
	desc?: string;
}

export type IR = IRAnalysis &
	(
		| { k: "unknown" | "null" | "undefined" | "boolean" | "bigint" | "symbol" | "never" | "anyobject"; desc?: string }
		| { k: "string"; min?: number; max?: number; url?: boolean; desc?: string }
		| {
				k: "number";
				min?: number;
				max?: number;
				xmin?: boolean;
				xmax?: boolean;
				int?: boolean;
				divisor?: number;
				desc?: string;
		  }
		| { k: "lit"; v: unknown; desc?: string }
		| { k: "union"; members: IR[]; desc?: string }
		| { k: "intersection"; members: IR[]; desc?: string }
		| { k: "array"; el: IR; min?: number; max?: number; desc?: string }
		| TupleIR
		| {
				k: "object";
				props: PropIR[];
				index?: IR;
				symbolIndex?: IR;
				patternIndexes?: { key: IR; val: IR }[];
				extras: Extras;
				desc?: string;
		  }
		| {
				k: "refine";
				base: IR;
				pred: (value: unknown) => boolean | OmpErrors;
				check?: (value: unknown) => boolean;
				expected: string;
				json?: Record<string, unknown>;
				desc?: string;
		  }
		| { k: "morph"; input: IR; fn: (value: unknown, context: MorphContext) => unknown; out?: IR; desc?: string }
		| { k: "instance"; ctor: Constructor; expected: string; desc?: string }
		| { k: "alias"; name: string; resolve: () => IR; desc?: string }
		| { k: "sub"; schema: EmbeddableSchema; desc?: string }
	);

export interface PropIR {
	key: PropertyKey;
	opt: boolean;
	val: IR;
	def?: unknown;
	defFactory?: boolean;
	hasDefault?: boolean;
	defValidated?: boolean;
}

export type Def = string | RegExp | Date | EmbeddableSchema | readonly unknown[] | { readonly [k: string]: unknown };

// ── tokenizer ────────────────────────────────────────────────────────────────

type Tok =
	| { t: "id" | "str" | "op"; v: string }
	| { t: "num"; v: number }
	| { t: "bigint"; v: bigint }
	| { t: "date"; v: Date }
	| { t: "regex"; v: RegExp };

const operators: Record<string, Tok> = Object.create(null);
for (const v of ["|", "&", "(", ")", "[", "]", "=", "?", "%", ",", "#", "<", ">", "<=", ">=", "=="])
	operators[v] = { t: "op", v };

const isIdentStart = (code: number): boolean =>
	(code >= 65 && code <= 90) || (code >= 97 && code <= 122) || code === 95 || code === 36;

function tokenize(src: string): Tok[] {
	const toks: Tok[] = [];
	const n = src.length;
	for (let i = 0; i < n;) {
		const c = src[i];
		if (c === " " || c === "\t" || c === "\n" || c === "\r") {
			i++;
			continue;
		}
		const op = operators[c];
		if (op) {
			if ((c === "=" || c === "<" || c === ">") && src[i + 1] === "=") {
				toks.push(operators[`${c}=`]);
				i += 2;
			} else {
				toks.push(op);
				i++;
			}
			continue;
		}
		if (c === "d" && (src[i + 1] === "'" || src[i + 1] === '"')) {
			const end = src.indexOf(src[i + 1], i + 2);
			if (end < 0) throw new OmpTypeError(`unterminated date literal in "${src}"`);
			const raw = src.slice(i + 2, end).trim();
			const value = /^\d+$/.test(raw) ? new Date(Number(raw)) : new Date(raw);
			if (Number.isNaN(value.valueOf())) throw new OmpTypeError(`invalid date literal in "${src}"`);
			toks.push({ t: "date", v: value });
			i = end + 1;
			continue;
		}
		if (c === "'" || c === '"') {
			let j = i + 1;
			let value = "";
			for (; j < n && src[j] !== c; j++) {
				if (src[j] === "\\" && ++j >= n) break;
				value += src[j];
			}
			if (j >= n) throw new OmpTypeError(`unterminated string literal in "${src}"`);
			toks.push({ t: "str", v: value });
			i = j + 1;
			continue;
		}
		if (c === "/") {
			let j = i + 1;
			for (; j < n; j++) {
				if (src[j] === "\\") j++;
				else if (src[j] === "/") break;
			}
			if (j >= n) throw new OmpTypeError(`unterminated regular expression in "${src}"`);
			let end = j + 1;
			while (end < n && /[dgimsuvy]/.test(src[end])) end++;
			try {
				toks.push({ t: "regex", v: new RegExp(src.slice(i + 1, j), src.slice(j + 1, end)) });
			} catch {
				throw new OmpTypeError(`invalid regular expression "${src.slice(i, end)}"`);
			}
			i = end;
			continue;
		}
		if ((c >= "0" && c <= "9") || (c === "-" && i + 1 < n && src[i + 1] >= "0" && src[i + 1] <= "9")) {
			let j = i + 1;
			while (j < n && /[\w.+-]/.test(src[j])) j++;
			const raw = src.slice(i, j);
			if (/^-?(?:0|[1-9]\d*)n$/.test(raw) && raw !== "-0n") {
				toks.push({ t: "bigint", v: BigInt(raw.slice(0, -1)) });
			} else {
				const value = Number(raw);
				if (!/^-?(?:0|[1-9]\d*)(?:\.\d+)?$/.test(raw) || Object.is(value, -0) || String(value) !== raw)
					throw new OmpTypeError(`Malformed number literal '${raw}'`);
				toks.push({ t: "num", v: value });
			}
			i = j;
			continue;
		}
		if (isIdentStart(src.charCodeAt(i))) {
			let j = i + 1;
			for (; j < n; j++) {
				const code = src.charCodeAt(j);
				if (!isIdentStart(code) && (code < 48 || code > 57) && code !== 46) break;
			}
			toks.push({ t: "id", v: src.slice(i, j) });
			i = j;
			continue;
		}
		throw new OmpTypeError(`unexpected character '${c}' in "${src}"`);
	}
	return toks;
}

// ── string-definition parser ─────────────────────────────────────────────────

const CMP: Record<string, true> = { "<": true, "<=": true, ">": true, ">=": true };

export interface AliasResolver {
	(name: string): IR | undefined;
	hasGeneric?(name: string): boolean;
	generic?(name: string, arguments_: readonly IR[]): IR | undefined;
}

/** Resolvers that only intercept `this` may still share the global string-def cache for `this`-free inputs. */
const THIS_ONLY_RESOLVERS = new WeakSet<AliasResolver>();
export const markThisOnlyResolver = (resolve: AliasResolver): void => {
	THIS_ONLY_RESOLVERS.add(resolve);
};

function resolveIdentifier(name: string, src: string, resolve?: AliasResolver): IR {
	const ir = resolve?.(name) ?? keywordIR(name);
	if (!ir) throw new OmpTypeError(`unknown keyword "${name}" in "${src}"`);
	return ir;
}

interface ParsedTop {
	ir: IR;
	def?: unknown;
	hasDefault: boolean;
	defValidated?: boolean;
	optional: boolean;
}

class StrParser {
	#toks: Tok[];
	#pos = 0;
	#src: string;
	#resolve: AliasResolver | undefined;

	constructor(src: string, resolve?: AliasResolver) {
		this.#src = src;
		this.#resolve = resolve;
		this.#toks = tokenize(src);
	}

	#peek(offset = 0): Tok | undefined {
		return this.#toks[this.#pos + offset];
	}

	#next(): Tok {
		const t = this.#toks[this.#pos++];
		if (!t) throw new OmpTypeError(`unexpected end of definition "${this.#src}"`);
		return t;
	}

	#eatOp(v: string): boolean {
		const t = this.#peek();
		if (t?.t !== "op" || t.v !== v) return false;
		this.#pos++;
		return true;
	}

	parseTop(): ParsedTop {
		const ir = this.parseUnion();
		let def: unknown;
		let hasDefault = false;
		if (this.#eatOp("=")) {
			const t = this.#next();
			if (t.t === "num" || t.t === "bigint" || t.t === "date" || t.t === "str") def = t.v;
			else if (t.t === "id" && (t.v === "true" || t.v === "false")) def = t.v === "true";
			else if (t.t === "id" && t.v === "null") def = null;
			else if (t.t === "id" && t.v === "undefined") def = undefined;
			else throw new OmpTypeError(`unsupported default literal in "${this.#src}"`);
			hasDefault = true;
		}
		const optional = this.#eatOp("?");
		if (this.#pos < this.#toks.length) throw new OmpTypeError(`trailing tokens in definition "${this.#src}"`);
		return { ir, def, hasDefault, optional };
	}

	parseUnion(): IR {
		const first = this.parseIntersection();
		if (!this.#eatOp("|")) return first;
		const members = [first, this.parseIntersection()];
		while (this.#eatOp("|")) members.push(this.parseIntersection());
		return { k: "union", members };
	}

	parseIntersection(): IR {
		const first = this.parseBounded();
		if (!this.#eatOp("&")) return first;
		const members = [first, this.parseBounded()];
		while (this.#eatOp("&")) members.push(this.parseBounded());
		const literal = members.find((m): m is Extract<IR, { k: "lit" }> => m.k === "lit");
		if (literal && typeof literal.v === "number") {
			for (const m of members) {
				if (
					m.k === "number" &&
					((m.int && !Number.isInteger(literal.v)) ||
						(m.divisor !== undefined && literal.v % m.divisor !== 0) ||
						(m.min !== undefined && (m.xmin ? literal.v <= m.min : literal.v < m.min)) ||
						(m.max !== undefined && (m.xmax ? literal.v >= m.max : literal.v > m.max)))
				)
					throw new OmpTypeError("literal is excluded by intersection");
			}
			return literal;
		}
		return { k: "intersection", members };
	}

	parseBounded(): IR {
		const t = this.#peek();
		const t1 = this.#peek(1);
		if ((t?.t === "num" || t?.t === "date") && t1?.t === "op" && (t1.v === "<" || t1.v === "<=")) {
			this.#pos += 2;
			const node = applyBound(this.#eatDivisor(this.parsePostfix()), flip(t1.v), t.v, this.#src);
			const t2 = this.#peek();
			if (!(t2?.t === "op" && CMP[t2.v]))
				throw new OmpTypeError(`left bound requires a corresponding right bound in "${this.#src}"`);
			if (t2.v === ">" || t2.v === ">=") throw new OmpTypeError(`right bound must use < or <= in "${this.#src}"`);
			this.#pos++;
			const hi = this.#next();
			if (hi.t !== "num" && hi.t !== "date")
				throw new OmpTypeError(`expected bound after comparator in "${this.#src}"`);
			return this.#eatArrays(applyBound(node, t2.v, hi.v, this.#src));
		}
		const node = this.#eatDivisor(this.parsePostfix());
		const t2 = this.#peek();
		if (t2?.t === "op" && t2.v === "==") {
			this.#pos++;
			const limit = this.#next();
			if (limit.t !== "num" && limit.t !== "bigint" && limit.t !== "date")
				throw new OmpTypeError(`expected literal after == in "${this.#src}"`);
			return applyEquality(node, limit.v, this.#src);
		}
		if (t2?.t === "op" && CMP[t2.v] && (this.#peek(1)?.t === "num" || this.#peek(1)?.t === "date")) {
			this.#pos++;
			const limit = this.#next() as Extract<Tok, { t: "num" | "date" }>;
			return this.#eatArrays(applyBound(node, t2.v, limit.v, this.#src));
		}
		return node;
	}

	#eatDivisor(node: IR): IR {
		if (!this.#eatOp("%")) return node;
		const d = this.#next();
		if (d.t !== "num") throw new OmpTypeError(`expected number after % in "${this.#src}"`);
		if (node.k !== "number") throw new OmpTypeError(`% requires number in "${this.#src}"`);
		if (!Number.isFinite(d.v) || !Number.isInteger(d.v) || d.v === 0)
			throw new OmpTypeError(`divisor must be a non-zero integer in "${this.#src}"`);
		return { ...node, divisor: Math.abs(d.v) };
	}

	#eatArrays(node: IR): IR {
		while (this.#eatOp("[")) {
			if (!this.#eatOp("]")) throw new OmpTypeError(`expected ']' in "${this.#src}"`);
			node = { k: "array", el: node };
		}
		return node;
	}

	parsePostfix(): IR {
		let node = this.parsePrimary();
		for (;;) {
			if (this.#eatOp("[")) {
				if (!this.#eatOp("]")) throw new OmpTypeError(`expected ']' in "${this.#src}"`);
				node = { k: "array", el: node };
			} else if (this.#eatOp("#")) {
				if (this.#next().t !== "id") throw new OmpTypeError(`expected brand name after # in "${this.#src}"`);
			} else return node;
		}
	}

	#parseGenericArguments(): IR[] {
		this.#eatOp("<");
		const args: IR[] = [];
		if (this.#eatOp(">")) return args;
		for (;;) {
			args.push(this.parseUnion());
			if (this.#eatOp(">")) return args;
			if (!this.#eatOp(",")) throw new OmpTypeError(`expected ',' or '>' in "${this.#src}"`);
			const next = this.#peek();
			if (next?.t === "op" && (next.v === "," || next.v === ">"))
				throw new OmpTypeError(`generic arguments cannot be empty in "${this.#src}"`);
		}
	}

	parsePrimary(): IR {
		const t = this.#next();
		if (t.t === "op" && t.v === "(") {
			const inner = this.parseUnion();
			if (!this.#eatOp(")")) throw new OmpTypeError(`expected ')' in "${this.#src}"`);
			return inner;
		}
		if (t.t === "str" || t.t === "num" || t.t === "bigint" || t.t === "date") return { k: "lit", v: t.v };
		if (t.t === "regex") return patternIR(t.v);
		if (t.t === "id") {
			if (t.v === "keyof") {
				try {
					return keyOf(this.parsePostfix());
				} catch (error) {
					if (error instanceof OmpTypeError) throw new OmpTypeError("keyof operand must be an object");
					throw error;
				}
			}
			if (this.#peek()?.t === "op" && this.#peek()?.v === "<") {
				if (t.v === "Array.liftFrom") {
					this.#pos++;
					const el = this.parsePrimary();
					if (!this.#eatOp(">")) throw new OmpTypeError(`expected '>' in "${this.#src}"`);
					return liftFromIR(el);
				}
				if (t.v === "Record") {
					const args = this.#parseGenericArguments();
					if (args.length !== 2) throw new OmpTypeError("Record requires two arguments");
					return { k: "object", props: [], index: args[1], extras: "keep" };
				}
				if (this.#resolve?.hasGeneric?.(t.v)) {
					const instantiated = this.#resolve.generic?.(t.v, this.#parseGenericArguments());
					if (!instantiated) throw new OmpTypeError(`unknown generic "${t.v}" in "${this.#src}"`);
					return instantiated;
				}
			}
			return resolveIdentifier(t.v, this.#src, this.#resolve);
		}
		throw new OmpTypeError(`unexpected token in "${this.#src}"`);
	}
}

const STRING_DEF_CACHE_MAX = 1_024;
const stringDefCache = new Map<string, ParsedTop>();

const isWsAt = (src: string, index: number): boolean => {
	const code = src.charCodeAt(index);
	return code === 32 || (code >= 9 && code <= 13) || (code > 127 && /\s/.test(src[index]));
};

const CORE_PARSED: Record<string, ParsedTop> = Object.create(null);
for (const name in CORE_KEYWORDS) CORE_PARSED[name] = { ir: CORE_KEYWORDS[name], hasDefault: false, optional: false };
for (const name of ["string", "number", "boolean"])
	CORE_PARSED[`${name}[]`] = {
		ir: simpleIR({ k: "array", el: CORE_KEYWORDS[name] }),
		hasDefault: false,
		optional: false,
	};

function isSimpleIdent(src: string): boolean {
	let end = src.length;
	if (end === 0 || !isIdentStart(src.charCodeAt(0))) return false;
	if (end >= 3 && src.charCodeAt(end - 2) === 91 && src.charCodeAt(end - 1) === 93) end -= 2;
	for (let i = 1; i < end; i++) {
		const c = src.charCodeAt(i);
		if (!isIdentStart(c) && (c < 48 || c > 57) && c !== 46) return false;
	}
	return true;
}

function parseStrictNumber(src: string, start: number, end: number): number | undefined {
	if (start >= end) return undefined;
	let i = start;
	if (src.charCodeAt(i) === 45) i++;
	if (i >= end) return undefined;
	let seenDot = false;
	for (let j = i; j < end; j++) {
		const c = src.charCodeAt(j);
		if (c >= 48 && c <= 57) continue;
		if (c === 46 && !seenDot && j > i && j + 1 < end) {
			seenDot = true;
			continue;
		}
		return undefined;
	}
	const raw = start === 0 && end === src.length ? src : src.slice(start, end);
	const val = Number(raw);
	return Object.is(val, -0) || String(val) !== raw ? undefined : val;
}

function readIdentEnd(src: string, start: number, limit: number): number {
	let i = start;
	while (i < limit) {
		const c = src.charCodeAt(i);
		if (!isIdentStart(c) && (c < 48 || c > 57) && c !== 46) break;
		i++;
	}
	return i;
}

function makeBoundIR(
	kind: string,
	min: number | undefined,
	xmin: boolean,
	max: number | undefined,
	xmax: boolean,
): IR | undefined {
	if (kind === "string") {
		if (
			(min !== undefined && (!Number.isInteger(min) || min < 0)) ||
			(max !== undefined && (!Number.isInteger(max) || max < 0))
		)
			return undefined;
		const lo = min === undefined ? undefined : xmin ? min + 1 : min;
		const hi = max === undefined ? undefined : xmax ? max - 1 : max;
		if ((lo !== undefined && hi !== undefined && lo > hi) || (hi !== undefined && hi < 0)) return undefined;
		const ir: Extract<IR, { k: "string" }> = { k: "string" };
		if (lo !== undefined) ir.min = lo;
		if (hi !== undefined) ir.max = hi;
		return simpleIR(ir);
	}
	if (min !== undefined && max !== undefined && (min > max || (min === max && (xmin || xmax)))) return undefined;
	const ir: Extract<IR, { k: "number" }> = kind === "number.integer" ? { k: "number", int: true } : { k: "number" };
	if (min !== undefined) {
		ir.min = min;
		ir.xmin = xmin;
	}
	if (max !== undefined) {
		ir.max = max;
		ir.xmax = xmax;
	}
	return simpleIR(ir);
}

/** Fast path for literal/keyword unions and `(a | b)[]` pervasive in tool schemas. */
function parseSimpleUnion(src: string, allowKeywords: boolean): IR | undefined {
	let i = 0;
	let endLimit = src.length;
	let wrapArray = false;
	while (i < endLimit && isWsAt(src, i)) i++;
	if (src[i] === "(" && endLimit >= i + 4 && src.endsWith(")[]")) {
		wrapArray = true;
		i++;
		endLimit -= 3;
		while (i < endLimit && isWsAt(src, i)) i++;
	}
	let first: IR | undefined;
	let members: IR[] | undefined;
	for (;;) {
		if (i >= endLimit) return undefined;
		const ch = src[i];
		let member: IR | undefined;
		if (ch === "'" || ch === '"') {
			const end = src.indexOf(ch, i + 1);
			if (end < 0 || end >= endLimit) return undefined;
			const value = src.slice(i + 1, end);
			if (value.includes("\\")) return undefined;
			member = simpleIR({ k: "lit", v: value });
			i = end + 1;
		} else if (allowKeywords && isIdentStart(src.charCodeAt(i))) {
			const j = readIdentEnd(src, i + 1, endLimit);
			member = CORE_KEYWORDS[src.slice(i, j)];
			if (member === undefined) return undefined;
			i = j;
		} else {
			return undefined;
		}
		if (members !== undefined) members.push(member);
		else if (first === undefined) first = member;
		else members = [first, member];
		while (i < endLimit && isWsAt(src, i)) i++;
		if (i === endLimit) {
			let ir: IR = first!;
			if (members !== undefined) {
				ir = { k: "union", members };
				if (isSimpleUnion(members)) simpleIR(ir);
				else {
					ir[kSimple] = false;
					ir[kSimpleOwner] = ir;
				}
			}
			if (wrapArray) {
				const arr: IR = { k: "array", el: ir };
				if (isSimpleIR(ir)) simpleIR(arr);
				else {
					arr[kSimple] = false;
					arr[kSimpleOwner] = arr;
				}
				return arr;
			}
			return ir;
		}
		if (src[i] !== "|") return undefined;
		i++;
		while (i < endLimit && isWsAt(src, i)) i++;
	}
}

/** Zero-regex fast path for bounded primitives (`number >= 0`, `0 < number <= 3600`) and primitive defaults. */
function parseSimpleBoundOrDefault(src: string): ParsedTop | undefined {
	const len = src.length;
	const c0 = src.charCodeAt(0);
	if (c0 === 110 || c0 === 115 || c0 === 98) {
		let i = readIdentEnd(src, 1, len);
		const kind = src.slice(0, i);
		if (kind !== "number" && kind !== "number.integer" && kind !== "string" && kind !== "boolean") return undefined;
		while (i < len && isWsAt(src, i)) i++;
		if (i >= len) return undefined;
		const op0 = src.charCodeAt(i);
		if (op0 === 61 && src.charCodeAt(i + 1) !== 61) {
			i++;
			while (i < len && isWsAt(src, i)) i++;
			if (i >= len) return undefined;
			let def: unknown;
			let defValidated = false;
			const ch = src.charCodeAt(i);
			if (ch === 39 || ch === 34) {
				if (src.charCodeAt(len - 1) !== ch || len - 1 === i) return undefined;
				const raw = src.slice(i + 1, len - 1);
				if (raw.includes("\\") || raw.includes(src[i])) return undefined;
				def = raw;
				defValidated = kind === "string";
			} else {
				const raw = src.slice(i);
				if (raw === "true" || raw === "false") {
					def = raw === "true";
					defValidated = kind === "boolean";
				} else if (raw === "null") def = null;
				else if (raw === "undefined") def = undefined;
				else {
					const num = parseStrictNumber(src, i, len);
					if (num === undefined) return undefined;
					def = num;
					defValidated =
						(kind === "number" && Number.isFinite(num)) || (kind === "number.integer" && Number.isInteger(num));
				}
			}
			return { ir: CORE_KEYWORDS[kind], def, hasDefault: true, defValidated, optional: false };
		}
		if ((op0 === 60 || op0 === 62) && kind !== "boolean") {
			const eq = src.charCodeAt(i + 1) === 61;
			i += eq ? 2 : 1;
			while (i < len && isWsAt(src, i)) i++;
			const val = parseStrictNumber(src, i, len);
			if (val === undefined) return undefined;
			const ir =
				op0 === 62 ? makeBoundIR(kind, val, !eq, undefined, false) : makeBoundIR(kind, undefined, false, val, !eq);
			return ir === undefined ? undefined : { ir, hasDefault: false, optional: false };
		}
		return undefined;
	}
	if ((c0 >= 48 && c0 <= 57) || c0 === 45) {
		let i = 1;
		while (i < len && ((src.charCodeAt(i) >= 48 && src.charCodeAt(i) <= 57) || src.charCodeAt(i) === 46)) i++;
		const lo = parseStrictNumber(src, 0, i);
		if (lo === undefined) return undefined;
		while (i < len && isWsAt(src, i)) i++;
		if (src.charCodeAt(i) !== 60) return undefined;
		const xmin = src.charCodeAt(i + 1) !== 61;
		i += xmin ? 1 : 2;
		while (i < len && isWsAt(src, i)) i++;
		const kindStart = i;
		i = readIdentEnd(src, i, len);
		const kind = src.slice(kindStart, i);
		if (kind !== "number" && kind !== "number.integer" && kind !== "string") return undefined;
		while (i < len && isWsAt(src, i)) i++;
		if (src.charCodeAt(i) !== 60) return undefined;
		const xmax = src.charCodeAt(i + 1) !== 61;
		i += xmax ? 1 : 2;
		while (i < len && isWsAt(src, i)) i++;
		const hi = parseStrictNumber(src, i, len);
		if (hi === undefined) return undefined;
		const ir = makeBoundIR(kind, lo, xmin, hi, xmax);
		return ir === undefined ? undefined : { ir, hasDefault: false, optional: false };
	}
	return undefined;
}

function genericArguments(src: string): { name: string; args: string[] } | undefined {
	const open = src.indexOf("<");
	if (open < 1 || !src.endsWith(">")) return undefined;
	const name = src.slice(0, open).trim();
	const body = src.slice(open + 1, -1);
	const args: string[] = [];
	let depth = 0;
	let quote = "";
	let start = 0;
	for (let i = 0; i < body.length; i++) {
		const ch = body[i];
		if (quote !== "") {
			if (ch === quote && body[i - 1] !== "\\") quote = "";
		} else if (ch === "'" || ch === '"' || ch === "`") quote = ch;
		else if (ch === "<" || ch === "(" || ch === "[") depth++;
		else if (ch === ">" || ch === ")" || ch === "]") depth--;
		else if (ch === "," && depth === 0) {
			args.push(body.slice(start, i).trim());
			start = i + 1;
		}
	}
	args.push(body.slice(start).trim());
	return { name, args };
}

function genericKeys(ir: IR, keys = new Set<PropertyKey>()): Set<PropertyKey> {
	if (ir.k === "lit" && typeof ir.v === "string") keys.add(ir.v);
	else if (ir.k === "union") for (const m of ir.members) genericKeys(m, keys);
	return keys;
}

function resolveStructuralIR(ir: IR): IR {
	const seen = new Set<IR>();
	while (ir.k === "alias") {
		if (seen.has(ir)) throw new OmpTypeError(`cannot structurally transform recursive alias "${ir.name}"`);
		seen.add(ir);
		ir = ir.resolve();
	}
	return ir;
}

function mergeObjectIR(left: IR, right: IR): ObjectIR {
	left = resolveStructuralIR(left);
	right = resolveStructuralIR(right);
	if (left.k !== "object" || right.k !== "object") throw new OmpTypeError("Merge requires object arguments");
	return mergeObjects(left, right);
}

export function mergeObjects(left: ObjectIR, right: ObjectIR): ObjectIR {
	const props = [...left.props];
	for (const prop of right.props) {
		const idx = props.findIndex(c => c.key === prop.key);
		if (idx < 0) props.push(prop);
		else props[idx] = prop;
	}
	return {
		k: "object",
		props,
		index: right.index ?? left.index,
		symbolIndex: right.symbolIndex ?? left.symbolIndex,
		patternIndexes:
			left.patternIndexes === undefined && right.patternIndexes === undefined
				? undefined
				: [...(left.patternIndexes ?? []), ...(right.patternIndexes ?? [])],
		extras: right.extras === "keep" ? left.extras : right.extras,
	};
}

function liftFromIR(element: IR): IR {
	const array: IR = { k: "array", el: element, desc: "an object" };
	return {
		k: "morph",
		input: { k: "union", members: [element, array] },
		fn: v => (Array.isArray(v) ? v : [v]),
		out: array,
	};
}

function parseGeneric(src: string, resolve?: AliasResolver): IR | undefined {
	const g = genericArguments(src);
	if (g === undefined) return undefined;
	if (g.name === "Array.liftFrom" && g.args.length === 1) return liftFromIR(parseDef(g.args[0], resolve));
	if (g.name === "Record" && g.args.length === 2)
		return { k: "object", props: [], index: parseDef(g.args[1], resolve), extras: "keep" };
	if ((g.name === "Extract" || g.name === "Exclude") && g.args.length === 2)
		return distributeFilter(parseDef(g.args[0], resolve), parseDef(g.args[1], resolve), g.name === "Extract");
	if ((g.name === "Partial" || g.name === "Required") && g.args.length === 1) {
		const obj = resolveStructuralIR(parseDef(g.args[0], resolve));
		if (obj.k !== "object") throw new OmpTypeError(`${g.name} requires an object`);
		return { ...obj, props: obj.props.map(p => ({ ...p, opt: g.name === "Partial" })) };
	}
	if ((g.name === "Pick" || g.name === "Omit") && g.args.length === 2) {
		const obj = resolveStructuralIR(parseDef(g.args[0], resolve));
		if (obj.k !== "object") throw new OmpTypeError(`${g.name} requires an object`);
		const keys = genericKeys(parseDef(g.args[1], resolve));
		return { ...obj, props: obj.props.filter(p => keys.has(p.key) === (g.name === "Pick")) };
	}
	if (g.name === "Merge" && g.args.length === 2)
		return mergeObjectIR(parseDef(g.args[0], resolve), parseDef(g.args[1], resolve));
	return undefined;
}

let isAssignable: ((source: IR, target: IR) => boolean) | undefined;
export const useAssignability = (compare: (source: IR, target: IR) => boolean): void => {
	isAssignable = compare;
};

export function distributeFilter(base: IR, target: IR, keepAssignable: boolean): IR {
	const compare = (isAssignable ??= (require("./ark-extras") as typeof ArkExtrasMod).isSubtype);
	const resolved = base.k === "alias" ? base.resolve() : base;
	const members = resolved.k === "union" ? resolved.members : [resolved];
	const retained = members.filter(m => compare(m, target) === keepAssignable);
	return retained.length === 0
		? { k: "never" }
		: retained.length === 1
			? retained[0]
			: { k: "union", members: retained };
}

function parseRegexExec(src: string): IR {
	const end = src.lastIndexOf("/");
	if (end < 2) throw new OmpTypeError(`unterminated regular expression in "${src}"`);
	let regex: RegExp;
	try {
		regex = new RegExp(src.slice(2, end), src.slice(end + 1));
	} catch {
		throw new OmpTypeError(`invalid regular expression "${src.slice(1)}"`);
	}
	return {
		k: "morph",
		input: patternIR(regex),
		fn: (value, ctx) => {
			regex.lastIndex = 0;
			return regex.exec(value as string) ?? ctx.error(`a string matching ${regex}`);
		},
	};
}

function parseStringDef(src: string, resolve?: AliasResolver): ParsedTop {
	const cacheable = resolve === undefined || (!src.includes("this") && THIS_ONLY_RESOLVERS.has(resolve));
	if (cacheable) {
		const core = CORE_PARSED[src];
		if (core !== undefined) return core;
		const cached = stringDefCache.get(src);
		if (cached) return cached;
	}
	let parsed: ParsedTop | undefined;
	const c0 = src.charCodeAt(0);
	if (isSimpleIdent(src)) {
		const array = src.endsWith("]");
		const name = array ? src.slice(0, -2) : src;
		if (name !== "keyof") {
			const el = resolveIdentifier(name, src, resolve);
			parsed = { ir: array ? { k: "array", el } : el, hasDefault: false, optional: false };
		}
	}
	if (parsed === undefined) {
		const pipeIndex = src.indexOf("|>");
		if (pipeIndex >= 0) {
			const input = src.slice(0, pipeIndex).trim();
			const output = src.slice(pipeIndex + 2).trim();
			if (input.length === 0 || output.length === 0)
				throw new OmpTypeError(`pipe expression requires operands in "${src}"`);
			const parsedIn = parseStringDef(input, resolve);
			if (parsedIn.hasDefault) throw new OmpTypeError(`unexpected pipe expression after default in "${src}"`);
			parsed = {
				ir: { k: "morph", input: parsedIn.ir, fn: v => v, out: parseStringDef(output, resolve).ir },
				hasDefault: false,
				optional: false,
			};
		} else {
			let ir: IR | undefined;
			if (c0 === 39 || c0 === 34 || c0 === 40 || isWsAt(src, 0) || (cacheable && src.includes("|")))
				ir = parseSimpleUnion(src, cacheable);
			if (ir !== undefined) {
				parsed = { ir, hasDefault: false, optional: false };
			} else {
				if (cacheable) parsed = parseSimpleBoundOrDefault(src);
				if (parsed === undefined) {
					if (src.startsWith("x/")) ir = parseRegexExec(src);
					else if (src.endsWith(">")) ir = parseGeneric(src, resolve);
					else if (c0 === 96 && src.endsWith("`")) ir = templateIR(src.slice(1, -1));
					parsed =
						ir === undefined
							? new StrParser(src, resolve).parseTop()
							: { ir, hasDefault: false, optional: false };
				}
			}
		}
	}
	if (cacheable && stringDefCache.size < STRING_DEF_CACHE_MAX) stringDefCache.set(src, parsed);
	return parsed;
}

const flip = (op: string): string => (op === "<" ? ">" : op === "<=" ? ">=" : op === ">" ? "<" : "<=");
const acceptsDate = (node: IR): boolean =>
	(node.k === "instance" && node.ctor === Date) || (node.k === "refine" && acceptsDate(node.base));
const boundKind = (node: IR): "number" | "length" | "date" | undefined =>
	node.k === "number"
		? "number"
		: node.k === "string" || node.k === "array"
			? "length"
			: acceptsDate(node)
				? "date"
				: undefined;

function applyEquality(node: IR, value: number | bigint | Date, src: string): IR {
	if (node.k === "union") return { k: "union", members: node.members.map(m => applyEquality(m, value, src)) };
	if (value instanceof Date) {
		if (!acceptsDate(node)) throw new OmpTypeError(`Date equality requires Date in "${src}"`);
		return { k: "lit", v: value };
	}
	if ((node.k === "number" && typeof value === "number") || (node.k === "bigint" && typeof value === "bigint"))
		return { k: "lit", v: value };
	if ((node.k === "string" || node.k === "array") && typeof value === "number") {
		if (!Number.isInteger(value) || value < 0)
			throw new OmpTypeError(`exact length must be a non-negative integer in "${src}"`);
		return { ...node, min: value, max: value };
	}
	throw new OmpTypeError(`equality literal is incompatible with ${node.k} in "${src}"`);
}

function applyBound(node: IR, op: string, value: number | Date, src: string): IR {
	if (node.k === "alias") return applyBound(node.resolve(), op, value, src);
	if (node.k === "refine" && !(value instanceof Date)) return { ...node, base: applyBound(node.base, op, value, src) };
	if (node.k === "union") {
		if (new Set(node.members.map(boundKind)).size !== 1)
			throw new OmpTypeError(`cannot apply one bound to multiple bound kinds in "${src}"`);
		return { k: "union", members: node.members.map(m => applyBound(m, op, value, src)) };
	}
	if (!(value instanceof Date) && acceptsDate(node)) return applyBound(node, op, new Date(value), src);
	if (value instanceof Date) {
		if (!acceptsDate(node)) throw new OmpTypeError(`date bound requires Date in "${src}"`);
		const limit = value.valueOf();
		const rel =
			op === ">=" ? "on or after" : op === ">" ? "later than" : op === "<=" ? "on or before" : "earlier than";
		return {
			k: "refine",
			base: node,
			pred: input => {
				if (!(input instanceof Date)) return false;
				const t = input.valueOf();
				return op === ">=" ? t >= limit : op === ">" ? t > limit : op === "<=" ? t <= limit : t < limit;
			},
			expected: `a Date ${rel} ${value.toISOString()}`,
		};
	}
	if (node.k === "number") {
		const b =
			op === ">=" || op === ">"
				? { ...node, min: value, xmin: op === ">" }
				: { ...node, max: value, xmax: op === "<" };
		if (b.min !== undefined && b.max !== undefined && (b.min > b.max || (b.min === b.max && (b.xmin || b.xmax))))
			throw new OmpTypeError(`numeric range is unsatisfiable in "${src}"`);
		return b;
	}
	if (node.k === "string" || node.k === "array") {
		if (!Number.isInteger(value) || value < 0)
			throw new OmpTypeError(`length bound must be a non-negative integer in "${src}"`);
		const b =
			op === ">="
				? { ...node, min: value }
				: op === ">"
					? { ...node, min: value + 1 }
					: op === "<="
						? { ...node, max: value }
						: { ...node, max: value - 1 };
		if ((b.min !== undefined && b.max !== undefined && b.min > b.max) || (b.max ?? 0) < 0)
			throw new OmpTypeError(`length range is unsatisfiable in "${src}"`);
		return b;
	}
	throw new OmpTypeError(`cannot bound ${node.k} in "${src}"`);
}

// ── definition parser ────────────────────────────────────────────────────────

const isEmbedded = (def: unknown): def is EmbeddableSchema =>
	(typeof def === "function" || (typeof def === "object" && def !== null)) && IR_BRAND in def;

export function embed(schema: EmbeddableSchema): IR {
	if (schema.hasSteps) return { k: "sub", schema, desc: schema.description, descAuto: schema.ir.desc === undefined };
	if (schema.description !== undefined && schema.ir.desc === undefined)
		return { ...schema.ir, desc: schema.description, descAuto: true };
	return schema.ir;
}

function parseTupleItem(def: unknown, resolve?: AliasResolver): TupleItemIR {
	if (Array.isArray(def) && def.length === 2 && def[1] === "?") return { val: parseDef(def[0], resolve), opt: true };
	if (Array.isArray(def) && def.length === 3 && def[1] === "=")
		return {
			val: parseDef(def[0], resolve),
			opt: true,
			def: def[2],
			defFactory: typeof def[2] === "function",
			hasDefault: true,
		};
	if (typeof def === "string") {
		const p = parseStringDef(def, resolve);
		return { val: p.ir, opt: p.optional || p.hasDefault, def: p.def, hasDefault: p.hasDefault };
	}
	return { val: parseDef(def, resolve), opt: false };
}

function appendTupleItem(tuple: TupleIR, item: TupleItemIR): void {
	const hasOptPrefix = tuple.prefix.some(i => i.opt || i.hasDefault === true);
	if (tuple.variadic !== undefined) {
		if (item.opt || item.hasDefault) throw new OmpTypeError("An optional element may not follow a variadic element");
		if (hasOptPrefix)
			throw new OmpTypeError("A postfix required element cannot follow an optional or defaultable element");
		tuple.postfix.push(item.val);
		return;
	}
	if (item.hasDefault && tuple.prefix.some(i => i.opt && !i.hasDefault))
		throw new OmpTypeError("A defaultable element may not follow an optional element without a default");
	if (hasOptPrefix && !item.opt) throw new OmpTypeError("required tuple elements cannot follow optional elements");
	tuple.prefix.push(item);
}

function spreadAlternatives(spread: IR): TupleIR[] {
	if (spread.k === "alias") return spreadAlternatives(spread.resolve());
	if (spread.k === "sub") return spreadAlternatives(spread.schema.ir);
	if (spread.k === "union") return spread.members.flatMap(spreadAlternatives);
	if (spread.k === "array") return [{ k: "tuple", prefix: [], variadic: spread.el, postfix: [] }];
	if (spread.k === "tuple") return [spread];
	throw new OmpTypeError("tuple spread element must be an array");
}

function parseTuple(def: readonly unknown[], resolve?: AliasResolver): IR {
	let branches: TupleIR[] = [{ k: "tuple", prefix: [], postfix: [] }];
	for (let i = 0; i < def.length; i++) {
		if (def[i] === "...") {
			if (i + 1 >= def.length) throw new OmpTypeError("a tuple may have one spread followed by an array definition");
			const alts = spreadAlternatives(parseDef(def[++i], resolve));
			branches = branches.flatMap(b =>
				alts.map(alt => {
					const next: TupleIR = { ...b, prefix: b.prefix.map(x => ({ ...x })), postfix: [...b.postfix] };
					if (next.variadic !== undefined && alt.variadic !== undefined)
						throw new OmpTypeError("a tuple may have one spread followed by an array definition");
					for (const x of alt.prefix) appendTupleItem(next, { ...x });
					if (alt.variadic !== undefined) next.variadic = alt.variadic;
					for (const x of alt.postfix) appendTupleItem(next, { val: x, opt: false });
					return next;
				}),
			);
			continue;
		}
		const item = parseTupleItem(def[i], resolve);
		for (const b of branches) appendTupleItem(b, { ...item });
	}
	return branches.length === 1 ? branches[0] : { k: "union", members: branches };
}

export function keyOf(node: IR): IR {
	if (node.k === "alias") return keyOf(node.resolve());
	if (node.k === "sub") return keyOf(node.schema.ir);
	if (node.k === "refine") return keyOf(node.base);
	if (node.k === "intersection") {
		const members = node.members.flatMap(m => {
			const keys = keyOf(m);
			return keys.k === "union" ? keys.members : [keys];
		});
		return members.length === 1 ? members[0] : { k: "union", members };
	}
	if (node.k === "object") {
		const members: IR[] = node.props.map(p => ({ k: "lit", v: p.key }));
		if (node.index !== undefined || (node.patternIndexes?.length ?? 0) > 0) members.push({ k: "string" });
		if (node.symbolIndex !== undefined) members.push({ k: "symbol" });
		return members.length === 0 ? { k: "never" } : members.length === 1 ? members[0] : { k: "union", members };
	}
	if (node.k === "tuple") return { k: "number", int: true, min: 0 };
	if (node.k === "union") {
		if (node.members.length === 0) return { k: "never" };
		const sets = node.members.map(m => {
			const keyed = keyOf(m);
			const keys = new Set<PropertyKey>();
			for (const l of keyed.k === "union" ? keyed.members : [keyed])
				if (l.k === "lit" && (typeof l.v === "string" || typeof l.v === "number" || typeof l.v === "symbol"))
					keys.add(l.v);
			return keys;
		});
		const common = [...sets[0]].filter(k => sets.slice(1).every(s => s.has(k)));
		if (common.length === 0) throw new OmpTypeError("keyof operand must be an object");
		const members = common.map(v => ({ k: "lit", v }) satisfies IR);
		return members.length === 1 ? members[0] : { k: "union", members };
	}
	throw new OmpTypeError("keyof operand must be an object");
}

function parseArrayExpression(def: readonly unknown[], resolve?: AliasResolver): IR {
	if (def.length === 2 && def[1] === "[]") return { k: "array", el: parseDef(def[0], resolve) };
	if (def.length === 2 && def[0] === "keyof") return keyOf(parseDef(def[1], resolve));
	if (def[0] === "instanceof") {
		const members: IR[] = def.slice(1).map(ctor => {
			if (typeof ctor !== "function" || ctor.prototype === undefined)
				throw new OmpTypeError("instanceof operands must be constructors");
			return {
				k: "instance",
				ctor: ctor as Constructor,
				expected: ctor === Error ? "an Error" : `an instance of ${ctor.name || "the constructor"}`,
			};
		});
		return members.length === 1 ? members[0] : { k: "union", members };
	}
	if (def[0] === "===") {
		const members = def.slice(1).map(v => ({ k: "lit", v }) satisfies IR);
		return members.length === 0 ? { k: "never" } : members.length === 1 ? members[0] : { k: "union", members };
	}
	if (def.length >= 3 && (def[1] === "|" || def[1] === "&"))
		return {
			k: def[1] === "|" ? "union" : "intersection",
			members: [parseDef(def[0], resolve), parseDef(def[2], resolve)],
		};
	if (def.length === 3 && def[1] === "=>") {
		if (typeof def[2] !== "function") throw new OmpTypeError("morph operator requires a function");
		return { k: "morph", input: parseDef(def[0], resolve), fn: def[2] as (v: unknown, c: MorphContext) => unknown };
	}
	if (def.length === 3 && def[1] === "|>")
		return { k: "morph", input: parseDef(def[0], resolve), fn: v => v, out: parseDef(def[2], resolve) };
	if (def.length === 3 && def[1] === ":") {
		if (typeof def[2] !== "function") throw new OmpTypeError("narrow operator requires a predicate");
		const predicate = def[2] as (v: unknown, c: { error: unknown; reject: unknown }) => unknown;
		return {
			k: "refine",
			base: parseDef(def[0], resolve),
			pred: value => {
				let errors: OmpErrors | undefined;
				const error = (
					input:
						| string
						| {
								expected: string;
								actual?: unknown;
								path?: readonly PropertyKey[];
								relativePath?: readonly PropertyKey[];
						  },
				): OmpErrors => {
					const d = typeof input === "string" ? { expected: input } : input;
					const next = OmpErrors.single([...(d.path ?? d.relativePath ?? [])], d.expected, value, {
						preserveActual: true,
						...(Object.hasOwn(d, "actual") ? { actual: String(d.actual) } : {}),
					});
					errors = errors ? errors.append(next) : next;
					return next;
				};
				const res = predicate(value, { error, reject: error });
				return errors ?? (res instanceof OmpErrors ? res : res === true);
			},
			expected:
				predicate.name.length === 0
					? "valid according to an anonymous predicate"
					: `valid according to ${predicate.name}`,
		};
	}
	if (def.length >= 3 && def[1] === "@") {
		const base = parseDef(def[0], resolve);
		const meta = def[2];
		if (typeof meta === "string") return { ...base, desc: meta, cfg: { ...base.cfg, expected: meta } };
		if (typeof meta === "object" && meta !== null) {
			const cfg = meta as ErrorConfig & { description?: string };
			return {
				...base,
				cfg: { ...(typeof cfg.description === "string" ? { expected: cfg.description } : {}), ...cfg },
				...(typeof cfg.description === "string" ? { desc: cfg.description } : {}),
			};
		}
		return base;
	}
	return parseTuple(def, resolve);
}

const isObjectDefinition = (def: unknown): def is Record<PropertyKey, unknown> =>
	typeof def === "object" && def !== null && !Array.isArray(def) && !(def instanceof RegExp) && !(def instanceof Date);

function spreadObjectOf(ir: IR): ObjectIR | undefined {
	if (ir.k === "alias") return spreadObjectOf(ir.resolve());
	if (ir.k === "sub") return spreadObjectOf(ir.schema.ir);
	if (ir.k === "refine") return spreadObjectOf(ir.base);
	if (ir.k === "anyobject") return { k: "object", props: [], extras: "keep" };
	if (ir.k === "object") return ir;
	if (ir.k !== "intersection") return undefined;
	let res: ObjectIR = { k: "object", props: [], extras: "keep" };
	for (const m of ir.members) {
		const obj = spreadObjectOf(m);
		if (obj === undefined) return undefined;
		res = mergeObjectIR(res, obj);
	}
	return res;
}

function indexKeyKind(
	key: IR,
	value: IR,
	props: PropIR[],
	indexes: { string?: IR; symbol?: IR; patterns: { key: IR; val: IR }[] },
): void {
	if (key.k === "alias") return indexKeyKind(key.resolve(), value, props, indexes);
	if (key.k === "union") {
		for (const m of key.members) indexKeyKind(m, value, props, indexes);
		return;
	}
	if (key.k === "lit" && (typeof key.v === "string" || typeof key.v === "symbol"))
		props.push({ key: key.v, opt: false, val: value });
	else if (key.k === "string") indexes.string = value;
	else if (key.k === "symbol") indexes.symbol = value;
	else if (key.k === "refine" && key.base.k === "string") indexes.patterns.push({ key, val: value });
	else throw new OmpTypeError(`indexed key definition must resolve to a string or symbol (was ${expectedOf(key)})`);
}

function addObjectProp(props: PropIR[], spreadKeys: Set<PropertyKey> | undefined, prop: PropIR): void {
	if (spreadKeys === undefined) {
		props.push(prop);
		return;
	}
	const prev = props.findIndex(c => c.key === prop.key);
	if (prev < 0) props.push(prop);
	else {
		if (!spreadKeys.delete(prop.key)) throw new OmpTypeError(`duplicate object key ${String(prop.key)}`);
		props[prev] = prop;
	}
}

function parseProp(key: PropertyKey, opt: boolean, val: unknown, resolve: AliasResolver | undefined): PropIR {
	if (typeof val === "string") {
		const p = parseStringDef(val, resolve);
		return p.hasDefault
			? { key, opt: opt || p.optional, val: p.ir, def: p.def, hasDefault: true, defValidated: p.defValidated }
			: { key, opt: opt || p.optional, val: p.ir };
	}
	if (Array.isArray(val) && val.length === 2 && val[1] === "?")
		return { key, opt: true, val: parseDef(val[0], resolve) };
	if (Array.isArray(val) && val.length === 3 && val[1] === "=")
		return {
			key,
			opt,
			val: parseDef(val[0], resolve),
			def: val[2],
			defFactory: typeof val[2] === "function",
			hasDefault: true,
		};
	if (isEmbedded(val)) {
		return val.hasDefault
			? {
					key,
					opt,
					val: embed(val),
					def: val.hasDefaultOutput ? val.defaultOutput : val.defaultValue,
					defFactory: typeof val.defaultValue === "function",
					hasDefault: true,
					defValidated: val.hasDefaultOutput,
				}
			: { key, opt, val: embed(val) };
	}
	return { key, opt, val: isObjectDefinition(val) ? parseObjectDefinition(val, resolve) : parseDef(val, resolve) };
}

function parseObjectDefinition(def: Record<PropertyKey, unknown>, resolve?: AliasResolver): IR {
	const props: PropIR[] = [];
	let spreadKeys: Set<PropertyKey> | undefined;
	let normalizedKey: PropertyKey | undefined;
	let normalizedKeys: PropertyKey[] | undefined;
	let optionalRunStart = 0;
	let indexes: { string?: IR; symbol?: IR; patterns: { key: IR; val: IR }[] } | undefined;
	let extras: Extras = "keep";
	let simple = true;
	for (const originalKey in def) {
		if (!Object.hasOwn(def, originalKey)) continue;
		const val = def[originalKey];
		const c0 = originalKey.charCodeAt(0);
		const cLast = originalKey.charCodeAt(originalKey.length - 1);
		// Fast path for plain property keys (no +, ..., [index], \escape, or trailing ?).
		if (c0 !== 43 && c0 !== 46 && c0 !== 91 && c0 !== 92 && cLast !== 63) {
			const prop = parseProp(originalKey, false, val, resolve);
			if (!spreadKeys?.has(originalKey) && (originalKey === normalizedKey || normalizedKeys?.includes(originalKey)))
				throw new OmpTypeError(`duplicate object key ${originalKey}`);
			if (simple && (prop.hasDefault || !isSimpleIR(prop.val))) simple = false;
			addObjectProp(props, spreadKeys, prop);
			optionalRunStart = props.length;
			continue;
		}
		if (originalKey === "+") {
			if (val === "reject" || val === "delete") {
				extras = val;
				if (val === "delete") simple = false;
			} else if (val === "ignore") extras = "keep";
			else throw new OmpTypeError(`bad "+" value ${String(val)}`);
			continue;
		}
		if (originalKey === "...") {
			const parsed = parseDef(val, resolve);
			const spread = spreadObjectOf(parsed);
			if (spread === undefined)
				throw new OmpTypeError(`object spread must resolve to an object literal (was ${expectedOf(parsed)})`);
			if (simple && !isSimpleIR(spread)) simple = false;
			spreadKeys ??= new Set();
			for (const prop of spread.props) {
				const prev = props.findIndex(c => c.key === prop.key);
				if (prev < 0) props.push(prop);
				else props[prev] = prop;
				spreadKeys.add(prop.key);
			}
			if (spread.index !== undefined || spread.symbolIndex !== undefined || spread.patternIndexes !== undefined) {
				const idx = (indexes ??= { patterns: [] });
				idx.string ??= spread.index;
				idx.symbol ??= spread.symbolIndex;
				if (spread.patternIndexes !== undefined) idx.patterns.push(...spread.patternIndexes);
			}
			if (spread.extras !== "keep") extras = spread.extras;
			optionalRunStart = props.length;
			continue;
		}
		if (c0 === 91 && cLast === 93) {
			let value: IR;
			if (typeof val === "string") {
				const p = parseStringDef(val, resolve);
				if (p.hasDefault) throw new OmpTypeError("index signatures cannot specify a default");
				value = p.ir;
			} else {
				if ((Array.isArray(val) && val.length === 3 && val[1] === "=") || (isEmbedded(val) && val.hasDefault))
					throw new OmpTypeError("index signatures cannot specify a default");
				value = parseDef(val, resolve);
			}
			const keyDef = originalKey.slice(1, -1);
			const regex = keyDef.charCodeAt(0) === 47 ? /^\/((?:\\.|[^\\/])*)\/([dgimsuvy]*)$/.exec(keyDef) : null;
			let key: IR;
			if (regex === null) key = parseDef(keyDef, resolve);
			else {
				try {
					key = patternIR(new RegExp(regex[1], regex[2]));
				} catch {
					throw new OmpTypeError(`invalid index signature pattern ${keyDef}`);
				}
			}
			indexKeyKind(key, value, props, (indexes ??= { patterns: [] }));
			optionalRunStart = props.length;
			if (simple && (!isSimpleIR(key) || !isSimpleIR(value))) simple = false;
			continue;
		}
		const question = cLast === 63;
		const escapedOpt = question && originalKey.endsWith("\\?");
		const escapedMeta =
			c0 === 92 && (originalKey === "\\+" || originalKey === "\\..." || originalKey.startsWith("\\["));
		const opt = question && !escapedOpt && !escapedMeta;
		const key = opt
			? originalKey.slice(0, -1)
			: escapedOpt
				? `${originalKey.slice(0, -2)}?`
				: escapedMeta
					? originalKey.slice(1)
					: originalKey;
		const prop = parseProp(key, opt, val, resolve);
		if (key !== originalKey) {
			if (!spreadKeys?.has(key)) {
				const end = opt ? optionalRunStart : props.length;
				for (let i = 0; i < end; i++)
					if (props[i].key === key) throw new OmpTypeError(`duplicate object key ${String(key)}`);
			}
			if (normalizedKey === undefined) normalizedKey = key;
			else (normalizedKeys ??= [normalizedKey]).push(key);
		} else if (!spreadKeys?.has(key) && (key === normalizedKey || normalizedKeys?.includes(key))) {
			throw new OmpTypeError(`duplicate object key ${String(key)}`);
		}
		if (opt && prop.hasDefault) throw new OmpTypeError(`optional key ${String(key)} cannot specify a default`);
		if (simple && (prop.hasDefault || !isSimpleIR(prop.val))) simple = false;
		addObjectProp(props, spreadKeys, prop);
		if (!opt) optionalRunStart = props.length;
	}
	for (const key of Object.getOwnPropertySymbols(def)) {
		if (!Object.prototype.propertyIsEnumerable.call(def, key)) continue;
		const prop = parseProp(key, false, def[key], resolve);
		if (simple && (prop.hasDefault || !isSimpleIR(prop.val))) simple = false;
		addObjectProp(props, spreadKeys, prop);
	}
	const object: IR = {
		k: "object",
		props,
		index: indexes?.string,
		symbolIndex: indexes?.symbol,
		patternIndexes: indexes === undefined || indexes.patterns.length === 0 ? undefined : indexes.patterns,
		extras,
	};
	object[kSimple] = simple;
	object[kSimpleOwner] = object;
	return object;
}

export function parseDef(def: unknown, resolve?: AliasResolver): IR {
	if (typeof def === "string") {
		const p = parseStringDef(def, resolve);
		if (p.hasDefault)
			throw new OmpTypeError("A default may only be specified for an object property or tuple element");
		if (p.optional) throw new OmpTypeError(`optional "?" marker is only valid on object property values`);
		return p.ir;
	}
	if (Array.isArray(def)) {
		if (def.length === 3 && def[1] === "=")
			throw new OmpTypeError("A default may only be specified for an object property or tuple element");
		return parseArrayExpression(def, resolve);
	}
	if (def instanceof RegExp) return patternIR(def);
	if (def instanceof Date) return { k: "lit", v: def };
	if (isEmbedded(def)) return embed(def);
	if (typeof def === "function") {
		const resolved = Reflect.apply(def, undefined, []);
		if (!isEmbedded(resolved)) throw new OmpTypeError(`thunk must return a Type (was ${typeof resolved})`);
		return embed(resolved);
	}
	if (isObjectDefinition(def)) return parseObjectDefinition(def, resolve);
	throw new OmpTypeError(`unsupported definition ${String(def)} (was ${typeof def})`);
}

// ── IR analyses ──────────────────────────────────────────────────────────────

function someChild(ir: IR, pred: (child: IR) => boolean, includePatternKeys = true): boolean {
	switch (ir.k) {
		case "array":
			return pred(ir.el);
		case "refine":
			return pred(ir.base);
		case "morph":
			return pred(ir.input) || (ir.out !== undefined && pred(ir.out));
		case "union":
		case "intersection":
			return ir.members.some(pred);
		case "tuple":
			return (
				ir.prefix.some(item => pred(item.val)) ||
				(ir.variadic !== undefined && pred(ir.variadic)) ||
				ir.postfix.some(pred)
			);
		case "object":
			return (
				ir.props.some(p => pred(p.val)) ||
				(ir.index !== undefined && pred(ir.index)) ||
				(ir.symbolIndex !== undefined && pred(ir.symbolIndex)) ||
				(ir.patternIndexes?.some(p => (includePatternKeys && pred(p.key)) || pred(p.val)) ?? false)
			);
		default:
			return false;
	}
}

/** Whether `ir` requires algebraic normalization or morph-union determinacy checks in `ark-extras`. */
export function needsNormalizeIR(ir: IR): boolean {
	if (ir[kSimpleOwner] === ir && ir[kSimple]) return false;
	if (ir.k === "intersection" || ir.k === "alias") return true;
	if (ir.k === "union") return !isSimpleUnion(ir.members);
	return someChild(ir, needsNormalizeIR);
}

function cachedFlag(
	ir: IR,
	valKey: typeof kSimple | typeof kMorph | typeof kAlias,
	ownerKey: typeof kSimpleOwner | typeof kMorphOwner | typeof kAliasOwner,
	scan: (node: IR) => boolean,
): boolean {
	if (ir[ownerKey] === ir) return ir[valKey]!;
	const res = scan(ir);
	ir[valKey] = res;
	ir[ownerKey] = ir;
	return res;
}

export const isSimpleIR = (ir: IR): boolean => cachedFlag(ir, kSimple, kSimpleOwner, scanSimpleIR);
export const hasMorph = (ir: IR): boolean => cachedFlag(ir, kMorph, kMorphOwner, scanMorph);
export const hasAlias = (ir: IR): boolean => cachedFlag(ir, kAlias, kAliasOwner, scanAlias);

const nonUnit = Symbol("non-primitive-unit");

const primitiveUnit = (ir: IR): unknown =>
	ir.k === "null"
		? null
		: ir.k === "undefined"
			? undefined
			: ir.k === "lit" && (ir.v === null || (typeof ir.v !== "object" && typeof ir.v !== "function"))
				? ir.v
				: nonUnit;

export function withLengthBound(ir: IR, side: "min" | "max", bound: number): IR {
	if (ir.k === "array" || ir.k === "string") return side === "min" ? { ...ir, min: bound } : { ...ir, max: bound };
	throw new OmpTypeError(`cannot apply length bound to ${ir.k}`);
}

export function withNumericBound(ir: IR, side: "min" | "max", bound: number, exclusive = false): IR {
	if (!Number.isFinite(bound)) throw new OmpTypeError("numeric bound must be finite");
	if (ir.k === "number")
		return side === "min" ? { ...ir, min: bound, xmin: exclusive } : { ...ir, max: bound, xmax: exclusive };
	if (ir.k === "union") return { ...ir, members: ir.members.map(m => withNumericBound(m, side, bound, exclusive)) };
	throw new OmpTypeError(`cannot apply numeric bound to ${ir.k}`);
}

function primitiveDomain(ir: IR): string | undefined {
	if (
		ir.k === "string" ||
		ir.k === "number" ||
		ir.k === "boolean" ||
		ir.k === "bigint" ||
		ir.k === "symbol" ||
		ir.k === "null" ||
		ir.k === "undefined"
	)
		return ir.k;
	if (ir.k === "array" || ir.k === "tuple") return "array";
	if (ir.k === "lit") return ir.v === null ? "null" : Array.isArray(ir.v) ? "array" : typeof ir.v;
	return undefined;
}

function hasDisjointRequiredProp(a: ObjectIR, b: ObjectIR): boolean {
	for (const pa of a.props) {
		if (pa.opt) continue;
		const da = primitiveDomain(pa.val);
		if (da === undefined) continue;
		const pb = b.props.find(p => p.key === pa.key && !p.opt);
		if (!pb) continue;
		const db = primitiveDomain(pb.val);
		if (db === undefined) continue;
		if (da !== db || (pa.val.k === "lit" && pb.val.k === "lit" && pa.val.v !== pb.val.v)) return true;
	}
	return false;
}

const DOMAIN_BITS: Record<string, number> = Object.assign(Object.create(null), {
	string: 1,
	number: 2,
	boolean: 4,
	bigint: 8,
	symbol: 16,
	array: 32,
	null: 64,
	undefined: 128,
});

function isSimpleUnion(members: IR[]): boolean {
	const count = members.length;
	if (count < 2) return false;
	// Disjoint primitive domains and non-overlapping primitive literals need no ark-extras normalization.
	let domainMask = 0;
	let litDomainMask = 0;
	let litSet: Set<unknown> | undefined;
	let boolLits = 0;
	let allSimplePrims = true;
	for (let i = 0; i < count; i++) {
		const m = members[i];
		const u = primitiveUnit(m);
		if (u !== nonUnit) {
			const bit = u === null ? 64 : (DOMAIN_BITS[typeof u] ?? 0);
			if ((domainMask & bit) !== 0 || (typeof u === "boolean" && ++boolLits === 2)) {
				allSimplePrims = false;
				break;
			}
			if (count <= 8) {
				if ((litDomainMask & bit) !== 0) {
					for (let j = 0; j < i; j++) {
						const prev = primitiveUnit(members[j]);
						if (prev === u || (prev !== prev && u !== u)) {
							allSimplePrims = false;
							break;
						}
					}
					if (!allSimplePrims) break;
				}
			} else {
				if (litSet?.has(u)) {
					allSimplePrims = false;
					break;
				}
				(litSet ??= new Set()).add(u);
			}
			litDomainMask |= bit;
			continue;
		}
		const bit = m.k === "null" || m.k === "undefined" ? 0 : (DOMAIN_BITS[m.k] ?? 0);
		if (bit !== 0 && ((domainMask | litDomainMask) & bit) === 0 && isSimpleIR(m)) {
			domainMask |= bit;
			continue;
		}
		allSimplePrims = false;
		break;
	}
	if (allSimplePrims) return true;
	// Disjoint string-tagged or disjoint-required-domain simple objects need no ark-extras normalization.
	const m0 = members[0];
	if (m0.k !== "object" || m0.props.length === 0) return false;
	if (
		count === 2 &&
		members[1].k === "object" &&
		isSimpleIR(m0) &&
		isSimpleIR(members[1]) &&
		hasDisjointRequiredProp(m0, members[1])
	)
		return true;
	const tagKey = m0.props[0].key;
	const tags = new Set<string>();
	for (const m of members) {
		if (m.k !== "object" || !isSimpleIR(m)) return false;
		const p0 = m.props[0];
		if (
			!p0 ||
			p0.key !== tagKey ||
			p0.opt ||
			p0.val.k !== "lit" ||
			typeof p0.val.v !== "string" ||
			tags.has(p0.val.v)
		)
			return false;
		tags.add(p0.val.v);
	}
	return true;
}

function scanSimpleIR(ir: IR): boolean {
	if (ir[kSimpleOwner] === ir) return ir[kSimple]!;
	if (ir.k === "intersection" || ir.k === "morph" || ir.k === "sub" || ir.k === "alias") return false;
	if (ir.k === "union") return isSimpleUnion(ir.members);
	if (ir.k === "object" && (ir.extras === "delete" || ir.props.some(p => p.hasDefault))) return false;
	if (ir.k === "tuple" && ir.prefix.some(i => i.hasDefault)) return false;
	return !someChild(ir, scanSimpleIRFalse);
}

const scanSimpleIRFalse = (child: IR): boolean => !scanSimpleIR(child);

function scanMorph(ir: IR, activeAliases?: Set<IR>): boolean {
	if (ir[kMorphOwner] === ir) return ir[kMorph]!;
	if (ir[kSimpleOwner] === ir && ir[kSimple]) return false;
	if (ir.k === "sub" || ir.k === "morph") return true;
	if (ir.k === "alias") {
		if (activeAliases?.has(ir)) return false;
		const aliases = activeAliases ?? new Set<IR>();
		aliases.add(ir);
		const result = scanMorph(ir.resolve(), aliases);
		aliases.delete(ir);
		return result;
	}
	if (ir.k === "object" && (ir.extras === "delete" || ir.props.some(p => p.hasDefault === true))) return true;
	if (ir.k === "tuple" && ir.prefix.some(i => i.hasDefault === true)) return true;
	return someChild(ir, child => scanMorph(child, activeAliases), false);
}

const scanAlias = (ir: IR): boolean =>
	ir[kAliasOwner] === ir ? ir[kAlias]! : ir.k === "alias" || someChild(ir, scanAlias);

const SIMPLE_EXPECTED: Partial<Record<IR["k"], string>> = {
	unknown: "unknown",
	null: "null",
	undefined: "undefined",
	boolean: "boolean",
	bigint: "a bigint",
	symbol: "a symbol",
	never: "never",
	anyobject: "an object",
	array: "an array",
	tuple: "a tuple",
	object: "an object",
};

export function expectedOf(ir: IR): string {
	if (ir.desc !== undefined) return ir.desc;
	const fixed = SIMPLE_EXPECTED[ir.k];
	if (fixed !== undefined) return fixed;
	switch (ir.k) {
		case "string": {
			let out = ir.url ? "a URL string" : "a string";
			if (ir.min !== undefined && ir.max !== undefined) out += ` (length ${ir.min} to ${ir.max})`;
			else if (ir.min !== undefined) out += ` (length at least ${ir.min})`;
			else if (ir.max !== undefined) out += ` (length at most ${ir.max})`;
			return out;
		}
		case "number": {
			let out = ir.int ? "an integer" : "a number";
			if (ir.min !== undefined) out += ` ${ir.xmin ? "more than" : "at least"} ${ir.min}`;
			if (ir.max !== undefined)
				out += `${ir.min !== undefined ? " and" : ""} ${ir.xmax ? "less than" : "at most"} ${ir.max}`;
			if (ir.divisor !== undefined) out += ` divisible by ${ir.divisor}`;
			return out;
		}
		case "lit":
			return ir.v instanceof Date
				? `the date ${ir.v.toISOString()}`
				: typeof ir.v === "string"
					? JSON.stringify(ir.v)
					: String(ir.v);
		case "union": {
			if (ir.members.length === 0) return "";
			const list: string[] = [];
			for (const m of ir.members) {
				const exp = expectedOf(m);
				if (!list.includes(exp)) list.push(exp);
			}
			return list.join(" or ");
		}
		case "intersection":
			return ir.members.map(expectedOf).join(" and ");
		case "instance":
		case "refine":
			return ir.expected;
		case "morph":
			return expectedOf(ir.input);
		case "alias":
			return ir.name === "this" ? expectedOf(ir.resolve()) : ir.name;
		case "sub":
			return ir.desc ?? ir.schema.description ?? expectedOf(ir.schema.ir);
		default:
			return "";
	}
}
