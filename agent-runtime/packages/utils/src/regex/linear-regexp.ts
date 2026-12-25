/**
 * `RegExp` without catastrophic backtracking, with JavaScript's answers.
 *
 * Heavy engine modules (`parse`, `backtrack`, `literal-alternatives`,
 * `wide-block`, `wide-run`, `logger`) load lazily only when a pattern is not
 * proven trivially linear or rejected by mandatory-literal precheck, or when
 * `.stream()` / `.streamsExactly` is queried.
 */
import type * as LoggerMod from "../logger";
import type * as BacktrackMod from "./backtrack";
import type { BacktrackMatch, Backtracker, MemoLimits } from "./backtrack";
import type * as LiteralAlternativesMod from "./literal-alternatives";
import type * as ParseMod from "./parse";
import type { CharClasses, DfaLimits, LazyDfa, ParsedPattern, PatternFlags, RegexNode } from "./parse";
import type { RegexStream } from "./stream";
import type * as WideRunMod from "./wide-run";

export interface EngineLimits extends MemoLimits, DfaLimits {
	window: number;
	lookbehindContext: number;
}

interface StartFilter {
	dfa: LazyDfa;
	behind: boolean;
}
interface Matcher {
	test(text: string, from: number): boolean;
	match(text: string, from: number): BacktrackMatch | undefined;
	stream(): RegexStream;
}
interface CompiledPattern {
	matcher?: Matcher;
	names?: ParsedPattern["names"];
	exact?: boolean;
	unicode?: boolean;
	native?: RegExp;
	trivial?: boolean;
}
interface MatchFlags extends PatternFlags {
	sticky: boolean;
}

const DEFAULT_LIMITS: EngineLimits = {
	window: 1024,
	lookbehindContext: 256,
	dfaEntries: 1 << 20,
	jitAfter: 1 << 14,
	memoAfter: 256,
	memoPages: 1 << 15,
	memoContexts: 1 << 16,
	scanSteps: 256,
};
const SCRATCH = 4096;
const MAX_WIDTH = 128;
const MAX_PATHS = 32;
const MAX_STEPS = 256;

type Mask = readonly [number, number, number, number];
const WORD_MASK: Mask = [0, 0x03ff0000, 0x87fffffe, 0x07fffffe];
const DIGIT_MASK: Mask = [0, 0x03ff0000, 0, 0];
const SPACE_MASK: Mask = [0x00003e00, 0x00000001, 0, 0];
const ESC_CODE: Record<number, number> = { 0x74: 9, 0x6e: 10, 0x72: 13, 0x66: 12, 0x76: 11 };
const ESC_CLASS: Record<number, readonly [Mask, boolean, boolean]> = {
	0x64: [DIGIT_MASK, false, false],
	0x44: [DIGIT_MASK, true, true],
	0x77: [WORD_MASK, false, false],
	0x57: [WORD_MASK, true, true],
	0x73: [SPACE_MASK, false, true],
	0x53: [SPACE_MASK, true, true],
};
const SHORTHAND_ESCAPES = new Set([0x64, 0x44, 0x77, 0x57, 0x73, 0x53, 0x62, 0x42, 0x74, 0x6e, 0x72, 0x66, 0x76]);
const isAsciiAlnum = (c: number) => (c >= 0x30 && c <= 0x39) || (c >= 0x41 && c <= 0x5a) || (c >= 0x61 && c <= 0x7a);

interface SynItem {
	kind: "unit" | "assert" | "group" | "run";
	mask?: Mask;
	nonAscii?: boolean;
	edge?: "start" | "end" | "word";
	min?: number;
	w: number;
	p: number;
	s: number;
	alts?: SynItem[][];
}

const mkUnit = (mask: Mask, nonAscii: boolean): SynItem => ({ kind: "unit", mask, nonAscii, w: 1, p: 1, s: 1 });
const invMask = (m: Mask): Mask => [~m[0], ~m[1], ~m[2], ~m[3]];
const setBit = (m: [number, number, number, number], c: number, ic: boolean) => {
	m[c >>> 5]! |= 1 << (c & 31);
	if (ic && ((c >= 0x41 && c <= 0x5a) || (c >= 0x61 && c <= 0x7a))) m[(c ^ 0x20) >>> 5]! |= 1 << (c & 31);
};
const maskOverlap = (a: SynItem, b: SynItem) =>
	((a.mask![0] & b.mask![0]) | (a.mask![1] & b.mask![1]) | (a.mask![2] & b.mask![2]) | (a.mask![3] & b.mask![3])) !==
		0 ||
	(a.nonAscii === true && b.nonAscii === true);
