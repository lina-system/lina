/**
 * Validation error containers mirroring ArkType's observable error surface:
 * `result instanceof type.errors` / `instanceof OmpErrors`, lazy `.summary`,
 * array iteration, and per-entry `.path` / `.problem` / `.message`.
 *
 * Construction stays minimal: single-error failures store `#private` fields
 * (0 own enumerable keys or symbols, matching baseline `toEqual` parity) and
 * defer path-array and text formatting until read.
 */

export interface ErrorContext {
	readonly code: string;
	readonly path: readonly PropertyKey[];
	readonly propString: string;
	readonly data: unknown;
	readonly expected: string;
	readonly actual: string;
	readonly problem: string;
	readonly description: string;
	readonly rule?: unknown;
}

export interface ErrorConfig {
	readonly expected?: string | ((context: ErrorContext) => string);
	readonly actual?: string | ((data: unknown) => string);
	readonly problem?: string | ((context: ErrorContext) => string);
	readonly message?: string | ((context: ErrorContext) => string);
	/** Internal: custom predicate expectations display the offending value rather than its domain. */
	readonly preserveActual?: boolean;
}

const format = (
	override: string | ((context: ErrorContext) => string) | undefined,
	context: ErrorContext,
	fallback: string,
): string => (typeof override === "function" ? override(context) : (override ?? fallback));

/** A single validation failure at one path. */
export class OmpError {
	#rawExpected: string;
	#config: ErrorConfig | undefined;

	constructor(
		readonly path: PropertyKey[],
		expected: string,
		readonly data: unknown,
		config?: ErrorConfig,
	) {
		this.#rawExpected = expected;
		this.#config = config;
	}

	prefix(key: PropertyKey): this {
		this.path.unshift(key);
		return this;
	}

	configure(config: ErrorConfig): this {
		this.#config = { ...this.#config, ...config };
		return this;
	}

