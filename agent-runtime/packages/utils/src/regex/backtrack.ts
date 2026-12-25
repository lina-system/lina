/**
 * Memoized backtracking matcher with JavaScript's semantics, for {@link LinearRegExp}.
 */
import {
	assertionOf,
	capturesWithin,
	caseFoldEquals,
	type CharClasses,
	holds,
	insideSurrogatePair,
	MAX_NODES,
	NO_CAPTURES,
	nullable,
	type ParsedPattern,
	type RegexNode,
	unicodeCaseFoldEquals,
} from "./parse";
import { stepCodePoint, type StringAtom } from "./string-atom";

const CHAR = 0;
const SPLIT = 1;
const OPEN = 2;
const CLOSE = 3;
const CLEAR = 4;
const MARK = 5;
const CHECK = 6;
const ASSERT = 7;
const BACKREF = 8;
const LOOK = 9;
const SUCCEED = 10;
const RUN = 11;
const RETRY = 12;
const STRING = 13;
const STRING_RETRY = 14;

const MAX_NULLABLE_DEPTH = 30;
const PAGE_SHIFT = 12;
const PAGE_MASK = (1 << PAGE_SHIFT) - 1;
const PAGE_BYTES = 1 << (PAGE_SHIFT - 3);
const PAGE_POOL = 64;
const KEEP_MEMO_RATIO = 512;

export interface MemoLimits {
	memoAfter: number;
	memoPages: number;
	memoContexts: number;
	scanSteps: number;
}

export interface BacktrackMatch {
	start: number;
	end: number;
	registers: Int32Array;
}

interface Program {
	op: Uint8Array;
	next: Int32Array;
	x: Int32Array;
	y: Int32Array;
	z: Int32Array;
	follow: (Uint8Array | undefined)[];
	entry: number;
	groupCount: number;
	refs: number[][];
	strings: StringAtom[];
	memo: Uint8Array;
	reads: Int32Array;
	readGroups: number[][];
}