const maskIn = (sub: Mask, sup: Mask) =>
	(sub[0] & ~sup[0]) === 0 && (sub[1] & ~sup[1]) === 0 && (sub[2] & ~sup[2]) === 0 && (sub[3] & ~sup[3]) === 0;
const itemHasEdge = (n: SynItem, run: SynItem, multiline: boolean): boolean => {
	if (n.kind === "unit") return !maskOverlap(n, run);
	if (n.kind === "assert") {
		if (n.edge === "word") return !run.nonAscii && maskIn(run.mask!, WORD_MASK);
		return n.edge !== undefined && (!multiline || ((run.mask![0] & 0x2400) === 0 && !run.nonAscii));
	}
	return n.alts !== undefined && n.min! > 0 && n.alts.every(seq => seq.some(c => itemHasEdge(c, run, multiline)));
};
const seqStats = (items: SynItem[], skipAt = items.length, skip = 0): [number, number, number] | null => {
	let w = 0;
	let p = 1;
	let s = 1;
	for (let i = 0; i < items.length; i++) {
		if (i === skipAt && (i += skip) >= items.length) break;
		const it = items[i]!;
		w += it.w;
		p *= it.p;
		s += it.s;
		if (w > MAX_WIDTH || p > MAX_PATHS || s > MAX_STEPS) return null;
	}
	return [w, p, s];
};

/**
 * Pure-syntactic strict subset of `canUseNativeExec`: proves linear native
 * execution without loading `parse`. Any non-ASCII, `u`/`v`, backref, inline
 * modifier, lookaround, or ambiguous quantifier routes to the full engine.
 */
