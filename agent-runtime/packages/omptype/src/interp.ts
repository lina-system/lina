/**
 * Tree-walking validator for a schema's first calls, recursive aliases,
 * and CSP environments where `new Function` is unavailable.
 */
import { MISSING, OmpErrors } from "./errors";
import { expectedOf, hasAlias, hasMorph, type IR } from "./ir";

const own = Object.prototype.hasOwnProperty;

/** Return an independent runtime value for a prevalidated static default. */
export function materializeDefault(payload: unknown): unknown {
	if (payload === null || typeof payload !== "object") return payload;
	return payload instanceof Date ? new Date(payload) : structuredClone(payload);
}

// Allocated lazily only when an alias cycle guard is active, so non-recursive walks allocate nothing.
let activeVisits: WeakMap<object, Set<IR>> | undefined;
let activeChecks: WeakMap<object, Set<IR>> | undefined;
let compiledWalk = false;

export function walk(ir: IR, value: unknown, path: PropertyKey[] = [], compiled = false): unknown {
	const prevV = activeVisits;
	const prevC = activeChecks;
	const prevCompiled = compiledWalk;
	activeVisits = undefined;
	activeChecks = undefined;
	compiledWalk = compiled;
	try {
		return visit(ir, value, path);
	} finally {
		activeVisits = prevV;
		activeChecks = prevC;
		compiledWalk = prevCompiled;
	}
}

function fail(path: PropertyKey[], expected: string, data: unknown): OmpErrors {
	return new OmpErrors(path.length === 0 ? undefined : path.length === 1 ? path[0] : [...path], expected, data);
}

function mergeErr(errors: OmpErrors | undefined, next: OmpErrors): OmpErrors {
	return errors ? errors.append(next) : next;
}

function visitInto<K extends PropertyKey>(
	errors: OmpErrors | undefined,
	ir: IR,
	value: unknown,
	key: K,
	path: PropertyKey[],
	target: { [P in K]?: unknown } | undefined,
): OmpErrors | undefined {
	path.push(key);
	const res = visit(ir, value, path);
	path.pop();
	if (res instanceof OmpErrors) return mergeErr(errors, res);
	if (target) target[key] = res;
	return errors;
}

function failInto(
	errors: OmpErrors | undefined,
	path: PropertyKey[],
	key: PropertyKey,
	expected: string,
	data: unknown,
): OmpErrors {
	path.push(key);
	const err = fail(path, expected, data);
	path.pop();
	return mergeErr(errors, err);
}

function withCycleGuard<T>(isCheck: boolean, ir: IR, v: unknown, onCycle: T, run: () => T): T {
	if (typeof v !== "object" || v === null || !hasAlias(ir)) return run();
	let map = isCheck ? activeChecks : activeVisits;
	if (map === undefined) {
		map = new WeakMap();
		if (isCheck) activeChecks = map;
		else activeVisits = map;
	}
	let seen = map.get(v);
	if (seen?.has(ir)) return onCycle;
	if (seen === undefined) map.set(v, (seen = new Set()));
	seen.add(ir);
	try {
		return run();
	} finally {
		seen.delete(ir);
	}
}

function checkPrimitive(ir: IR, v: unknown): boolean {
	switch (ir.k) {
		case "unknown":
			return true;
		case "null":
			return v === null;
		case "undefined":
			return v === undefined;
		case "boolean":
			return typeof v === "boolean";
		case "bigint":
			return typeof v === "bigint";
		case "symbol":
			return typeof v === "symbol";
		case "never":
			return false;
		case "anyobject":
			return typeof v === "object" && v !== null;
		case "instance":
			return v instanceof ir.ctor;
		case "lit":
			return ir.v instanceof Date ? v instanceof Date && v.valueOf() === ir.v.valueOf() : v === ir.v;
		default:
			return false;
	}
}

