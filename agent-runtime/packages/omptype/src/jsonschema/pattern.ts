/**
 * Compiles simple anchored ASCII `pattern`s (at most one variable-length segment)
 * into char-code checks matching `u`-flag RegExp semantics.
 */
type Range = readonly [number, number];
interface Segment {
	readonly ranges: readonly Range[];
	readonly min: number;
	readonly max: number;
}

const DIGIT: Range[] = [[48, 57]];
const WORD: Range[] = [
	[48, 57],
	[65, 90],
	[95, 95],
	[97, 122],
];
const isPunct = (c: number): boolean =>
	c < 128 && !(c >= 48 && c <= 57) && !(c >= 65 && c <= 90) && !(c >= 97 && c <= 122);
const escRanges = (c: number): Range[] | undefined =>
	Number.isNaN(c) ? undefined : c === 100 ? DIGIT : c === 119 ? WORD : isPunct(c) ? [[c, c]] : undefined;

function parseClass(body: string, start: number): { ranges: Range[]; end: number } | undefined {
	if (body.charCodeAt(start) === 94) return undefined;
	const ranges: Range[] = [];
	let i = start;
	const single = (): number | undefined => {
		const c = body.charCodeAt(i);
		if (c === 92) {
			const e = body.charCodeAt(i + 1);
			if (!isPunct(e)) return undefined;
			i += 2;
			return e;
		}
		if (Number.isNaN(c) || c >= 128 || c === 91 || c === 93) return undefined;
		i++;
		return c;
	};
	while (i < body.length && body.charCodeAt(i) !== 93) {
		if (body.charCodeAt(i) === 92 && (body.charCodeAt(i + 1) === 100 || body.charCodeAt(i + 1) === 119)) {
			ranges.push(...escRanges(body.charCodeAt(i + 1))!);
			i += 2;
			continue;
		}
		const lo = single();
		if (lo === undefined) return undefined;
		if (body.charCodeAt(i) === 45 && i + 1 < body.length && body.charCodeAt(i + 1) !== 93) {
			i++;
			const hi = single();
			if (hi === undefined || hi < lo) return undefined;
			ranges.push([lo, hi]);
		} else {
			ranges.push([lo, lo]);
		}
	}
	return i < body.length && ranges.length > 0 ? { ranges, end: i + 1 } : undefined;
}

function parseQuant(body: string, i: number): { min: number; max: number; end: number } | undefined {
	const c = body.charCodeAt(i);
	let q: { min: number; max: number; end: number };
	if (c === 43) q = { min: 1, max: Infinity, end: i + 1 };
	else if (c === 42) q = { min: 0, max: Infinity, end: i + 1 };
	else if (c === 63) q = { min: 0, max: 1, end: i + 1 };
	else if (c === 123) {
		const m = /^\{(\d+)(,(\d*))?\}/.exec(body.slice(i));
		if (!m) return undefined;
		const min = Number(m[1]);
		const max = m[2] === undefined ? min : m[3] === "" ? Infinity : Number(m[3]);
		if (max < min) return undefined;
		q = { min, max, end: i + m[0].length };
	} else {
		return { min: 1, max: 1, end: i };
	}
	return body.charCodeAt(q.end) === 63 || body.charCodeAt(q.end) === 43 ? undefined : q;
}

function parse(source: string): Segment[] | undefined {
	if (source.length < 2 || source.charCodeAt(0) !== 94 || source.charCodeAt(source.length - 1) !== 36)
		return undefined;
	const body = source.slice(1, -1);
	let slashes = 0;
	for (let i = body.length - 1; i >= 0 && body.charCodeAt(i) === 92; i--) slashes++;
	if (slashes % 2 === 1) return undefined;
	const segs: Segment[] = [];
	let i = 0;
	let variable = 0;
	while (i < body.length) {
		const c = body.charCodeAt(i);
		let ranges: Range[] | undefined;
		if (c === 91) {
			const cls = parseClass(body, i + 1);
			if (!cls) return undefined;
			ranges = cls.ranges;
			i = cls.end;
		} else if (c === 92) {
			ranges = escRanges(body.charCodeAt(i + 1));
			i += 2;
		} else if (c < 128 && !"()|.*+?{}^$]".includes(body[i])) {
			ranges = [[c, c]];
			i++;
		}
		if (!ranges) return undefined;
		const q = parseQuant(body, i);
		if (!q) return undefined;
		i = q.end;
		if (q.min !== q.max && ++variable > 1) return undefined;
		segs.push({ ranges, min: q.min, max: q.max });
	}
	return segs;
}

function rangeTest(ranges: readonly Range[]): string {
	const merged: [number, number][] = [];
	for (const [lo, hi] of [...ranges].sort((a, b) => a[0] - b[0])) {
		const last = merged[merged.length - 1];
		if (last && lo <= last[1] + 1) last[1] = Math.max(last[1], hi);
		else merged.push([lo, hi]);
	}
	return merged.map(([lo, hi]) => (lo === hi ? `c===${lo}` : `(c>=${lo}&&c<=${hi})`)).join("||");
}

function positions(ranges: readonly Range[], from: string, to: string, count: number | undefined): string {
	const test = rangeTest(ranges);
	if (count !== undefined && count <= 4) {
		let out = "";
		for (let k = 0; k < count; k++) out += `c=s.charCodeAt(${from}+${k});if(!(${test}))return false;`;
		return out;
	}
	return `for(let i=${from};i<${to};i++){c=s.charCodeAt(i);if(!(${test}))return false;}`;
}

export function compileSimplePattern(source: string, name: string): string | undefined {
	const segs = parse(source);
	if (!segs) return undefined;
	let fixed = 0;
	let variable: Segment | undefined;
	for (const s of segs) {
		if (s.min === s.max) fixed += s.min;
		else variable = s;
	}
	let body = "const n=s.length;let c;";
	if (!variable) body += `if(n!==${fixed})return false;`;
	else {
		body += `if(n<${fixed + variable.min})return false;`;
		if (variable.max !== Infinity) body += `if(n>${fixed + variable.max})return false;`;
	}
	let pos = 0;
	let suffix = 0;
	if (variable) for (let i = segs.length - 1; segs[i] !== variable; i--) suffix += segs[i].min;
	let fromEnd = false;
	for (const s of segs) {
		if (s === variable) {
			body += positions(s.ranges, String(pos), `n-${suffix}`, undefined);
			fromEnd = true;
			continue;
		}
		if (s.min === 0) continue;
		const start = fromEnd ? `n-${suffix}` : String(pos);
		body += positions(s.ranges, start, `${start}+${s.min}`, s.min);
		if (fromEnd) suffix -= s.min;
		else pos += s.min;
	}
	return `function ${name}(s){${body}return true}`;
}