function isTriviallyLinear(source: string, flags: string): boolean {
	if (source.length === 0 || source.length > 512 || flags.includes("u") || flags.includes("v")) return false;
	const ic = flags.includes("i");
	const multiline = flags.includes("m");
	const dotAll = flags.includes("s");
	let pos = 0;
	let visited = 0;
	const readEsc = (inClass: boolean): { code?: number; cls?: readonly [Mask, boolean, boolean] } | null => {
		if (pos >= source.length) return null;
		const ch = source.charCodeAt(pos++);
		if (ch >= 128) return null;
		if (ESC_CLASS[ch]) return { cls: ESC_CLASS[ch] };
		if (ESC_CODE[ch] !== undefined) return { code: ESC_CODE[ch] };
		if (ch === 0x62) return inClass ? { code: 8 } : null;
		if (ch === 0x30) {
			const next = source.charCodeAt(pos);
			return next >= 0x30 && next <= 0x39 ? null : { code: 0 };
		}
		return isAsciiAlnum(ch) ? null : { code: ch };
	};
	const parseClass = (): SynItem | null => {
		if (++visited > MAX_STEPS) return null;
		const neg = source.charCodeAt(pos) === 0x5e;
		if (neg) pos++;
		if (pos >= source.length || source.charCodeAt(pos) === 0x5d) return null;
		const m: [number, number, number, number] = [0, 0, 0, 0];
		let nonAscii = false;
		let any = false;
		while (pos < source.length) {
			const c = source.charCodeAt(pos);
			if (c === 0x5d) return (pos++, any ? mkUnit(neg ? invMask(m) : m, neg || nonAscii) : null);
			if (c >= 128 || c === 0x5b) return null;
			let start = c;
			if (c === 0x5c) {
				pos++;
				const esc = readEsc(true);
				if (!esc) return null;
				if (esc.cls) {
					for (let i = 0; i < 4; i++) m[i]! |= esc.cls[1] ? ~esc.cls[0][i]! : esc.cls[0][i]!;
					if (esc.cls[2]) nonAscii = true;
					any = true;
					continue;
				}
				start = esc.code!;
			} else pos++;
			if (pos + 1 < source.length && source.charCodeAt(pos) === 0x2d && source.charCodeAt(pos + 1) !== 0x5d) {
				pos++;
				const ec = source.charCodeAt(pos);
				if (ec >= 128) return null;
				let end = ec;
				if (ec === 0x5c) {
					pos++;
					const esc = readEsc(true);
					if (!esc || esc.code === undefined) return null;
					end = esc.code;
				} else pos++;
				if (start > end) return null;
				for (let code = start; code <= end; code++) setBit(m, code, ic);
			} else setBit(m, start, ic);
			any = true;
		}
		return null;
	};
	const parseAlts = (top: boolean): SynItem[][] | null => {
		const alts: SynItem[][] = [];
		for (;;) {
			const seq: SynItem[] = [];
			while (pos < source.length) {
				const c = source.charCodeAt(pos);
				if (c === 0x7c || c === 0x29) break;
				if (c >= 128 || ++visited > MAX_STEPS) return null;
				let atom: SynItem | null;
				if (c === 0x5e || c === 0x24) {
					pos++;
					atom = { kind: "assert", edge: c === 0x5e ? "start" : "end", w: 0, p: 1, s: 1 };
				} else if (c === 0x2e) {
					pos++;
					atom = mkUnit(dotAll ? [-1, -1, -1, -1] : [~0x2400, -1, -1, -1], true);
				} else if (c === 0x5b) {
					pos++;
					atom = parseClass();
				} else if (c === 0x28) {
					pos++;
					if (source.charCodeAt(pos) === 0x3f) {
						if (source.charCodeAt(pos + 1) !== 0x3a) return null;
						pos += 2;
					}
					const inner = parseAlts(false);
					if (!inner || source.charCodeAt(pos) !== 0x29) return null;
					pos++;
					let w = 0;
					let p = 0;
					let s = 1;
					for (const branch of inner) {
						const st = seqStats(branch);
						if (!st) return null;
						w = Math.max(w, st[0]);
						p += st[1];
						s += st[2];
						if (w > MAX_WIDTH || p > MAX_PATHS || s > MAX_STEPS) return null;
					}
					atom = { kind: "group", alts: inner, min: 1, w, p, s };
				} else if (c === 0x5c) {
					pos++;
					const n = source.charCodeAt(pos);
					if (n === 0x62 || n === 0x42) {
						pos++;
						atom = { kind: "assert", edge: n === 0x62 ? "word" : undefined, w: 0, p: 1, s: 1 };
					} else {
						const esc = readEsc(false);
						if (!esc) return null;
						if (esc.cls) atom = mkUnit(esc.cls[1] ? invMask(esc.cls[0]) : esc.cls[0], esc.cls[2]);
						else {
							const m: [number, number, number, number] = [0, 0, 0, 0];
							setBit(m, esc.code!, ic);
							atom = mkUnit(m, false);
						}
					}
				} else if (c === 0x2a || c === 0x2b || c === 0x3f || c === 0x7b || c === 0x5d || c === 0x7d) return null;
				else {
					pos++;
					const m: [number, number, number, number] = [0, 0, 0, 0];
					setBit(m, c, ic);
					atom = mkUnit(m, false);
				}
				if (!atom) return null;
				const q = pos < source.length ? readSynQuant(source, pos, MAX_WIDTH) : null;
				if (q) {
					pos = q.end;
					if (atom.kind === "assert") return null;
					if (q.max === Infinity) {
						if (!top || alts.length > 0 || atom.kind !== "unit" || q.min > MAX_WIDTH) return null;
						atom = { kind: "run", mask: atom.mask, nonAscii: atom.nonAscii, min: q.min, w: 0, p: 1, s: 1 };
					} else {
						const w = q.max * atom.w;
						const p = (q.max - q.min + 1) * atom.p ** q.max;
						const s = 1 + q.max * (1 + atom.s);
						if (w > MAX_WIDTH || p > MAX_PATHS || s > MAX_STEPS) return null;
						atom = {
							kind: "group",
							alts: atom.alts ?? (atom.mask ? [[mkUnit(atom.mask, atom.nonAscii === true)]] : undefined),
							min: q.min,
							w,
							p,
							s,
						};
					}
				}
				seq.push(atom);
			}
			if (seq.length === 0) return null;
			alts.push(seq);
			if (pos < source.length && source.charCodeAt(pos) === 0x7c) {
				if (top && seq.some(n => n.kind === "run")) return null;
				pos++;
				continue;
			}
			return alts;
		}
	};
	const alts = parseAlts(true);
	if (!alts || pos !== source.length) return false;
	if (alts.length > 1) {
		let p = 0;
		let s = 1;
		for (const branch of alts) {
			const st = seqStats(branch);
			if (!st) return false;
			p += st[1];
			s += st[2];
			if (p > MAX_PATHS || s > MAX_STEPS) return false;
		}
		return true;
	}
	const items = alts[0]!;
	const runs: number[] = [];
	for (let i = 0; i < items.length; i++) if (items[i]!.kind === "run") runs.push(i);
	if (runs.length === 0) return seqStats(items) !== null;
	const idx = runs[0]!;
	if (runs.length === 1) {
		return (
			seqStats(items, idx, 1) !== null &&
			(idx + 1 === items.length || items.slice(0, idx).some(it => itemHasEdge(it, items[idx]!, multiline)))
		);
	}
	if (runs.length === 2 && runs[1] === idx + 2) {
		const fence = items[idx + 1]!;
		return (
			fence.kind === "unit" &&
			seqStats(items, idx, 3) !== null &&
			!maskOverlap(items[idx]!, fence) &&
			!maskOverlap(items[idx + 2]!, fence) &&
			items.slice(0, idx).some(it => itemHasEdge(it, items[idx]!, multiline))
		);
	}
	return false;
}

