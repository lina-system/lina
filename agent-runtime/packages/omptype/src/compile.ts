/**
 * JIT compiler: lowers schema IR into a specialized validator via `new Function`.
 *
 * Hot-path design:
 * - required leaf properties load once (`const p = v.key`) and test type directly,
 *   checking `"key" in v` only on the cold failure branch when `undefined` is rejected
 * - `number.integer` uses a 32-bit `(p | 0) === p` fast path before `Number.isInteger`
 * - discriminated object unions compile to O(1) `switch (v.<tag>)` dispatch on both
 *   valid and invalid paths (skipping `unionFail` / `collectDiscriminants` on valid tags)
 * - fixed-key morphing objects (`delete`/`reject`/defaults) validate before allocating
 *   and emit monomorphic object literals instead of `{ ...v }` spreads
 * - dynamic 2/3-segment error paths call `AE.at2`/`AE.at3` (zero array allocation)
 * - union predicates hoist inner helper functions (zero per-call IIFE allocations)
 */
import { MISSING, OmpErrors } from "./errors";
import { canRefineUnionFailure, materializeDefault, unionFail, walk } from "./interp";
import { expectedOf, hasMorph, type IR, type ObjectIR, type PropIR } from "./ir";

type LiteralIR = Extract<IR, { k: "lit" }>;
type PathSeg = { s: PropertyKey } | { d: string };

interface DiscriminantPlan {
	key: string;
	tags: { lit: string; member: ObjectIR }[];
	expectedTags: string;
}

const own = Object.prototype.hasOwnProperty;
const getProto = Object.getPrototypeOf;
const objProto = Object.prototype;
const ownKeys = Reflect.ownKeys;
const IDENT = /^[A-Za-z_$][\w$]*$/;

const canFastOwnKeyCount = (node: ObjectIR): boolean =>
	node.extras === "reject" &&
	node.index === undefined &&
	node.patternIndexes === undefined &&
	node.symbolIndex === undefined &&
	node.props.every(p => typeof p.key === "string" && !(p.key in objProto));

const addErr = (
	e: OmpErrors | undefined,
	path: PropertyKey[] | PropertyKey | undefined,
	expected: string,
	data: unknown,
): OmpErrors => (e === undefined ? new OmpErrors(path, expected, data) : e.add(path, expected, data));

const addErr2 = (
	e: OmpErrors | undefined,
	p1: PropertyKey,
	p2: PropertyKey,
	expected: string,
	data: unknown,
): OmpErrors => (e === undefined ? OmpErrors.at2(p1, p2, expected, data) : e.addOwned([p1, p2], expected, data));

const addErr3 = (
	e: OmpErrors | undefined,
	p1: PropertyKey,
	p2: PropertyKey,
	p3: PropertyKey,
	expected: string,
	data: unknown,
): OmpErrors =>
	e === undefined ? OmpErrors.at3(p1, p2, p3, expected, data) : e.addOwned([p1, p2, p3], expected, data);

const mergeErr = (e: OmpErrors | undefined, other: OmpErrors): OmpErrors => (e === undefined ? other : e.append(other));

function litSource(v: unknown): string | undefined {
	if (v === null) return "null";
	if (v === undefined) return "undefined";
	if (typeof v === "string" || typeof v === "boolean") return JSON.stringify(v);
	return typeof v === "number" && Number.isFinite(v) ? String(v) : undefined;
}

const isPrimitiveLiteral = (node: IR): node is LiteralIR =>
	node.k === "lit" && (node.v === null || (typeof node.v !== "object" && typeof node.v !== "function"));

const collectsObjectByDelegate = (node: ObjectIR): boolean =>
	node.patternIndexes !== undefined ||
	node.symbolIndex !== undefined ||
	node.props.some(prop => typeof prop.key === "symbol");

/** Whether `undefined` necessarily fails, allowing `"key" in v` to be deferred to cold paths. */
function rejectsUndefined(node: IR): boolean {
	switch (node.k) {
		case "unknown":
		case "undefined":
		case "alias":
		case "sub":
			return false;
		case "lit":
			return node.v !== undefined;
		case "union":
			return node.members.every(rejectsUndefined);
		case "intersection":
			return node.members.some(rejectsUndefined);
		case "refine":
			return rejectsUndefined(node.base);
		case "morph":
			return rejectsUndefined(node.input);
		default:
			return true;
	}
}

/**
 * Whether a required property's type-mismatch message matches its missing-key
 * message (`expectedOf(node)`), letting us emit a single check (`typeof p !== "string"`)
 * without an extra `p !== void 0` branch on the valid hot path.
 */
function canDirectRequiredCheck(node: IR): boolean {
	if (node.cfg !== undefined || node.desc !== undefined) return false;
	switch (node.k) {
		case "string":
			return node.min === undefined && node.max === undefined && !node.url;
		case "number":
			return node.min === undefined && node.max === undefined && node.divisor === undefined;
		case "array":
			return node.min === undefined && node.max === undefined;
		case "object":
			return !collectsObjectByDelegate(node);
		case "boolean":
		case "bigint":
		case "symbol":
		case "null":
		case "never":
		case "anyobject":
		case "instance":
			return true;
		case "lit":
			return isPrimitiveLiteral(node) && node.v !== undefined;
		case "union":
			return rejectsUndefined(node);
		default:
			return false;
	}
}

