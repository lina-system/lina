import type { BacktrackMatch } from "./backtrack";
import {
	type CharClasses,
	isLineUnit,
	isWideBounds,
	LINE_CLASS,
	MAX_NODES,
	NO_CAPTURES,
	type ParsedPattern,
	type RegexNode,
} from "./parse";
import type { RegexStream } from "./stream";

type Unit = Extract<RegexNode, { type: "unit" }>;
type Repeat = Extract<RegexNode, { type: "repeat" }>;
type Anchor = "absolute" | "line";

const UNIT_COUNT = 0x10000;
const COMPLETE = -1;

interface RunPlan {
	classes: CharClasses;
	run: UnitRun;
	min: number;
	max: number;
	greedy: boolean;
	prefix: Uint8Array | undefined;
	suffix: Uint8Array | undefined;
	start: Anchor | undefined;
	end: Anchor | undefined;
	fixed: boolean;
	leftEdge: boolean;
	rightEdge: boolean;
}

interface CapturePoint {
	register: number;
	fromEnd: boolean;
	offset: number;
}

const accepts = (classes: CharClasses, members: Uint8Array, unit: number) =>
	unit >= 0 && members[classes.alphabet.classOf(unit)] !== 0;

class UnitRun {
	readonly empty: boolean;
	readonly needle: string | undefined;
	readonly #low: number;
	readonly #span: number;

	constructor(
		private readonly classes: CharClasses,
		private readonly members: Uint8Array,
	) {
		let low = 0x10000;
		let high = -1;
		let size = 0;
		for (let id = 0; id < members.length; id++) {
			if (!members[id]) continue;
			const ranges = classes.alphabet.runs[id]!;
			for (let i = 0; i < ranges.length; i += 2) {
				low = Math.min(low, ranges[i]!);
				high = Math.max(high, ranges[i + 1]!);
				size += ranges[i + 1]! - ranges[i]! + 1;
			}
		}
		this.empty = size === 0;
		this.needle = size === 1 ? String.fromCharCode(low) : undefined;
		this.#low = low;
		this.#span = size === high - low + 1 ? high - low : -1;
	}