function checks(ir: IR, v: unknown): boolean {
	return withCycleGuard(true, ir, v, true, () => {
		switch (ir.k) {
			case "string":
				return (
					typeof v === "string" &&
					(ir.min === undefined || v.length >= ir.min) &&
					(ir.max === undefined || v.length <= ir.max) &&
					(!ir.url || URL.canParse(v))
				);
			case "number":
				return (
					typeof v === "number" &&
					(ir.int ? Number.isInteger(v) : Number.isFinite(v)) &&
					(ir.divisor === undefined || v % ir.divisor === 0) &&
					(ir.min === undefined || (ir.xmin ? v > ir.min : v >= ir.min)) &&
					(ir.max === undefined || (ir.xmax ? v < ir.max : v <= ir.max))
				);
			case "union":
				return ir.members.some(m => checks(m, v));
			case "intersection":
				return ir.members.every(m => checks(m, v));
			case "array":
				return (
					Array.isArray(v) &&
					(ir.min === undefined || v.length >= ir.min) &&
					(ir.max === undefined || v.length <= ir.max) &&
					v.every(el => checks(ir.el, el))
				);
			case "refine":
				if (!checks(ir.base, v)) return false;
				if (ir.check !== undefined) return ir.check(v);
				try {
					return ir.pred(v) === true;
				} catch {
					return false;
				}
			case "alias":
				return checks(ir.resolve(), v);
			case "morph":
				return checks(ir.input, v);
			case "sub":
				return !(ir.schema.run(v) instanceof OmpErrors);
			case "tuple":
			case "object":
				return !(visitNode(ir, v, [], true) instanceof OmpErrors);
			default:
				return checkPrimitive(ir, v);
		}
	});
}

function visit(ir: IR, v: unknown, path: PropertyKey[]): unknown {
	return withCycleGuard(false, ir, v, v, () => {
		const out = visitNode(ir, v, path, false);
		if (!(out instanceof OmpErrors) || ir.cfg === undefined) return out;
		for (const err of out) if (err.path.length !== path.length) return out;
		return out.configure(ir.cfg);
	});
}

