import type { BacktrackMatch } from "./backtrack";
import { LEAD_SURROGATE, type ParsedPattern, type RegexNode, SURROGATE_END, TRAIL_SURROGATE } from "./parse";
import type { RegexStream } from "./stream";

const MIN_LITERAL_WEIGHT = 1024;
const MAX_STATES = 1 << 16;
const MAX_PATTERN_ITEMS = 1 << 20;
const MAX_NESTING = 256;
const NO_RANK = 0xffffffff;
const DEAD = -1;
const FOUND = -2;

const isLead = (code: number) => code >= LEAD_SURROGATE && code < TRAIL_SURROGATE;
const escapeUnit = (code: number) => `\\u${code.toString(16).padStart(4, "0")}`;

function looksLarge(root: RegexNode): boolean {
	if (root.type === "seq") return root.items.length >= MIN_LITERAL_WEIGHT;
	if (root.type !== "alt") return false;
	let weight = root.options.length;
	for (let i = 0; weight < MIN_LITERAL_WEIGHT && i < root.options.length; i++) {
		const option = root.options[i]!;
		if (option.type === "seq") weight += option.items.length;
	}
	return weight >= MIN_LITERAL_WEIGHT;
}

export function compileLiteralAlternatives(
	pattern: ParsedPattern,
	flags: { sticky: boolean; ignoreCase: boolean },
	force = false,
): LiteralAlternatives | undefined {
	if (flags.ignoreCase || pattern.scopedCase) return undefined;
	let root = pattern.root;
	let budget = MAX_PATTERN_ITEMS;
	while (root.type === "group") {
		if (--budget < 0) return undefined;
		root = root.body;
	}
	if (!force && !looksLarge(root)) return undefined;
	const { unicode } = pattern;
	const options = root.type === "alt" ? root.options : [root];
	if (options.length > budget) return undefined;
	const byEdge = new Map<number, number>();
	const parents = [0];
	const ranks = [NO_RANK];
	const append = (node: RegexNode, state: number, nesting: number): number => {
		if (--budget < 0 || nesting > MAX_NESTING) return DEAD;
		if (node.type === "unit") {
			const { code } = node;
			if (code === undefined || node.set !== undefined || node.ignoreCase) return DEAD;
			if (unicode && isLead(parents[state]! & 0xffff) !== (code >= TRAIL_SURROGATE && code < SURROGATE_END))
				return DEAD;
			const key = (state << 16) | code;
			const known = byEdge.get(key);
			if (known !== undefined) return known;
			if (parents.length === MAX_STATES) return DEAD;
			const child = parents.push(key) - 1;
			byEdge.set(key, child);
			ranks.push(NO_RANK);
			return child;
		}
		if (node.type === "seq") {
			for (const item of node.items) if ((state = append(item, state, nesting + 1)) === DEAD) return DEAD;
			return state;
		}
		return node.type === "group" && node.capture === undefined ? append(node.body, state, nesting + 1) : DEAD;
	};
	for (let i = 0; i < options.length; i++) {
		const state = append(options[i]!, 0, 0);
		if (state === DEAD || (unicode && (state === 0 || isLead(parents[state]! & 0xffff)))) return undefined;
		if (ranks[state] === NO_RANK) ranks[state] = i;
	}
	return new LiteralAlternatives(parents, ranks, flags.sticky, Math.max(1, pattern.groups.length));
}

export type { LiteralAlternatives };

/** Sparse Aho-Corasick trie with optional dense non-root tables and native prefix gate. */
class LiteralAlternatives {
	readonly #groupCount: number;
	readonly #offsets: Uint16Array;
	readonly #edges: Uint32Array;
	readonly #root: Uint16Array;
	readonly #rootBase: number;
	readonly #prefix: string;
	readonly #gate: RegExp | undefined;
	readonly #denseOffsets: Uint32Array | undefined;
	readonly #denseEdges: Uint16Array | undefined;
	readonly #failure: Uint16Array | undefined;
	readonly #output: Uint16Array;
	readonly #depth: Uint16Array;
	readonly #rank: Uint32Array;
	readonly #bestRank: Uint32Array;

