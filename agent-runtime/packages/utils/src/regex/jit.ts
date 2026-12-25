/**
 * WebAssembly scan kernels generated from cached {@link LazyDfa} transitions.
 */
export const FIND = 0;
export const MARK_AHEAD = 1;
export const MARK_BACK = 2;
export type ScanMode = typeof FIND | typeof MARK_AHEAD | typeof MARK_BACK;

const NARROW = 0;
const WIDE = 1;
export type Layout = typeof NARROW | typeof WIDE;

type Run = (p: number, stop: number, state: number, bias: number, lo: number) => number;

const MAX_TESTS = 1 << 15;
const MAX_SIMD_RUNS = 4;
const EXIT = -1;
const HIT = -2;
const LAST_UNIT = 0xffff;
const LAST_ASCII = 0x7f;
const MARKS = 16;
const MIN_LOAD_SPAN = 16;
const MAX_TEXT_UNITS = 1 << 23;
const COPY_BLOCK = 32 * 1024;
const HEAD = 1024;

const memory = new WebAssembly.Memory({ initial: 1 });
let capacity = 0;
let textAt = MARKS;
let bytes = new Uint8Array(memory.buffer);
let word = new Int32Array(memory.buffer, 0, 1);
let writer = Buffer.from(memory.buffer);
let loaded: string | undefined;
let loadedLayout: Layout = NARROW;

function reserve(units: number): void {
	if (units <= capacity) return;
	capacity = Math.min(MAX_TEXT_UNITS, (Math.max(units, capacity * 2, 1024) + 15) & ~15);
	textAt = MARKS + capacity + 16;
	const need = textAt + 2 * capacity;
	if (need > memory.buffer.byteLength) memory.grow(Math.ceil((need - memory.buffer.byteLength) / 65536));
	bytes = new Uint8Array(memory.buffer);
	word = new Int32Array(memory.buffer, 0, 1);
	writer = Buffer.from(memory.buffer);
	bytes.fill(0, MARKS, textAt);
	loaded = undefined;
}

export function cachedLayout(text: string, from: number, to: number, backward: boolean): Layout | -1 {
	if (loaded === undefined || text.length !== loaded.length) return -1;
	const headFrom = backward ? Math.max(from, to - HEAD) : from;
	const headTo = backward ? to : Math.min(to, from + HEAD);
	if (text.substring(headFrom, headTo) !== loaded.substring(headFrom, headTo)) return -1;
	if (headFrom !== from || headTo !== to) {
		if (text !== loaded) return -1;
		loaded = text;
	}
	return loadedLayout;
}

export function load(text: string, span: number): Layout | -1 {
	if (span < MIN_LOAD_SPAN || text.length > MAX_TEXT_UNITS) return -1;
	reserve(text.length);
	loadedLayout = NARROW;
	for (let start = 0; start < text.length; start += COPY_BLOCK) {
		const end = Math.min(start + COPY_BLOCK, text.length);
		const part = start === 0 && end === text.length ? text : text.slice(start, end);
		// Four extra bytes fit any next UTF-8 scalar, so exact length guarantees pure ASCII.
		if (writer.write(part, textAt + start, part.length + 4, "utf8") === part.length) continue;
		writer.write(text, textAt, "utf16le");
		loadedLayout = WIDE;
		break;
	}
	loaded = text;
	return loadedLayout;
}

export function runKernel(
	kernel: Kernel,
	layout: Layout,
	mode: ScanMode,
	index: number,
	stop: number,
	state: number,
	marks: Uint8Array | undefined,
	lo: number,
): number {
	const at = kernel.run(layout)(
		textAt + (index << layout),
		textAt + (stop << layout),
		state,
		MARKS - lo - (textAt >> layout),
		textAt + (lo << layout),
	);
	if (at < 0) return ~((~at - textAt) >> layout);
	const end = (at - textAt) >> layout;
	if (marks && end !== index) {
		const from = mode === MARK_BACK ? end + 2 - lo : Math.max(index, lo) - lo;
		const to = mode === MARK_BACK ? index + 2 - lo : end - lo;
		if (to > from) {
			marks.set(bytes.subarray(MARKS + from, MARKS + to), from);
			bytes.fill(0, MARKS + from, MARKS + to);
		}
	}
	return end;
}

export const stoppedState = (): number => word[0]!;

export class Kernel {
	readonly #mode: ScanMode;
	readonly #layout: Layout | undefined;
	readonly #plan: Map<number, number[]>[];
	readonly #runs: (Run | undefined)[] = [];

