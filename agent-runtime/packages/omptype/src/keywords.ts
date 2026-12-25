import type { IR, MorphContext } from "./ir";

const NUMERIC = /^(?:(?!^-0\.?0*$)(?:-?(?:(?:0|[1-9]\d*)(?:\.\d+)?)|\.\d+?))$/;
const INTEGER = /^[+-]?(?:0|[1-9]\d*)$/;
const EMAIL = /^[\w%+.-]+@[\d.A-Za-z-]+\.[A-Za-z]{2,}$/;
const SEMVER =
	/^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][\dA-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][\dA-Za-z-]*))*))?(?:\+([\dA-Za-z-]+(?:\.[\dA-Za-z-]+)*))?$/;
const UUID = /^[\da-f]{8}-[\da-f]{4}-[1-8][\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/i;
const IPV4_SEG = "(?:[0-9]|[1-9][0-9]|1[0-9][0-9]|2[0-4][0-9]|25[0-5])";
const IPV4_ADDR = `(?:${IPV4_SEG}[.]){3}${IPV4_SEG}`;
const IPV4 = new RegExp(`^${IPV4_ADDR}$`);
const IPV6_SEG = "(?:[0-9a-fA-F]{1,4})";
const IPV6 = new RegExp(
	`^(${[
		`(?:${IPV6_SEG}:){7}(?:${IPV6_SEG}|:)`,
		`(?:${IPV6_SEG}:){6}(?:${IPV4_ADDR}|:${IPV6_SEG}|:)`,
		`(?:${IPV6_SEG}:){5}(?::${IPV4_ADDR}|(:${IPV6_SEG}){1,2}|:)`,
		`(?:${IPV6_SEG}:){4}(?:(:${IPV6_SEG}){0,1}:${IPV4_ADDR}|(:${IPV6_SEG}){1,3}|:)`,
		`(?:${IPV6_SEG}:){3}(?:(:${IPV6_SEG}){0,2}:${IPV4_ADDR}|(:${IPV6_SEG}){1,4}|:)`,
		`(?:${IPV6_SEG}:){2}(?:(:${IPV6_SEG}){0,3}:${IPV4_ADDR}|(:${IPV6_SEG}){1,5}|:)`,
		`(?:${IPV6_SEG}:){1}(?:(:${IPV6_SEG}){0,4}:${IPV4_ADDR}|(:${IPV6_SEG}){1,6}|:)`,
		`(?::((?::${IPV6_SEG}){0,5}:${IPV4_ADDR}|(?::${IPV6_SEG}){1,7}|:))`,
	].join("|")})(?:%[\\d.A-Za-z]{1,})?$`,
);
const ISO_DATE =
	/^([+-]?\d{4}(?!\d{2}\b))((-?)((0[1-9]|1[0-2])(\3([12]\d|0[1-9]|3[01]))?|W([0-4]\d|5[0-3])(-?[1-7])?|(00[1-9]|0[1-9]\d|[12]\d{2}|3([0-5]\d|6[1-6])))(T((([01]\d|2[0-3])((:?)[0-5]\d)?|24:?00)([,.]\d+(?!:))?)?(\17[0-5]\d([,.]\d+)?)?([Zz]|([+-])([01]\d|2[0-3]):?([0-5]\d)?)?)?)?$/;
const DATE_IR: IR = { k: "instance", ctor: Date, expected: "a Date" };

const pattern = (regex: RegExp, expected: string, format?: string): IR => ({
	k: "refine",
	base: { k: "string" },
	pred: value => ((regex.lastIndex = 0), regex.test(value as string)),
	expected,
	json: format === undefined ? { pattern: regex.source } : { pattern: regex.source, format },
});

const morph = (input: IR, fn: (value: string, context: MorphContext) => unknown, out?: IR): IR => ({
	k: "morph",
	input,
	fn: (value, context) => fn(value as string, context),
	out,
});

const parsableJson = (): IR => ({
	k: "refine",
	base: { k: "string" },
	pred: value => {
		try {
			JSON.parse(value as string);
			return true;
		} catch {
			return false;
		}
	},
	expected: "a JSON string",
	json: { contentMediaType: "application/json" },
});

const parsableDate = (): IR => ({
	k: "refine",
	base: { k: "string" },
	pred: value => !Number.isNaN(new Date(value as string).valueOf()),
	expected: "a parsable date",
	json: { format: "date-time" },
});

const patternForNormalized = (form: "NFC" | "NFD" | "NFKC" | "NFKD"): IR => ({
	k: "refine",
	base: { k: "string" },
	pred: value => (value as string).normalize(form) === value,
	expected: `${form}-normalized unicode`,
});

function isLuhnValid(input: string): boolean {
	const value = input.replace(/[ -]+/g, "");
	let sum = 0;
	let double = false;
	for (let i = value.length - 1; i >= 0; i--) {
		let digit = Number(value[i]);
		if (double && (digit *= 2) > 9) digit -= 9;
		sum += digit;
		double = !double;
	}
	return value.length > 0 && sum % 10 === 0;
}

const finiteNumber = (expected = "a number"): IR => ({
	k: "refine",
	base: { k: "unknown" },
	pred: v => typeof v === "number" && !Number.isNaN(v),
	expected,
});

function jsonObject(): IR {
	const value: { current?: IR } = {};
	const resolve = (): IR => value.current as IR;
	const object: IR = { k: "object", props: [], index: { k: "alias", name: "$jsonValue", resolve }, extras: "keep" };
	const array: IR = { k: "array", el: { k: "alias", name: "$jsonValue", resolve }, desc: "an object" };
	value.current = {
		k: "union",
		members: [
			object,
			array,
			{ k: "number" },
			{ k: "string" },
			{ k: "lit", v: false },
			{ k: "null" },
			{ k: "lit", v: true },
		],
	};
	return object;
}

const instance = (ctor: new (...args: never[]) => object, name: string): IR => ({
	k: "instance",
	ctor,
	expected: `${/^[AEIOU]/.test(name) ? "an" : "a"} ${name} instance`,
});

const STRING_PATTERNS: Record<string, [RegExp, string, string?]> = {
	"string.alpha": [/^[A-Za-z]*$/, "only letters"],
	"string.alphanumeric": [/^[\dA-Za-z]*$/, "only letters and digits 0-9"],
	"string.hex": [/^[\dA-Fa-f]+$/, "hex characters only"],
	"string.base64": [/^(?:[\d+/A-Za-z]{4})*(?:[\d+/A-Za-z]{2}==|[\d+/A-Za-z]{3}=)?$/, "base64-encoded"],
	"string.base64.url": [/^(?:[\w-]{4})*(?:[\w-]{2}(?:==|%3D%3D)?|[\w-]{3}(?:=|%3D)?)?$/, "base64url-encoded"],
	"string.capitalize.preformatted": [/^[A-Z].*$/, "capitalized"],
	"string.date.iso": [ISO_DATE, "an ISO 8601 date", "date-time"],
	"string.date.epoch": [INTEGER, "an integer string representing a Unix timestamp"],
	"string.digits": [/^\d*$/, "only digits 0-9"],
	"string.email": [EMAIL, "an email address", "email"],
	"string.integer": [INTEGER, "a well-formed integer string"],
	"string.ip.v4": [IPV4, "an IPv4 address", "ipv4"],
	"string.ip.v6": [IPV6, "an IPv6 address", "ipv6"],
	"string.lower.preformatted": [/^[a-z]*$/, "only lowercase letters"],
	"string.numeric": [NUMERIC, "a well-formed numeric string"],
	"string.semver": [SEMVER, "a semantic version"],
	"string.trim.preformatted": [/^\S.*\S$|^\S?$/, "trimmed"],
	"string.upper.preformatted": [/^[A-Z]*$/, "only uppercase letters"],
	"string.uuid": [UUID, "a UUID", "uuid"],
};

const INSTANCES: Record<string, new (...args: never[]) => object> = {
	Function: Function as unknown as new (...args: never[]) => object,
	RegExp,
	File,
	Error,
	Set,
	Map,
	WeakSet,
	WeakMap,
	Promise,
	FormData,
};

const parseNumMorph = () =>
	morph(pattern(NUMERIC, "a well-formed numeric string"), v => Number.parseFloat(v), { k: "number" });
const parseJsonMorph = () =>
	morph(parsableJson(), (value, ctx) => {
		try {
			return JSON.parse(value);
		} catch {
			return ctx.error("a JSON string");
		}
	});
const parseDateMorph = () => morph(parsableDate(), v => new Date(v), DATE_IR);
const parseUrlMorph = () =>
	morph({ k: "string", url: true }, v => new URL(v), { k: "instance", ctor: URL, expected: "a URL" });

const keywordFactories: Record<string, () => IR> = {
	"FormData.parse": () => ({
		k: "morph",
		input: instance(FormData, "FormData"),
		fn: value => {
			const out: Record<string, Bun.FormDataEntryValue | Bun.FormDataEntryValue[]> = {};
			for (const [key, entry] of (value as FormData).entries()) {
				const cur = out[key];
				out[key] = cur === undefined ? entry : Array.isArray(cur) ? [...cur, entry] : [cur, entry];
			}
			return out;
		},
		out: { k: "object", props: [], index: { k: "unknown" }, extras: "keep" },
	}),
	"object.json": jsonObject,
	"object.json.stringify": () => ({
		k: "morph",
		input: jsonObject(),
		fn: v => JSON.stringify(v),
		out: { k: "string" },
	}),
	"number.epoch": () => ({
		k: "refine",
		base: {
			k: "refine",
			base: {
				k: "refine",
				base: finiteNumber("a number representing a Unix timestamp"),
				pred: Number.isInteger,
				expected: "an integer representing a Unix timestamp",
			},
			pred: v => (v as number) >= -8_640_000_000_000_000,
			expected: "a Unix timestamp after -8640000000000000",
		},
		pred: v => (v as number) <= 8_640_000_000_000_000,
		expected: "a Unix timestamp before 8640000000000000",
	}),
	"number.safe": () => ({
		k: "refine",
		base: {
			k: "refine",
			base: finiteNumber(),
			pred: v => (v as number) >= Number.MIN_SAFE_INTEGER,
			expected: `at least ${Number.MIN_SAFE_INTEGER}`,
		},
		pred: v => (v as number) <= Number.MAX_SAFE_INTEGER,
		expected: `at most ${Number.MAX_SAFE_INTEGER}`,
	}),
	"number.NaN": () => ({ k: "refine", base: { k: "unknown" }, pred: Number.isNaN, expected: "NaN" }),
	"number.Infinity": () => ({ k: "lit", v: Infinity }),
	"number.NegativeInfinity": () => ({ k: "lit", v: -Infinity }),
	"string.capitalize": () => morph({ k: "string" }, v => v.charAt(0).toUpperCase() + v.slice(1)),
	"string.creditCard": () => ({
		k: "refine",
		base: pattern(
			/^(?:4\d{12}(?:\d{3,6})?|5[1-5]\d{14}|3[47]\d{13}|6(?:011|5\d\d)\d{12,15})$/,
			"a credit card number",
		),
		pred: v => isLuhnValid(v as string),
		expected: "a credit card number",
	}),
	"string.date": parsableDate,
	"string.date.parse": parseDateMorph,
	"string.date.iso.parse": () => morph(pattern(ISO_DATE, "an ISO 8601 date", "date-time"), v => new Date(v), DATE_IR),
	"string.date.epoch.parse": () =>
		morph(pattern(INTEGER, "an integer string representing a Unix timestamp"), v => new Date(Number(v)), DATE_IR),
	"string.integer.parse": () =>
		morph(
			pattern(INTEGER, "a well-formed integer string"),
			(value, ctx) => {
				const parsed = Number.parseInt(value, 10);
				return Number.isSafeInteger(parsed) ? parsed : ctx.error("a safe integer string");
			},
			{ k: "number", int: true },
		),
	"string.ip": () => ({
		k: "union",
		members: [pattern(IPV4, "an IPv4 address", "ipv4"), pattern(IPV6, "an IPv6 address", "ipv6")],
	}),
	"string.json": parsableJson,
	"string.json.parse": parseJsonMorph,
	"string.lower": () => morph({ k: "string" }, v => v.toLowerCase()),
	"string.numeric.parse": parseNumMorph,
	"string.regex": () => ({
		k: "refine",
		base: { k: "string" },
		pred: v => {
			try {
				new RegExp(v as string);
				return true;
			} catch {
				return false;
			}
		},
		expected: "a regex pattern",
		json: { format: "regex" },
	}),
	"string.trim": () => morph({ k: "string" }, v => v.trim()),
	"string.upper": () => morph({ k: "string" }, v => v.toUpperCase()),
	"string.url.parse": parseUrlMorph,
	"parse.number": parseNumMorph,
	"parse.integer": () =>
		morph(pattern(INTEGER, "a well-formed integer string"), v => Number.parseInt(v, 10), { k: "number", int: true }),
	"parse.json": parseJsonMorph,
	"parse.date": parseDateMorph,
	"parse.url": parseUrlMorph,
	"parse.boolean": () => morph(pattern(/^(?:true|false)$/, "a boolean string"), v => v === "true", { k: "boolean" }),
	"parse.bigint": () => morph(pattern(INTEGER, "an integer string"), v => BigInt(v), { k: "bigint" }),
};

/** Lower a built-in keyword into fresh validation IR. */
export function keywordIR(name: string): IR | undefined {
	if (Object.hasOwn(STRING_PATTERNS, name)) return pattern(...STRING_PATTERNS[name]);
	if (Object.hasOwn(INSTANCES, name)) return instance(INSTANCES[name], name);
	if (name.startsWith("string.uuid.v") && name.length === 14 && name[13] >= "1" && name[13] <= "8") {
		const ver = name[13];
		return pattern(
			new RegExp(`^[\\da-f]{8}-[\\da-f]{4}-${ver}[\\da-f]{3}-[89ab][\\da-f]{3}-[\\da-f]{12}$`, "i"),
			`a UUIDv${ver}`,
			"uuid",
		);
	}
	if (name.startsWith("string.normalize")) {
		const form = (name === "string.normalize" ? "NFC" : name.split(".")[2]) as "NFC" | "NFD" | "NFKC" | "NFKD";
		if (form === "NFC" || form === "NFD" || form === "NFKC" || form === "NFKD")
			return name.endsWith(".preformatted")
				? patternForNormalized(form)
				: morph({ k: "string" }, v => v.normalize(form), patternForNormalized(form));
	}
	return Object.hasOwn(keywordFactories, name) ? keywordFactories[name]() : undefined;
}

/** Lower a regular expression into a string refinement. */
export const patternIR = (regex: RegExp): IR => pattern(regex, `a string matching ${regex}`);

/** Lower an ArkType-style template literal into a string pattern. */
export function templateIR(source: string): IR {
	const esc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
	let out = "^";
	let idx = 0;
	const ph = /\$\{(string|number|bigint|boolean)\}/g;
	for (let m = ph.exec(source); m; m = ph.exec(source)) {
		out += esc(source.slice(idx, m.index));
		out +=
			m[1] === "number"
				? "[+-]?(?:\\d+(?:\\.\\d*)?|\\.\\d+)"
				: m[1] === "bigint"
					? "[+-]?\\d+"
					: m[1] === "boolean"
						? "(?:true|false)"
						: ".*";
		idx = m.index + m[0].length;
	}
	return pattern(new RegExp(`${out}${esc(source.slice(idx))}$`), `a string matching \`${source}\``);
}