	constructor(parents: number[], ranks: number[], sticky: boolean, groupCount: number) {
		this.#groupCount = groupCount;
		const size = parents.length;
		const offsets = (this.#offsets = new Uint16Array(size + 1));
		const edges = (this.#edges = new Uint32Array(size - 1));
		this.#failure = sticky ? undefined : new Uint16Array(size);
		const output = (this.#output = new Uint16Array(size));
		const depth = (this.#depth = new Uint16Array(size));
		this.#rank = Uint32Array.from(ranks);
		const bestRank = (this.#bestRank = this.#rank.slice());
		for (let c = 1; c < size; c++) {
			offsets[parents[c]! >>> 16]!++;
			depth[c] = depth[parents[c]! >>> 16]! + 1;
			if (ranks[c] !== NO_RANK) output[c] = c;
		}
		for (let s = 0, end = 0; s < size; s++) offsets[s] = end += offsets[s]!;
		offsets[size] = offsets[size - 1]!;
		for (let c = size - 1; c > 0; c--) {
			const key = parents[c]!;
			const p = key >>> 16;
			edges[--offsets[p]!] = (key << 16) | c;
			if (bestRank[c]! < bestRank[p]!) bestRank[p] = bestRank[c]!;
		}
		for (let s = 0; s < size; s++) {
			if (offsets[s + 1]! - offsets[s]! > 1) edges.subarray(offsets[s]!, offsets[s + 1]!).sort();
		}
		const rootEnd = offsets[1]!;
		this.#rootBase = rootEnd === 0 ? 0 : edges[0]! >>> 16;
		this.#root = new Uint16Array(rootEnd === 0 ? 0 : (edges[rootEnd - 1]! >>> 16) - this.#rootBase + 1);
		for (let e = 0; e < rootEnd; e++) this.#root[(edges[e]! >>> 16) - this.#rootBase] = edges[e]! & 0xffff;
		let prefix = "";
		let state = 0;
		if (!sticky) {
			while (prefix.length < 16 && ranks[state] === NO_RANK && offsets[state + 1]! - offsets[state]! === 1) {
				const edge = edges[offsets[state]!]!;
				prefix += String.fromCharCode(edge >>> 16);
				state = edge & 0xffff;
			}
		}
		this.#prefix = prefix;
		const lo = offsets[state]!;
		const hi = offsets[state + 1]!;
		if (!sticky && ranks[state] === NO_RANK && hi - lo >= 8) {
			const first = edges[lo]! >>> 16;
			const last = edges[hi - 1]! >>> 16;
			if (first >= 128 && last - first < 2 * (hi - lo)) {
				let source = "";
				for (let i = 0; i < prefix.length; i++) source += escapeUnit(prefix.charCodeAt(i));
				this.#gate = new RegExp(`${source}[${escapeUnit(first)}-${escapeUnit(last)}]`, "g");
			}
		}
		let denseSize = 0;
		let denseOffsets: Uint32Array | undefined;
		for (let s = 1; s < size; s++) {
			const count = offsets[s + 1]! - offsets[s]!;
			if (count < 8) continue;
			const span = (edges[offsets[s + 1]! - 1]! >>> 16) - (edges[offsets[s]!]! >>> 16) + 1;
			if (span > 2 * count) continue;
			(denseOffsets ??= new Uint32Array(size))[s] = denseSize + 1;
			denseSize += span;
		}
		if (denseOffsets) {
			const denseEdges = new Uint16Array(denseSize);
			for (let s = 1; s < size; s++) {
				const offset = denseOffsets[s]!;
				if (!offset) continue;
				const base = offset - 1 - (edges[offsets[s]!]! >>> 16);
				for (let i = offsets[s]!; i < offsets[s + 1]!; i++)
					denseEdges[base + (edges[i]! >>> 16)] = edges[i]! & 0xffff;
			}
			this.#denseOffsets = denseOffsets;
			this.#denseEdges = denseEdges;
		}
		if (this.#failure) {
			const failures = this.#failure;
			const queue = new Uint16Array(edges.length);
			let tail = 0;
			for (let e = 0; e < rootEnd; e++) queue[tail++] = edges[e]! & 0xffff;
			for (let head = 0; head < tail; head++) {
				const cur = queue[head]!;
				for (let e = offsets[cur]!; e < offsets[cur + 1]!; e++) {
					const child = edges[e]! & 0xffff;
					const fail = this.#step(failures[cur]!, edges[e]! >>> 16);
					failures[child] = fail;
					if (output[child] === 0) output[child] = output[fail]!;
					queue[tail++] = child;
				}
			}
		}
	}

	test = (text: string, from: number): boolean =>
		from <= text.length && (this.#rank[0] !== NO_RANK || this.#scan(text, from, 0, true) === FOUND);

	match(text: string, from: number): BacktrackMatch | undefined {
		if (from > text.length) return undefined;
		let best = this.#rank[0] === NO_RANK ? DEAD : 0;
		let start = from;
		if (best === 0 && this.#rank[0] === this.#bestRank[0]) return this.#result(from, from);
		let state = 0;
		for (let i = from; i < text.length; i++) {
			if (state === 0 && best === DEAD && (i = this.#nextStart(text, i)) < 0) break;
			if ((state = this.#step(state, text.charCodeAt(i))) === DEAD) break;
			const end = i + 1;
			const out = this.#output[state]!;
			if (out !== 0) {
				const outStart = end - this.#depth[out]!;
				if (best === DEAD || outStart < start || (outStart === start && this.#rank[out]! < this.#rank[best]!)) {
					best = out;
					start = outStart;
				}
			}
			if (best !== DEAD) {
				const liveStart = end - this.#depth[state]!;
				if (liveStart > start || (liveStart === start && this.#bestRank[state]! >= this.#rank[best]!)) break;
			}
		}
		return best === DEAD ? undefined : this.#result(start, start + this.#depth[best]!);
	}

	stream(): RegexStream {
		let state = this.#rank[0] === NO_RANK ? 0 : FOUND;
		return {
			push: chunk => {
				if (state >= 0) state = this.#scan(chunk, 0, state);
			},
			get matched() {
				return state === FOUND;
			},
		};
	}

	#result(start: number, end: number): BacktrackMatch {
		const registers = new Int32Array(this.#groupCount * 2);
		for (let i = 0; i < registers.length; i += 2) {
			registers[i] = start;
			registers[i + 1] = end;
		}
		return { start, end, registers };
	}

	#nextStart(text: string, from: number): number {
		if (this.#gate) {
			this.#gate.lastIndex = from;
			return this.#gate.test(text) ? this.#gate.lastIndex - this.#prefix.length - 1 : DEAD;
		}
		return !this.#prefix || text.startsWith(this.#prefix, from) ? from : text.indexOf(this.#prefix, from + 1);
	}

	#scan(text: string, from: number, state: number, complete = false): number {
		for (let i = from; i < text.length; i++) {
			if (state === 0 && complete && (i = this.#nextStart(text, i)) < 0) return 0;
			if ((state = this.#step(state, text.charCodeAt(i))) === DEAD) return DEAD;
			if (this.#output[state] !== 0) return FOUND;
		}
		return state;
	}

	#step(state: number, code: number): number {
		let next = this.#edge(state, code);
		if (next !== 0) return next;
		if (!this.#failure) return DEAD;
		while (state !== 0) {
			if ((next = this.#edge((state = this.#failure[state]!), code)) !== 0) return next;
		}
		return 0;
	}

	#edge(state: number, code: number): number {
		if (state === 0) {
			const idx = (code - this.#rootBase) >>> 0;
			return idx < this.#root.length ? this.#root[idx]! : 0;
		}
		let lo = this.#offsets[state]!;
		let hi = this.#offsets[state + 1]!;
		if (hi - lo === 1) return this.#edges[lo]! >>> 16 === code ? this.#edges[lo]! & 0xffff : 0;
		const dense = this.#denseOffsets?.[state];
		if (dense) {
			const first = this.#edges[lo]! >>> 16;
			return code >= first && code <= this.#edges[hi - 1]! >>> 16 ? this.#denseEdges![dense - 1 + code - first]! : 0;
		}
		while (lo < hi) {
			const mid = (lo + hi) >>> 1;
			const packed = this.#edges[mid]!;
			const label = packed >>> 16;
			if (label === code) return packed & 0xffff;
			if (label < code) lo = mid + 1;
			else hi = mid;
		}
		return 0;
	}
}