function compileProgram(
	pattern: ParsedPattern,
	classes: CharClasses,
	flags: { ignoreCase: boolean; multiline: boolean },
): Program {
	const opArr: number[] = [];
	const nextArr: number[] = [];
	const xArr: number[] = [];
	const yArr: number[] = [];
	const zArr: number[] = [];
	const refs: number[][] = [];
	const strings: StringAtom[] = [];
	let depth = 0;
	const add = (kind: number, then: number, a = 0, b = 0, c = 0): number => {
		if (opArr.length >= MAX_NODES) throw new RangeError(`more than ${MAX_NODES} instructions`);
		opArr.push(kind);
		nextArr.push(then);
		xArr.push(a);
		yArr.push(b);
		zArr.push(c);
		return opArr.length - 1;
	};
	const repeat = (
		body: RegexNode,
		min: number,
		max: number,
		greedy: boolean,
		then: number,
		backward: boolean,
	): number => {
		if (min > MAX_NODES || (max !== Infinity && max > MAX_NODES))
			throw new RangeError(`quantifier bound past ${MAX_NODES}`);
		if (greedy && !backward && body.type === "unit") {
			// Its retry sits right before RUN so RUN can fall into RETRY with zero extra lookup.
			add(RETRY, then);
			return add(RUN, then, classes.setOf(body), min, max === Infinity ? -1 : max);
		}
		const captures = capturesWithin(body);
		const emptyFails = nullable(body);
		const iteration = (optional: boolean, after: number): number => {
			const checked = optional && emptyFails;
			const bit = depth;
			if (checked) {
				if (bit >= MAX_NULLABLE_DEPTH) throw new RangeError(`nullable loops nested past ${MAX_NULLABLE_DEPTH}`);
				depth++;
			}
			try {
				let entry = compile(body, checked ? add(CHECK, after, bit) : after, backward);
				if (captures) entry = add(CLEAR, entry, captures[0], captures[1]);
				return checked ? add(MARK, entry, bit) : entry;
			} finally {
				if (checked) depth--;
			}
		};
		let entry = then;
		if (max === Infinity) {
			const loop = add(SPLIT, -1, -1);
			const bodyEntry = iteration(true, loop);
			nextArr[loop] = greedy ? bodyEntry : then;
			xArr[loop] = greedy ? then : bodyEntry;
			entry = loop;
		} else {
			for (let c = min; c < max; c++) {
				const b = iteration(true, entry);
				entry = greedy ? add(SPLIT, b, then) : add(SPLIT, then, b);
			}
		}
		for (let c = 0; c < min; c++) entry = iteration(false, entry);
		return entry;
	};
	const compile = (node: RegexNode, then: number, backward: boolean): number => {
		const dir = backward ? 1 : 0;
		switch (node.type) {
			case "unit":
				return add(CHAR, then, classes.setOf(node), dir);
			case "string":
				add(STRING_RETRY, then);
				return add(STRING, then, strings.push(node.atom) - 1, dir);
			case "seq": {
				let entry = then;
				for (let i = 0; i < node.items.length; i++) {
					entry = compile(node.items[backward ? i : node.items.length - 1 - i]!, entry, backward);
				}
				return entry;
			}
			case "alt": {
				const entries = node.options.map(option => compile(option, then, backward));
				let entry = entries[entries.length - 1]!;
				for (let i = entries.length - 2; i >= 0; i--) entry = add(SPLIT, entries[i]!, entry);
				return entry;
			}
			case "group":
				return node.capture === undefined
					? compile(node.body, then, backward)
					: add(OPEN, compile(node.body, add(CLOSE, then, node.capture, dir), backward), node.capture);
			case "assert":
				return add(
					ASSERT,
					then,
					assertionOf(node.kind, node.multiline ?? flags.multiline, false, node.unicodeWord),
				);
			case "look": {
				const saved = depth;
				depth = 0;
				try {
					return add(LOOK, then, compile(node.body, add(SUCCEED, -1), node.behind), node.negate ? 1 : 0);
				} finally {
					depth = saved;
				}
			}
			case "backref": {
				const groups = typeof node.target === "number" ? [node.target] : (pattern.names.get(node.target) ?? []);
				return add(BACKREF, then, refs.push(groups) - 1, dir, (node.ignoreCase ?? flags.ignoreCase) ? 1 : 0);
			}
			case "repeat":
				return repeat(node.body, node.min, node.max, node.greedy, then, backward);
		}
	};
	const entry = compile(pattern.root, add(SUCCEED, -1), false);
	const op = Uint8Array.from(opArr);
	const next = Int32Array.from(nextArr);
	const x = Int32Array.from(xArr);
	const y = Int32Array.from(yArr);
	const size = op.length;
	const successors = (pc: number): number[] =>
		op[pc] === SUCCEED ? [] : op[pc] === SPLIT || op[pc] === LOOK ? [next[pc]!, x[pc]!] : [next[pc]!];
	const inDegree = new Uint32Array(size);
	inDegree[entry]!++;
	for (let pc = 0; pc < size; pc++) for (const s of successors(pc)) inDegree[s]!++;
	const memo = Uint8Array.from(inDegree, (d, pc) => (d >= 2 || op[pc] === RUN ? 1 : 0));
	const follow = Array.from(op, (kind, pc): Uint8Array | undefined => {
		if (kind !== RUN && kind !== RETRY) return undefined;
		let after = next[pc]!;
		while (op[after] === OPEN || op[after] === CLOSE || op[after] === CLEAR) after = next[after]!;
		return op[after] === CHAR && y[after] === 0 ? classes.sets[x[after]!] : undefined;
	});
	const reads = Array.from({ length: size }, (): Set<number> | undefined => undefined);
	if (refs.length > 0) {
		for (let pc = 0; pc < size; pc++) if (op[pc] === BACKREF) reads[pc] = new Set(refs[x[pc]!]);
		for (let changed = true; changed;) {
			changed = false;
			for (let pc = size - 1; pc >= 0; pc--) {
				for (const s of successors(pc)) {
					const down = reads[s];
					if (!down) continue;
					const own = (reads[pc] ??= new Set());
					for (const g of down) {
						if (!own.has(g)) {
							own.add(g);
							changed = true;
						}
					}
				}
			}
		}
	}
	const readGroups: number[][] = [[]];
	const readIds = new Map<string, number>();
	const readsOf = Int32Array.from(reads, groups => {
		if (!groups || groups.size === 0) return 0;
		const sorted = [...groups].sort((a, b) => a - b);
		const key = sorted.join(",");
		let id = readIds.get(key);
		if (id === undefined) readIds.set(key, (id = readGroups.push(sorted) - 1));
		return id;
	});
	return {
		op,
		next,
		x,
		y,
		z: Int32Array.from(zArr),
		follow,
		entry,
		groupCount: pattern.groups.length === 0 ? 0 : pattern.groups.length - 1,
		refs,
		strings,
		memo,
		reads: readsOf,
		readGroups,
	};
}

