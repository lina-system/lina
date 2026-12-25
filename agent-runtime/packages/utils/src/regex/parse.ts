/**
 * Consolidated cold-loaded core engine for {@link LinearRegExp}: alphabet,
 * parser, NFA compiler, lazy DFA, and bounded native-exec prover live in one
 * module so the first non-trivial compile loads one file instead of five.
 */
import type * as JitMod from "./jit";
import type { Kernel, Layout, ScanMode } from "./jit";
import type { RegexStream } from "./stream";
import type * as StringAtomMod from "./string-atom";
import type { StringAtom } from "./string-atom";

/** Set of UTF-16 code units: bit `u` is word `u >>> 5`, bit `u & 31`. */
export type UnitSet = Uint32Array;
export const LEAD_SURROGATE = 0xd800;
export const TRAIL_SURROGATE = 0xdc00;
export const SURROGATE_END = 0xe000;
export const NO_CAPTURES = new Int32Array(2).fill(-1);
export const CHAR = 0;
export const SPLIT = 1;
export const ASSERT = 2;
export const MATCH = 3;
export const WORD_CLASS = 1;
export const LINE_CLASS = 2;
export const AT_START = 1;
export const MAX_NODES = 10_000;

const UNIT_COUNT = 0x10000;
const SET_WORDS = UNIT_COUNT / 32;
const ORACLE_CACHE_LIMIT = 4096;
const LEAD_CLASS = 4;
const TRAIL_CLASS = 8;
const UNICODE_WORD_CLASS = 16;
const AFTER_WORD = WORD_CLASS << 1;
const AFTER_LINE = LINE_CLASS << 1;
const MAX_CLASSES = 4096;
const ASSERT_START = 0;
const ASSERT_END = 1;
const ASSERT_LINE_START = 2;
const ASSERT_LINE_END = 3;
const ASSERT_WORD = 4;
const ASSERT_NONWORD = 5;
const ASSERT_BOUNDARY = 6;
const ASSERT_REVERSE_BOUNDARY = 7;
const ASSERT_UNICODE_WORD = 8;
const ASSERT_UNICODE_NONWORD = 9;
const FIND = 0;
const MARK_AHEAD = 1;
const MARK_BACK = 2;
const END = -1;
const KERNEL_ENTRIES = 1 << 14;
const ASCII_UNITS = 128;
const LOAD_SHIFT = 4;
const MAX_WIDTH = 128;
const MAX_PATHS = 32;
const MAX_STEPS = 256;

const oracleCache = new Map<string, UnitSet>();
const supplementaryCache = new Map<string, readonly number[]>();
const unicodeFoldCache = new Map<number, RegExp>();
let allUnits: string | undefined;
let unicodeUnits: string | undefined;
let supplementaryPoints: string | undefined;
let anyUnit: UnitSet | undefined;
let lineTerminators: UnitSet | undefined;
let digitSet: UnitSet | undefined;
let wordSetAscii: UnitSet | undefined;
let spaceSet: UnitSet | undefined;
let dotSet: UnitSet | undefined;

export const isLineUnit = (u: number): boolean => u === 10 || u === 13 || u === 0x2028 || u === 0x2029;
export const isWideBounds = (min: number, max: number): boolean =>
	Number.isInteger(min) && min <= 0x7fffffff && (max === Infinity || (Number.isInteger(max) && max <= 0x7fffffff));

export function insideSurrogatePair(text: string, index: number): boolean {
	const before = text.charCodeAt(index - 1);
	const after = text.charCodeAt(index);
	return before >= LEAD_SURROGATE && before < TRAIL_SURROGATE && after >= TRAIL_SURROGATE && after < SURROGATE_END;
}

export class OracleMismatchError extends Error {}
export class UnsupportedPatternError extends Error {}

function buildCodeRangeString(start: number, count: number, fromCode: (...codes: number[]) => string): string {
	const chunks: string[] = [];
	for (let base = start; base < start + count; base += 4096) {
		chunks.push(fromCode(...Array.from({ length: 4096 }, (_, i) => base + i)));
	}
	return chunks.join("");
}

const hasBit = (set: UnitSet, unit: number) => (set[unit >>> 5]! & (1 << (unit & 31))) !== 0;
const firstBit = (bits: number) => 31 - Math.clz32(bits & -bits);
const setCache = <K, V>(cache: Map<K, V>, key: K, value: V): V => {
	if (cache.size >= ORACLE_CACHE_LIMIT) cache.clear();
	cache.set(key, value);
	return value;
};

export function firstUnit(set: UnitSet): number | undefined {
	for (let w = 0; w < set.length; w++) if (set[w]) return w * 32 + firstBit(set[w]!);
	return undefined;
}

export function anyUnitSet(): UnitSet {
	return (anyUnit ??= new Uint32Array(SET_WORDS).fill(0xffffffff));
}

export function addUnitRange(set: UnitSet, first: number, last: number): void {
	const start = first >>> 5;
	const end = last >>> 5;
	const leading = 0xffffffff << (first & 31);
	const trailing = 0xffffffff >>> (31 - (last & 31));
	if (start === end) set[start]! |= leading & trailing;
	else {
		set[start]! |= leading;
		set.fill(0xffffffff, start + 1, end);
		set[end]! |= trailing;
	}
}

export function unitRange(first: number, last: number): UnitSet {
	const set = new Uint32Array(SET_WORDS);
	addUnitRange(set, first, last);
	return set;
}

export function hasSurrogate(set: UnitSet): boolean {
	for (let w = LEAD_SURROGATE >>> 5; w < SURROGATE_END >>> 5; w++) if (set[w]) return true;
	return false;
}

const ALL_SUPPLEMENTARY = [0x10000, 0x10ffff];
const NO_SUPPLEMENTARY: readonly number[] = [];

export function supplementaryRanges(source: string, flags: string): readonly number[] {
	if (source === "." || source === "\\D" || source === "\\S") return ALL_SUPPLEMENTARY;
	if (source === "\\d" || source === "\\s") return NO_SUPPLEMENTARY;
	if (source === "\\w" && !flags.includes("i")) return NO_SUPPLEMENTARY;
	if (source === "\\W" && !flags.includes("i")) return ALL_SUPPLEMENTARY;
	const key = `${flags}/${source}`;
	const cached = supplementaryCache.get(key);
	if (cached) return cached;
	const ranges: number[] = [];
	const matcher = new RegExp(`(?:${source})+`, `${flags}g`);
	const text = (supplementaryPoints ??= buildCodeRangeString(0x10000, 0x100000, String.fromCodePoint));
	for (let match = matcher.exec(text); match; match = matcher.exec(text)) {
		ranges.push(0x10000 + match.index / 2, 0x10000 + matcher.lastIndex / 2 - 1);
	}
	return setCache(supplementaryCache, key, ranges);
}

export function literalSet(code: number): UnitSet {
	const set = new Uint32Array(SET_WORDS);
	set[code >>> 5] = 1 << (code & 31);
	return set;
}

function buildSet(points: readonly number[], ranges: readonly number[] = []): UnitSet {
	const set = new Uint32Array(SET_WORDS);
	for (const u of points) set[u >>> 5]! |= 1 << (u & 31);
	for (let i = 0; i < ranges.length; i += 2) addUnitRange(set, ranges[i]!, ranges[i + 1]!);
	return set;
}

const buildDigitSet = () => (digitSet ??= unitRange(0x30, 0x39));
const buildAsciiWordSet = () => (wordSetAscii ??= buildSet([0x5f], [0x30, 0x39, 0x41, 0x5a, 0x61, 0x7a]));
const buildSpaceSet = () =>
	(spaceSet ??= buildSet(
		[0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x20, 0xa0, 0x1680, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff],
		[0x2000, 0x200a],
	));
export const lineTerminatorSet = () => (lineTerminators ??= buildSet([0x0a, 0x0d, 0x2028, 0x2029]));

function invertSet(src: UnitSet): UnitSet {
	const out = new Uint32Array(SET_WORDS);
	for (let i = 0; i < SET_WORDS; i++) out[i] = ~src[i]!;
	return out;
}

function setAsciiUnit(dst: UnitSet, code: number, ignoreCase: boolean): void {
	dst[code >>> 5]! |= 1 << (code & 31);
	if (ignoreCase && ((code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a))) {
		dst[(code ^ 0x20) >>> 5]! |= 1 << (code & 31);
	}
}

const ESCAPE_CODES: Record<number, number> = { 0x74: 9, 0x6e: 10, 0x72: 13, 0x66: 12, 0x76: 11, 0x30: 0 };
const ASCII_CLASSES: Record<number, readonly [() => UnitSet, boolean]> = {
	0x64: [buildDigitSet, false],
	0x44: [buildDigitSet, true],
	0x77: [buildAsciiWordSet, false],
	0x57: [buildAsciiWordSet, true],
	0x73: [buildSpaceSet, false],
	0x53: [buildSpaceSet, true],
};
const isAsciiAlnum = (c: number) => (c >= 0x30 && c <= 0x39) || (c >= 0x41 && c <= 0x5a) || (c >= 0x61 && c <= 0x7a);