	skip(text: string, at: number, limit: number, direction: 1 | -1): number {
		if (this.empty) return at;
		if (this.#span === 0xffff) return limit;
		if (this.#span >= 0) {
			while (at !== limit && (text.charCodeAt(at) - this.#low) >>> 0 <= this.#span) at += direction;
			return at;
		}
		const { blockIndex, blocks } = this.classes.alphabet;
		const latin1 = blockIndex[0]! << 8;
		while (at !== limit) {
			const unit = text.charCodeAt(at);
			if (!this.members[blocks[(unit < 256 ? latin1 : blockIndex[unit >>> 8]! << 8) | (unit & 255)]!]) break;
			at += direction;
		}
		return at;
	}
}

class WideRun {
	constructor(
		private readonly plan: RunPlan,
		private readonly groupCount: number,
		private readonly captures: readonly CapturePoint[] | undefined,
		private readonly lastIteration: readonly number[] | undefined,
	) {}

	match = (text: string, from: number): BacktrackMatch | undefined => this.#search(text, from, true);
	test = (text: string, from: number): boolean => this.#search(text, from, false);
	stream = (): RegexStream => new WideRunStream(this.plan);

	#search(text: string, from: number, capture: true): BacktrackMatch | undefined;
	#search(text: string, from: number, capture: false): boolean;
	#search(text: string, from: number, capture: boolean): BacktrackMatch | boolean | undefined {
		const { classes, run, min, max, greedy, prefix, suffix, start, end, fixed, leftEdge, rightEdge } = this.plan;
		const miss = capture ? undefined : false;
		if ((start === "absolute" && from !== 0) || (run.empty && min !== 0)) return miss;
		const pw = prefix ? 1 : 0;
		const sw = suffix ? 1 : 0;
		if (end === "absolute") {
			const runEnd = text.length - sw;
			const first = from + pw;
			const avail = runEnd - first;
			if (avail < min || (fixed && (avail > max || !this.#allowsStart(text, from)))) return miss;
			if (suffix && !accepts(classes, suffix, text.charCodeAt(runEnd))) return miss;
			const limit = fixed ? first : Math.max(first, runEnd - (capture || leftEdge ? max : min));
			const runStart = run.skip(text, runEnd - 1, limit - 1, -1) + 1;
			if (fixed ? runStart !== first : runEnd - runStart < min || !this.#allowsStart(text, runStart - pw))
				return miss;
			return capture ? this.#result(runStart - pw, runStart, runEnd, text.length) : true;
		}
		const lastStart = text.length - min - sw;
		const needle = !leftEdge && min > 0 ? run.needle : undefined;
		for (let at = from + pw; at <= lastStart;) {
			if (needle !== undefined && ((at = text.indexOf(needle, at)) < 0 || at > lastStart)) return miss;
			const eligible = this.#allowsStart(text, at - pw);
			if (!eligible && fixed) return miss;
			const limit =
				eligible && (!rightEdge || fixed)
					? Math.min(text.length, at + (rightEdge || (capture && greedy) ? max : min))
					: text.length;
			const runEnd = run.skip(text, at, limit, 1);
			const runStart = rightEdge && !leftEdge ? Math.max(at, runEnd - max) : at;
			const wholeEnd = runEnd + sw;
			if (
				eligible &&
				runEnd - runStart >= min &&
				runEnd - runStart <= max &&
				(!suffix || accepts(classes, suffix, text.charCodeAt(runEnd))) &&
				(!end || wholeEnd === text.length || isLineUnit(text.charCodeAt(wholeEnd)))
			) {
				return capture ? this.#result(runStart - pw, runStart, runEnd, wholeEnd) : true;
			}
			if (fixed) return miss;
			at = runEnd + 1;
		}
		return miss;
	}

	#allowsStart(text: string, at: number): boolean {
		const { classes, start, prefix } = this.plan;
		return (
			(start !== "line" || at === 0 || isLineUnit(text.charCodeAt(at - 1))) &&
			(!prefix || accepts(classes, prefix, text.charCodeAt(at)))
		);
	}

	#result(start: number, runStart: number, runEnd: number, end: number): BacktrackMatch {
		if (this.groupCount === 0) return { start, end, registers: NO_CAPTURES };
		const registers = new Int32Array(2 * (this.groupCount + 1));
		registers[0] = registers[1] = -1;
		if (this.captures) {
			for (const { register, fromEnd, offset } of this.captures)
				registers[register] = (fromEnd ? runEnd : start) + offset;
		}
		if (this.lastIteration) {
			const nonempty = runEnd !== runStart;
			for (const group of this.lastIteration) {
				registers[2 * group] = nonempty ? runEnd - 1 : -1;
				registers[2 * group + 1] = nonempty ? runEnd : -1;
			}
		}
		return { start, end, registers };
	}
}

class WideRunStream implements RegexStream {
	readonly #countLimit: number;
	#count = 0;
	#allowed: boolean;
	#atStart = true;
	#lastLine = false;
	#pendingEnd = false;
	#found = false;
	#dead: boolean;

	constructor(private readonly plan: RunPlan) {
		this.#countLimit = plan.leftEdge && plan.rightEdge && plan.max !== Infinity ? plan.max + 1 : plan.min;
		this.#allowed = !plan.prefix;
		this.#dead = plan.run.empty && plan.min !== 0;
	}

	get matched(): boolean {
		const { min, max, suffix, end } = this.plan;
		return (
			this.#found ||
			this.#pendingEnd ||
			(!suffix && this.#allowed && this.#count >= min && (!end || this.#count <= max))
		);
	}

	push(chunk: string): void {
		if (this.#found || this.#dead) return;
		const { classes, run, min, max, prefix, suffix, start, end, fixed, rightEdge } = this.plan;
		const trackLine = prefix !== undefined && start === "line";
		for (let at = 0; at < chunk.length;) {
			if (this.#pendingEnd) {
				this.#pendingEnd = false;
				if (end === "line" && isLineUnit(chunk.charCodeAt(at))) return void (this.#found = true);
				if (fixed && !this.#allowed) return void (this.#dead = true);
			}
			const remaining = this.#allowed
				? !rightEdge
					? min - this.#count
					: fixed
						? max + 1 - this.#count
						: Infinity
				: fixed
					? 1
					: Infinity;
			const runEnd = run.skip(chunk, at, Math.min(chunk.length, at + remaining), 1);
			if (runEnd !== at) {
				this.#count = Math.min(this.#countLimit, this.#count + (runEnd - at));
				if (fixed && (!this.#allowed || (rightEdge && this.#count > max))) {
					this.#allowed = false;
					this.#dead = true;
					return;
				}
				this.#atStart = false;
				if (trackLine) this.#lastLine = isLineUnit(chunk.charCodeAt(runEnd - 1));
			}
			const enough = this.#allowed && this.#count >= min;
			if (!rightEdge && enough) return void (this.#found = true);
			if (runEnd === chunk.length) return;
			const after = chunk.charCodeAt(runEnd);
			if (enough && this.#count <= max) {
				if (suffix && accepts(classes, suffix, after)) {
					if (!end) return void (this.#found = true);
					this.#pendingEnd = true;
				} else if (!suffix && end === "line" && isLineUnit(after)) return void (this.#found = true);
			}
			this.#allowed = prefix
				? (!fixed || this.#atStart) &&
					(start !== "line" || this.#atStart || this.#lastLine) &&
					accepts(classes, prefix, after)
				: !fixed && (start !== "line" || isLineUnit(after));
			this.#lastLine = trackLine && isLineUnit(after);
			this.#atStart = false;
			this.#count = 0;
			at = runEnd + 1;
			if (fixed && !this.#allowed && !this.#pendingEnd) return void (this.#dead = true);
		}
	}
}

export function compileWideRun(
	pattern: ParsedPattern,
	classes: CharClasses,
	flags: { sticky: boolean; multiline: boolean },
): WideRun | undefined {
	if (pattern.unicode) return undefined;
	let prefix: Unit | undefined;
	let suffix: Unit | undefined;
	let repeat: Repeat | undefined;
	let unit: Unit | undefined;
	let start: Anchor | undefined;
	let end: Anchor | undefined;
	let captures: CapturePoint[] | undefined;
	let lastIteration: number[] | undefined;
	const point = (register: number) =>
		(captures ??= []).push({ register, fromEnd: repeat !== undefined, offset: Number(!!(repeat ? suffix : prefix)) });
	const visit = (node: RegexNode): boolean => {
		if (node.type === "seq") return node.items.every(visit);
		if (node.type === "group") {
			if (node.capture !== undefined) point(2 * node.capture);
			if (!visit(node.body)) return false;
			if (node.capture !== undefined) point(2 * node.capture + 1);
			return true;
		}
		if (node.type === "unit") {
			if (end || (repeat ? suffix : prefix)) return false;
			if (repeat) suffix = node;
			else prefix = node;
			return true;
		}
		if (node.type === "repeat") {
			if (repeat || !isWideBounds(node.min, node.max)) return false;
			let body = node.body;
			while (body.type === "group") {
				if (body.capture !== undefined) (lastIteration ??= []).push(body.capture);
				body = body.body;
			}
			if (body.type !== "unit") return false;
			repeat = node;
			unit = body;
			return true;
		}
		if (node.type === "assert") {
			const anchor = (node.multiline ?? flags.multiline) ? "line" : "absolute";
			if (node.kind === "start" && !start && !prefix && !repeat) start = anchor;
			else if (node.kind === "end" && repeat && !end) end = anchor;
			else return false;
			return true;
		}
		return false;
	};
	if (!visit(pattern.root) || !repeat || !unit) return undefined;
	const { min, max, greedy } = repeat;
	const count = max === Infinity ? min + 2 : max + (max - min);
	if (count + 1 + Number(!!prefix) + Number(!!suffix) + Number(!!start) + Number(!!end) <= MAX_NODES) return undefined;
	const members = classes.sets[classes.setOf(unit)]!;
	const left = prefix && classes.sets[classes.setOf(prefix)]!;
	const right = suffix && classes.sets[classes.setOf(suffix)]!;
	if (members.some((m, id) => m !== 0 && (left?.[id] || right?.[id]))) return undefined;
	const fixed = flags.sticky || start === "absolute";
	if (
		((!fixed && !left && start === "line") || (!right && end === "line")) &&
		members.some((m, id) => m !== 0 && (classes.classFlags[id]! & LINE_CLASS) !== 0)
	) {
		return undefined;
	}
	return new WideRun(
		{
			classes,
			run: new UnitRun(classes, members),
			min,
			max,
			greedy,
			prefix: left,
			suffix: right,
			start,
			end,
			fixed,
			leftEdge: fixed || start !== undefined || left !== undefined,
			rightEdge: end !== undefined || right !== undefined,
		},
		Math.max(0, pattern.groups.length - 1),
		captures,
		lastIteration,
	);
}

class Block {
	constructor(
		readonly width: number,
		readonly first: string | undefined,
		private readonly matcher: string | ReadonlyMap<number, number>,
	) {}

	step(state: number, unit: number): number {
		if (typeof this.matcher !== "string") return this.matcher.get(state * UNIT_COUNT + unit) ?? 0;
		return this.matcher.charCodeAt(state) !== unit ? 0 : state + 1 === this.width ? COMPLETE : state + 1;
	}

	matchesAt(text: string, at: number): boolean {
		if (typeof this.matcher === "string") return text.startsWith(this.matcher, at);
		let state = 0;
		for (const end = at + this.width; at < end; at++) {
			if ((state = this.matcher.get(state * UNIT_COUNT + text.charCodeAt(at)) ?? 0) === 0) return false;
		}
		return true;
	}
}

interface BlockPlan {
	block: Block;
	min: number;
	max: number;
	greedy: boolean;
	start: Anchor | undefined;
	end: Anchor | undefined;
	fixed: boolean;
}

class WideBlock {
	constructor(
		private readonly plan: BlockPlan,
		private readonly outerCaptures: number,
		private readonly groupCount: number,
	) {}

	test = (text: string, from: number): boolean => this.#search(text, from, false);
	match = (text: string, from: number): BacktrackMatch | undefined => this.#search(text, from, true);
	stream = (): RegexStream => new WideBlockStream(this.plan);

	#search(text: string, from: number, capture: true): BacktrackMatch | undefined;
	#search(text: string, from: number, capture: false): boolean;
	#search(text: string, from: number, capture: boolean): BacktrackMatch | boolean | undefined {
		const { block, min, max, greedy, start, end, fixed } = this.plan;
		const miss = capture ? undefined : false;
		if (start === "absolute" && from !== 0) return miss;
		const { width } = block;
		const remaining = text.length - from;
		const available = Math.floor(remaining / width);
		if (available < min) return miss;
		if (end === "absolute") {
			if (fixed && (remaining % width !== 0 || available > max)) return miss;
			const limit = fixed ? available : Math.min(available, capture || start ? max : min);
			let count = 0;
			let at = text.length;
			while (count < limit && block.matchesAt(text, at - width)) {
				count++;
				at -= width;
			}
			if (
				count < min ||
				(fixed && at !== from) ||
				(start === "line" && at !== 0 && !isLineUnit(text.charCodeAt(at - 1)))
			) {
				return miss;
			}
			return capture ? this.#result(at, text.length) : true;
		}
		const lastStart = text.length - min * width;
		const wanted = end ? (fixed ? max + 1 : Infinity) : capture && greedy ? max : min;
		const needle = !fixed && min > 0 ? block.first : undefined;
		for (let at = from; at <= lastStart;) {
			if (needle !== undefined && at < lastStart && ((at = text.indexOf(needle, at)) < 0 || at > lastStart))
				return miss;
			if (start === "line" && at !== 0 && !isLineUnit(text.charCodeAt(at - 1))) {
				if (fixed) return miss;
				at++;
				continue;
			}
			const limit = Math.min(wanted, Math.floor((text.length - at) / width));
			let count = 0;
			let edge = at;
			while (count < limit && block.matchesAt(text, edge)) {
				count++;
				edge += width;
			}
			if (count >= min && (!end || edge === text.length || (end === "line" && isLineUnit(text.charCodeAt(edge))))) {
				if (count <= max) return capture ? this.#result(at, edge) : true;
				if (!fixed && !start) return capture ? this.#result(edge - max * width, edge) : true;
			}
			if (fixed) return miss;
			at = edge + 1;
		}
		return miss;
	}

	#result(start: number, end: number): BacktrackMatch {
		if (this.groupCount === 0) return { start, end, registers: NO_CAPTURES };
		const registers = new Int32Array(2 * (this.groupCount + 1));
		registers[0] = registers[1] = -1;
		for (let g = 1; g <= this.outerCaptures; g++) {
			registers[2 * g] = start;
			registers[2 * g + 1] = end;
		}
		for (let g = this.outerCaptures + 1; g <= this.groupCount; g++) {
			registers[2 * g] = start === end ? -1 : end - this.plan.block.width;
			registers[2 * g + 1] = start === end ? -1 : end;
		}
		return { start, end, registers };
	}
}

class WideBlockStream implements RegexStream {
	readonly #cap: number;
	#state = 0;
	#count = 0;
	#startsHere = true;
	#found: boolean;
	#dead = false;

	constructor(private readonly plan: BlockPlan) {
		this.#cap =
			plan.end && (plan.fixed || plan.start) && plan.max !== Infinity ? plan.max + 1 : Math.max(1, plan.min);
		this.#found = !plan.end && plan.min === 0;
	}

	get matched(): boolean {
		return this.#found || (!this.#dead && this.#acceptsBoundary());
	}

	push(chunk: string): void {
		if (this.#found || this.#dead) return;
		const { block, min, max, start, end, fixed } = this.plan;
		const trackLines = start === "line" || end === "line";
		for (let i = 0; i < chunk.length; i++) {
			const unit = chunk.charCodeAt(i);
			const line = trackLines && isLineUnit(unit);
			if (end === "line" && line && this.#acceptsBoundary()) return void (this.#found = true);
			const state = this.#state;
			let next = state || this.#count || this.#startsHere ? block.step(state, unit) : 0;
			if (next === 0) {
				if (fixed) return void (this.#dead = true);
				if (state !== 0 && this.#startsHere) next = block.step(0, unit);
				this.#count = 0;
			}
			this.#startsHere = !fixed && (start !== "line" || line);
			if (next === COMPLETE) {
				this.#state = 0;
				if (this.#count < this.#cap) this.#count++;
				if (fixed && this.#count > max) return void (this.#dead = true);
				if (!end && this.#count >= min) return void (this.#found = true);
			} else this.#state = next;
		}
	}

	#acceptsBoundary(): boolean {
		return (
			(this.plan.min === 0 && this.#startsHere) ||
			(this.#state === 0 && this.#count !== 0 && this.#count >= this.plan.min && this.#count <= this.plan.max)
		);
	}
}

function walkLiteral(node: RegexNode, ignoreCase: boolean, unit: (code: number) => boolean): boolean {
	if (node.type === "unit") {
		return node.code !== undefined && node.set === undefined && !(node.ignoreCase ?? ignoreCase) && unit(node.code);
	}
	if (node.type === "seq") return node.items.every(item => walkLiteral(item, ignoreCase, unit));
	return node.type === "group" && node.capture === undefined && walkLiteral(node.body, ignoreCase, unit);
}

export function compileWideBlock(
	pattern: ParsedPattern,
	flags: { sticky: boolean; multiline: boolean; ignoreCase: boolean },
): WideBlock | undefined {
	let node = pattern.root;
	let outerCaptures = 0;
	let start: Anchor | undefined;
	let end: Anchor | undefined;
	while (node.type !== "repeat") {
		if (node.type === "group") {
			if (node.capture !== undefined) outerCaptures++;
			node = node.body;
			continue;
		}
		if (node.type !== "seq" || node.items.length < 2 || node.items.length > 3) return undefined;
		let left = 0;
		let right = node.items.length - 1;
		const first = node.items[left]!;
		const last = node.items[right]!;
		if (!start && first.type === "assert" && first.kind === "start") {
			start = (first.multiline ?? flags.multiline) ? "line" : "absolute";
			left++;
		}
		if (!end && last.type === "assert" && last.kind === "end") {
			end = (last.multiline ?? flags.multiline) ? "line" : "absolute";
			right--;
		}
		if (left !== right) return undefined;
		node = node.items[left]!;
	}
	const { min, max, greedy } = node;
	if (!isWideBounds(min, max)) return undefined;
	let body = node.body;
	while (body.type === "group") body = body.body;
	if (body.type !== "seq" && body.type !== "alt") return undefined;
	const first = body.type === "alt" ? body.options[0]! : body;
	const lines = start === "line" || end === "line";
	const fixed = flags.sticky || start === "absolute";
	let width = 0;
	if (!walkLiteral(first, flags.ignoreCase, code => (width++, !(lines && isLineUnit(code)))) || width === 0)
		return undefined;
	const branches = body.type === "alt" ? body.options.length : 1;
	const available = MAX_NODES - 1 - Number(!!start) - Number(!!end) - (max === Infinity ? 1 : max - min);
	if ((max === Infinity ? min + 1 : max) <= Math.floor(available / (width * branches + branches - 1)))
		return undefined;

	let block: Block;
	if (body.type === "seq") {
		let literal = "";
		walkLiteral(body, flags.ignoreCase, code => ((literal += String.fromCharCode(code)), true));
		if (!fixed && literal.includes(literal[0]!, 1)) return undefined;
		block = new Block(width, literal[0], literal);
	} else {
		const edges = new Map<number, number>();
		let states = 0;
		let lead: number | undefined;
		for (let i = 0; i < body.options.length; i++) {
			let state = 0;
			let offset = 0;
			const ok = walkLiteral(body.options[i]!, flags.ignoreCase, code => {
				if (offset === width || (lines && isLineUnit(code))) return false;
				if (offset++ === 0) lead = i === 0 ? code : code === lead ? lead : undefined;
				const key = state * UNIT_COUNT + code;
				state = edges.get(key) ?? (edges.set(key, offset === width ? COMPLETE : ++states), edges.get(key)!);
				return true;
			});
			if (!ok || offset !== width) return undefined;
		}
		if (!fixed)
			for (const key of edges.keys()) if (key >= UNIT_COUNT && edges.has(key % UNIT_COUNT)) return undefined;
		block = new Block(width, lead === undefined ? undefined : String.fromCharCode(lead), edges);
	}
	return new WideBlock(
		{ block, min, max, greedy, start, end, fixed },
		outerCaptures,
		Math.max(0, pattern.groups.length - 1),
	);
}