function insideSurrogatePairInline(text: string, index: number): boolean {
	const before = text.charCodeAt(index - 1);
	const after = text.charCodeAt(index);
	return before >= 0xd800 && before < 0xdc00 && after >= 0xdc00 && after < 0xe000;
}

function readSynQuant(source: string, pos: number, maxBound: number): { min: number; max: number; end: number } | null {
	const readDigits = (at: number): [number, number] | null => {
		let i = at;
		let n = 0;
		while (i < source.length) {
			const d = source.charCodeAt(i);
			if (d < 0x30 || d > 0x39) break;
			n = n * 10 + (d - 0x30);
			if (n > maxBound) return null;
			i++;
		}
		return i === at ? null : [n, i];
	};
	const c = source.charCodeAt(pos);
	let min = 1;
	let max = 1;
	let end = pos + 1;
	if (c === 0x3f) min = 0;
	else if (c === 0x2a) {
		min = 0;
		max = Infinity;
	} else if (c === 0x2b) max = Infinity;
	else if (c === 0x7b) {
		const first = readDigits(pos + 1);
		if (!first) return null;
		min = first[0];
		const sep = source.charCodeAt(first[1]);
		if (sep === 0x7d) {
			max = min;
			end = first[1] + 1;
		} else if (sep === 0x2c) {
			if (source.charCodeAt(first[1] + 1) === 0x7d) {
				max = Infinity;
				end = first[1] + 2;
			} else {
				const second = readDigits(first[1] + 1);
				if (!second || source.charCodeAt(second[1]) !== 0x7d || second[0] < min) return null;
				max = second[0];
				end = second[1] + 1;
			}
		} else return null;
	} else return null;
	if (end < source.length && source.charCodeAt(end) === 0x3f) end++;
	return { min, max, end };
}

function isSafeLiteralCode(code: number, ignoreCase: boolean): boolean {
	return code < 128 && (!ignoreCase || !((code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a)));
}

function literalScore(s: string): number {
	let punct = 0;
	for (let i = 0; i < s.length; i++) {
		const c = s.charCodeAt(i);
		if (!isAsciiAlnum(c) && c !== 0x5f) punct++;
	}
	return s.length * 2 + punct * 3;
}

/**
 * Pure-syntactic sound mandatory literal substrings: every match must contain
 * all of them, letting `indexOf` reject without loading `parse`.
 * Conservative on top-level `|`, `/v`, inline modifiers, lookarounds, and `/i`
 * letters; group candidates commit only when the whole group parses cleanly.
 */