	get code(): string {
		return errorCode(this.#rawExpected, this.data);
	}

	#context(expected: string, actual: string, problem = ""): ErrorContext {
		const { description, rule } = describeExpectation(this.#rawExpected);
		return {
			code: this.code,
			path: this.path,
			propString: formatPath(this.path),
			data: this.data,
			expected,
			actual,
			problem,
			description,
			...(rule === undefined ? {} : { rule }),
		};
	}

	get expected(): string {
		const fallback = formatExpected(this.#rawExpected);
		const override = this.#config?.expected;
		if (override === undefined) return fallback;
		return format(
			override,
			this.#context(fallback, describeValue(this.data, this.#config?.preserveActual ? "predicate" : this.code)),
			fallback,
		);
	}

	get actual(): string {
		const override = this.#config?.actual;
		if (override !== undefined) return typeof override === "function" ? override(this.data) : override;
		return describeValue(this.data, this.#config?.preserveActual ? "predicate" : this.code);
	}

	get problem(): string {
		const cfg = this.#config;
		if (cfg === undefined) return formatProblem(this.#rawExpected, this.data);
		const expected = this.expected;
		const actual = this.actual;
		const fallback =
			this.data === MISSING
				? `must be ${expected} (was missing)`
				: actual === ""
					? `must be ${expected}`
					: `must be ${expected} (was ${actual})`;
		return format(cfg.problem, this.#context(expected, actual, fallback), fallback);
	}

	get message(): string {
		const at = this.path.length === 0 ? "" : `${formatPath(this.path)} `;
		const cfg = this.#config;
		if (cfg === undefined) return `${at}${formatProblem(this.#rawExpected, this.data)}`;
		const expected = this.expected;
		const problem = this.problem;
		const messageActual = cfg.actual === undefined ? describeKind(this.data) : this.actual;
		return format(cfg.message, this.#context(expected, messageActual, problem), `${at}${problem}`);
	}

	toString(): string {
		return this.message;
	}
}

/** Sentinel for a required key that was absent (distinguishes from `undefined`). */
export const MISSING: unique symbol = Symbol("omptype.missing");

function stringifyValue(data: object): string {
	const seen = new WeakSet<object>();
	return (
		JSON.stringify(data, (_key, value: unknown) => {
			if (typeof value !== "object" || value === null) return value;
			if (seen.has(value)) return "(cycle)";
			seen.add(value);
			return value;
		}) ?? "an object"
	);
}

function describeValue(data: unknown, code: string): string {
	if (data === MISSING) return "missing";
	if (code === "undeclared" || code === "referenceSame") return "";
	if (code === "domain") return describeKind(data);
	if (data === null) return "null";
	if (Array.isArray(data)) return "an array";
	const t = typeof data;
	if (t === "string")
		return (data as string).length <= 40 ? JSON.stringify(data) : `a string (length ${(data as string).length})`;
	if (t === "number" || t === "boolean") return String(data);
	if (t === "bigint") return `${data}n`;
	if (t === "undefined") return "undefined";
	return t === "object" ? stringifyValue(data as object) : t === "function" ? "a function" : "a symbol";
}

function describeKind(data: unknown): string {
	if (data === MISSING) return "missing";
	if (typeof data === "number" && Number.isNaN(data)) return "NaN";
	if (data === null) return "null";
	if (Array.isArray(data)) return "an object";
	switch (typeof data) {
		case "string":
			return "a string";
		case "number":
			return "a number";
		case "bigint":
			return "a bigint";
		case "boolean":
			return "boolean";
		case "undefined":
			return "undefined";
		case "object": {
			const ctor = Object.getPrototypeOf(data)?.constructor;
			return typeof ctor?.name === "string" && ctor.name !== "Object" ? ctor.name : "an object";
		}
		case "function":
			return "a function";
		default:
			return "a symbol";
	}
}

function describeExpectation(expected: string): { description: string; rule?: unknown } {
	const divisor = /divisible by (\d+(?:\.\d+)?)/.exec(expected);
	if (divisor) {
		const rule = Number(divisor[1]);
		return { description: rule === 2 ? "even" : `divisible by ${rule}`, rule };
	}
	return { description: expected.replace(/^(?:an?|the) /, "") };
}

function formatExpected(raw: string): string {
	const first = raw.indexOf(" or ");
	if (first < 0 || raw.indexOf(" or ", first + 4) < 0) return raw;
	const parts = raw.split(" or ");
	return `${parts.slice(0, -1).join(", ")} or ${parts[parts.length - 1]}`;
}

function formatProblem(rawExpected: string, data: unknown): string {
	const expected = formatExpected(rawExpected);
	if (data === MISSING) return `must be ${expected} (was missing)`;
	const actual = describeValue(data, errorCode(rawExpected, data));
	return actual === "" ? `must be ${expected}` : `must be ${expected} (was ${actual})`;
}

const appendPathSeg = (out: string, key: PropertyKey): string =>
	typeof key === "number"
		? `${out}[${key}]`
		: typeof key === "symbol"
			? `${out}[${String(key)}]`
			: out.length === 0
				? key
				: `${out}.${key}`;

function formatPath(path: readonly PropertyKey[]): string {
	let out = "";
	for (let i = 0; i < path.length; i++) out = appendPathSeg(out, path[i]);
	return out;
}

const FAST_DOMAINS = new Set([
	"a string",
	"a number",
	"a bigint",
	"a symbol",
	"boolean",
	"an object",
	"an array",
	"a tuple",
	"unknown",
	"never",
]);
const UNIT_LITERALS = new Set(["true", "false", "null", "undefined", "NaN", "Infinity", "-Infinity"]);
const NUM_LITERAL_RE = /^-?\d+(?:\.\d+)?n?$/;
const UNIT_PART_RE = /^".*"$|^-?\d+(?:\.\d+)?n?$|^(?:true|false|null|undefined)$/;

function errorCode(expected: string, data: unknown): string {
	if (data === MISSING) return "required";
	if (expected === "removed") return "undeclared";
	if (FAST_DOMAINS.has(expected)) return "domain";
	if (expected.includes("serialized to the same value")) return "referenceSame";
	if (expected.includes("divisible by") || expected.includes("integer")) return "divisor";
	if (
		UNIT_LITERALS.has(expected) ||
		NUM_LITERAL_RE.test(expected) ||
		(expected.includes(" or ") && expected.split(" or ").every(part => UNIT_PART_RE.test(part)))
	)
		return "unit";
	if (
		expected.includes("at least") ||
		expected.includes("more than") ||
		expected.includes("timestamp after") ||
		expected === "non-negative" ||
		expected === "positive"
	)
		return "min";
	if (
		expected.includes("at most") ||
		expected.includes("less than") ||
		expected.includes("timestamp before") ||
		expected === "non-positive" ||
		expected === "negative"
	)
		return "max";
	if (
		expected.includes("matching") ||
		expected.includes("format") ||
		expected.includes("email") ||
		expected.includes("parsable") ||
		expected.includes("only digits")
	)
		return "pattern";
	if (expected.includes("predicate") || expected.includes("satisfying") || expected.includes("according to"))
		return "predicate";
	if (expected.startsWith('"') || expected.startsWith("the date ")) return "unit";
	if (
		expected === "an Error" ||
		expected === "a Date" ||
		expected.startsWith("an instance of ") ||
		(expected.includes(" or ") && !expected.includes("IPv")) ||
		expected.endsWith(" instance") ||
		expected.startsWith("a number representing")
	)
		return "domain";
	return "predicate";
}

type StoredPath = PropertyKey[] | PropertyKey | undefined;
interface ErrorsExtra {
	first?: OmpError;
	entries?: OmpError[];
	config?: ErrorConfig;
	sep?: string;
}

/** Validation failure result with lazy private single-error storage (0 own keys/symbols). */
export class OmpErrors implements Iterable<OmpError> {
	#p: StoredPath;
	#p2: PropertyKey | undefined;
	#p3: PropertyKey | undefined;
	#e: string;
	#d: unknown;
	#x: ErrorsExtra | undefined;

	constructor(
		path: StoredPath,
		expected: string,
		data: unknown,
		config?: ErrorConfig,
		p2?: PropertyKey,
		p3?: PropertyKey,
	) {
		this.#p = path;
		this.#p2 = p2;
		this.#p3 = p3;
		this.#e = expected;
		this.#d = data;
		this.#x = config === undefined ? undefined : { config };
	}

	get length(): number {
		return this.#x?.entries === undefined ? 1 : this.#x.entries.length;
	}

	get 0(): OmpError {
		return this.#x?.entries !== undefined ? this.#x.entries[0] : this.#getEntry();
	}

	static single(path: PropertyKey[], expected: string, data: unknown, config?: ErrorConfig): OmpErrors {
		return new OmpErrors(path, expected, data, config);
	}
	static at2(p1: PropertyKey, p2: PropertyKey, expected: string, data: unknown): OmpErrors {
		return new OmpErrors(p1, expected, data, undefined, p2);
	}
	static at3(p1: PropertyKey, p2: PropertyKey, p3: PropertyKey, expected: string, data: unknown): OmpErrors {
		return new OmpErrors(p1, expected, data, undefined, p2, p3);
	}

	#materializePath(): PropertyKey[] {
		const p = this.#p;
		if (p === undefined) return [];
		if (Array.isArray(p)) return [...p];
		if (this.#p3 !== undefined) return [p, this.#p2 as PropertyKey, this.#p3];
		return this.#p2 !== undefined ? [p, this.#p2] : [p];
	}

	#getEntry(): OmpError {
		const extra = (this.#x ??= {});
		return (extra.first ??= new OmpError(this.#materializePath(), this.#e, this.#d, extra.config));
	}

	append(other: OmpErrors): this {
		const entries = ((this.#x ??= {}).entries ??= [this.#getEntry()]);
		const otherEntries = other.#x?.entries;
		if (otherEntries !== undefined) entries.push(...otherEntries);
		else entries.push(other.#getEntry());
		return this;
	}

	prefix(key: PropertyKey): this {
		const entries = this.#x?.entries;
		if (entries !== undefined) {
			for (const entry of entries) entry.prefix(key);
		} else {
			this.#p = [key, ...this.#materializePath()];
			this.#p2 = undefined;
			this.#p3 = undefined;
			if (this.#x !== undefined) this.#x.first = undefined;
		}
		return this;
	}

	configure(config: ErrorConfig): this {
		const extra = (this.#x ??= {});
		if (extra.entries !== undefined) {
			for (const entry of extra.entries) entry.configure(config);
		} else {
			extra.config = { ...extra.config, ...config };
			extra.first = undefined;
		}
		return this;
	}

	get byPath(): Readonly<Record<string, OmpError>> {
		const result: Record<string, OmpError> = {};
		for (const entry of this) result[entry.path.map(String).join(".")] = entry;
		return result;
	}

	map<result>(fn: (error: OmpError, index: number, errors: OmpErrors) => result): result[] {
		const result: result[] = [];
		let index = 0;
		for (const entry of this) result.push(fn(entry, index++, this));
		return result;
	}

	filter(fn: (error: OmpError, index: number, errors: OmpErrors) => unknown): OmpError[] {
		const result: OmpError[] = [];
		let index = 0;
		for (const entry of this) if (fn(entry, index++, this)) result.push(entry);
		return result;
	}

	*[Symbol.iterator](): IterableIterator<OmpError> {
		if (this.#x?.entries !== undefined) yield* this.#x.entries;
		else yield this.#getEntry();
	}

	/** @internal Render multiple branch failures as alternatives rather than independent failures. */
	asAlternatives(): this {
		(this.#x ??= {}).sep = " or ";
		return this;
	}

	add(path: StoredPath, expected: string, data: unknown): this {
		return this.addOwned(path === undefined ? [] : Array.isArray(path) ? [...path] : [path], expected, data);
	}

	addOwned(path: PropertyKey[], expected: string, data: unknown): this {
		const entries = ((this.#x ??= {}).entries ??= [this.#getEntry()]);
		entries.push(new OmpError(path, expected, data));
		return this;
	}

	get summary(): string {
		const extra = this.#x;
		if (extra === undefined) {
			const p = this.#p;
			const problem = formatProblem(this.#e, this.#d);
			if (p === undefined) return problem;
			if (Array.isArray(p)) return p.length === 0 ? problem : `${formatPath(p)} ${problem}`;
			let at = appendPathSeg("", p);
			if (this.#p2 !== undefined) at = appendPathSeg(at, this.#p2);
			if (this.#p3 !== undefined) at = appendPathSeg(at, this.#p3);
			return `${at} ${problem}`;
		}
		const entries = extra.entries;
		if (entries === undefined) return this.#getEntry().message;
		const sep = extra.sep ?? "\n";
		if (sep === "\n" && entries.length > 1) {
			const first = entries[0];
			const sameTarget = entries.every(
				(e, i) =>
					i === 0 ||
					(Object.is(e.data, first.data) &&
						e.path.length === first.path.length &&
						e.path.every((seg, j) => seg === first.path[j])),
			);
			if (sameTarget) {
				const at = formatPath(first.path);
				const actual = typeof first.data === "string" ? JSON.stringify(first.data) : String(first.data);
				return `${at}${at === "" ? "" : " "}(${actual}) must be...\n${entries.map(e => `  ◦ ${e.expected}`).join("\n")}`;
			}
		}
		return entries.map(e => e.message).join(sep);
	}

	toString(): string {
		return this.summary;
	}

	throw(): never {
		throw new TraversalError(this);
	}
}

export class TraversalError extends Error {
	constructor(readonly errors: OmpErrors) {
		super(errors.summary);
		this.name = "TraversalError";
	}
}

export class OmpTypeError extends Error {
	constructor(message: string) {
		super(message);
		this.name = "OmpTypeError";
	}
}