/** Fast pure-bitmask path for common non-Unicode ASCII atoms/classes; returns undefined for JSC oracle. */
function fastAsciiSet(source: string, flags: string): UnitSet | undefined {
	if (flags.includes("u") || flags.includes("v")) return undefined;
	const ignoreCase = flags.includes("i");
	if (source === ".") return flags.includes("s") ? anyUnitSet() : (dotSet ??= invertSet(lineTerminatorSet()));
	if (source.length === 1) {
		const code = source.charCodeAt(0);
		if (code >= 128 || "^$\\.*+?()[]{}|".includes(source)) return undefined;
		const set = new Uint32Array(SET_WORDS);
		setAsciiUnit(set, code, ignoreCase);
		return set;
	}
	if (source.length === 2 && source.charCodeAt(0) === 0x5c) {
		const ch = source.charCodeAt(1);
		const cls = ASCII_CLASSES[ch];
		if (cls) return cls[1] ? invertSet(cls[0]()) : cls[0]();
		if (ch >= 128) return undefined;
		const code = ESCAPE_CODES[ch] ?? (!isAsciiAlnum(ch) ? ch : -1);
		if (code < 0) return undefined;
		const set = new Uint32Array(SET_WORDS);
		setAsciiUnit(set, code, ignoreCase);
		return set;
	}
	if (source.length >= 3 && source.charCodeAt(0) === 0x5b && source.charCodeAt(source.length - 1) === 0x5d) {
		let pos = 1;
		const end = source.length - 1;
		const negate = source.charCodeAt(pos) === 0x5e;
		if (negate) pos++;
		if (pos === end) return undefined;
		const set = new Uint32Array(SET_WORDS);
		const readAtom = (): { code?: number; cls?: readonly [() => UnitSet, boolean] } | null => {
			if (pos >= end) return null;
			const c = source.charCodeAt(pos++);
			if (c >= 128 || c === 0x5b || c === 0x5d) return null;
			if (c !== 0x5c) return { code: c };
			if (pos >= end) return null;
			const e = source.charCodeAt(pos++);
			if (e >= 128) return null;
			const cls = ASCII_CLASSES[e];
			if (cls) return { cls };
			if (e === 0x62) return { code: 8 };
			if (e === 0x30) {
				return pos < end && source.charCodeAt(pos) >= 0x30 && source.charCodeAt(pos) <= 0x39 ? null : { code: 0 };
			}
			const ctrl = ESCAPE_CODES[e];
			return ctrl !== undefined ? { code: ctrl } : isAsciiAlnum(e) ? null : { code: e };
		};
		const addClass = ([build, inverted]: readonly [() => UnitSet, boolean]): void => {
			const src = build();
			for (let i = 0; i < SET_WORDS; i++) set[i]! |= inverted ? ~src[i]! : src[i]!;
		};
		while (pos < end) {
			const first = readAtom();
			if (!first) return undefined;
			if (first.cls) {
				addClass(first.cls);
				// `\d-x` is no range: it is the class, `-` and `x`, and `x` cannot start a range of its own.
				if (pos + 1 < end && source.charCodeAt(pos) === 0x2d) {
					pos++;
					const last = readAtom();
					if (!last) return undefined;
					setAsciiUnit(set, 0x2d, false);
					if (last.cls) addClass(last.cls);
					else setAsciiUnit(set, last.code!, ignoreCase);
				}
				continue;
			}
			if (pos + 1 < end && source.charCodeAt(pos) === 0x2d) {
				pos++;
				const last = readAtom();
				if (!last || last.code === undefined || first.code! > last.code) return undefined;
				for (let code = first.code!; code <= last.code; code++) setAsciiUnit(set, code, ignoreCase);
			} else setAsciiUnit(set, first.code!, ignoreCase);
		}
		return negate ? invertSet(set) : set;
	}
	return undefined;
}

export function oracleSet(source: string, flags: string): UnitSet {
	const key = `${flags}/${source}`;
	const cached = oracleCache.get(key);
	if (cached) return cached;
	const fast = fastAsciiSet(source, flags);
	if (fast) return setCache(oracleCache, key, fast);
	const units = (allUnits ??= buildCodeRangeString(0, UNIT_COUNT, String.fromCharCode));
	// Keep every surrogate isolated; in ascending order the middle two form a pair.
	const text =
		flags.includes("u") || flags.includes("v")
			? (unicodeUnits ??=
					units.slice(0, LEAD_SURROGATE) +
					units.slice(TRAIL_SURROGATE, SURROGATE_END) +
					units.slice(LEAD_SURROGATE, TRAIL_SURROGATE) +
					units.slice(SURROGATE_END))
			: units;
	const rest = text.replace(new RegExp(`(?:${source})+`, `${flags}g`), "");
	const set = new Uint32Array(SET_WORDS).fill(0xffffffff);
	for (let i = 0; i < rest.length; i++) set[rest.charCodeAt(i) >>> 5]! &= ~(1 << (rest.charCodeAt(i) & 31));
	const member = firstUnit(set);
	if (member !== undefined && !new RegExp(`^(?:${source})$`, flags).test(String.fromCharCode(member))) {
		throw new OracleMismatchError(`"${source}" does not match one code unit`);
	}
	return setCache(oracleCache, key, set);
}

export const caseFoldEquals = (a: number, b: number): boolean =>
	a === b || hasBit(oracleSet(`\\u${a.toString(16).padStart(4, "0")}`, "i"), b);

export function unicodeCaseFoldEquals(a: number, b: number): boolean {
	if (a === b) return true;
	if ((a | b) < 128) {
		const lower = a | 32;
		return lower >= 97 && lower <= 122 && lower === (b | 32);
	}
	let matcher = unicodeFoldCache.get(a);
	if (!matcher) matcher = setCache(unicodeFoldCache, a, new RegExp(`\\u{${a.toString(16)}}`, "iu"));
	return matcher.test(String.fromCodePoint(b));
}

export const wordUnitSet = (unicodeIgnoreCase: boolean): UnitSet =>
	unicodeIgnoreCase ? oracleSet("\\w", "iu") : buildAsciiWordSet();

function popcount(bits: number): number {
	bits -= (bits >>> 1) & 0x55555555;
	bits = (bits & 0x33333333) + ((bits >>> 2) & 0x33333333);
	return Math.imul((bits + (bits >>> 4)) & 0x0f0f0f0f, 0x01010101) >>> 24;
}

/** Partitions UTF-16 code units into classes no set distinguishes. */
export class Alphabet {
	readonly size: number;
	readonly blockIndex: Uint16Array;
	readonly blocks: Uint16Array;
	readonly runs: readonly (readonly number[])[];

	constructor(sets: readonly UnitSet[], maxClasses: number) {
		const distinct = [...new Set(sets)];
		const cuts = new Uint32Array(SET_WORDS);
		cuts[0] = 1;
		const words = [0];
		for (const set of distinct) {
			let previous = 0;
			for (let w = 0; w < SET_WORDS; w++) {
				const bits = set[w]!;
				if (bits === (previous ? 0xffffffff : 0)) continue;
				if (!cuts[w]) words.push(w);
				cuts[w] = cuts[w]! | (bits ^ ((bits << 1) | previous));
				previous = bits >>> 31;
			}
		}
		words.sort((a, b) => a - b);
		const bounds: number[] = [];
		for (const w of words) for (let b = cuts[w]!; b; b &= b - 1) bounds.push((w << 5) + firstBit(b));
		bounds.push(UNIT_COUNT);
		const ids = new Map<number, number>();
		const runs: number[][] = [];
		const tables: Uint16Array[] = [];
		const uniform = new Map<number, number>();
		this.blockIndex = new Uint16Array(256);
		const assignId = (sig: number): number => {
			let id = ids.get(sig);
			if (id === undefined) {
				if (ids.size >= maxClasses) throw new RangeError(`more than ${maxClasses} character classes`);
				id = ids.size;
				ids.set(sig, id);
				runs.push([]);
			}
			return id;
		};
		const internUniform = (id: number, table?: Uint16Array): number => {
			let index = uniform.get(id);
			if (index === undefined) {
				index = tables.push(table ?? new Uint16Array(256).fill(id)) - 1;
				uniform.set(id, index);
			}
			return index;
		};
		const segCount = bounds.length - 1;
		if (distinct.length <= 32) {
			const segIds = new Uint16Array(segCount);
			for (let s = 0; s < segCount; s++) {
				const first = bounds[s]!;
				let sig = 0;
				const word = first >>> 5;
				const bit = 1 << (first & 31);
				for (const set of distinct) sig = (sig << 1) | Number((set[word]! & bit) !== 0);
				const id = assignId(sig);
				runs[id]!.push(first, bounds[s + 1]! - 1);
				segIds[s] = id;
			}
			// Build only boundary-crossing 256-unit blocks; uniform blocks share one table.
			let seg = 0;
			for (let block = 0; block < 256; block++) {
				const bs = block << 8;
				const be = bs + 256;
				while (bounds[seg + 1]! <= bs) seg++;
				if (bounds[seg + 1]! >= be) {
					this.blockIndex[block] = internUniform(segIds[seg]!);
					continue;
				}
				const table = new Uint16Array(256);
				const singleId = segIds[seg]!;
				let isUniform = true;
				let cursor = seg;
				while (cursor < segCount && bounds[cursor]! < be) {
					const id = segIds[cursor]!;
					if (id !== singleId) isUniform = false;
					table.fill(id, Math.max(bounds[cursor]!, bs) - bs, Math.min(bounds[cursor + 1]!, be) - bs);
					cursor++;
				}
				seg = cursor - 1;
				this.blockIndex[block] = isUniform ? internUniform(singleId, table) : tables.push(table) - 1;
			}
		} else {
			const classes = new Uint16Array(UNIT_COUNT);
			refineClasses(distinct, cuts, words, segCount, classes, maxClasses);
			for (let s = 0; s < segCount; s++) {
				const first = bounds[s]!;
				const id = assignId(classes[first]!);
				runs[id]!.push(first, bounds[s + 1]! - 1);
				classes.fill(id, first, bounds[s + 1]!);
			}
			for (let block = 0; block < 256; block++) {
				const table = classes.subarray(block * 256, block * 256 + 256);
				const first = table[0]!;
				this.blockIndex[block] = table.every(id => id === first)
					? internUniform(first, table)
					: tables.push(table) - 1;
			}
		}
		this.runs = runs;
		this.size = runs.length;
		this.blocks = new Uint16Array(tables.length * 256);
		for (const [index, table] of tables.entries()) this.blocks.set(table, index * 256);
	}