function extractRequiredLiterals(source: string, flags: string): string | string[] | null {
	if (source.length === 0 || source.length > 2048 || flags.includes("v")) return null;
	const ignoreCase = flags.includes("i");
	const scan = (start: number, end: number): string[] | null => {
		const out: string[] = [];
		let pos = start;
		let run = "";
		const flush = (): void => {
			if (run.length > 0) {
				out.push(run);
				run = "";
			}
		};
		const quantAt = (at: number) => (at < end ? readSynQuant(source, at, Infinity) : null);
		while (pos < end) {
			const c = source.charCodeAt(pos);
			if (c === 0x7c) return null;
			if (c === 0x5b) {
				flush();
				for (pos++; pos < end;) {
					const cc = source.charCodeAt(pos);
					if (cc === 0x5c) pos += 2;
					else if (cc === 0x5d) {
						pos++;
						break;
					} else pos++;
				}
				const q = quantAt(pos);
				if (q) pos = q.end;
			} else if (c === 0x28) {
				flush();
				const isNonCap = source.charCodeAt(pos + 1) === 0x3f && source.charCodeAt(pos + 2) === 0x3a;
				const isPlain = source.charCodeAt(pos + 1) !== 0x3f || isNonCap;
				let depth = 1;
				let i = pos + 1;
				let inClass = false;
				while (i < end && depth > 0) {
					const gc = source.charCodeAt(i);
					if (gc === 0x5c) {
						i += 2;
						continue;
					}
					if (inClass) inClass = gc !== 0x5d;
					else if (gc === 0x5b) inClass = true;
					else if (gc === 0x28) depth++;
					else if (gc === 0x29) depth--;
					i++;
				}
				if (depth !== 0) return null;
				const q = quantAt(i);
				if (isPlain && (!q || q.min > 0)) {
					const inner = scan(isNonCap ? pos + 3 : pos + 1, i - 1);
					if (inner) out.push(...inner);
				}
				pos = q ? q.end : i;
			} else if (c === 0x5c) {
				if (pos + 1 >= end) return null;
				const next = source.charCodeAt(pos + 1);
				const isZero = next === 0x30 && !(source.charCodeAt(pos + 2) >= 0x30 && source.charCodeAt(pos + 2) <= 0x39);
				const q = quantAt(pos + 2);
				if (SHORTHAND_ESCAPES.has(next) || isZero) flush();
				// Reject multi-char escapes (\x, \u, \p, \P, \k, \c, backrefs) so payloads never leak as literals.
				else if (isAsciiAlnum(next)) return null;
				else if (!isSafeLiteralCode(next, ignoreCase) || (q && q.min === 0)) flush();
				else {
					run += source[pos + 1]!;
					if (q) flush();
				}
				pos = q ? q.end : pos + 2;
			} else if (c === 0x2e || c === 0x5e || c === 0x24) {
				flush();
				const q = quantAt(pos + 1);
				pos = q ? q.end : pos + 1;
			} else if (c === 0x2a || c === 0x2b || c === 0x3f || c === 0x7b || c === 0x7d || c === 0x29) {
				flush();
				pos++;
			} else {
				const q = quantAt(pos + 1);
				if (!isSafeLiteralCode(c, ignoreCase) || (q && q.min === 0)) flush();
				else {
					run += source[pos]!;
					if (q) flush();
				}
				pos = q ? q.end : pos + 1;
			}
		}
		flush();
		return out;
	};
	const found = scan(0, source.length);
	if (!found || found.length === 0) return null;
	// Prefer longer and non-alphanumeric literals first (e.g. "(" or "@" beats "a") and drop substrings.
	found.sort((a, b) => literalScore(b) - literalScore(a));
	const kept: string[] = [];
	for (const lit of found) {
		if (kept.some(prev => prev.includes(lit))) continue;
		kept.push(lit);
		if (kept.length === 4) break;
	}
	return kept.length === 1 ? kept[0]! : kept;
}

/** Longest case-invariant mandatory literal substring in top-level seq/group/repeat(min>0). */
function findRequiredLiteral(root: RegexNode, ignoreCase: boolean, unicode: boolean): string | undefined {
	let best = "";
	const isSafeUnit = (node: RegexNode): number | undefined => {
		if (node.type !== "unit" || node.code === undefined) return undefined;
		const code = node.code;
		if (code >= 0xd800 && code < 0xe000) return undefined;
		if (
			(node.ignoreCase ?? ignoreCase) &&
			((code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a) || code >= 128)
		) {
			return undefined;
		}
		return unicode && code >= 0x10000 ? undefined : code;
	};
	const walk = (node: RegexNode): void => {
		if (node.type === "group") return walk(node.body);
		if (node.type === "repeat") return node.min > 0 ? walk(node.body) : undefined;
		if (node.type !== "seq") {
			const c = isSafeUnit(node);
			if (c !== undefined && best.length === 0) best = String.fromCharCode(c);
			return;
		}
		let run = "";
		for (const item of node.items) {
			const c = isSafeUnit(item);
			if (c !== undefined) run += String.fromCharCode(c);
			else {
				if (run.length > best.length) best = run;
				run = "";
				walk(item);
			}
		}
		if (run.length > best.length) best = run;
	};
	walk(root);
	return best.length > 0 ? best : undefined;
}

function leadingLookarounds(root: RegexNode): Extract<RegexNode, { type: "look" }>[] {
	const items = root.type === "seq" ? root.items : [root];
	const looks: Extract<RegexNode, { type: "look" }>[] = [];
	for (const item of items) {
		if (item.type === "look") {
			if (!item.negate) looks.push(item);
		} else if (item.type !== "assert") break;
	}
	return looks;
}