	constructor(mode: ScanMode, plan: Map<number, number[]>[], layout?: Layout) {
		this.#mode = mode;
		this.#plan = plan;
		this.#layout = layout;
	}

	supports(layout: Layout): boolean {
		return this.#layout === undefined || this.#layout === layout;
	}

	run(layout: Layout): Run {
		const existing = this.#runs[layout];
		if (existing) return existing;
		const rows = layout === NARROW && this.#layout === undefined ? this.#plan.map(clip) : this.#plan;
		const run: unknown = new WebAssembly.Instance(new WebAssembly.Module(emit(this.#mode, rows, layout)), {
			m: { m: memory },
		}).exports.k;
		if (typeof run !== "function") throw new TypeError("Wasm kernel does not export k");
		return (this.#runs[layout] = run as Run);
	}
}

const transitionAction = (mode: ScanMode, next: number) =>
	next < 0 ? EXIT : mode === FIND && (next & 1) !== 0 ? HIT : next;

function pushAction(groups: Map<number, number[]>, action: number, items: readonly number[]): void {
	let units = groups.get(action);
	if (!units) groups.set(action, (units = []));
	for (const u of items) units.push(u);
}

export function compileKernel(
	mode: ScanMode,
	states: number,
	width: number,
	transitions: Int32Array,
	runs: readonly (readonly number[])[],
): Kernel | undefined {
	const plan: Map<number, number[]>[] = [];
	let tests = 0;
	for (let state = 0; state < states; state++) {
		const groups = new Map<number, number[]>();
		const row = state * width;
		for (let id = 0; id < width; id++) pushAction(groups, transitionAction(mode, transitions[row + id]!), runs[id]!);
		for (const [action, units] of groups) {
			const joined = joinRuns(units);
			tests += joined.length / 2;
			groups.set(action, joined);
		}
		if (tests > MAX_TESTS) return undefined;
		plan.push(groups);
	}
	return new Kernel(mode, plan);
}

export function compileAsciiKernel(
	mode: ScanMode,
	states: number,
	width: number,
	transitions: Int32Array,
	asciiClasses: Uint16Array,
): Kernel {
	const plan: Map<number, number[]>[] = [];
	for (let state = 0; state < states; state++) {
		const groups = new Map<number, number[]>();
		const row = state * width;
		let first = 0;
		let action = transitionAction(mode, transitions[row + asciiClasses[0]!]!);
		for (let unit = 1; unit <= LAST_ASCII + 1; unit++) {
			const next = unit > LAST_ASCII ? undefined : transitionAction(mode, transitions[row + asciiClasses[unit]!]!);
			if (next === action) continue;
			pushAction(groups, action, [first, unit - 1]);
			first = unit;
			if (next !== undefined) action = next;
		}
		plan.push(groups);
	}
	return new Kernel(mode, plan, NARROW);
}

const P = 0;
const STOP = 1;
const STATE = 2;
const BIAS = 3;
const LO = 4;
const C = 5;
const V = 6;
const ENTRY = 7;
const I32 = 0x7f;
const V128 = 0x7b;
const SIMD = 0xfd;
const OP = {
	eqz: 0x45,
	eq: 0x46,
	ltU: 0x49,
	gtU: 0x4b,
	leU: 0x4d,
	geU: 0x4f,
	clz: 0x67,
	ctz: 0x68,
	add: 0x6a,
	sub: 0x6b,
	or: 0x72,
	xor: 0x73,
	shl: 0x74,
	shrU: 0x76,
};
const LANE = {
	splat: [0x0f, 0x10],
	eq: [0x23, 0x2d],
	ltU: [0x26, 0x30],
	geU: [0x2c, 0x36],
	sub: [0x71, 0x91],
	bitmask: [0x64, 0x84],
};

function uleb(value: number): number[] {
	const out: number[] = [];
	do {
		const low = value & 0x7f;
		value >>>= 7;
		out.push(value ? low | 0x80 : low);
	} while (value);
	return out;
}
const vec = (items: number[][]) => [...uleb(items.length), ...items.flat()];
const section = (id: number, body: number[]) => [id, ...uleb(body.length), ...body];

class Code {
	readonly bytes: number[] = [];
	op(...ops: number[]): this {
		this.bytes.push(...ops);
		return this;
	}
	simd = (op: number) => this.op(SIMD, ...uleb(op));
	i32(v: number): this {
		this.bytes.push(0x41);
		for (;;) {
			const low = v & 0x7f;
			v >>= 7;
			if ((v === 0 && !(low & 0x40)) || (v === -1 && low & 0x40)) return this.op(low);
			this.bytes.push(low | 0x80);
		}
	}
	get = (local: number) => this.op(0x20, local);
	set = (local: number) => this.op(0x21, local);
	block = () => this.op(0x02, 0x40);
	loop = () => this.op(0x03, 0x40);
	if = () => this.op(0x04, 0x40);
	end = () => this.op(0x0b);
	br = (depth: number) => this.op(0x0c, ...uleb(depth));
	brIf = (depth: number) => this.op(0x0d, ...uleb(depth));
}

function emit(mode: ScanMode, rows: readonly Map<number, number[]>[], layout: Layout): Uint8Array<ArrayBuffer> {
	const narrow = layout === NARROW;
	const back = mode === MARK_BACK;
	const step = back ? (narrow ? -1 : -2) : narrow ? 1 : 2;
	const states = rows.length;
	const c = new Code();
	c.block().loop();
	for (let s = 0; s < states; s++) c.block();
	c.get(STATE).op(0x0e, ...uleb(states));
	for (let s = 0; s <= states; s++) c.op(...uleb(s === states ? states + 1 : s));

	const markAddress = (): void => {
		c.get(BIAS).get(P);
		if (!narrow) c.i32(1).op(OP.shrU);
		c.op(OP.add);
	};

	for (let state = 0; state < states; state++) {
		c.end();
		const exitDepth = states - state;
		const groups = rows[state]!;
		if (groups.size === 0 || (groups.size === 1 && groups.has(EXIT))) {
			c.br(exitDepth);
			continue;
		}
		let fallback = EXIT;
		let widest = -1;
		for (const [action, units] of groups) {
			if (units.length > widest) {
				fallback = action;
				widest = units.length;
			}
		}
		const order = [...groups.keys()].sort((a, b) => Number(b >>> 1 === state) - Number(a >>> 1 === state));
		const shared = narrow && mode === FIND ? sharedRun(rows, state) : undefined;
		if (shared) emitSharedRun(c, shared, exitDepth);
		const act = (action: number, nested: number): void => {
			if (action === EXIT) return void c.br(exitDepth + 1 + nested);
			if (action === HIT) return void c.get(P).i32(-1).op(OP.xor, 0x0f);
			if (action & 1) {
				if (back) {
					markAddress();
					c.i32(1).op(0x3a, 0, 1);
				} else {
					c.get(P).get(LO).op(OP.geU).if();
					markAddress();
					c.i32(1).op(0x3a, 0, 0).end();
				}
			}
			c.get(P).i32(step).op(OP.add).set(P);
			const target = action >>> 1;
			if (target !== state)
				c.i32(target)
					.set(STATE)
					.br(exitDepth + nested);
			else c.br(nested);
		};

		c.loop();
		const unmarkedStay = groups.get(state << 1);
		if (unmarkedStay) emitSkip(c, unmarkedStay, narrow, back, false, markAddress);
		const markedStay = groups.get((state << 1) | 1);
		if (markedStay) emitSkip(c, markedStay, narrow, back, true, markAddress);
		c.get(P)
			.get(STOP)
			.op(back ? OP.leU : OP.geU)
			.brIf(exitDepth + 1);
		c.get(P)
			.op(narrow ? 0x2d : 0x2f, narrow ? 0 : 1, 0)
			.set(C);
		const last = narrow ? LAST_ASCII : LAST_UNIT;
		for (const action of order) {
			if (action === fallback) continue;
			const units = groups.get(action)!;
			if (units.length === 2) {
				emitRange(c, units[0]!, units[1]!, last, -1);
				c.if();
			} else {
				c.block().block();
				for (let i = 0; i < units.length; i += 2) {
					emitRange(c, units[i]!, units[i + 1]!, last, -1);
					if (i + 2 < units.length) c.brIf(0);
					else c.op(OP.eqz).brIf(1);
				}
				c.end();
			}
			act(action, 1);
			c.end();
		}
		act(fallback, 0);
		c.end();
	}
	c.end().end().i32(0).get(STATE).op(0x36, 2, 0).get(P).end();
	const body = [
		...vec([
			[1, I32],
			[1, V128],
			[1, I32],
		]),
		...c.bytes,
	];
	const name = (text: string) => vec([...text].map(ch => [ch.charCodeAt(0)]));
	return new Uint8Array([
		0x00,
		0x61,
		0x73,
		0x6d,
		0x01,
		0x00,
		0x00,
		0x00,
		...section(1, vec([[0x60, ...vec([[I32], [I32], [I32], [I32], [I32]]), ...vec([[I32]])]])),
		...section(2, vec([[...name("m"), ...name("m"), 0x02, 0x00, 0x00]])),
		...section(3, vec([[0]])),
		...section(7, vec([[...name("k"), 0x00, 0]])),
		...section(10, vec([[...uleb(body.length), ...body]])),
	]);
}

function emitSkip(
	c: Code,
	stay: readonly number[],
	narrow: boolean,
	back: boolean,
	marked: boolean,
	markAddress: () => void,
): void {
	const last = narrow ? LAST_ASCII : LAST_UNIT;
	const leave = complement(stay, last);
	if (leave.length === 0 && !marked) return void c.get(STOP).set(P);
	const testStay = stay.length <= leave.length;
	const tested = testStay ? stay : leave;
	const nibble = tested.length / 2 > MAX_SIMD_RUNS;
	if (nibble && !narrow) return;
	const lane = narrow ? 0 : 1;
	const lanes = narrow ? 16 : 8;
	c.block().loop();
	if (back) c.get(P).get(STOP).i32(16).op(OP.add, OP.ltU).brIf(1);
	else c.get(P).i32(16).op(OP.add).get(STOP).op(OP.gtU).brIf(1);
	if (marked && !back) c.get(P).get(LO).op(OP.ltU).brIf(1);
	if (tested.length === 0) c.i32(1);
	else {
		c.get(P);
		if (back) c.i32(narrow ? 15 : 14).op(OP.sub);
		c.simd(0x00).op(0, 0).set(V);
		if (nibble) emitAsciiMembership(c, leave);
		else {
			emitVectorRanges(c, tested, lane, last);
			if (testStay) c.simd(0x4d);
		}
		c.set(V).get(V).simd(0x53).op(OP.eqz);
	}
	c.if();
	if (marked) {
		markAddress();
		if (back) c.i32(lanes - 2).op(OP.sub);
		c.i32(1).simd(0x0f);
		if (narrow) c.simd(0x0b).op(0, 0);
		else c.simd(0x5b).op(0, 0, 0);
	}
	c.get(P)
		.i32(back ? -16 : 16)
		.op(OP.add)
		.set(P)
		.br(1)
		.end();
	if (!marked) {
		c.get(P).get(V);
		if (nibble) c.i32(0).simd(0x0f).simd(0x24);
		c.simd(LANE.bitmask[lane]!);
		if (back) c.i32(32 - lanes).op(OP.shl, OP.clz);
		else c.op(OP.ctz);
		if (!narrow) c.i32(1).op(OP.shl);
		c.op(back ? OP.sub : OP.add).set(P);
	}
	c.end().end();
}

interface SharedRun {
	leave: number[];
	toOther: number[];
	other: number;
}

function sharedRun(rows: readonly ReadonlyMap<number, number[]>[], state: number): SharedRun | undefined {
	const ours = rows[state]!;
	const stay = ours.get(state << 1);
	if (!stay) return undefined;
	let best: SharedRun | undefined;
	let shortest = 65;
	for (const [action, units] of ours) {
		if (action < 0 || action & 1 || action >>> 1 === state) continue;
		const other = action >>> 1;
		const theirs = rows[other]!;
		const toUs = intersect(stay, theirs.get(state << 1));
		const toOther = intersect(units, theirs.get(action));
		if (toUs.length === 0 || toOther.length === 0) continue;
		const leave = complement(joinRuns([...toUs, ...toOther]), LAST_ASCII);
		let excluded = 0;
		for (let i = 0; i < leave.length; i += 2) excluded += leave[i + 1]! - leave[i]! + 1;
		if (excluded < shortest) {
			shortest = excluded;
			best = { leave, toOther, other };
		}
	}
	return best;
}

function intersect(a: readonly number[], b: readonly number[] | undefined): number[] {
	const out: number[] = [];
	if (!b) return out;
	for (let i = 0, j = 0; i < a.length && j < b.length;) {
		const lo = Math.max(a[i]!, b[j]!);
		const hi = Math.min(a[i + 1]!, b[j + 1]!);
		if (lo <= hi) out.push(lo, hi);
		if (a[i + 1]! < b[j + 1]!) i += 2;
		else j += 2;
	}
	return out;
}

function emitSharedRun(c: Code, { leave, toOther, other }: SharedRun, exitDepth: number): void {
	c.get(P).set(ENTRY).block().loop().get(P).i32(16).op(OP.add).get(STOP).op(OP.gtU).brIf(1);
	if (leave.length) {
		c.get(P).simd(0).op(0, 0).set(V);
		if (leave.length <= 4) emitVectorRanges(c, leave, 0, LAST_ASCII);
		else emitAsciiMembership(c, leave);
		c.simd(0x53).brIf(1);
	}
	c.get(P).i32(16).op(OP.add).set(P).br(0).end().end();
	c.get(P).get(ENTRY).op(0x47).if();
	c.get(P).i32(1).op(OP.sub).op(0x2d, 0, 0).set(C);
	for (let i = 0; i < toOther.length; i += 2) {
		emitRange(c, toOther[i]!, toOther[i + 1]!, LAST_ASCII, -1);
		if (i > 0) c.op(OP.or);
	}
	c.if()
		.i32(other)
		.set(STATE)
		.br(exitDepth + 1)
		.end()
		.end();
}

function emitAsciiMembership(c: Code, ranges: readonly number[]): void {
	const table = Array<number>(16).fill(0);
	for (let i = 0; i < ranges.length; i += 2) {
		for (let u = ranges[i]!; u <= ranges[i + 1]!; u++) table[u & 15]! |= 1 << (u >>> 4);
	}
	c.simd(0x0c)
		.op(...table)
		.get(V)
		.i32(15)
		.simd(0x0f)
		.simd(0x4e)
		.simd(0x0e);
	c.simd(0x0c).op(1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0, 0);
	c.get(V).i32(4).simd(0x6d).simd(0x0e).simd(0x4e);
}

function emitVectorRanges(c: Code, ranges: readonly number[], lane: Layout, last: number): void {
	for (let i = 0; i < ranges.length; i += 2) {
		emitRange(c, ranges[i]!, ranges[i + 1]!, last, lane);
		if (i !== 0) c.simd(0x50);
	}
}

function emitRange(c: Code, first: number, end: number, last: number, lane: Layout | -1): void {
	if (lane < 0) {
		c.get(C);
		if (first === end) c.i32(first).op(OP.eq);
		else if (first === 0) c.i32(end + 1).op(OP.ltU);
		else if (end === last) c.i32(first).op(OP.geU);
		else
			c.i32(first)
				.op(OP.sub)
				.i32(end - first + 1)
				.op(OP.ltU);
		return;
	}
	const splat = LANE.splat[lane]!;
	c.get(V);
	if (first === end) c.i32(first).simd(splat).simd(LANE.eq[lane]!);
	else if (first === 0)
		c.i32(end + 1)
			.simd(splat)
			.simd(LANE.ltU[lane]!);
	else if (end === last) c.i32(first).simd(splat).simd(LANE.geU[lane]!);
	else
		c.i32(first)
			.simd(splat)
			.simd(LANE.sub[lane]!)
			.i32(end - first + 1)
			.simd(splat)
			.simd(LANE.ltU[lane]!);
}

function clip(groups: ReadonlyMap<number, number[]>): Map<number, number[]> {
	const clipped = new Map<number, number[]>();
	for (const [action, units] of groups) {
		const ascii: number[] = [];
		for (let i = 0; i < units.length && units[i]! <= LAST_ASCII; i += 2) {
			ascii.push(units[i]!, Math.min(units[i + 1]!, LAST_ASCII));
		}
		if (ascii.length > 0) clipped.set(action, ascii);
	}
	return clipped;
}

function complement(runs: readonly number[], last: number): number[] {
	const out: number[] = [];
	let next = 0;
	for (let i = 0; i < runs.length; i += 2) {
		if (runs[i]! > next) out.push(next, runs[i]! - 1);
		next = runs[i + 1]! + 1;
	}
	if (next <= last) out.push(next, last);
	return out;
}

function joinRuns(runs: readonly number[]): number[] {
	const order = Array.from({ length: runs.length / 2 }, (_, i) => i).sort((a, b) => runs[2 * a]! - runs[2 * b]!);
	const joined: number[] = [];
	for (const r of order) {
		const first = runs[2 * r]!;
		const last = runs[2 * r + 1]!;
		if (joined.length > 0 && joined[joined.length - 1]! + 1 === first) joined[joined.length - 1] = last;
		else joined.push(first, last);
	}
	return joined;
}