/** Runs a compiled program; keeps the failure memo while asked about the same text. */
export class Backtracker {
	readonly #program: Program;
	readonly #pattern: ParsedPattern;
	readonly #classes: CharClasses;
	readonly #limits: MemoLimits;
	readonly #registers: Int32Array;
	readonly #pending: number;
	readonly #undo: number[] = [];
	readonly #choices: number[] = [];
	readonly #path: number[] = [];
	#text: string | undefined;
	#pageCount = 1;
	readonly #failed = new Map<number, Uint8Array>();
	readonly #freePages: Uint8Array[] = [];
	#recorded = 0;
	readonly #contexts = new Map<string, number>();
	readonly #maskContexts = new Map<number, number>();
	#nextContext = 1;
	#version = 0;
	readonly #cachedVersion: Float64Array;
	readonly #cachedMask: Int32Array;
	readonly #cachedContext: Int32Array;
	#contextVisits = 0;

	constructor(
		pattern: ParsedPattern,
		classes: CharClasses,
		flags: { ignoreCase: boolean; multiline: boolean },
		limits: MemoLimits,
	) {
		this.#program = compileProgram(pattern, classes, flags);
		this.#pattern = pattern;
		this.#classes = classes;
		this.#limits = limits;
		const groups = this.#program.groupCount;
		this.#pending = 2 * groups + 2;
		this.#registers = new Int32Array(3 * groups + 3);
		const readSets = this.#program.readGroups.length;
		this.#cachedVersion = new Float64Array(readSets).fill(-1);
		this.#cachedMask = new Int32Array(readSets);
		this.#cachedContext = new Int32Array(readSets);
	}