/** Automata for existence and a lazily constructed backtracker for exact matches. */
class Engine implements Matcher {
	readonly regular: boolean;
	readonly native: RegExp | undefined;
	readonly #pattern: ParsedPattern;
	readonly #classes: CharClasses;
	readonly #flags: MatchFlags;
	readonly #anchored: boolean;
	readonly #required: string | undefined;
	readonly #forward: LazyDfa;
	#reverse: LazyDfa | undefined;
	#filters: StartFilter[] | undefined;
	#backtracker: Backtracker | undefined;
	readonly #limits: EngineLimits;
	readonly #marks = new Uint8Array(SCRATCH);
	readonly #filterMarks = new Uint8Array(SCRATCH);
	readonly #dfaCtor: typeof ParseMod.LazyDfa;
	readonly #compileNfa: typeof ParseMod.compileNfa;

	constructor(
		source: string,
		flagSet: string,
		pattern: ParsedPattern,
		classes: CharClasses,
		flags: MatchFlags,
		limits: EngineLimits,
		coreMod: typeof ParseMod,
	) {
		this.#limits = limits;
		this.#pattern = pattern;
		this.#classes = classes;
		this.#flags = flags;
		this.#anchored = flags.sticky;
		this.#dfaCtor = coreMod.LazyDfa;
		this.#compileNfa = coreMod.compileNfa;
		if (coreMod.canUseNativeExec(pattern, classes)) this.native = new RegExp(source, flagSet);
		this.#required =
			!this.#anchored && !this.native
				? findRequiredLiteral(pattern.root, flags.ignoreCase, pattern.unicode === true)
				: undefined;
		const forward = this.#compileNfa(pattern, classes, flags.multiline, false);
		this.regular = forward.exact;
		this.#forward = new this.#dfaCtor(forward, this.#anchored, limits);
	}