function visitNode(ir: IR, v: unknown, path: PropertyKey[], checkOnly: boolean): unknown {
	switch (ir.k) {
		case "alias":
			return visit(ir.resolve(), v, path);
		case "refine": {
			const base = visit(ir.base, v, path);
			if (base instanceof OmpErrors) return base;
			try {
				const res = ir.pred(base);
				if (res instanceof OmpErrors) return path.length === 0 ? res : prefixAll(res, path);
				return res ? base : fail(path, ir.expected, base);
			} catch {
				return fail(path, ir.expected, base);
			}
		}
		case "morph": {
			const input = visit(ir.input, v, path);
			if (input instanceof OmpErrors) return input;
			const ctx = {
				error: (expected: string, data: unknown = input) => fail(path, expected, data),
				reject: (problem: string, data: unknown = input) => fail(path, problem, data),
			};
			const output = ir.fn(input, ctx);
			return output instanceof OmpErrors || ir.out === undefined ? output : visit(ir.out, output, path);
		}
		case "intersection": {
			let out = v;
			for (const m of ir.members) {
				out = visit(m, out, path);
				if (out instanceof OmpErrors) return out;
			}
			return out;
		}
		case "sub": {
			const out = ir.schema.run(v, path);
			return out instanceof OmpErrors && path.length > 0 ? prefixAll(out, path) : out;
		}
		case "union": {
			for (const m of ir.members) {
				if (m.k !== "sub" && checks(m, v)) {
					if (hasMorph(m)) break;
					return v;
				}
			}
			let targeted: OmpErrors | undefined;
			let targetCount = 0;
			for (const m of ir.members) {
				if (m.k === "sub" || hasMorph(m)) {
					const out = visit(m, v, path);
					if (!(out instanceof OmpErrors)) return out;
					if (kindMatches(unwrapBase(m), v)) {
						targetCount++;
						targeted ??= out;
					}
				}
			}
			if (!compiledWalk && targetCount === 1 && targeted !== undefined) return targeted;
			return compiledWalk || ir.members.some(canRefineUnionFailure)
				? unionFail(ir, v, path)
				: fail(path, expectedOf(ir), v);
		}
		case "array": {
			if (!Array.isArray(v)) return fail(path, "an array", v);
			if (ir.min !== undefined && v.length < ir.min) return fail(path, `at least length ${ir.min}`, v.length);
			if (ir.max !== undefined && v.length > ir.max) return fail(path, `at most length ${ir.max}`, v.length);
			const morph = hasMorph(ir.el);
			// oxlint-disable-next-line unicorn/no-new-array -- preallocate exact output array length
			const out = morph ? new Array<unknown>(v.length) : v;
			let errors: OmpErrors | undefined;
			for (let i = 0; i < v.length; i++) errors = visitInto(errors, ir.el, v[i], i, path, morph ? out : undefined);
			return errors ?? out;
		}
		case "tuple": {
			if (!Array.isArray(v)) return fail(path, "an array", v);
			let req = ir.postfix.length;
			for (const item of ir.prefix) if (!item.opt && !item.hasDefault) req++;
			if (v.length < req) return fail(path, `an array of at least length ${req}`, v);
			const max = ir.prefix.length + ir.postfix.length;
			if (ir.variadic === undefined && v.length > max) return fail(path, `an array of at most length ${max}`, v);
			const postStart = v.length - ir.postfix.length;
			const preCount = Math.min(ir.prefix.length, postStart);
			const morph = !checkOnly && hasMorph(ir);
			const out = morph ? [...v] : v;
			const target = morph ? out : undefined;
			let errors: OmpErrors | undefined;
			for (let i = 0; i < preCount; i++) {
				if (checkOnly) {
					if (!checks(ir.prefix[i].val, v[i])) return fail(path, "", v);
				} else errors = visitInto(errors, ir.prefix[i].val, v[i], i, path, target);
			}
			for (let i = preCount; i < ir.prefix.length; i++) {
				const item = ir.prefix[i];
				if (item.hasDefault && morph) {
					if (item.defFactory && typeof item.def === "function")
						errors = visitInto(errors, item.val, item.def(), i, path, out);
					else out[i] = materializeDefault(item.def);
				} else if (!item.opt && !item.hasDefault) {
					if (checkOnly) return fail(path, "", MISSING);
					errors = failInto(errors, path, i, expectedOf(item.val), MISSING);
				}
			}
			if (ir.variadic !== undefined) {
				for (let i = preCount; i < postStart; i++) {
					if (checkOnly) {
						if (!checks(ir.variadic, v[i])) return fail(path, "", v);
					} else errors = visitInto(errors, ir.variadic, v[i], i, path, target);
				}
			}
			for (let i = 0; i < ir.postfix.length; i++) {
				if (checkOnly) {
					if (!checks(ir.postfix[i], v[postStart + i])) return fail(path, "", v);
				} else errors = visitInto(errors, ir.postfix[i], v[postStart + i], postStart + i, path, target);
			}
			return errors ?? out;
		}
		case "object": {
			if (typeof v !== "object" || v === null) return fail(path, "an object", v);
			const rec = v as Record<PropertyKey, unknown>;
			const morph = !checkOnly && hasMorph(ir);
			const out: Record<PropertyKey, unknown> | undefined = morph
				? ir.extras === "delete" &&
					ir.index === undefined &&
					ir.symbolIndex === undefined &&
					ir.patternIndexes === undefined
					? {}
					: { ...rec }
				: undefined;
			let errors: OmpErrors | undefined;
			for (const p of ir.props) {
				if (!(p.key in rec)) {
					if (p.hasDefault && out) {
						if (p.defFactory && typeof p.def === "function")
							errors = visitInto(errors, p.val, p.def(), p.key, path, out);
						else out[p.key] = materializeDefault(p.def);
					} else if (!p.opt && !p.hasDefault) {
						if (checkOnly) return fail(path, "", MISSING);
						errors = failInto(errors, path, p.key, expectedOf(p.val), MISSING);
					}
					continue;
				}
				if (checkOnly) {
					if (!checks(p.val, rec[p.key])) return fail(path, "", rec);
				} else errors = visitInto(errors, p.val, rec[p.key], p.key, path, out);
			}
			if (ir.index !== undefined || ir.patternIndexes !== undefined || ir.extras === "reject") {
				for (const key in rec) {
					if (!own.call(rec, key)) continue;
					let indexed = false;
					if (ir.index !== undefined) {
						indexed = true;
						if (checkOnly) {
							if (!checks(ir.index, rec[key])) return fail(path, "", rec);
						} else errors = visitInto(errors, ir.index, rec[key], key, path, out);
					}
					if (ir.patternIndexes !== undefined) {
						for (const pat of ir.patternIndexes) {
							if (!checks(pat.key, key)) continue;
							indexed = true;
							if (checkOnly) {
								if (!checks(pat.val, rec[key])) return fail(path, "", rec);
							} else errors = visitInto(errors, pat.val, rec[key], key, path, out);
						}
					}
					if (ir.extras === "reject" && !indexed && !ir.props.some(p => p.key === key)) {
						if (checkOnly) return fail(path, "", rec);
						errors = failInto(errors, path, key, "removed", rec[key]);
					}
				}
			}
			if (ir.symbolIndex !== undefined || ir.extras === "reject") {
				for (const key of Object.getOwnPropertySymbols(rec)) {
					if (!Object.prototype.propertyIsEnumerable.call(rec, key)) continue;
					if (ir.symbolIndex !== undefined) {
						if (checkOnly) {
							if (!checks(ir.symbolIndex, rec[key])) return fail(path, "", rec);
						} else errors = visitInto(errors, ir.symbolIndex, rec[key], key, path, out);
					} else if (ir.extras === "reject" && !ir.props.some(p => p.key === key)) {
						if (checkOnly) return fail(path, "", rec);
						errors = failInto(errors, path, key, "removed", rec[key]);
					}
				}
			}
			return errors ?? out ?? v;
		}
		case "string":
			if (typeof v !== "string") return fail(path, "a string", v);
			if (ir.min !== undefined && v.length < ir.min) return fail(path, `at least length ${ir.min}`, v.length);
			if (ir.max !== undefined && v.length > ir.max) return fail(path, `at most length ${ir.max}`, v.length);
			if (ir.url && !URL.canParse(v)) return fail(path, "a URL string", v);
			return v;
		case "number": {
			if (typeof v !== "number" || !Number.isFinite(v)) return fail(path, ir.int ? "an integer" : "a number", v);
			let errors: OmpErrors | undefined;
			const add = (expected: string) => {
				errors = mergeErr(errors, fail(path, expected, v));
			};
			if (ir.int && !Number.isInteger(v)) add("an integer");
			if (ir.divisor !== undefined && v % ir.divisor !== 0) add(`a number divisible by ${ir.divisor}`);
			if (ir.min !== undefined && (ir.xmin ? v <= ir.min : v < ir.min)) {
				add(
					ir.min === 0
						? ir.xmin
							? "positive"
							: "non-negative"
						: `a number ${ir.xmin ? "more than" : "at least"} ${ir.min}`,
				);
			}
			if (ir.max !== undefined && (ir.xmax ? v >= ir.max : v > ir.max)) {
				add(
					ir.max === 0
						? ir.xmax
							? "negative"
							: "non-positive"
						: `a number ${ir.xmax ? "less than" : "at most"} ${ir.max}`,
				);
			}
			return errors ?? v;
		}
		case "lit": {
			if (checkPrimitive(ir, v)) return v;
			if ((typeof ir.v === "object" && ir.v !== null) || typeof ir.v === "function") {
				let expected = "the specified reference";
				try {
					const s = JSON.stringify(ir.v);
					if (s !== undefined) {
						expected = `reference equal to ${s}`;
						if (typeof v === "object" && v !== null && JSON.stringify(v) === s)
							expected += " (serialized to the same value)";
					}
				} catch {}
				return fail(path, expected, v);
			}
			return fail(path, expectedOf(ir), v);
		}
		default:
			return checkPrimitive(ir, v) ? v : fail(path, expectedOf(ir), v);
	}
}