	search(text: string, lo: number, marks: Uint8Array | undefined, count: number): BacktrackMatch | undefined {
		if (this.#text === undefined || text !== this.#text) {
			this.release();
			this.#text = text;
			this.#pageCount = (text.length >>> PAGE_SHIFT) + 1;
		}
		for (let offset = 0; offset < count; offset++) {
			if (marks) {
				offset = marks.indexOf(1, offset);
				if (offset < 0 || offset >= count) break;
			}
			const start = lo + offset;
			this.#registers.fill(-1);
			this.#version++;
			this.#undo.length = 0;
			this.#contextVisits = 0;
			const end = this.#run(this.#program.entry, start);
			if (end >= 0) {
				const registers = this.#pending === 2 ? NO_CAPTURES : this.#registers.slice(0, this.#pending);
				if (this.#recorded * KEEP_MEMO_RATIO < text.length) this.release();
				return { start, end, registers };
			}
		}
		return undefined;
	}

	release(): void {
		if (this.#text === undefined) return;
		this.#text = undefined;
		this.#resetMemo();
	}

	#run(entry: number, start: number): number {
		const { op, next, x, y, z, follow, memo, refs, strings, reads } = this.#program;
		const { sets } = this.#classes;
		const { blockIndex, blocks } = this.#classes.alphabet;
		const size = op.length;
		const text = this.#text!;
		const length = text.length;
		const registers = this.#registers;
		const pending = this.#pending;
		const undo = this.#undo;
		const failed = this.#failed;
		const choices = this.#choices;
		const base = choices.length;
		const path = this.#path;
		const pathBase = path.length;
		let pc = entry;
		let position = start;
		let mask = 0;
		let stringLimit = -1;
		for (;;) {
			fail: {
				if (memo[pc]) {
					const context = reads[pc] === 0 && mask === 0 ? 0 : this.#contextOf(reads[pc]!, mask);
					if (context >= 0) {
						const key = (context * this.#pageCount + (position >>> PAGE_SHIFT)) * size + pc;
						const bit = position & PAGE_MASK;
						const page = failed.get(key);
						if (page !== undefined && page[bit >> 3]! & (1 << (bit & 7))) break fail;
						path.push(key, bit);
					}
				}
				switch (op[pc]) {
					case CHAR: {
						const at = y[pc] ? position - 1 : position;
						if (at < 0 || at >= length) break fail;
						const unit = text.charCodeAt(at);
						if (!sets[x[pc]!]![blocks[(blockIndex[unit >>> 8]! << 8) | (unit & 255)]!]) break fail;
						position = y[pc] ? at : at + 1;
						mask = 0;
						pc = next[pc]!;
						continue;
					}
					case STRING:
					case STRING_RETRY: {
						const retry = op[pc] === STRING_RETRY;
						const atomPc = retry ? pc + 1 : pc;
						const atom = strings[x[atomPc]!]!;
						const backward = y[atomPc] === 1;
						const end = retry
							? atom.retry(text, position, stringLimit, backward)
							: atom.first(text, position, backward);
						if (end < 0) break fail;
						const then = next[atomPc]!;
						if (end === position) {
							const single = atom.singleAfterEmpty(text, position, backward);
							if (single >= 0) choices.push(then, single, 0, undo.length, path.length);
						} else {
							const shorter = stepCodePoint(text, end, !backward);
							if (shorter !== position)
								choices.push(shorter, atomPc - 1, position, mask, undo.length, path.length);
							else if (atom.nullable) choices.push(then, position, mask, undo.length, path.length);
							mask = 0;
						}
						position = end;
						pc = then;
						continue;
					}
					case SPLIT:
						choices.push(x[pc]!, position, mask, undo.length, path.length);
						pc = next[pc]!;
						continue;
					case RUN: {
						const members = sets[x[pc]!]!;
						const most = z[pc]!;
						const limit = most < 0 || length - position < most ? length : position + most;
						let end = position;
						while (end < limit) {
							const unit = text.charCodeAt(end);
							if (!members[blocks[(blockIndex[unit >>> 8]! << 8) | (unit & 255)]!]) break;
							end++;
						}
						let lowest = position + y[pc]!;
						if (end < lowest) break fail;
						// An unbounded run that failed one position on tried every longer length of this one.
						if (most < 0 && end > lowest) {
							const ctx = reads[pc] === 0 ? 0 : this.#contextOf(reads[pc]!, 0);
							const page =
								ctx < 0
									? undefined
									: failed.get((ctx * this.#pageCount + ((position + 1) >>> PAGE_SHIFT)) * size + pc);
							const bit = (position + 1) & PAGE_MASK;
							if (page !== undefined && page[bit >> 3]! & (1 << (bit & 7))) end = lowest;
						}
						if (lowest === position) {
							if (end === position) {
								pc = next[pc]!;
								continue;
							}
							choices.push(next[pc]!, position, mask, undo.length, path.length);
							lowest++;
						}
						position = end;
						mask = lowest;
						pc--; // Fall straight into this RUN's RETRY slot to trim follow-set & push retries.
						continue;
					}
					case RETRY: {
						const lowest = mask;
						const after = follow[pc];
						if (after) {
							while (position >= lowest) {
								if (position < length) {
									const unit = text.charCodeAt(position);
									if (after[blocks[(blockIndex[unit >>> 8]! << 8) | (unit & 255)]!]) break;
								}
								position--;
							}
							if (position < lowest) break fail;
						}
						if (position > lowest) choices.push(pc, position - 1, lowest, undo.length, path.length);
						mask = 0;
						pc = next[pc]!;
						continue;
					}
					case OPEN:
						this.#set(pending + x[pc]!, position);
						pc = next[pc]!;
						continue;
					case CLOSE: {
						const group = x[pc]!;
						const opened = registers[pending + group]!;
						this.#set(2 * group, y[pc] ? position : opened);
						this.#set(2 * group + 1, y[pc] ? opened : position);
						pc = next[pc]!;
						continue;
					}
					case CLEAR:
						for (let group = x[pc]!; group <= y[pc]!; group++) {
							if (registers[2 * group]! >= 0) {
								this.#set(2 * group, -1);
								this.#set(2 * group + 1, -1);
							}
						}
						pc = next[pc]!;
						continue;
					case MARK:
						mask |= 1 << x[pc]!;
						pc = next[pc]!;
						continue;
					case CHECK:
						if (mask & (1 << x[pc]!)) break fail;
						pc = next[pc]!;
						continue;
					case ASSERT:
						if (
							!holds(
								x[pc]!,
								this.#classes.flagsBefore(text, position),
								position === length,
								this.#classes.flagsAt(text, position),
							)
						) {
							break fail;
						}
						pc = next[pc]!;
						continue;
					case BACKREF: {
						const consumed = this.#backreference(refs[x[pc]!]!, position, y[pc] === 1, z[pc] === 1);
						if (consumed < 0) break fail;
						position += y[pc] ? -consumed : consumed;
						if (consumed > 0) mask = 0;
						pc = next[pc]!;
						continue;
					}
					case LOOK: {
						const mark = undo.length;
						const found = this.#run(x[pc]!, position) >= 0;
						if (!found || y[pc]) this.#undoTo(mark);
						if (found === (y[pc] === 1)) break fail;
						pc = next[pc]!;
						continue;
					}
					default:
						choices.length = base;
						if (path.length > pathBase) path.length = pathBase;
						return position;
				}
			}
			if (choices.length === base) {
				this.#confirm(pathBase);
				return -1;
			}
			this.#confirm(choices.pop()!);
			this.#undoTo(choices.pop()!);
			mask = choices.pop()!;
			position = choices.pop()!;
			pc = choices.pop()!;
			if (op[pc] === STRING_RETRY) stringLimit = choices.pop()!;
		}
	}

	#confirm(length: number): void {
		const path = this.#path;
		const failed = this.#failed;
		for (let i = length; i < path.length; i += 2) {
			const key = path[i]!;
			let page = failed.get(key);
			if (page === undefined) {
				if (failed.size >= this.#limits.memoPages) return this.#resetMemo();
				failed.set(key, (page = this.#freePages.pop()?.fill(0) ?? new Uint8Array(PAGE_BYTES)));
			}
			const bit = path[i + 1]!;
			page[bit >> 3]! |= 1 << (bit & 7);
			this.#recorded++;
		}
		if (path.length > length) path.length = length;
	}

	#contextOf(reads: number, mask: number): number {
		if (reads === 0) {
			let id = this.#maskContexts.get(mask);
			if (id === undefined) this.#maskContexts.set(mask, (id = this.#newContext()));
			return id;
		}
		if (this.#contextVisits < this.#limits.memoAfter) {
			this.#contextVisits++;
			return -1;
		}
		if (this.#cachedVersion[reads] === this.#version && this.#cachedMask[reads] === mask) {
			return this.#cachedContext[reads]!;
		}
		const registers = this.#registers;
		let key = `${reads}:${mask}`;
		for (const g of this.#program.readGroups[reads]!) {
			key += `:${registers[2 * g]},${registers[2 * g + 1]},${registers[this.#pending + g]}`;
		}
		let id = this.#contexts.get(key);
		if (id === undefined) this.#contexts.set(key, (id = this.#newContext()));
		this.#cachedVersion[reads] = this.#version;
		this.#cachedMask[reads] = mask;
		this.#cachedContext[reads] = id;
		return id;
	}

	#newContext(): number {
		if (this.#nextContext >= this.#limits.memoContexts) this.#resetMemo();
		return this.#nextContext++;
	}

	#resetMemo(): void {
		for (const page of this.#failed.values()) {
			if (this.#freePages.length >= PAGE_POOL) break;
			this.#freePages.push(page);
		}
		this.#failed.clear();
		if (this.#nextContext > 1) {
			this.#contexts.clear();
			this.#maskContexts.clear();
			this.#nextContext = 1;
			this.#cachedVersion.fill(-1);
		}
		this.#recorded = 0;
		this.#path.length = 0;
	}

	#backreference(groups: number[], position: number, backward: boolean, ignoreCase: boolean): number {
		const registers = this.#registers;
		const text = this.#text!;
		for (const group of groups) {
			const start = registers[2 * group]!;
			if (start < 0) continue;
			const end = registers[2 * group + 1]!;
			if (start === end) return 0;
			if (ignoreCase && this.#pattern.unicode) return this.#foldedReference(text, start, end, position, backward);
			const length = end - start;
			const at = backward ? position - length : position;
			if (at < 0 || at + length > text.length) return -1;
			if (this.#pattern.unicode && insideSurrogatePair(text, backward ? at : at + length)) return -1;
			for (let i = 0; i < length; i++) {
				const exp = text.charCodeAt(start + i);
				const act = text.charCodeAt(at + i);
				if (exp !== act && !(ignoreCase && caseFoldEquals(exp, act))) return -1;
			}
			return length;
		}
		return 0;
	}

	#foldedReference(text: string, start: number, end: number, position: number, backward: boolean): number {
		if (insideSurrogatePair(text, position)) return -1;
		let at = position;
		if (backward) {
			while (end > start) {
				if (at === 0) return -1;
				end -= insideSurrogatePair(text, end - 1) ? 2 : 1;
				at -= insideSurrogatePair(text, at - 1) ? 2 : 1;
				if (!unicodeCaseFoldEquals(text.codePointAt(end)!, text.codePointAt(at)!)) return -1;
			}
			return position - at;
		}
		while (start < end) {
			if (at === text.length) return -1;
			const exp = text.codePointAt(start)!;
			const act = text.codePointAt(at)!;
			if (!unicodeCaseFoldEquals(exp, act)) return -1;
			start += exp > 0xffff ? 2 : 1;
			at += act > 0xffff ? 2 : 1;
		}
		return at - position;
	}

	#set(register: number, value: number): void {
		this.#undo.push(register, this.#registers[register]!);
		this.#registers[register] = value;
		this.#version++;
	}

	#undoTo(length: number): void {
		const undo = this.#undo;
		if (undo.length <= length) return;
		while (undo.length > length) {
			const value = undo.pop()!;
			this.#registers[undo.pop()!] = value;
		}
		this.#version++;
	}
}