	#getReverse(): LazyDfa {
		return (this.#reverse ??= new this.#dfaCtor(
			this.#compileNfa(this.#pattern, this.#classes, this.#flags.multiline, true),
			false,
			this.#limits,
		));
	}

	#getFilters(): StartFilter[] {
		if (!this.#filters) {
			const looks = this.#anchored ? [] : leadingLookarounds(this.#pattern.root);
			this.#filters = looks.map(look => ({
				dfa: new this.#dfaCtor(
					this.#compileNfa(
						{ ...this.#pattern, root: look.body },
						this.#classes,
						this.#flags.multiline,
						!look.behind,
					),
					false,
					this.#limits,
				),
				behind: look.behind,
			}));
		}
		return this.#filters;
	}

	#getBacktracker(): Backtracker {
		if (!this.#backtracker) {
			const { Backtracker: Ctor } = require("./backtrack") as typeof BacktrackMod;
			this.#backtracker = new Ctor(this.#pattern, this.#classes, this.#flags, this.#limits);
		}
		return this.#backtracker;
	}

	test(text: string, from: number): boolean {
		if (this.regular) {
			return (
				(this.#required === undefined || text.indexOf(this.#required, from) >= 0) &&
				this.#firstMatchEnd(text, from) >= 0
			);
		}
		return this.match(text, from) !== undefined;
	}

	match(text: string, from: number): BacktrackMatch | undefined {
		if (this.#required !== undefined && text.indexOf(this.#required, from) < 0) {
			this.#backtracker?.release();
			return undefined;
		}
		const match = this.#anchored ? this.#matchAt(text, from) : this.#search(text, from);
		if (!match) this.#backtracker?.release();
		return match;
	}

	stream(): RegexStream {
		const { DfaStream } = require("./parse") as typeof ParseMod;
		return new DfaStream(this.#forward);
	}

	#firstMatchEnd(text: string, from: number): number {
		return this.#forward.firstMatchEnd(text, from, this.#classes.flagsBefore(text, from));
	}

	#matchAt(text: string, from: number): BacktrackMatch | undefined {
		return this.#firstMatchEnd(text, from) < 0 ? undefined : this.#getBacktracker().search(text, from, undefined, 1);
	}

	#search(text: string, from: number): BacktrackMatch | undefined {
		let widen = false;
		for (let lo = from; lo <= text.length;) {
			const end = this.#firstMatchEnd(text, lo);
			if (end < 0) return undefined;
			const hi = widen ? Math.min(text.length, Math.max(end, lo + this.#limits.window - 1)) : end;
			widen = !this.regular;
			const size = hi - lo + 1;
			const marks = size <= SCRATCH ? this.#marks : new Uint8Array(size);
			this.#getReverse().markStarts(text, lo, hi, marks);
			for (const { dfa, behind } of this.#getFilters()) {
				const holds = size <= SCRATCH ? this.#filterMarks : new Uint8Array(size);
				if (behind) dfa.markEnds(text, lo, hi, this.#limits.lookbehindContext, holds);
				else dfa.markStarts(text, lo, hi, holds);
				for (let index = 0; index < size; index++) marks[index]! &= holds[index]!;
			}
			const match = this.#getBacktracker().search(text, lo, marks, size);
			if (match) return match;
			lo = hi + 1;
		}
		return undefined;
	}
}

function defineUndefined(target: object, key: number | string): void {
	Object.defineProperty(target, key, { value: undefined, writable: true, enumerable: true, configurable: true });
}

function namedGroups<T>(
	names: ParsedPattern["names"],
	registers: Int32Array,
	values: readonly (T | undefined)[],
): Record<string, T> | undefined {
	if (names.size === 0) return undefined;
	const groups: Record<string, T> = Object.create(null);
	for (const [name, indices] of names) {
		const index = indices.find(group => registers[2 * group]! >= 0);
		if (index === undefined) defineUndefined(groups, name);
		else groups[name] = values[index]!;
	}
	return groups;
}

function execArray(
	text: string,
	match: BacktrackMatch,
	names: ParsedPattern["names"],
	withIndices: boolean,
): RegExpExecArray {
	const { registers } = match;
	const count = registers.length / 2;
	const values = [text.slice(match.start, match.end)];
	const spans: RegExpIndicesArray | undefined = withIndices ? [[match.start, match.end]] : undefined;
	for (let group = 1; group < count; group++) {
		const start = registers[2 * group]!;
		if (start >= 0) {
			const end = registers[2 * group + 1]!;
			values[group] = text.slice(start, end);
			if (spans) spans[group] = [start, end];
		} else {
			defineUndefined(values, group);
			if (spans) defineUndefined(spans, group);
		}
	}
	const result = values as RegExpExecArray;
	result.index = match.start;
	result.input = text;
	result.groups = namedGroups(names, registers, values);
	if (spans) {
		spans.groups = namedGroups<[number, number]>(names, registers, spans);
		result.indices = spans;
	}
	return result;
}

function toLength(value: unknown): number {
	const number = Math.trunc(Number(value));
	return Number.isNaN(number) || number <= 0 ? 0 : Math.min(number, Number.MAX_SAFE_INTEGER);
}

/** A `RegExp` that cannot backtrack catastrophically; construct it like `RegExp`. */
export class LinearRegExp extends RegExp {
	#engine: CompiledPattern | null | undefined;
	#requiredLit: string | string[] | null | undefined;
	readonly #limits: EngineLimits;
	readonly #origin: LinearRegExp | undefined;

	constructor(pattern: string | RegExp, flags?: string, limits?: Partial<EngineLimits>) {
		super(pattern, flags);
		const original = pattern instanceof LinearRegExp ? pattern : undefined;
		this.#limits = limits ? { ...DEFAULT_LIMITS, ...limits } : original ? original.#limits : DEFAULT_LIMITS;
		if (original && !limits && original.flags === this.flags) {
			if (original.#engine !== undefined) this.#engine = original.#engine;
			else this.#origin = original;
			this.#requiredLit = original.#requiredLit;
		}
	}

	#precheckMiss(text: string, from: number): boolean {
		const src = this.#origin ?? this;
		if (src.#engine !== undefined) {
			this.#engine = src.#engine;
			return false;
		}
		if (src.#requiredLit === undefined) {
			if (isTriviallyLinear(this.source, this.flags)) {
				src.#engine = this.#engine = { native: new RegExp(this.source, this.flags), trivial: true };
				return false;
			}
			src.#requiredLit = extractRequiredLiterals(this.source, this.flags);
		}
		const req = src.#requiredLit;
		if (req === null) return false;
		if (typeof req === "string") return text.indexOf(req, from) < 0;
		for (let i = 0; i < req.length; i++) if (text.indexOf(req[i]!, from) < 0) return true;
		return false;
	}

	override exec(string: string): RegExpExecArray | null {
		const text = String(string);
		const advancing = this.global || this.sticky;
		let from = advancing ? toLength(this.lastIndex) : 0;
		if (this.#engine === undefined) {
			if (from > text.length) {
				if (advancing) this.lastIndex = 0;
				return null;
			}
			const checkFrom = this.unicode && insideSurrogatePairInline(text, from) ? from - 1 : from;
			if (this.#precheckMiss(text, checkFrom)) {
				if (advancing) this.lastIndex = 0;
				return null;
			}
		}
		const engine = this.#compiled(false);
		if (!engine) {
			if (advancing) this.lastIndex = from;
			return super.exec(text);
		}
		if (engine.native) {
			// Coerce before touching the shared matcher: lastIndex.valueOf can reenter exec.
			if (advancing) engine.native.lastIndex = from;
			const result = engine.native.exec(text);
			if (advancing) this.lastIndex = engine.native.lastIndex;
			return result;
		}
		if (engine.unicode && insideSurrogatePairInline(text, from)) from--;
		const match = from > text.length ? undefined : engine.matcher!.match(text, from | 0);
		if (!match) {
			if (advancing) this.lastIndex = 0;
			return null;
		}
		if (advancing) this.lastIndex = match.end;
		return execArray(text, match, engine.names!, this.hasIndices);
	}

	override test(string: string): boolean {
		if (this.global || this.sticky) return this.exec(string) !== null;
		const text = String(string);
		if (this.#engine === undefined && this.#precheckMiss(text, 0)) return false;
		const engine = this.#compiled(false);
		if (!engine) return super.test(text);
		return engine.native ? engine.native.test(text) : engine.matcher!.test(text, 0);
	}

	stream(): RegexStream | undefined {
		return this.#compiled(true)?.matcher?.stream();
	}

	get streamsExactly(): boolean {
		return this.#compiled(true)?.exact ?? false;
	}

	#compiled(needStream: boolean): CompiledPattern | null {
		if (this.#engine === undefined) {
			this.#engine = this.#origin
				? this.#origin.#compiled(needStream)
				: !needStream && isTriviallyLinear(this.source, this.flags)
					? { native: new RegExp(this.source, this.flags), trivial: true }
					: compileFull(this, this.#limits);
		} else if (needStream && this.#engine?.trivial) {
			this.#engine = compileFull(this, this.#limits);
		}
		return this.#engine;
	}
}

function compileFull(regex: RegExp, limits: EngineLimits): CompiledPattern | null {
	const coreMod = require("./parse") as typeof ParseMod;
	const { CharClasses, OracleMismatchError, parsePattern, UnsupportedPatternError } = coreMod;
	const source = regex.source;
	const flagSet = regex.flags;
	const flags: MatchFlags = {
		ignoreCase: flagSet.includes("i"),
		multiline: flagSet.includes("m"),
		dotAll: flagSet.includes("s"),
		sticky: flagSet.includes("y"),
	};
	let pattern: ParsedPattern | undefined;
	try {
		pattern = parsePattern(source, flagSet);
		const names = pattern.names;
		const unicode = pattern.unicode === true;
		// Guard heavy specialist modules so ordinary patterns never load them.
		if (source.length >= 1024 && source.includes("|")) {
			const literals = (
				require("./literal-alternatives") as typeof LiteralAlternativesMod
			).compileLiteralAlternatives(pattern, flags);
			if (literals) return { matcher: literals, names, unicode, exact: true };
		}
		const hasLargeQuant = source.includes("{") && /\{(?:\d{3,}|\d+,\d{3,})/.test(source);
		if (hasLargeQuant) {
			const wide = require("./wide-run") as typeof WideRunMod;
			const blocks = wide.compileWideBlock(pattern, flags);
			if (blocks) return { matcher: blocks, names, unicode, exact: true };
			const classes = new CharClasses(pattern, flags);
			const run = wide.compileWideRun(pattern, classes, flags);
			if (run) return { matcher: run, names, unicode, exact: true };
			const engine = new Engine(source, flagSet, pattern, classes, flags, limits, coreMod);
			return { matcher: engine, names, unicode, exact: engine.regular, native: engine.native };
		}
		const classes = new CharClasses(pattern, flags);
		const engine = new Engine(source, flagSet, pattern, classes, flags, limits, coreMod);
		return { matcher: engine, names, unicode, exact: engine.regular, native: engine.native };
	} catch (error) {
		if (pattern && error instanceof RangeError) {
			const literals = (
				require("./literal-alternatives") as typeof LiteralAlternativesMod
			).compileLiteralAlternatives(pattern, flags, true);
			if (literals) {
				return { matcher: literals, names: pattern.names, unicode: pattern.unicode === true, exact: true };
			}
		}
		if (
			error instanceof UnsupportedPatternError ||
			error instanceof OracleMismatchError ||
			error instanceof RangeError
		) {
			(require("../logger") as typeof LoggerMod).debug("Regex keeps the native engine", {
				source: regex.source,
				reason: error.message,
			});
			return null;
		}
		throw error;
	}
}