	classOf(unit: number): number {
		return this.blocks[(this.blockIndex[unit >>> 8]! << 8) | (unit & 255)]!;
	}

	singleUnit(members: Uint8Array): number | undefined {
		const id = members.indexOf(1);
		if (id < 0 || members.indexOf(1, id + 1) !== -1) return undefined;
		const run = this.runs[id]!;
		return run.length === 2 && run[0] === run[1] ? run[0] : undefined;
	}

	membership(set: UnitSet): Uint8Array {
		return Uint8Array.from(this.runs, run => Number(hasBit(set, run[0]!)));
	}
}

function refineClasses(
	sets: readonly UnitSet[],
	cuts: Uint32Array,
	words: readonly number[],
	segCount: number,
	classes: Uint16Array,
	maxClasses: number,
): void {
	if (segCount === 1) return;
	const counts = new Uint32Array(segCount);
	const moved = new Uint32Array(segCount);
	const split = new Uint16Array(segCount);
	const selected = new Uint16Array(segCount >>> 1);
	counts[0] = segCount;
	let size = 1;
	for (const set of sets) {
		let inside = 0;
		for (const w of words) inside += popcount(set[w]! & cuts[w]!);
		if (inside === 0 || inside === segCount) continue;
		const invert = inside > segCount - inside ? -1 : 0;
		let length = 0;
		for (const w of words) {
			for (let bits = (set[w]! ^ invert) & cuts[w]!; bits; bits &= bits - 1) {
				const first = (w << 5) + firstBit(bits);
				selected[length++] = first;
				moved[classes[first]!]!++;
			}
		}
		for (let i = 0; i < length; i++) {
			const first = selected[i]!;
			const id = classes[first]!;
			const count = moved[id]!;
			if (count) {
				if (count === counts[id]) split[id] = id;
				else {
					if (size >= maxClasses) throw new RangeError(`more than ${maxClasses} character classes`);
					counts[id]! -= count;
					counts[size] = count;
					split[id] = size++;
				}
				moved[id] = 0;
			}
			classes[first] = split[id]!;
		}
		if (size === segCount) break;
	}
}

// --- parse ---
let lazyStringAtom: typeof StringAtomMod.StringAtom | undefined;
const makeStringAtom = (source: string, flags: string): StringAtom =>
	new (lazyStringAtom ??= (require("./string-atom") as typeof StringAtomMod).StringAtom)(source, flags);

export type AssertKind = "start" | "end" | "word" | "nonword" | "boundary";
export type RegexNode =
	| { type: "unit"; source: string; code?: number; ignoreCase?: boolean; dotAll?: boolean; set?: UnitSet }
	| { type: "string"; atom: StringAtom }
	| { type: "seq"; items: RegexNode[] }
	| { type: "alt"; options: RegexNode[] }
	| { type: "repeat"; body: RegexNode; min: number; max: number; greedy: boolean }
	| { type: "group"; body: RegexNode; capture?: number }
	| { type: "assert"; kind: AssertKind; multiline?: boolean; unicodeWord?: boolean }
	| { type: "look"; body: RegexNode; behind: boolean; negate: boolean }
	| { type: "backref"; target: number | string; ignoreCase?: boolean };

export interface ParsedPattern {
	root: RegexNode;
	unicode?: boolean;
	scopedCase?: boolean;
	groups: RegexNode[];
	names: Map<string, number[]>;
}