function prefixAll(errs: OmpErrors, path: PropertyKey[]): OmpErrors {
	for (let i = path.length - 1; i >= 0; i--) errs.prefix(path[i]);
	return errs;
}

export function canRefineUnionFailure(member: IR): boolean {
	const base = unwrapBase(member);
	if (base.k === "array" || base.k === "object") return true;
	if (base.k === "string") return base.min !== undefined || base.max !== undefined || base.url === true;
	return base.k === "number" && (base.int === true || base.min !== undefined || base.max !== undefined);
}

export function unionFail(ir: IR & { k: "union" }, v: unknown, path: PropertyKey[], expected?: string): OmpErrors {
	let best: IR | undefined;
	for (const m of ir.members) {
		if (!kindMatches(unwrapBase(m), v)) continue;
		if (best !== undefined) {
			best = undefined;
			break;
		}
		best = m;
	}
	if (best === undefined) {
		const discriminated = discriminateFailure(ir.members, v, path);
		if (discriminated !== undefined) return discriminated;
	}
	if (best !== undefined) {
		const out = visit(best, v, path);
		if (out instanceof OmpErrors) return out;
	}
	if (ir.members.every(m => unwrapBase(m).k === "object")) {
		const branches = ir.members.flatMap(m => {
			const res = visit(m, v, path);
			return res instanceof OmpErrors ? [[...res]] : [];
		});
		if (branches.length !== 0) {
			const common = branches[0].filter(
				(e, idx, first) =>
					first.findIndex(c => pathsEqual(c.path, e.path)) === idx &&
					branches.every(b => b.some(c => pathsEqual(c.path, e.path))),
			);
			const normExp = (exp: string) => (exp.endsWith(" instance") ? "an object" : exp);
			const alts: OmpErrors[] =
				common.length !== 0
					? common.map(e => {
							const exps = new Set<string>();
							for (const b of branches)
								for (const c of b) if (pathsEqual(c.path, e.path)) exps.add(normExp(c.expected));
							return new OmpErrors(e.path, [...exps].join(" or "), e.data, { preserveActual: true });
						})
					: branches.flatMap(b =>
							b.map(e => new OmpErrors(e.path, normExp(e.expected), e.data, { preserveActual: true })),
						);
			const combined = alts[0];
			for (let i = 1; i < alts.length; i++) combined.append(alts[i]);
			return alts.length === 1 ? combined : combined.asAlternatives();
		}
	}
	return fail(path, expected ?? expectedOf(ir), v);
}