function isSwitchTagValue(v: unknown): boolean {
	return typeof v === "string" || typeof v === "boolean" || (typeof v === "number" && Number.isFinite(v) && v !== 0);
}

/** Find a clean shared required literal discriminant key for O(1) switch dispatch. */
function findDiscriminant(node: Extract<IR, { k: "union" }>): DiscriminantPlan | undefined {
	if (node.members.length < 2) return undefined;
	for (const m of node.members) {
		if (m.k !== "object" || m.cfg !== undefined || collectsObjectByDelegate(m)) return undefined;
	}
	const objects = node.members as ObjectIR[];
	for (const p0 of objects[0].props) {
		const isLit =
			!p0.opt &&
			!p0.hasDefault &&
			typeof p0.key === "string" &&
			p0.val.k === "lit" &&
			p0.val.cfg === undefined &&
			p0.val.desc === undefined &&
			isSwitchTagValue(p0.val.v);
		if (!isLit) {
			// Stop if an earlier prop could itself be a discriminant candidate in `discriminateFailure`.
			if (
				p0.val.k === "lit" ||
				p0.val.k === "object" ||
				p0.val.k === "alias" ||
				p0.val.k === "sub" ||
				p0.val.k === "refine"
			)
				return undefined;
			continue;
		}
		const key = p0.key as string;
		const seen = new Set<unknown>();
		const tags: { lit: string; member: ObjectIR }[] = [];
		const expectedMembers: IR[] = [];
		let ok = true;
		for (const m of objects) {
			const p = m.props.find(prop => prop.key === key);
			if (
				!p ||
				p.opt ||
				p.hasDefault ||
				p.val.k !== "lit" ||
				p.val.cfg !== undefined ||
				p.val.desc !== undefined ||
				!isSwitchTagValue(p.val.v) ||
				seen.has(p.val.v)
			) {
				ok = false;
				break;
			}
			const lit = litSource(p.val.v);
			if (lit === undefined) {
				ok = false;
				break;
			}
			seen.add(p.val.v);
			tags.push({ lit, member: m });
			expectedMembers.push(p.val);
		}
		if (ok) return { key, tags, expectedTags: expectedOf({ k: "union", members: expectedMembers }) };
		return undefined;
	}
	return undefined;
}

class Builder {
	#helpers: string[] = [];
	#lines: string[] = [];
	#refs: unknown[] = [];
	#id = 0;

	next(prefix: string): string {
		return `${prefix}${this.#id++}`;
	}

	push(line: string): void {
		this.#lines.push(line);
	}

	ref(value: unknown): string {
		const idx = this.#refs.indexOf(value);
		if (idx >= 0) return `R[${idx}]`;
		this.#refs.push(value);
		return `R[${this.#refs.length - 1}]`;
	}

	lit(v: unknown): string {
		return litSource(v) ?? this.ref(v);
	}

	access(base: string, key: PropertyKey): string {
		return typeof key === "string" && IDENT.test(key) ? `${base}.${key}` : `${base}[${this.lit(key)}]`;
	}

	segExpr(seg: PathSeg): string {
		return "s" in seg ? this.lit(seg.s) : seg.d;
	}

	pathExpr(segs: PathSeg[]): string {
		return `[${segs.map(seg => this.segExpr(seg)).join(",")}]`;
	}

	err(errors: string, segs: PathSeg[], expected: string, dataExpr: string): string {
		const exp = JSON.stringify(expected);
		if (segs.length === 0) return `${errors}=E(${errors},void 0,${exp},${dataExpr});`;
		if (segs.length === 1) return `${errors}=E(${errors},${this.segExpr(segs[0])},${exp},${dataExpr});`;
		if (segs.every(seg => "s" in seg))
			return `${errors}=E(${errors},${this.ref(segs.map(seg => (seg as { s: PropertyKey }).s))},${exp},${dataExpr});`;
		if (segs.length === 2)
			return `${errors}=E2(${errors},${this.segExpr(segs[0])},${this.segExpr(segs[1])},${exp},${dataExpr});`;
		if (segs.length === 3)
			return `${errors}=E3(${errors},${this.segExpr(segs[0])},${this.segExpr(segs[1])},${this.segExpr(segs[2])},${exp},${dataExpr});`;
		return `${errors}=E(${errors},${this.pathExpr(segs)},${exp},${dataExpr});`;
	}

	appendError(errors: string, error: string): string {
		return `${errors}=ME(${errors},${error});`;
	}