const BOUNDARY: RegexNode = { type: "assert", kind: "boundary" };
const HEX = /^[0-9a-fA-F]+$/;
const MODIFIER_GROUP = /\(\?([ims]*)(?:-([ims]+))?:/y;
const NAME_ESCAPE = /\\u(?:\{([0-9a-fA-F]+)\}|([0-9a-fA-F]{4}))/g;
const QUANTIFIER_BRACE = /\{(\d+)(?:(,)(\d*))?\}/y;
const CONTROL_ESCAPES: Record<string, number> = { f: 0x0c, n: 0x0a, r: 0x0d, t: 0x09, v: 0x0b };
const CLASS_ESCAPES = new Set("dDsSwW");
const CLASS_SET_ESCAPE = "^$\\.*+?()[]{}|/&-!#%,:;<=>@`~";
const isDigit = (c: string | undefined) => c !== undefined && c >= "0" && c <= "9";
const isLetter = (c: string | undefined) => c !== undefined && ((c >= "a" && c <= "z") || (c >= "A" && c <= "Z"));
const isOctal = (c: string | undefined) => c !== undefined && c >= "0" && c <= "7";
const literalSource = (code: number) =>
	code <= 0xffff ? `\\u${code.toString(16).padStart(4, "0")}` : `\\u{${code.toString(16)}}`;
const decodeName = (name: string) =>
	name.replace(NAME_ESCAPE, (_, b: string | undefined, f: string) =>
		String.fromCodePoint(Number.parseInt(b ?? f, 16)),
	);
const isGroupName = (source: string, i: number) =>
	source[i + 1] === "?" && source[i + 2] === "<" && source[i + 3] !== "=" && source[i + 3] !== "!";

export function nullable(node: RegexNode): boolean {
	switch (node.type) {
		case "unit":
			return false;
		case "string":
			return node.atom.nullable;
		case "seq":
			return node.items.every(nullable);
		case "alt":
			return node.options.some(nullable);
		case "repeat":
			return node.min === 0 || nullable(node.body);
		case "group":
			return nullable(node.body);
		default:
			return true;
	}
}

export function capturesWithin(node: RegexNode): [number, number] | undefined {
	let first = Infinity;
	let last = -Infinity;
	const visit = (n: RegexNode): void => {
		if (n.type === "seq") n.items.forEach(visit);
		else if (n.type === "alt") n.options.forEach(visit);
		else if (n.type === "group") {
			if (n.capture !== undefined) {
				first = Math.min(first, n.capture);
				last = Math.max(last, n.capture);
			}
			visit(n.body);
		} else if (n.type === "repeat" || n.type === "look") visit(n.body);
	};
	visit(node);
	return first <= last ? [first, last] : undefined;
}

export function parsePattern(source: string, flags = ""): ParsedPattern {
	const parser = new Parser(source, flags);
	let root = parser.disjunction();
	if (parser.unicode && nullable(root)) {
		root = { type: "seq", items: [BOUNDARY, ...(root.type === "seq" ? root.items : [root])] };
	}
	if (parser.pos !== source.length) throw new UnsupportedPatternError(`unbalanced ")" at ${parser.pos}`);
	return { root, groups: parser.groups, names: parser.names, unicode: parser.unicode, scopedCase: parser.scopedCase };
}

function classEnd(source: string, start: number, unicodeSets: boolean): number {
	let depth = 1;
	for (let i = start + 1; i < source.length; i++) {
		const ch = source[i];
		if (ch === "\\") i++;
		else if (ch === "[" && unicodeSets) depth++;
		else if (ch === "]" && --depth === 0) return i + 1;
	}
	return source.length + 1;
}

function scanGroups(source: string, unicodeSets: boolean, findNamed: boolean): number {
	let count = 0;
	for (let i = 0; i < source.length; i++) {
		const ch = source[i];
		if (ch === "\\") i++;
		else if (ch === "[") i = classEnd(source, i, unicodeSets) - 1;
		else if (ch === "(") {
			if (findNamed) {
				if (isGroupName(source, i)) return 1;
			} else if (source[i + 1] !== "?" || isGroupName(source, i)) count++;
		}
	}
	return count;
}

export const countCapturingGroups = (source: string, flags = ""): number =>
	scanGroups(source, flags.includes("v"), false);

function lowerUnit(source: string, flags: string, code: number | undefined): RegexNode {
	if (code !== undefined && !flags.includes("i")) {
		if (code > 0xffff) {
			const v = code - 0x10000;
			const lead = LEAD_SURROGATE + (v >>> 10);
			const trail = TRAIL_SURROGATE + (v & 1023);
			return {
				type: "seq",
				items: [
					{ type: "unit", source: literalSource(lead), code: lead },
					{ type: "unit", source: literalSource(trail), code: trail },
				],
			};
		}
		const unit: RegexNode = { type: "unit", source, code };
		return code >= LEAD_SURROGATE && code < SURROGATE_END ? { type: "seq", items: [BOUNDARY, unit, BOUNDARY] } : unit;
	}
	const bmp = oracleSet(source, flags);
	const unit: RegexNode = { type: "unit", source, set: bmp };
	const bmpNode: RegexNode = hasSurrogate(bmp) ? { type: "seq", items: [BOUNDARY, unit, BOUNDARY] } : unit;
	const astral = supplementaryRanges(source, flags);
	if (!astral.length) return bmpNode;
	const options: RegexNode[] = bmp.some(w => w !== 0) ? [bmpNode] : [];
	const byTrail = new Map<number, UnitSet>();
	const add = (fl: number, ll: number, ft: number, lt: number): void => {
		const key = (ft << 10) | lt;
		const set = byTrail.get(key);
		if (set) addUnitRange(set, LEAD_SURROGATE + fl, LEAD_SURROGATE + ll);
		else byTrail.set(key, unitRange(LEAD_SURROGATE + fl, LEAD_SURROGATE + ll));
	};
	for (let r = 0; r < astral.length; r += 2) {
		const f = astral[r]! - 0x10000;
		const l = astral[r + 1]! - 0x10000;
		const fl = f >>> 10;
		const ll = l >>> 10;
		const ft = f & 1023;
		const lt = l & 1023;
		if (fl === ll) add(fl, ll, ft, lt);
		else {
			const ms = fl + (ft === 0 ? 0 : 1);
			const me = ll - (lt === 1023 ? 0 : 1);
			if (ft !== 0) add(fl, fl, ft, 1023);
			if (ms <= me) add(ms, me, 0, 1023);
			if (lt !== 1023) add(ll, ll, 0, lt);
		}
	}
	for (const [trail, leadSet] of byTrail) {
		options.push({
			type: "seq",
			items: [
				{ type: "unit", source, set: leadSet },
				{
					type: "unit",
					source,
					set: unitRange(TRAIL_SURROGATE + (trail >>> 10), TRAIL_SURROGATE + (trail & 1023)),
				},
			],
		});
	}
	return options.length === 1 ? options[0]! : { type: "alt", options };
}

function readHex(source: string, start: number, digits: number): number | undefined {
	const hex = source.slice(start, start + digits);
	return hex.length === digits && HEX.test(hex) ? Number.parseInt(hex, 16) : undefined;
}

function readUnicodeEscape(source: string, start: number, unicode: boolean): { code: number; end: number } | undefined {
	if (unicode && source[start + 2] === "{") {
		const close = source.indexOf("}", start + 3);
		return { code: Number.parseInt(source.slice(start + 3, close), 16), end: close + 1 };
	}
	const code = readHex(source, start + 2, 4);
	if (code === undefined) return undefined;
	const end = start + 6;
	if (unicode && code >= LEAD_SURROGATE && code < TRAIL_SURROGATE && source.startsWith("\\u", end)) {
		const trail = readHex(source, end + 2, 4);
		if (trail !== undefined && trail >= TRAIL_SURROGATE && trail < SURROGATE_END) {
			return { code: 0x10000 + ((code - LEAD_SURROGATE) << 10) + trail - TRAIL_SURROGATE, end: end + 6 };
		}
	}
	return { code, end };
}

function isStringProperty(source: string): boolean {
	try {
		new RegExp(source, "u");
		return false;
	} catch (error) {
		if (!(error instanceof SyntaxError)) throw error;
		return true;
	}
}

function readClassString(
	source: string,
	start: number,
): { text: string; end: number; codePoints: number; matchable: boolean } {
	let text = "";
	let codePoints = 0;
	let matchable = true;
	let index = start;
	while (index < source.length) {
		const char = source[index]!;
		if (char === "|" || char === "}") return { text, end: index, codePoints, matchable };
		let code: number | undefined;
		if (char !== "\\") {
			code = source.codePointAt(index)!;
			index += code > 0xffff ? 2 : 1;
		} else {
			const esc = source[index + 1]!;
			if (esc === "u") {
				const value = readUnicodeEscape(source, index, true);
				code = value?.code;
				index = value?.end ?? index + 2;
			} else {
				index += 2;
				code =
					CONTROL_ESCAPES[esc] ??
					(esc === "b"
						? 8
						: esc === "0"
							? 0
							: esc === "x"
								? ((index += 2), readHex(source, index - 2, 2))
								: undefined);
				if (code === undefined && esc === "c" && isLetter(source[index++]))
					code = source.charCodeAt(index - 1) % 32;
				else if (code === undefined && CLASS_SET_ESCAPE.includes(esc)) code = esc.charCodeAt(0);
			}
		}
		if (code === undefined) throw new UnsupportedPatternError("unsupported escape in v-mode class string");
		const boundary = text.length;
		text += String.fromCodePoint(code);
		// Separately escaped surrogates cannot match adjacent input code points if paired.
		matchable &&= !insideSurrogatePair(text, boundary);
		codePoints++;
	}
	throw new UnsupportedPatternError("unterminated v-mode class string");
}

function inspectUnicodeSet(source: string): { points: string; strings?: Map<string, number> } | undefined {
	let strings: Map<string, number> | undefined;
	let points = "";
	let copied = 0;
	for (let i = 0; i < source.length; i++) {
		if (source[i] !== "\\") continue;
		const esc = source[++i];
		if (esc === "p" || esc === "P") {
			const end = source.indexOf("}", i + 2);
			if (isStringProperty(source.slice(i - 1, end + 1))) return undefined;
			i = end;
		} else if (esc === "q") {
			const start = i - 1;
			let next = i + 2;
			const singles: string[] = [];
			let removed = false;
			for (;;) {
				const alt = readClassString(source, next);
				if (alt.codePoints === 1) singles.push(source.slice(next, alt.end));
				else {
					if (alt.matchable) (strings ??= new Map()).set(alt.text, alt.codePoints);
					removed = true;
				}
				i = alt.end;
				if (source[i] === "}") break;
				next = i + 1;
			}
			if (removed) {
				points += source.slice(copied, start) + (singles.length ? `\\q{${singles.join("|")}}` : "[]");
				copied = i + 1;
			}
		}
	}
	return { points: copied ? points + source.slice(copied) : source, strings };
}

class Parser {
	pos = 0;
	readonly groups: RegexNode[] = [];
	readonly names = new Map<string, number[]>();
	readonly #source: string;
	readonly #groupCount: number;
	readonly #namedGroups: boolean;
	readonly #unicodeSets: boolean;
	readonly unicode: boolean;
	scopedCase = false;
	readonly #outerFlags: string;
	readonly #lowered = new Map<string, RegexNode>();
	#modifiers: { ignoreCase?: boolean; multiline?: boolean; dotAll?: boolean } = {};
	#nextGroup = 1;

	constructor(source: string, flags: string) {
		this.#unicodeSets = flags.includes("v");
		this.unicode = this.#unicodeSets || flags.includes("u");
		this.#outerFlags = flags;
		this.#source = source;
		this.#groupCount = scanGroups(source, this.#unicodeSets, false);
		this.#namedGroups = scanGroups(source, this.#unicodeSets, true) > 0;
	}

	disjunction(): RegexNode {
		const options = [this.#alternative()];
		while (this.#source[this.pos] === "|") {
			this.pos++;
			options.push(this.#alternative());
		}
		return options.length === 1 ? options[0]! : { type: "alt", options };
	}

	#alternative(): RegexNode {
		const items: RegexNode[] = [];
		while (this.pos < this.#source.length && this.#source[this.pos] !== "|" && this.#source[this.pos] !== ")") {
			items.push(this.#term());
		}
		return items.length === 1 ? items[0]! : { type: "seq", items };
	}

	#term(): RegexNode {
		const source = this.#source;
		const char = source[this.pos]!;
		if (char === "^" || char === "$") {
			this.pos++;
			return { type: "assert", kind: char === "^" ? "start" : "end", multiline: this.#modifiers.multiline };
		}
		if (char === "\\" && (source[this.pos + 1] === "b" || source[this.pos + 1] === "B")) {
			this.pos += 2;
			return {
				type: "assert",
				kind: source[this.pos - 1] === "b" ? "word" : "nonword",
				unicodeWord: this.unicode && (this.#modifiers.ignoreCase ?? this.#outerFlags.includes("i")),
			};
		}
		let atom: RegexNode;
		if (char === "(") atom = this.#group();
		else if (char === "[") {
			const end = classEnd(source, this.pos, this.#unicodeSets);
			atom = this.#unit(source.slice(this.pos, end));
			this.pos = end;
		} else if (char === "\\") atom = this.#escape();
		else if (char === ".") {
			this.pos++;
			atom = this.#unit(".");
		} else {
			const code = this.unicode ? source.codePointAt(this.pos)! : char.charCodeAt(0);
			this.pos += code > 0xffff ? 2 : 1;
			atom = this.#unit(literalSource(code), code);
		}
		return this.#quantified(atom);
	}

	#group(): RegexNode {
		const source = this.#source;
		const start = this.pos;
		let node: RegexNode;
		if (source.startsWith("(?:", start)) {
			this.pos += 3;
			node = { type: "group", body: this.disjunction() };
		} else if (source.startsWith("(?=", start) || source.startsWith("(?!", start)) {
			this.pos += 3;
			node = { type: "look", body: this.disjunction(), behind: false, negate: source[start + 2] === "!" };
		} else if (source.startsWith("(?<=", start) || source.startsWith("(?<!", start)) {
			this.pos += 4;
			node = { type: "look", body: this.disjunction(), behind: true, negate: source[start + 3] === "!" };
		} else if (isGroupName(source, start)) {
			const close = source.indexOf(">", start + 3);
			if (close === -1) throw new UnsupportedPatternError("unterminated group name");
			const name = decodeName(source.slice(start + 3, close));
			const index = this.#nextGroup++;
			const indices = this.names.get(name);
			if (indices) indices.push(index);
			else this.names.set(name, [index]);
			this.pos = close + 1;
			node = this.#capture(index);
		} else if (source[start + 1] === "?") {
			MODIFIER_GROUP.lastIndex = start;
			const match = MODIFIER_GROUP.exec(source);
			if (!match) throw new UnsupportedPatternError(`unsupported group "${source.slice(start, start + 4)}"`);
			this.pos = MODIFIER_GROUP.lastIndex;
			const previous = this.#modifiers;
			const add = match[1]!;
			const remove = match[2] ?? "";
			this.scopedCase ||= add.includes("i") || remove.includes("i");
			const eff = (f: string, inh: boolean | undefined) =>
				add.includes(f) ? true : remove.includes(f) ? false : inh;
			this.#modifiers = {
				ignoreCase: eff("i", previous.ignoreCase),
				multiline: eff("m", previous.multiline),
				dotAll: eff("s", previous.dotAll),
			};
			node = { type: "group", body: this.disjunction() };
			this.#modifiers = previous;
		} else {
			this.pos++;
			node = this.#capture(this.#nextGroup++);
		}
		if (source[this.pos] !== ")") throw new UnsupportedPatternError(`unterminated group at ${start}`);
		this.pos++;
		return node;
	}

	#capture(index: number): RegexNode {
		const body = this.disjunction();
		this.groups[index] = body;
		return { type: "group", body, capture: index };
	}

	#unit(source: string, code?: number): RegexNode {
		const { ignoreCase, dotAll } = this.#modifiers;
		if (!this.unicode) return { type: "unit", source, code, ignoreCase, dotAll };
		const folded = ignoreCase ?? this.#outerFlags.includes("i");
		const matchesAll = source === "." && (dotAll ?? this.#outerFlags.includes("s"));
		const flags = `${folded ? "i" : ""}${matchesAll ? "s" : ""}${this.#unicodeSets ? "v" : "u"}`;
		const key = `${flags}/${source}`;
		let node = this.#lowered.get(key);
		if (!node) {
			if (this.#unicodeSets && source[0] === "[") node = this.#lowerSet(source, flags);
			else {
				node =
					this.#unicodeSets && (source.startsWith("\\p{") || source.startsWith("\\P{")) && isStringProperty(source)
						? { type: "string", atom: makeStringAtom(source, flags) }
						: lowerUnit(source, flags, code);
			}
			this.#lowered.set(key, node);
		}
		return node;
	}

	#lowerSet(source: string, flags: string): RegexNode {
		const inspected = inspectUnicodeSet(source);
		if (!inspected) return { type: "string", atom: makeStringAtom(source, flags) };
		const { points, strings } = inspected;
		const single = lowerUnit(points, flags, undefined);
		if (!strings) return single;
		const whole = new RegExp(`^(?:${source})(?![\\s\\S])`, flags);
		const ordered = [...strings].filter(([s]) => s !== "" && whole.test(s)).sort((a, b) => b[1] - a[1]);
		const options: RegexNode[] = ordered.map(([text]) => ({
			type: "seq",
			items: [...text].map(ch => this.#unit(literalSource(ch.codePointAt(0)!), ch.codePointAt(0)!)),
		}));
		if (strings.has("") && whole.test("")) {
			const empty: RegexNode = { type: "seq", items: [] };
			const point = firstUnit(oracleSet(points, flags)) ?? supplementaryRanges(points, flags)[0];
			// JSC can try empty before the singleton class; preserve its actual priority.
			const emptyFirst =
				point !== undefined && new RegExp(`^(?:${source})`, flags).exec(String.fromCodePoint(point))?.[0] === "";
			options.push(...(emptyFirst ? [empty, single] : [single, empty]));
		} else options.push(single);
		return options.length === 1 ? single : { type: "alt", options };
	}

	#escape(): RegexNode {
		const source = this.#source;
		const start = this.pos;
		const char = source[start + 1]!;
		const unit = (length: number, code?: number): RegexNode => {
			this.pos = start + length;
			return this.#unit(code === undefined ? source.slice(start, start + length) : literalSource(code), code);
		};
		if (CLASS_ESCAPES.has(char)) return unit(2);
		if (CONTROL_ESCAPES[char] !== undefined) return unit(2, CONTROL_ESCAPES[char]);
		if (char === "c") return isLetter(source[start + 2]) ? unit(3, source.charCodeAt(start + 2) % 32) : unit(1, 0x5c);
		if (char === "x") {
			const code = readHex(source, start + 2, 2);
			return code === undefined ? unit(2, 0x78) : unit(4, code);
		}
		if (char === "u") {
			const escape = readUnicodeEscape(source, start, this.unicode);
			return escape === undefined ? unit(2, 0x75) : unit(escape.end - start, escape.code);
		}
		if ((char === "p" || char === "P") && this.unicode) return unit(source.indexOf("}", start + 3) + 1 - start);
		if (char === "k") {
			if (!this.#namedGroups) return unit(2, 0x6b);
			const close = source.indexOf(">", start + 3);
			if (source[start + 2] !== "<" || close === -1) throw new UnsupportedPatternError("malformed \\k");
			this.pos = close + 1;
			return {
				type: "backref",
				target: decodeName(source.slice(start + 3, close)),
				ignoreCase: this.#modifiers.ignoreCase ?? this.#outerFlags.includes("i"),
			};
		}
		if (isDigit(char)) {
			let end = start + 1;
			while (isDigit(source[end])) end++;
			const index = Number(source.slice(start + 1, end));
			if (char !== "0" && index <= this.#groupCount) {
				this.pos = end;
				return {
					type: "backref",
					target: index,
					ignoreCase: this.#modifiers.ignoreCase ?? this.#outerFlags.includes("i"),
				};
			}
			if (char === "8" || char === "9") return unit(2, char.charCodeAt(0));
			const digits = isOctal(source[start + 2]) ? (char <= "3" && isOctal(source[start + 3]) ? 3 : 2) : 1;
			return unit(1 + digits, Number.parseInt(source.slice(start + 1, start + 1 + digits), 8));
		}
		const code = source.charCodeAt(start + 1);
		return code < 0x80 && !isLetter(char) ? unit(2, code) : unit(2);
	}

	#quantified(atom: RegexNode): RegexNode {
		const source = this.#source;
		const char = source[this.pos];
		let min = 0;
		let max = Infinity;
		if (char === "*" || char === "+" || char === "?") {
			min = char === "+" ? 1 : 0;
			max = char === "?" ? 1 : Infinity;
			this.pos++;
		} else if (char === "{") {
			QUANTIFIER_BRACE.lastIndex = this.pos;
			const match = QUANTIFIER_BRACE.exec(source);
			if (!match) return atom;
			min = Number(match[1]);
			max = match[2] === undefined ? min : match[3] ? Number(match[3]) : Infinity;
			this.pos = QUANTIFIER_BRACE.lastIndex;
		} else return atom;
		const greedy = source[this.pos] !== "?";
		if (!greedy) this.pos++;
		return { type: "repeat", body: atom, min, max, greedy };
	}
}

// --- nfa ---
export interface PatternFlags {
	ignoreCase: boolean;
	multiline: boolean;
	dotAll: boolean;
}

export function holds(assertion: number, before: number, atEnd: boolean, after: number): boolean {
	switch (assertion) {
		case ASSERT_START:
			return (before & AT_START) !== 0;
		case ASSERT_END:
			return atEnd;
		case ASSERT_LINE_START:
			return (before & (AT_START | AFTER_LINE)) !== 0;
		case ASSERT_LINE_END:
			return atEnd || (after & LINE_CLASS) !== 0;
		case ASSERT_WORD:
			return ((before & AFTER_WORD) !== 0) !== ((after & WORD_CLASS) !== 0);
		case ASSERT_NONWORD:
			return ((before & AFTER_WORD) !== 0) === ((after & WORD_CLASS) !== 0);
		case ASSERT_BOUNDARY:
			return (before & (LEAD_CLASS << 1)) === 0 || (after & TRAIL_CLASS) === 0;
		case ASSERT_REVERSE_BOUNDARY:
			return (before & (TRAIL_CLASS << 1)) === 0 || (after & LEAD_CLASS) === 0;
		case ASSERT_UNICODE_WORD:
			return ((before & (UNICODE_WORD_CLASS << 1)) !== 0) !== ((after & UNICODE_WORD_CLASS) !== 0);
		default:
			return ((before & (UNICODE_WORD_CLASS << 1)) !== 0) === ((after & UNICODE_WORD_CLASS) !== 0);
	}
}

export function assertionOf(kind: AssertKind, multiline: boolean, mirrored: boolean, unicodeWord?: boolean): number {
	if (kind === "start" || kind === "end") {
		const atStart = (kind === "start") !== mirrored;
		return multiline ? (atStart ? ASSERT_LINE_START : ASSERT_LINE_END) : atStart ? ASSERT_START : ASSERT_END;
	}
	if (kind === "word") return unicodeWord ? ASSERT_UNICODE_WORD : ASSERT_WORD;
	if (kind === "nonword") return unicodeWord ? ASSERT_UNICODE_NONWORD : ASSERT_NONWORD;
	return mirrored ? ASSERT_REVERSE_BOUNDARY : ASSERT_BOUNDARY;
}

export class CharClasses {
	readonly alphabet: Alphabet;
	readonly classFlags: Uint8Array;
	readonly positionFlags: number;
	readonly sets: Uint8Array[] = [];
	readonly #unitSets = new Map<RegexNode, UnitSet>();
	readonly #setIndex = new Map<UnitSet, number>();

	constructor(pattern: ParsedPattern, flags: PatternFlags) {
		const literals = new Map<number, UnitSet>();
		let uses = 0; // bit0=word, bit1=line, bit2=boundary, bit3=unicodeWord
		const visit = (node: RegexNode): void => {
			if (node.type === "unit") {
				if (this.#unitSets.has(node)) return;
				const { code } = node;
				const ignoreCase = node.ignoreCase ?? flags.ignoreCase;
				let set = node.set;
				if (!set && code !== undefined && (!ignoreCase || pattern.unicode)) {
					set = literals.get(code);
					if (!set) literals.set(code, (set = literalSet(code)));
				}
				if (!set) {
					// `s` only changes `.`; leaving it off elsewhere shares oracle results.
					const f = `${ignoreCase ? "i" : ""}${(node.dotAll ?? flags.dotAll) && node.source === "." ? "s" : ""}`;
					set = oracleSet(node.source, f);
				}
				this.#unitSets.set(node, set);
			} else if (node.type === "seq") node.items.forEach(visit);
			else if (node.type === "alt") node.options.forEach(visit);
			else if (node.type === "repeat" || node.type === "group" || node.type === "look") visit(node.body);
			else if (node.type === "assert") {
				if (node.kind === "word" || node.kind === "nonword") uses |= node.unicodeWord ? 8 : 1;
				else if (node.kind === "boundary") uses |= 4;
				else if (node.multiline ?? flags.multiline) uses |= 2;
			}
		};
		visit(pattern.root);
		const flagSets: [number, UnitSet][] = [];
		if (uses & 1) flagSets.push([WORD_CLASS, wordUnitSet(false)]);
		if (uses & 2) flagSets.push([LINE_CLASS, lineTerminatorSet()]);
		if (uses & 4) {
			flagSets.push(
				[LEAD_CLASS, unitRange(LEAD_SURROGATE, TRAIL_SURROGATE - 1)],
				[TRAIL_CLASS, unitRange(TRAIL_SURROGATE, SURROGATE_END - 1)],
			);
		}
		if (uses & 8) {
			if (supplementaryRanges("\\w", "iu").length) throw new OracleMismatchError("supplementary Unicode word");
			flagSets.push([UNICODE_WORD_CLASS, wordUnitSet(true)]);
		}
		this.positionFlags = uses & 8 ? UNICODE_WORD_CLASS << 2 : uses & 4 ? TRAIL_CLASS << 2 : 8;
		const sets = [...this.#unitSets.values(), ...flagSets.map(([, set]) => set)];
		this.alphabet = new Alphabet(sets, MAX_CLASSES);
		this.classFlags = new Uint8Array(this.alphabet.size);
		for (const [bit, set] of flagSets) {
			for (const [id, member] of this.alphabet.membership(set).entries()) if (member) this.classFlags[id]! |= bit;
		}
	}

	setOf = (node: RegexNode): number => this.indexOf(this.#unitSets.get(node)!);
	anySet = (): number => this.indexOf(anyUnitSet());
	flagsBefore = (text: string, index: number): number =>
		index === 0 ? AT_START : this.classFlags[this.alphabet.classOf(text.charCodeAt(index - 1))]! << 1;
	flagsAt = (text: string, index: number): number =>
		index >= text.length ? 0 : this.classFlags[this.alphabet.classOf(text.charCodeAt(index))]!;

	indexOf(set: UnitSet): number {
		let index = this.#setIndex.get(set);
		if (index === undefined) this.#setIndex.set(set, (index = this.sets.push(this.alphabet.membership(set)) - 1));
		return index;
	}
}

export interface Nfa {
	readonly kind: Uint8Array;
	readonly out1: Int32Array;
	readonly out2: Int32Array;
	readonly start: number;
	readonly classes: CharClasses;
	readonly exact: boolean;
}

export function compileNfa(pattern: ParsedPattern, classes: CharClasses, multiline: boolean, reverse: boolean): Nfa {
	const kind: number[] = [];
	const out1: number[] = [];
	const out2: number[] = [];
	const expanding = new Set<number>();
	let exact = true;
	const add = (k: number, o1: number, o2: number): number => {
		if (kind.length >= MAX_NODES) throw new RangeError(`more than ${MAX_NODES} NFA nodes`);
		kind.push(k);
		out1.push(o1);
		out2.push(o2);
		return kind.length - 1;
	};
	const repeat = (body: RegexNode, min: number, max: number, next: number): number => {
		if (min > MAX_NODES || (max !== Infinity && max > MAX_NODES))
			throw new RangeError(`quantifier bound past ${MAX_NODES}`);
		let entry = next;
		if (max === Infinity) {
			const loop = add(SPLIT, -1, next);
			out1[loop] = compile(body, loop);
			entry = loop;
		} else {
			for (let c = min; c < max; c++) entry = add(SPLIT, compile(body, entry), next);
		}
		for (let c = 0; c < min; c++) entry = compile(body, entry);
		return entry;
	};
	const anyLoop = (next: number): number => {
		const loop = add(SPLIT, -1, next);
		return ((out1[loop] = add(CHAR, loop, classes.anySet())), loop);
	};
	const compile = (node: RegexNode, next: number): number => {
		switch (node.type) {
			case "unit":
				return add(CHAR, next, classes.setOf(node));
			case "string": {
				exact = false;
				const loop = anyLoop(next);
				return node.atom.nullable ? loop : out1[loop]!;
			}
			case "seq": {
				let entry = next;
				for (let i = 0; i < node.items.length; i++)
					entry = compile(node.items[reverse ? i : node.items.length - 1 - i]!, entry);
				return entry;
			}
			case "alt": {
				const entries = node.options.map(option => compile(option, next));
				let entry = entries[entries.length - 1]!;
				for (let i = entries.length - 2; i >= 0; i--) entry = add(SPLIT, entries[i]!, entry);
				return entry;
			}
			case "group":
				return compile(node.body, next);
			case "assert":
				return expanding.size > 0
					? next
					: add(ASSERT, next, assertionOf(node.kind, node.multiline ?? multiline, reverse, node.unicodeWord));
			case "look":
				exact = false;
				return next;
			case "backref": {
				exact = false;
				const mayFold = node.ignoreCase === true && (pattern.scopedCase === true || pattern.unicode === true);
				const indices = typeof node.target === "number" ? [node.target] : pattern.names.get(node.target);
				const index = indices?.length === 1 ? indices[0]! : undefined;
				const body = index === undefined ? undefined : pattern.groups[index];
				if (mayFold || index === undefined || !body || expanding.has(index)) return anyLoop(next);
				expanding.add(index);
				try {
					return repeat(body, 0, 1, next);
				} finally {
					expanding.delete(index);
				}
			}
			case "repeat":
				return repeat(node.body, node.min, node.max, next);
		}
	};
	const start = compile(pattern.root, add(MATCH, -1, -1));
	return {
		kind: Uint8Array.from(kind),
		out1: Int32Array.from(out1),
		out2: Int32Array.from(out2),
		start,
		classes,
		exact,
	};
}

// --- dfa ---
let lazyJit: typeof JitMod | undefined;
const getJit = () => (lazyJit ??= require("./jit") as typeof JitMod);

export interface DfaLimits {
	dfaEntries: number;
	jitAfter: number;
}

export class LazyDfa {
	epoch = 0;
	readonly #nfa: Nfa;
	readonly #anchored: boolean;
	readonly #width: number;
	readonly #maxStates: number;
	readonly #ids = new Map<string, number>();
	readonly #startCore: Int32Array;
	readonly #universalCore: Int32Array;
	readonly #initialIds: Int32Array;
	readonly #universalIds: Int32Array;
	#entryEpoch = 0;
	#cores: Int32Array[] = [];
	#flags: number[] = [];
	#transitions: Int32Array;
	#atEnd: Int8Array;
	readonly #visited: Uint32Array;
	#reached = 0;
	#generation = 0;
	readonly #stack: number[] = [];
	#kernels: (Kernel | undefined)[] = [];
	#kernelEpoch = 0;
	#interpreted = 0;
	#jitAt: number;
	readonly #jitAfter: number;
	#coldUnits = 0;
	#coldLength = -1;

	constructor(nfa: Nfa, anchored: boolean, limits: DfaLimits) {
		this.#nfa = nfa;
		this.#anchored = anchored;
		this.#initialIds = new Int32Array(nfa.classes.positionFlags).fill(-1);
		this.#universalIds = new Int32Array(nfa.classes.positionFlags).fill(-1);
		this.#width = nfa.classes.alphabet.size;
		this.#maxStates = Math.max(1, Math.floor(limits.dfaEntries / this.#width));
		this.#jitAfter = limits.jitAfter;
		this.#jitAt = limits.jitAfter;
		this.#startCore = Int32Array.of(nfa.start);
		this.#universalCore = Int32Array.from(nfa.kind, (_, node) => node);
		const cap = Math.min(16, this.#maxStates);
		this.#transitions = new Int32Array(cap * this.#width).fill(-1);
		this.#atEnd = new Int8Array(cap).fill(-1);
		this.#visited = new Uint32Array(nfa.kind.length);
	}

	initial = (before = AT_START): number => this.#entry(this.#initialIds, this.#startCore, before);
	coreOf = (state: number): Int32Array => this.#cores[state]!;
	flagsOf = (state: number): number => this.#flags[state]!;
	run = (state: number, text: string): number =>
		this.#scan(FIND, text, 0, text.length, state, undefined, 0) < text.length ? -1 : this.#reached;

	firstMatchEnd(text: string, from: number, before: number): number {
		const end = this.#scan(FIND, text, from, text.length, this.initial(before), undefined, 0);
		return end < text.length ? end : this.acceptsAtEnd(this.#reached) ? text.length : -1;
	}

	intern(core: Int32Array, flags: number): number {
		const key = `${flags}:${core.join(",")}`;
		const known = this.#ids.get(key);
		if (known !== undefined) return known;
		if (this.#cores.length >= this.#maxStates) {
			this.#ids.clear();
			this.#cores = [];
			this.#flags = [];
			this.#transitions.fill(-1);
			this.#atEnd.fill(-1);
			this.epoch++;
		}
		const id = this.#cores.push(core) - 1;
		this.#flags.push(flags);
		this.#ids.set(key, id);
		if (this.#atEnd.length <= id) {
			const atEnd = new Int8Array(Math.min(this.#maxStates, this.#atEnd.length * 2)).fill(-1);
			atEnd.set(this.#atEnd);
			this.#atEnd = atEnd;
			const transitions = new Int32Array(atEnd.length * this.#width).fill(-1);
			transitions.set(this.#transitions);
			this.#transitions = transitions;
		}
		return id;
	}

	#scan(
		mode: ScanMode,
		text: string,
		index: number,
		stop: number,
		state: number,
		marks: Uint8Array | undefined,
		lo: number,
	): number {
		const step = mode === MARK_BACK ? -1 : 1;
		let kernel = this.#kernel(mode);
		let interpreted = 0;
		let due = this.#jitAt - this.#interpreted;
		const start = index;
		let layout: Layout | -1 = -1;
		let loadAfter: number | undefined;
		while (index !== stop) {
			if (kernel && layout === -1) {
				const jit = getJit();
				if (loadAfter === undefined) {
					layout =
						mode === MARK_BACK
							? jit.cachedLayout(text, stop + 1, index + 1, true)
							: jit.cachedLayout(text, index, stop, false);
					if (this.#coldLength !== text.length) {
						this.#coldLength = text.length;
						this.#coldUnits = 0;
					}
					loadAfter = (text.length >>> LOAD_SHIFT) - this.#coldUnits;
				}
				if (layout === -1 && Math.abs(index - start) >= loadAfter) {
					layout = jit.load(text, mode === MARK_BACK ? index - stop : stop - index);
					if (layout === -1) {
						loadAfter = Infinity;
						kernel = undefined;
					} else this.#coldUnits = 0;
				}
			}
			if (kernel && layout !== -1 && !kernel.supports(layout)) {
				kernel = undefined;
				loadAfter = Infinity;
			}
			if (kernel && layout !== -1) {
				const jit = getJit();
				index = jit.runKernel(kernel, layout, mode, index, stop, state, marks, lo);
				if (mode === FIND && index < 0) return ~index;
				state = jit.stoppedState();
				if (index === stop) break;
			}
			let quota = Math.abs(stop - index);
			if (kernel && layout !== -1) quota = 1;
			else if (loadAfter !== Infinity) {
				quota = Math.min(quota, Math.max(1, due - interpreted));
				if (kernel) quota = Math.min(quota, Math.max(1, loadAfter! - Math.abs(index - start)));
			}
			const end = index + step * (quota | 0);
			index = this.#interpret(mode, text, index, end, state, marks, lo);
			state = this.#reached;
			interpreted += quota - Math.abs(end - index);
			if (index !== end) break;
			if (loadAfter !== Infinity) {
				this.#interpreted += interpreted;
				interpreted = 0;
				kernel = this.#kernel(mode);
				due = this.#jitAt - this.#interpreted;
			}
		}
		this.#interpreted += interpreted;
		if (loadAfter !== undefined && layout === -1) this.#coldUnits += Math.abs(index - start);
		this.#reached = state;
		return index;
	}

	// Keep the table scan loop isolated so the optimizing compiler takes it whole.
	#interpret(
		mode: ScanMode,
		text: string,
		index: number,
		end: number,
		state: number,
		marks: Uint8Array | undefined,
		lo: number,
	): number {
		const step = mode === MARK_BACK ? -1 : 1;
		const width = this.#width;
		const { blockIndex, blocks } = this.#nfa.classes.alphabet;
		let transitions = this.#transitions;
		while (index !== end) {
			const unit = text.charCodeAt(index);
			const id = blocks[(blockIndex[unit >>> 8]! << 8) | (unit & 255)]!;
			let next = transitions[state * width + id]!;
			if (next < 0) {
				next = this.#step(state, id);
				transitions = this.#transitions;
			}
			if (next & 1) {
				if (mode === FIND) break;
				if (mode === MARK_BACK) marks![index + 1 - lo] = 1;
				else if (index >= lo) marks![index - lo] = 1;
			}
			state = next >>> 1;
			index += step;
		}
		this.#reached = state;
		return index;
	}

	#kernel(mode: ScanMode): Kernel | undefined {
		if (this.#kernelEpoch !== this.epoch) {
			this.#kernels = [];
			this.#kernelEpoch = this.epoch;
			this.#interpreted = 0;
			this.#jitAt = this.#jitAfter;
		}
		if (this.#interpreted >= this.#jitAt) {
			this.#interpreted = 0;
			this.#jitAt = Math.max(1, this.#jitAt * 2);
			if (!this.#kernels[mode] && this.#nfa.kind.length <= 128) this.#prefill();
			const states = this.#cores.length;
			const alphabet = this.#nfa.classes.alphabet;
			const jit = getJit();
			let kernel =
				states * this.#width > KERNEL_ENTRIES
					? undefined
					: jit.compileKernel(mode, states, this.#width, this.#transitions, alphabet.runs);
			if (!kernel && this.#width > ASCII_UNITS && states * ASCII_UNITS <= KERNEL_ENTRIES) {
				const base = alphabet.blockIndex[0]! << 8;
				kernel = jit.compileAsciiKernel(
					mode,
					states,
					this.#width,
					this.#transitions,
					alphabet.blocks.subarray(base, base + ASCII_UNITS),
				);
			}
			if (kernel) this.#kernels[mode] = kernel;
		}
		return this.#kernels[mode];
	}

	#prefill(): void {
		const width = this.#width;
		for (let state = 0; state < this.#cores.length && (state + 1) * width <= 256; state++) {
			for (let id = 0; id < width; id++) {
				if (this.#cores.length >= this.#maxStates) return;
				if (this.#transitions[state * width + id]! < 0) this.#step(state, id);
			}
		}
	}

	markStarts(text: string, lo: number, hi: number, marks: Uint8Array): void {
		marks.fill(0, 0, hi - lo + 1);
		const state =
			hi === text.length
				? this.initial()
				: this.#entry(this.#universalIds, this.#universalCore, this.#nfa.classes.flagsAt(text, hi) << 1);
		this.#scan(MARK_BACK, text, hi - 1, Math.max(lo - 2, -1), state, marks, lo);
		if (lo === 0 && this.acceptsAtEnd(this.#reached)) marks[0] = 1;
	}

	markEnds(text: string, lo: number, hi: number, context: number, marks: Uint8Array): void {
		marks.fill(0, 0, hi - lo + 1);
		const from = Math.max(0, lo - context);
		const state =
			from === 0
				? this.initial()
				: this.#entry(this.#universalIds, this.#universalCore, this.#nfa.classes.flagsBefore(text, from));
		this.#scan(MARK_AHEAD, text, from, Math.min(hi + 1, text.length), state, marks, lo);
		if (hi === text.length && this.acceptsAtEnd(this.#reached)) marks[hi - lo] = 1;
	}

	acceptsAtEnd(state: number): boolean {
		let accepts = this.#atEnd[state]!;
		if (accepts < 0) this.#atEnd[state] = accepts = this.#close(state, END, undefined) ? 1 : 0;
		return accepts === 1;
	}

	#entry(ids: Int32Array, core: Int32Array, before: number): number {
		let id = this.#entryEpoch === this.epoch ? ids[before]! : -1;
		if (id < 0) {
			id = this.intern(core, before);
			if (this.#entryEpoch !== this.epoch) {
				this.#initialIds.fill(-1);
				this.#universalIds.fill(-1);
				this.#entryEpoch = this.epoch;
			}
			ids[before] = id;
		}
		return id;
	}

	#step(state: number, id: number): number {
		const successors: number[] = [];
		const matched = this.#close(state, id, successors);
		if (!this.#anchored) successors.push(this.#nfa.start);
		const core = Int32Array.from(new Set(successors)).sort();
		const epoch = this.epoch;
		const next = (this.intern(core, this.#nfa.classes.classFlags[id]! << 1) << 1) | (matched ? 1 : 0);
		if (epoch === this.epoch) this.#transitions[state * this.#width + id] = next;
		return next;
	}

	#close(state: number, id: number, successors: number[] | undefined): boolean {
		const { kind, out1, out2, classes } = this.#nfa;
		const { sets, classFlags } = classes;
		const before = this.#flags[state]!;
		const after = id === END ? 0 : classFlags[id]!;
		if (++this.#generation === 0xffffffff) {
			this.#visited.fill(0);
			this.#generation = 1;
		}
		const gen = this.#generation;
		const stack = this.#stack;
		for (const node of this.#cores[state]!) stack.push(node);
		let matched = false;
		while (stack.length > 0) {
			const node = stack.pop()!;
			if (this.#visited[node] === gen) continue;
			this.#visited[node] = gen;
			switch (kind[node]) {
				case CHAR:
					if (successors && sets[out2[node]!]![id]) successors.push(out1[node]!);
					break;
				case SPLIT:
					stack.push(out2[node]!, out1[node]!);
					break;
				case ASSERT:
					if (holds(out2[node]!, before, id === END, after)) stack.push(out1[node]!);
					break;
				case MATCH:
					matched = true;
			}
		}
		return matched;
	}
}

export class DfaStream implements RegexStream {
	readonly #dfa: LazyDfa;
	#state: number;
	#epoch: number;
	#core: Int32Array;
	#flags: number;
	#settled = false;

	constructor(dfa: LazyDfa) {
		this.#dfa = dfa;
		this.#state = dfa.initial();
		this.#epoch = dfa.epoch;
		this.#core = dfa.coreOf(this.#state);
		this.#flags = dfa.flagsOf(this.#state);
	}

	push(chunk: string): void {
		if (this.#settled || chunk.length === 0) return;
		const state = this.#dfa.run(this.#current(), chunk);
		if (state < 0) {
			this.#settled = true;
			return;
		}
		this.#state = state;
		this.#epoch = this.#dfa.epoch;
		this.#core = this.#dfa.coreOf(state);
		this.#flags = this.#dfa.flagsOf(state);
	}

	get matched(): boolean {
		return this.#settled || this.#dfa.acceptsAtEnd(this.#current());
	}

	#current(): number {
		if (this.#epoch !== this.#dfa.epoch) {
			this.#state = this.#dfa.intern(this.#core, this.#flags);
			this.#epoch = this.#dfa.epoch;
		}
		return this.#state;
	}
}

// --- native-exec ---
export function canUseNativeExec(pattern: ParsedPattern, classes: CharClasses): boolean {
	if (pattern.unicode) return false;
	let { root } = pattern;
	for (let depth = 0; root.type === "group"; depth++) {
		if (depth >= MAX_STEPS) return false;
		root = root.body;
	}
	const items = root.type === "seq" ? root.items : [root];
	if (items.length > MAX_STEPS) return false;
	const members = (u: RegexNode) => classes.sets[classes.setOf(u)]!;
	const unitRun = (n: RegexNode) => {
		const r = n.type === "group" ? n.body : n;
		return r.type === "repeat" && r.max === Infinity && r.body.type === "unit" ? r : undefined;
	};
	const overlap = (a: Uint8Array, b: Uint8Array) => a.some((v, id) => v !== 0 && b[id] !== 0);
	const wordOnly = (run: Uint8Array) => run.every((m, id) => !m || (classes.classFlags[id]! & WORD_CLASS) !== 0);
	const separates = (end: number, run: Uint8Array): boolean => {
		const hasEdge = (node: RegexNode): boolean => {
			if (node.type === "unit") return !overlap(run, members(node));
			if (node.type === "seq") return node.items.some(hasEdge);
			if (node.type === "alt") return node.options.every(hasEdge);
			if (node.type === "group") return hasEdge(node.body);
			if (node.type === "repeat") return node.min > 0 && hasEdge(node.body);
			if (node.type === "look") {
				if (!node.negate) return hasEdge(node.body);
				return node.body.type === "unit" && run.every((m, id) => !m || members(node.body)[id] !== 0);
			}
			if (node.type === "assert") {
				if (node.kind === "word") return wordOnly(run);
				return (
					(node.kind === "start" || node.kind === "end") &&
					(node.multiline === false || run.every((m, id) => !m || !(classes.classFlags[id]! & LINE_CLASS)))
				);
			}
			return false;
		};
		for (let i = 0; i < end; i++) if (hasEdge(items[i]!)) return true;
		return false;
	};
	for (let i = 0; i < items.length; i++) {
		const first = items[i]!;
		const run = unitRun(first);
		if (!run) continue;
		const left = members(run.body);
		const fence = items[i + 1];
		const tail = items[i + 2];
		const right = tail && unitRun(tail);
		if (fence?.type === "unit" && (right || tail?.type === "backref")) {
			if (!bounded(items, i, 3)) return false;
			const separator = members(fence);
			if (overlap(left, separator)) return false;
			if (tail?.type === "backref") {
				const boundary = items[0]!;
				if (i !== 1 || boundary.type !== "assert" || boundary.kind !== "word") return false;
				if (first.type !== "group" || first.capture === undefined || run.min === 0) return false;
				const target = tail.target;
				const names = typeof target === "string" ? pattern.names.get(target) : undefined;
				const capture = typeof target === "number" ? target : names?.length === 1 ? names[0] : undefined;
				return capture === first.capture && wordOnly(left);
			}
			return right !== undefined && !overlap(members(right.body), separator) && separates(i, left);
		}
		if (!bounded(items, i, 1)) return false;
		return (i + 1 === items.length && run.min <= MAX_WIDTH) || separates(i, left);
	}
	return bounded(items);
}

function bounded(items: readonly RegexNode[], skipStart = items.length, skipCount = 0): boolean {
	let visited = 0;
	const ok = (w: number, p: number, s: number): [number, number, number] | undefined =>
		w <= MAX_WIDTH && p <= MAX_PATHS && s <= MAX_STEPS ? [w, p, s] : undefined;
	const measure = (node: RegexNode): [number, number, number] | undefined => {
		if (++visited > MAX_STEPS) return undefined;
		if (node.type === "unit") return [1, 1, 1];
		if (node.type === "assert") return [0, 1, 1];
		if (node.type === "seq") return combine(node.items, false);
		if (node.type === "alt") return combine(node.options, true);
		if (node.type === "look" || node.type === "group") {
			const b = measure(node.body);
			return b && ok(node.type === "look" ? 0 : b[0], b[1], 1 + b[2]);
		}
		if (node.type === "repeat") {
			if (node.max > MAX_STEPS) return undefined;
			const b = measure(node.body);
			return b && ok(node.max * b[0], (node.max - node.min + 1) * b[1] ** node.max, 1 + node.max * (1 + b[2]));
		}
		return undefined;
	};
	const combine = (nodes: readonly RegexNode[], alt: boolean, skipAt = nodes.length, skip = 0) => {
		let w = 0;
		let p = alt ? 0 : 1;
		let s = 1;
		for (let i = 0; i < nodes.length; i++) {
			if (i === skipAt) i += skip;
			if (i === nodes.length) break;
			const part = measure(nodes[i]!);
			if (!part) return undefined;
			w = alt ? Math.max(w, part[0]) : w + part[0];
			p = alt ? p + part[1] : p * part[1];
			s += part[2];
			if (w > MAX_WIDTH || p > MAX_PATHS || s > MAX_STEPS) return undefined;
		}
		return ok(w, p, s);
	};
	return combine(items, false, skipStart, skipCount) !== undefined;
}