interface LiteralDiscriminant {
	path: PropertyKey[];
	value: unknown;
}

function unwrapBase(member: IR, seen = new Set<IR>()): IR {
	if (seen.has(member)) return member;
	seen.add(member);
	if (member.k === "sub") return unwrapBase(member.schema.ir, seen);
	if (member.k === "alias") return unwrapBase(member.resolve(), seen);
	if (member.k === "refine") return unwrapBase(member.base, seen);
	return member;
}

function collectDiscriminants(member: IR, prefix: PropertyKey[] = [], seen = new Set<IR>()): LiteralDiscriminant[] {
	if (seen.has(member)) return [];
	seen.add(member);
	const unwrapped = unwrapBase(member);
	if (unwrapped.k !== "object") return [];
	const out: LiteralDiscriminant[] = [];
	for (const p of unwrapped.props) {
		const pPath = [...prefix, p.key];
		const val = unwrapBase(p.val);
		if (val.k === "lit") out.push({ path: pPath, value: val.v });
		else out.push(...collectDiscriminants(p.val, pPath, new Set(seen)));
	}
	return out;
}

const pathsEqual = (a: readonly PropertyKey[], b: readonly PropertyKey[]): boolean =>
	a.length === b.length && a.every((k, i) => k === b[i]);

function valueAtPath(value: unknown, path: readonly PropertyKey[]): { present: boolean; value?: unknown } {
	let cur = value;
	for (const k of path) {
		if ((typeof cur !== "object" && typeof cur !== "function") || cur === null || !(k in cur))
			return { present: false };
		cur = (cur as Record<PropertyKey, unknown>)[k];
	}
	return { present: true, value: cur };
}

function discriminateFailure(members: IR[], value: unknown, path: PropertyKey[]): OmpErrors | undefined {
	if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined;
	const byMember = members.map(m => collectDiscriminants(m));
	const candidates: { path: PropertyKey[]; distinct: number; declared: number }[] = [];
	for (const ds of byMember) {
		for (const d of ds) {
			if (candidates.some(c => pathsEqual(c.path, d.path))) continue;
			const vals: unknown[] = [];
			let declared = 0;
			for (const branch of byMember) {
				const m = branch.find(c => pathsEqual(c.path, d.path));
				if (!m) continue;
				declared++;
				if (!vals.some(c => Object.is(c, m.value))) vals.push(m.value);
			}
			if (vals.length > 1) candidates.push({ path: d.path, distinct: vals.length, declared });
		}
	}
	candidates.sort((a, b) => b.distinct - a.distinct || b.declared - a.declared);
	for (const cand of candidates) {
		const actual = valueAtPath(value, cand.path);
		const exact: IR[] = [];
		const defaults: IR[] = [];
		const expectedMembers: IR[] = [];
		for (let i = 0; i < members.length; i++) {
			const d = byMember[i].find(item => pathsEqual(item.path, cand.path));
			if (!d) {
				defaults.push(members[i]);
				continue;
			}
			expectedMembers.push({ k: "lit", v: d.value });
			if (actual.present && Object.is(actual.value, d.value)) exact.push(members[i]);
		}
		if (!actual.present || exact.length === 0) {
			return defaults.length !== 0 && (!actual.present ? defaults.length < members.length : true)
				? discriminateFailure(defaults, value, path)
				: fail(
						[...path, ...cand.path],
						expectedOf({ k: "union", members: expectedMembers }),
						actual.present ? actual.value : undefined,
					);
		}
		if (exact.length === 1) {
			const res = visit(exact[0], value, path);
			return res instanceof OmpErrors ? res : undefined;
		}
		const nested = discriminateFailure(exact, value, path);
		if (nested !== undefined) return nested;
	}
	return undefined;
}

function kindMatches(base: IR, v: unknown): boolean {
	if (base.k === "array") return Array.isArray(v);
	if (base.k === "object" || base.k === "anyobject") return typeof v === "object" && v !== null && !Array.isArray(v);
	return base.k === "string" ? typeof v === "string" : base.k === "number" && typeof v === "number";
}