	#hoistPredicate(node: IR): string {
		const name = this.next("P");
		const saved = this.#lines;
		this.#lines = [];
		this.emitAllows(node, "v");
		const body = this.#lines.join("");
		this.#lines = saved;
		this.#helpers.push(`function ${name}(v){${body}return true}`);
		return name;
	}

	predicate(node: IR, v: string): string {
		switch (node.k) {
			case "unknown":
				return "true";
			case "null":
				return `${v}===null`;
			case "undefined":
				return `${v}===void 0`;
			case "boolean":
			case "bigint":
			case "symbol":
				return `typeof ${v}==="${node.k}"`;
			case "never":
				return "false";
			case "anyobject":
				return `(typeof ${v}==="object"&&${v}!==null)`;
			case "lit":
				return node.v instanceof Date
					? `(${v} instanceof Date&&${v}.valueOf()===${node.v.valueOf()})`
					: `${v}===${this.lit(node.v)}`;
			case "instance":
				return `${v} instanceof ${this.ref(node.ctor)}`;
			case "string": {
				let out = `typeof ${v}==="string"`;
				if (node.min !== undefined) out += `&&${v}.length>=${node.min}`;
				if (node.max !== undefined) out += `&&${v}.length<=${node.max}`;
				if (node.url) out += `&&URL.canParse(${v})`;
				return out;
			}
			case "number": {
				let out = node.int
					? `(typeof ${v}==="number"&&((${v}|0)===${v}||Number.isInteger(${v})))`
					: `(typeof ${v}==="number"&&Number.isFinite(${v}))`;
				if (node.divisor !== undefined) out += `&&${v}%${node.divisor}===0`;
				if (node.min !== undefined) out += `&&${v}${node.xmin ? ">" : ">="}${node.min}`;
				if (node.max !== undefined) out += `&&${v}${node.xmax ? "<" : "<="}${node.max}`;
				return out;
			}
			case "union": {
				if (findDiscriminant(node) !== undefined) return `${this.#hoistPredicate(node)}(${v})`;
				const lits = node.members.filter(isPrimitiveLiteral);
				if (lits.length > 8) {
					const values = this.ref(new Set(lits.map(member => member.v)));
					const literalNodes = new Set<IR>(lits);
					let out = `${values}.has(${v})`;
					for (const m of node.members) if (!literalNodes.has(m)) out += `||(${this.predicate(m, v)})`;
					return `(${out})`;
				}
				return `(${node.members.map(m => `(${this.predicate(m, v)})`).join("||")})`;
			}
			case "intersection":
				return `(${node.members.map(m => `(${this.predicate(m, v)})`).join("&&")})`;
			case "array":
			case "object":
				return `${this.#hoistPredicate(node)}(${v})`;
			case "sub":
				return `!(${this.ref(node.schema.run)}(${v}) instanceof AE)`;
			case "refine":
				if (node.check !== undefined) return `(${this.predicate(node.base, v)})&&${this.ref(node.check)}(${v})`;
				return `!(${this.ref(boundWalk(node))}(${v}) instanceof AE)`;
			default:
				return `!(${this.ref(boundWalk(node))}(${v}) instanceof AE)`;
		}
	}

	#pushLengthBounds(
		node: { min?: number; max?: number },
		v: string,
		segs: PathSeg[],
		errors: string,
		brk?: string,
	): void {
		const prefix = brk === undefined ? "else if" : "if";
		const tail = brk === undefined ? "" : `break ${brk};`;
		if (node.min !== undefined)
			this.push(
				`${prefix}(${v}.length<${node.min}){${this.err(errors, segs, `at least length ${node.min}`, `${v}.length`)}${tail}}`,
			);
		if (node.max !== undefined)
			this.push(
				`${prefix}(${v}.length>${node.max}){${this.err(errors, segs, `at most length ${node.max}`, `${v}.length`)}${tail}}`,
			);
	}

	declaredCheck(props: PropIR[], keyVar: string): string {
		if (props.length === 0) return "false";
		if (props.length > 6) return `${this.ref(new Set(props.map(p => p.key)))}.has(${keyVar})`;
		return `(${props.map(p => `${keyVar}===${this.lit(p.key)}`).join("||")})`;
	}

	#pushRejectedExtras(node: ObjectIR, v: string, segs: PathSeg[], errors: string, knownCountVar?: string): void {
		const k = this.next("k");
		const S = this.next("S");
		const i = this.next("i");
		const s = this.next("s");
		const symScan = `const ${S}=Object.getOwnPropertySymbols(${v});if(${S}.length>0)for(let ${i}=0;${i}<${S}.length;${i}++){const ${s}=${S}[${i}];if(Object.prototype.propertyIsEnumerable.call(${v},${s})&&!(${this.declaredCheck(node.props, s)})){${this.err(errors, [...segs, { d: s }], "removed", `${v}[${s}]`)}}}`;
		const strScan =
			node.index === undefined
				? `for(const ${k} in ${v})if(own.call(${v},${k})&&!(${this.declaredCheck(node.props, k)})){${this.err(errors, [...segs, { d: k }], "removed", `${v}[${k}]`)}}`
				: "";
		if (knownCountVar !== undefined && canFastOwnKeyCount(node)) {
			// When v has a standard/null prototype with no Object.prototype key collisions,
			// Reflect.ownKeys(v).length === kc proves zero undeclared own string or symbol keys.
			const pr = this.next("pr");
			this.push(
				`const ${pr}=GP(${v});if(!((${pr}===OP||${pr}===null)&&RK(${v}).length===${knownCountVar})){${strScan}${symScan}}`,
			);
		} else {
			this.push(`${strScan}${symScan}`);
		}
	}

	/** Emit property, index, and extras checks for a validated object `v` (shared by check, defer-copy, and switch cases). */
	#emitObjectBody(
		node: ObjectIR,
		v: string,
		segs: PathSeg[],
		errors: string,
		skipKey?: string,
		defFills?: { key: PropertyKey; def: unknown; flag: string }[],
	): void {
		const countVar = canFastOwnKeyCount(node) ? this.next("kc") : undefined;
		let baseRequired = 0;
		if (countVar !== undefined) this.push(`let ${countVar}=0;`);
		for (const prop of node.props) {
			if (skipKey !== undefined && prop.key === skipKey) {
				if (countVar !== undefined) baseRequired++;
				continue;
			}
			const present = `${this.lit(prop.key)} in ${v}`;
			const propSegs: PathSeg[] = [...segs, { s: prop.key }];
			const valVar = this.next("p");
			const rejUndef = rejectsUndefined(prop.val);
			if (defFills !== undefined && prop.hasDefault) {
				const flag = this.next("d");
				this.push(
					`let ${flag}=false;const ${valVar}=${this.access(v, prop.key)};if(${rejUndef ? `${valVar}===void 0&&!(${present})` : `!(${present})`}){${flag}=true;}else{`,
				);
				if (countVar !== undefined) this.push(`${countVar}++;`);
				this.emitCollectCheck(prop.val, valVar, propSegs, errors);
				this.push("}");
				defFills.push({ key: prop.key, def: prop.def, flag });
			} else if (prop.opt || prop.hasDefault) {
				if (rejUndef) {
					this.push(`const ${valVar}=${this.access(v, prop.key)};if(${valVar}!==void 0||${present}){`);
					if (countVar !== undefined) this.push(`${countVar}++;`);
					this.emitCollectCheck(prop.val, valVar, propSegs, errors);
					this.push("}");
				} else {
					this.push(`if(${present}){`);
					if (countVar !== undefined) this.push(`${countVar}++;`);
					this.emitCollectCheck(prop.val, this.access(v, prop.key), propSegs, errors);
					this.push("}");
				}
			} else if (rejUndef && canDirectRequiredCheck(prop.val)) {
				// Single check on the valid hot path: no `p !== void 0` and no `in` check when valid.
				this.push(`const ${valVar}=${this.access(v, prop.key)};`);
				if (countVar !== undefined) baseRequired++;
				const missingData =
					countVar !== undefined
						? `${valVar}===void 0&&!(${present})?(${countVar}--,M):${valVar}`
						: `${valVar}===void 0&&!(${present})?M:${valVar}`;
				this.emitCollectCheck(prop.val, valVar, propSegs, errors, missingData);
			} else if (rejUndef) {
				this.push(
					`const ${valVar}=${this.access(v, prop.key)};if(${valVar}===void 0&&!(${present})){${this.err(errors, propSegs, expectedOf(prop.val), "M")}}else{`,
				);
				if (countVar !== undefined) this.push(`${countVar}++;`);
				this.emitCollectCheck(prop.val, valVar, propSegs, errors);
				this.push("}");
			} else {
				this.push(`if(!(${present})){${this.err(errors, propSegs, expectedOf(prop.val), "M")}}else{`);
				if (countVar !== undefined) this.push(`${countVar}++;`);
				this.emitCollectCheck(prop.val, this.access(v, prop.key), propSegs, errors);
				this.push("}");
			}
		}
		if (countVar !== undefined && baseRequired > 0) this.push(`${countVar}+=${baseRequired};`);
		if (node.index !== undefined) {
			const k = this.next("k");
			this.push(`for(const ${k} in ${v})if(own.call(${v},${k})){`);
			this.emitCollectCheck(node.index, `${v}[${k}]`, [...segs, { d: k }], errors);
			this.push("}");
		}
		if (node.extras === "reject") this.#pushRejectedExtras(node, v, segs, errors, countVar);
	}

	emitCollectDelegate(node: IR, v: string, segs: PathSeg[], errors: string, brk?: string, out?: string): void {
		const sub = node.k === "sub";
		const runner = sub ? node.schema.run : boundWalk(node);
		const result = this.next("r");
		const args = segs.length > 0 ? `${v},${this.pathExpr(segs)}` : v;
		this.push(`const ${result}=${this.ref(runner)}(${args});`);
		const failure = sub && segs.length > 0 ? `PF(${result},${this.pathExpr(segs)})` : result;
		this.push(
			`if(${result} instanceof AE){${this.appendError(errors, failure)}${brk === undefined ? "" : `break ${brk};`}}`,
		);
		if (out !== undefined) this.push(`${out}=${result};`);
	}

	markErrors(errors: string): string {
		const mark = this.next("n");
		this.push(`const ${mark}=${errors}===void 0?0:${errors}.length;`);
		return mark;
	}

	guardGrowth(errors: string, mark: string, brk: string): void {
		this.push(`if((${errors}===void 0?0:${errors}.length)!==${mark})break ${brk};`);
	}

	#pushNumberConstraints(
		node: Extract<IR, { k: "number" }>,
		v: string,
		segs: PathSeg[],
		errors: string,
		failureData: string,
	): void {
		if (node.divisor !== undefined)
			this.push(
				`if(${v}%${node.divisor}!==0){${this.err(errors, segs, `a number divisible by ${node.divisor}`, failureData)}}`,
			);
		if (node.min !== undefined) {
			const exp =
				node.min === 0
					? node.xmin
						? "positive"
						: "non-negative"
					: `a number ${node.xmin ? "more than" : "at least"} ${node.min}`;
			this.push(`if(${v}${node.xmin ? "<=" : "<"}${node.min}){${this.err(errors, segs, exp, failureData)}}`);
		}
		if (node.max !== undefined) {
			const exp =
				node.max === 0
					? node.xmax
						? "negative"
						: "non-positive"
					: `a number ${node.xmax ? "less than" : "at most"} ${node.max}`;
			this.push(`if(${v}${node.xmax ? ">=" : ">"}${node.max}){${this.err(errors, segs, exp, failureData)}}`);
		}
	}

	emitCollectCheck(node: IR, v: string, segs: PathSeg[], errors: string, failureData = v): void {
		if (node.cfg !== undefined || node.k === "refine") {
			this.emitCollectDelegate(node, v, segs, errors);
			return;
		}
		switch (node.k) {
			case "unknown":
				return;
			case "array": {
				this.push(`if(!Array.isArray(${v})){${this.err(errors, segs, "an array", failureData)}}`);
				this.#pushLengthBounds(node, v, segs, errors);
				const i = this.next("i");
				const cacheEl =
					node.el.k === "object" || node.el.k === "array" || node.el.k === "tuple" || node.el.k === "union";
				if (cacheEl) {
					const x = this.next("x");
					this.push(`else{for(let ${i}=0;${i}<${v}.length;${i}++){const ${x}=${v}[${i}];`);
					this.emitCollectCheck(node.el, x, [...segs, { d: i }], errors);
					this.push("}}");
				} else {
					this.push(`else{for(let ${i}=0;${i}<${v}.length;${i}++){`);
					this.emitCollectCheck(node.el, `${v}[${i}]`, [...segs, { d: i }], errors);
					this.push("}}");
				}
				return;
			}
			case "tuple":
			case "intersection":
			case "sub":
			case "alias":
				this.emitCollectDelegate(node, v, segs, errors);
				return;
			case "object": {
				if (collectsObjectByDelegate(node)) {
					this.emitCollectDelegate(node, v, segs, errors);
					return;
				}
				this.push(
					`if(typeof ${v}!=="object"||${v}===null){${this.err(errors, segs, "an object", failureData)}}else{`,
				);
				this.#emitObjectBody(node, v, segs, errors);
				this.push("}");
				return;
			}
			case "union": {
				const disc = findDiscriminant(node);
				if (disc !== undefined) {
					const tagAccess = this.access(v, disc.key);
					this.push(`if(typeof ${v}==="object"&&${v}!==null&&!Array.isArray(${v})){switch(${tagAccess}){`);
					for (const { lit, member } of disc.tags) {
						this.push(`case ${lit}:{`);
						this.#emitObjectBody(member, v, segs, errors, disc.key);
						this.push("break;}");
					}
					this.push(
						`default:{${this.err(errors, [...segs, { s: disc.key }], disc.expectedTags, tagAccess)}}}}else if(typeof ${v}!=="object"||${v}===null||!(${this.predicate(node, v)})){${this.appendError(errors, `UF(${this.ref(node)},${failureData},${this.pathExpr(segs)},${JSON.stringify(expectedOf(node))})`)}}`,
					);
					return;
				}
				const body = node.members.some(canRefineUnionFailure)
					? this.appendError(
							errors,
							`UF(${this.ref(node)},${failureData},${this.pathExpr(segs)},${JSON.stringify(expectedOf(node))})`,
						)
					: this.err(errors, segs, expectedOf(node), failureData);
				this.push(`if(!(${this.predicate(node, v)})){${body}}`);
				return;
			}
			case "string": {
				this.push(`if(typeof ${v}!=="string"){${this.err(errors, segs, "a string", failureData)}}`);
				this.#pushLengthBounds(node, v, segs, errors);
				if (node.url)
					this.push(`else if(!URL.canParse(${v})){${this.err(errors, segs, "a URL string", failureData)}}`);
				return;
			}
			case "number": {
				if (node.int) {
					if (node.divisor === undefined && node.min === undefined && node.max === undefined) {
						this.push(
							`if(typeof ${v}!=="number"||((${v}|0)!==${v}&&!Number.isInteger(${v}))){${this.err(errors, segs, "an integer", failureData)}}`,
						);
						return;
					}
					this.push(`if(typeof ${v}==="number"&&(${v}|0)===${v}){`);
					this.#pushNumberConstraints(node, v, segs, errors, failureData);
					this.push(
						`}else if(typeof ${v}!=="number"||!Number.isFinite(${v})){${this.err(errors, segs, "an integer", failureData)}}else{if(!Number.isInteger(${v})){${this.err(errors, segs, "an integer", failureData)}}`,
					);
					this.#pushNumberConstraints(node, v, segs, errors, failureData);
					this.push("}");
					return;
				}
				this.push(
					`if(typeof ${v}!=="number"||!Number.isFinite(${v})){${this.err(errors, segs, "a number", failureData)}}else{`,
				);
				this.#pushNumberConstraints(node, v, segs, errors, failureData);
				this.push("}");
				return;
			}
			case "lit":
				if (
					(node.v !== null && typeof node.v === "object" && !(node.v instanceof Date)) ||
					typeof node.v === "function"
				)
					this.emitCollectDelegate(node, v, segs, errors);
				else
					this.push(`if(!(${this.predicate(node, v)})){${this.err(errors, segs, expectedOf(node), failureData)}}`);
				return;
			default:
				this.push(`if(!(${this.predicate(node, v)})){${this.err(errors, segs, expectedOf(node), failureData)}}`);
		}
	}

	emitDefaultFill(val: IR, def: unknown, isFactory: boolean, target: string, segs: PathSeg[], errors: string): void {
		if (isFactory && typeof def === "function") {
			const cand = this.next("d");
			const res = this.next("t");
			const lbl = this.next("L");
			this.push(`const ${cand}=${this.ref(def)}();let ${res};${lbl}:{`);
			this.emitCollectProduce(val, cand, segs, res, errors, lbl);
			this.push(`${target}=${res};}`);
		} else {
			// Static defaults were prevalidated at construction; MD clones
			// mutable payloads so callers cannot alias the schema's copy.
			this.push(`${target}=${litSource(def) ?? `MD(${this.ref(def)})`};`);
		}
	}

	/** Validate-before-allocate emitter for fixed-key `delete` morphing objects (exact schema key order). */
	#emitFixedDeleteObject(
		node: ObjectIR,
		v: string,
		segs: PathSeg[],
		out: string,
		errors: string,
		brk: string,
		failureData: string,
	): void {
		this.push(
			`if(typeof ${v}!=="object"||${v}===null){${this.err(errors, segs, "an object", failureData)}break ${brk};}`,
		);
		const mark = this.markErrors(errors);
		const propVars: { key: string; valVar: string; hasVar?: string; alwaysSet: boolean }[] = [];
		for (const prop of node.props) {
			const key = prop.key as string;
			const present = `${this.lit(key)} in ${v}`;
			const propSegs: PathSeg[] = [...segs, { s: key }];
			const valVar = this.next("p");
			const hasVar = prop.opt && !prop.hasDefault ? this.next("h") : undefined;
			const rejUndef = rejectsUndefined(prop.val);
			const morphs = hasMorph(prop.val);
			if (!morphs && !prop.opt && !prop.hasDefault && rejUndef && canDirectRequiredCheck(prop.val)) {
				// Single check on the valid hot path: defer `"key" in v` to the cold failure expression.
				this.push(`const ${valVar}=${this.access(v, key)};`);
				this.emitCollectCheck(prop.val, valVar, propSegs, errors, `${valVar}===void 0&&!(${present})?M:${valVar}`);
			} else {
				this.push(`let ${valVar}=${this.access(v, key)};`);
				if (hasVar !== undefined) this.push(`let ${hasVar}=false;`);
				this.push(rejUndef ? `if(${valVar}!==void 0||${present}){` : `if(${present}){`);
				if (hasVar !== undefined) this.push(`${hasVar}=true;`);
				if (morphs) {
					const lbl = this.next("L");
					this.push(`${lbl}:{`);
					this.emitCollectProduce(prop.val, valVar, propSegs, valVar, errors, lbl);
					this.push("}");
				} else {
					this.emitCollectCheck(prop.val, valVar, propSegs, errors);
				}
				if (prop.hasDefault || !prop.opt) {
					this.push("}else{");
					if (prop.hasDefault)
						this.emitDefaultFill(prop.val, prop.def, prop.defFactory === true, valVar, propSegs, errors);
					else this.push(this.err(errors, propSegs, expectedOf(prop.val), "M"));
				}
				this.push("}");
			}
			propVars.push({ key, valVar, hasVar, alwaysSet: !prop.opt || prop.hasDefault === true });
		}
		this.guardGrowth(errors, mark, brk);
		// Only place leading alwaysSet props before the first optional prop into the literal
		// so Object.keys(out) always matches exact schema property order.
		const litPairs: string[] = [];
		let firstOpt = propVars.length;
		for (let i = 0; i < propVars.length; i++) {
			const item = propVars[i];
			if (!item.alwaysSet) {
				firstOpt = i;
				break;
			}
			litPairs.push(`${IDENT.test(item.key) ? item.key : this.lit(item.key)}:${item.valVar}`);
		}
		if (firstOpt === propVars.length) {
			this.push(`${out}={${litPairs.join(",")}};`);
		} else {
			const obj = this.next("o");
			this.push(`const ${obj}={${litPairs.join(",")}};`);
			for (let i = firstOpt; i < propVars.length; i++) {
				const item = propVars[i];
				this.push(
					item.alwaysSet
						? `${this.access(obj, item.key)}=${item.valVar};`
						: `if(${item.hasVar})${this.access(obj, item.key)}=${item.valVar};`,
				);
			}
			this.push(`${out}=${obj};`);
		}
	}

	emitCollectProduce(
		node: IR,
		v: string,
		segs: PathSeg[],
		out: string,
		errors: string,
		brk: string,
		failureData = v,
	): void {
		if (node.cfg !== undefined || node.k === "refine") {
			this.emitCollectDelegate(node, v, segs, errors, brk, out);
			return;
		}
		if (!hasMorph(node)) {
			this.emitCollectCheck(node, v, segs, errors, failureData);
			this.push(`${out}=${v};`);
			return;
		}
		if (node.k === "union") {
			const ok = this.next("u");
			const label = this.next("b");
			this.push(`let ${ok}=false;${label}:{`);
			for (const m of node.members) {
				if (m.k !== "sub" && !hasMorph(m))
					this.push(`if(${this.predicate(m, v)}){${out}=${v};${ok}=true;break ${label};}`);
			}
			for (const m of node.members) {
				if (m.k === "sub" || hasMorph(m)) {
					const runner = m.k === "sub" ? m.schema.run : m.k === "alias" ? boundWalk(m) : compile(m);
					const r = this.next("r");
					this.push(
						`const ${r}=${this.ref(runner)}(${v});if(!(${r} instanceof AE)){${out}=${r};${ok}=true;break ${label};}`,
					);
				}
			}
			this.push("}");
			const failure = `UF(${this.ref(node)},${failureData},${this.pathExpr(segs)},${JSON.stringify(expectedOf(node))})`;
			this.push(`if(!${ok}){${errors}=ME(${errors},${failure});break ${brk};}`);
			return;
		}
		if (node.k !== "object" || collectsObjectByDelegate(node)) {
			this.emitCollectDelegate(node, v, segs, errors, brk, out);
			return;
		}
		if (
			node.extras === "delete" &&
			node.index === undefined &&
			node.props.every(p => typeof p.key === "string" && p.key !== "__proto__")
		) {
			this.#emitFixedDeleteObject(node, v, segs, out, errors, brk, failureData);
			return;
		}
		if (node.index !== undefined || !node.props.every(p => !hasMorph(p.val) && (!p.hasDefault || !p.defFactory))) {
			this.emitCollectDelegate(node, v, segs, errors, brk, out);
			return;
		}
		this.push(
			`if(typeof ${v}!=="object"||${v}===null){${this.err(errors, segs, "an object", failureData)}break ${brk};}`,
		);
		// Validate before allocating `{ ...v }` when no child properties morph (only defaults / reject):
		// invalid calls skip copying completely, and valid calls shallow-copy to match baseline morph semantics.
		const mark = this.markErrors(errors);
		const defFills: { key: PropertyKey; def: unknown; flag: string }[] = [];
		this.#emitObjectBody(node, v, segs, errors, undefined, defFills);
		this.guardGrowth(errors, mark, brk);
		if (defFills.length === 0) {
			this.push(`${out}={...${v}};`);
		} else {
			const obj = this.next("o");
			this.push(`const ${obj}={...${v}};`);
			for (const d of defFills)
				this.push(`if(${d.flag})${this.access(obj, d.key)}=${litSource(d.def) ?? `MD(${this.ref(d.def)})`};`);
			this.push(`${out}=${obj};`);
		}
	}

	build(ir: IR): (value: unknown) => unknown {
		const e = this.next("e");
		let ret = "v";
		if (hasMorph(ir)) {
			const lbl = this.next("L");
			this.push(`let ${e};let o;${lbl}:{`);
			this.emitCollectProduce(ir, "v", [], "o", e, lbl);
			this.push("}");
			ret = "o";
		} else {
			this.push(`let ${e};`);
			this.emitCollectCheck(ir, "v", [], e);
		}
		this.push(`if(${e}!==void 0)return ${e};`);
		const src = `${this.#helpers.join("")}return function(v){${this.#lines.join("")}return ${ret}}`;
		return new Function("R", "AE", "M", "PF", "UF", "own", "MD", "GP", "OP", "RK", "E", "E2", "E3", "ME", src)(
			this.#refs,
			OmpErrors,
			MISSING,
			prefixErrors,
			unionFail,
			own,
			materializeDefault,
			getProto,
			objProto,
			ownKeys,
			addErr,
			addErr2,
			addErr3,
			mergeErr,
		) as (value: unknown) => unknown;
	}

	#emitAllowsObjectBody(node: ObjectIR, o: string, skipKey?: string): void {
		if (collectsObjectByDelegate(node)) {
			this.push(`if(${this.ref(boundWalk(node))}(${o}) instanceof AE)return false;`);
			return;
		}
		const countVar = canFastOwnKeyCount(node) ? this.next("kc") : undefined;
		let baseRequired = 0;
		if (countVar !== undefined) this.push(`let ${countVar}=0;`);
		for (const prop of node.props) {
			if (skipKey !== undefined && prop.key === skipKey) {
				if (countVar !== undefined) baseRequired++;
				continue;
			}
			const val = this.next("p");
			const present = `${this.lit(prop.key)} in ${o}`;
			this.push(`const ${val}=${this.access(o, prop.key)};`);
			if (prop.opt || prop.hasDefault) {
				if (rejectsUndefined(prop.val)) {
					this.push(`if(${val}!==void 0){`);
					if (countVar !== undefined) this.push(`${countVar}++;`);
					this.emitAllows(prop.val, val);
					this.push(`}else if(${present})return false;`);
				} else {
					this.push(`if(${present}){`);
					if (countVar !== undefined) this.push(`${countVar}++;`);
					this.emitAllows(prop.val, val);
					this.push("}");
				}
			} else {
				if (!rejectsUndefined(prop.val)) this.push(`if(!(${present}))return false;`);
				if (countVar !== undefined) baseRequired++;
				this.emitAllows(prop.val, val);
			}
		}
		if (countVar !== undefined && baseRequired > 0) this.push(`${countVar}+=${baseRequired};`);
		const k = this.next("k");
		if (node.index !== undefined) {
			this.push(`for(const ${k} in ${o}){if(!own.call(${o},${k}))continue;`);
			this.emitAllows(node.index, `${o}[${k}]`);
			this.push("}");
		}
		if (node.extras === "reject") {
			const strSlow =
				node.index === undefined
					? `for(const ${k} in ${o})if(own.call(${o},${k})&&!(${this.declaredCheck(node.props, k)}))return false;`
					: "";
			const S = this.next("S");
			const i = this.next("i");
			const s = this.next("s");
			const symSlow = `const ${S}=Object.getOwnPropertySymbols(${o});if(${S}.length>0)for(let ${i}=0;${i}<${S}.length;${i}++){const ${s}=${S}[${i}];if(Object.prototype.propertyIsEnumerable.call(${o},${s})&&!(${this.declaredCheck(node.props, s)}))return false;}`;
			if (countVar !== undefined) {
				const pr = this.next("pr");
				this.push(
					`const ${pr}=GP(${o});if(!((${pr}===OP||${pr}===null)&&RK(${o}).length===${countVar})){${strSlow}${symSlow}}`,
				);
			} else {
				this.push(`${strSlow}${symSlow}`);
			}
		}
	}

	emitAllows(node: IR, v: string): void {
		switch (node.k) {
			case "array": {
				const a = this.next("a");
				const i = this.next("i");
				this.push(`const ${a}=${v};if(!Array.isArray(${a}))return false;`);
				if (node.min !== undefined) this.push(`if(${a}.length<${node.min})return false;`);
				if (node.max !== undefined) this.push(`if(${a}.length>${node.max})return false;`);
				this.push(`for(let ${i}=0;${i}<${a}.length;${i}++){`);
				this.emitAllows(node.el, `${a}[${i}]`);
				this.push("}");
				return;
			}
			case "object": {
				const o = this.next("o");
				this.push(`const ${o}=${v};if(typeof ${o}!=="object"||${o}===null)return false;`);
				this.#emitAllowsObjectBody(node, o);
				return;
			}
			case "union": {
				const disc = findDiscriminant(node);
				if (disc !== undefined) {
					const o = this.next("o");
					this.push(
						`const ${o}=${v};if(typeof ${o}!=="object"||${o}===null)return false;switch(${this.access(o, disc.key)}){`,
					);
					for (const { lit, member } of disc.tags) {
						this.push(`case ${lit}:{`);
						this.#emitAllowsObjectBody(member, o, disc.key);
						this.push("break;}");
					}
					this.push("default:return false;}");
					return;
				}
				const sources: string[] = [];
				for (const m of node.members) {
					if (!isPrimitiveLiteral(m)) break;
					const s = litSource(m.v);
					if (s === undefined) break;
					sources.push(s);
				}
				if (sources.length === node.members.length && sources.length >= 4) {
					this.push(`switch(${v}){${sources.map(s => `case ${s}:`).join("")}break;default:return false;}`);
					return;
				}
				this.push(`if(!(${this.predicate(node, v)}))return false;`);
				return;
			}
			default:
				this.push(`if(!(${this.predicate(node, v)}))return false;`);
		}
	}

	buildAllows(ir: IR): (value: unknown) => value is unknown {
		this.emitAllows(ir, "v");
		const src = `${this.#helpers.join("")}return function(v){${this.#lines.join("")}return true}`;
		return new Function("R", "AE", "own", "GP", "OP", "RK", src)(
			this.#refs,
			OmpErrors,
			own,
			getProto,
			objProto,
			ownKeys,
		) as (value: unknown) => value is unknown;
	}
}

function prefixErrors(errs: OmpErrors, parts: PropertyKey[]): OmpErrors {
	for (let i = parts.length - 1; i >= 0; i--) errs.prefix(parts[i]);
	return errs;
}

/** Keyed by node, not stored on it: a node is copied with a spread when a constraint is added, and the copy must not inherit this walk. */
const boundWalks = new WeakMap<IR, (value: unknown, path?: PropertyKey[]) => unknown>();
function boundWalk(node: IR): (value: unknown, path?: PropertyKey[]) => unknown {
	let bound = boundWalks.get(node);
	if (!bound) boundWalks.set(node, (bound = (value, path) => walk(node, value, path, true)));
	return bound;
}

let jitBlocked = false;
function tryBuild<T>(build: () => T): T | undefined {
	if (jitBlocked) return undefined;
	try {
		return build();
	} catch (error) {
		if (!(error instanceof EvalError)) throw error;
		jitBlocked = true;
		return undefined;
	}
}

function cachedCompile<F extends (value: unknown) => unknown>(
	cache: WeakMap<IR, F>,
	ir: IR,
	build: (root: IR) => F,
	fallback: (root: IR) => F,
): F {
	const root = ir.k === "alias" ? ir.resolve() : ir;
	const cached = cache.get(root);
	if (cached !== undefined) return cached;
	const built: { value?: F } = {};
	const fb = fallback(root);
	// Publish a deferred wrapper before building: recursive schemas re-enter
	// compile() for the same root mid-build (e.g. an alias element inside an
	// array), and each re-entry must reuse this build instead of starting a
	// fresh one forever. The wrapper resolves to the built validator by call
	// time; the interpreter is a safety net that never triggers post-build.
	cache.set(root, ((value: unknown) => (built.value === undefined ? fb(value) : built.value(value))) as F);
	const compiled = tryBuild(() => build(root)) ?? fb;
	built.value = compiled;
	cache.set(root, compiled);
	return compiled;
}

const compiledCache = new WeakMap<IR, (value: unknown) => unknown>();
const allowsCache = new WeakMap<IR, (value: unknown) => value is unknown>();

export function compile(ir: IR): (value: unknown) => unknown {
	return cachedCompile(
		compiledCache,
		ir,
		root => new Builder().build(root),
		root => v => walk(root, v),
	);
}

export function compileAllows(ir: IR): (value: unknown) => value is unknown {
	return cachedCompile(
		allowsCache,
		ir,
		root => new Builder().buildAllows(root),
		root =>
			(v: unknown): v is unknown =>
				!(walk(root, v) instanceof OmpErrors),
	);
}
