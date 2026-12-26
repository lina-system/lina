/**
 * Tool-call argument validation pipeline for ArkType and plain JSON Schema.
 * Normalizes conservative LLM quirks, validates, performs schema-directed
 * repairs, and preserves unknown root fields when allowed.
 */
import { type Type, type } from "@lina-agent-runtime/schema";
import { isRecord, structuredCloneJSON } from "@lina-agent-runtime/utils";
import * as AIError from "../error";
import type { Tool, ToolCall } from "../types";
import { upgradeJsonSchemaTo202012 } from "./schema/draft";
import {
	getTagSelectedUnionBranch,
	isJsonSchemaValueValid,
	type JsonSchemaValidationIssue,
	matchesJsonSchemaTypes,
	validateJsonSchemaValue,
} from "./schema/json-schema-validator";
import { resolveLocalSchemaRef } from "./schema/shared";
import { stamp } from "./schema/stamps";
import { arkToWireSchema, isArkSchema } from "./schema/wire";
import { boundRawToolArguments } from "./tool-call-arguments";

const JSON_NUMBER_PATTERN = /^[+-]?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/;
const NUMERIC_STRING_PATTERN = /^[+-]?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?$/;
const MAX_HEAL_DISTANCE = 3;
const BRACKET_CHARS = ["[", "]", "{", "}"] as const;
const MAX_NESTED_JSON_STRING_PARSE_DEPTH = 3;
const MAX_KEY_DECODE_DEPTH = 3;
const MAX_FLATTENED_INDEX = 100_000;
const MAX_COERCION_PASSES = 5;
const MAX_ERROR_ARG_STRING_LENGTH = 256;

const IDENTIFIER_STRING_KEYS: ReadonlySet<string> = new Set([
	"path",
	"paths",
	"file",
	"file_path",
	"filePath",
	"filepath",
	"url",
	"uri",
	"title",
	"label",
]);
const CONTENT_CARRYING_KEYS: Record<string, true> = {
	content: true,
	input: true,
	body: true,
	text: true,
	command: true,
	code: true,
	payload: true,
};
const TRAILING_LINE_TERMINATOR_RE = /[\r\n]+$/;
const FLATTENED_IDENT_RE = /^[A-Za-z_$][A-Za-z0-9_$]*/;
const FLATTENED_INDEX_RE = /^\[(\d+)\]/;

const SPILL_KEY_OPEN = "<arg_key>";
const SPILL_KEY_CLOSE = "</arg_key>";
const SPILL_VALUE_OPEN = "<arg_value>";
const SPILL_VALUE_CLOSE = "</arg_value>";
const SPILL_TOOL_CLOSE = "</tool_call>";
const SPILL_KEY_PATTERN = /^[\w.$-]{1,128}$/;

const unchanged = (value: unknown): { value: unknown; changed: boolean } => ({ value, changed: false });

function defineOwn(target: Record<string, unknown>, key: string, value: unknown): void {
	Object.defineProperty(target, key, { value, writable: true, enumerable: true, configurable: true });
}

function tryParseNumberString(value: string, expectedTypes: string[]): { value: unknown; changed: boolean } {
	if (!expectedTypes.includes("number") && !expectedTypes.includes("integer")) return unchanged(value);
	const trimmed = value.trim();
	if (!trimmed || !NUMERIC_STRING_PATTERN.test(trimmed)) return unchanged(value);
	const parsed = Number(trimmed);
	return Number.isFinite(parsed) && matchesJsonSchemaTypes(parsed, expectedTypes)
		? { value: parsed, changed: true }
		: unchanged(value);
}

function tryCoerceBoolean(value: unknown, expectedTypes: string[]): { value: unknown; changed: boolean } {
	if (!expectedTypes.includes("boolean")) return unchanged(value);
	if (typeof value === "number") {
		if (value === 0) return { value: false, changed: true };
		if (value === 1) return { value: true, changed: true };
		return unchanged(value);
	}
	if (typeof value !== "string") return unchanged(value);
	switch (value.trim().toLowerCase()) {
		case "true":
		case "1":
		case "yes":
		case "on":
			return { value: true, changed: true };
		case "false":
		case "0":
		case "no":
		case "off":
			return { value: false, changed: true };
		default:
			return unchanged(value);
	}
}

function tryCoerceForExpectedTypes(
	value: unknown,
	expectedTypes: string[],
	allowLossy: boolean,
): { value: unknown; changed: boolean } {
	if (typeof value === "string") {
		const parsed = tryParseJsonForTypes(value, expectedTypes);
		return parsed.changed ? parsed : tryCoerceBoolean(value, expectedTypes);
	}
	const bool = tryCoerceBoolean(value, expectedTypes);
	if (bool.changed) return bool;
	if (typeof value === "boolean" && (expectedTypes.includes("number") || expectedTypes.includes("integer"))) {
		return { value: value ? 1 : 0, changed: true };
	}
	if (!expectedTypes.includes("string") || value === null || value === undefined || typeof value === "function") {
		return unchanged(value);
	}
	if (typeof value === "object") {
		// Container->string is irreversible: require an authoritative non-lossy-guarded diagnosis.
		if (!allowLossy) return unchanged(value);
		try {
			const stringified = JSON.stringify(value);
			return stringified === undefined ? unchanged(value) : { value: stringified, changed: true };
		} catch {
			return unchanged(value);
		}
	}
	return { value: String(value), changed: true };
}

function tryParseJson(text: string): { ok: true; value: unknown } | { ok: false } {
	try {
		return { ok: true, value: JSON.parse(text) };
	} catch {
		return { ok: false };
	}
}

function cleanLiteralEscapes(value: string): string {
	let result = "";
	let inString = false;
	for (let i = 0; i < value.length; i++) {
		const ch = value[i];
		if (inString) {
			if (ch === "\\" && i + 1 < value.length) {
				result += ch + value[++i];
				continue;
			}
			if (ch === '"') inString = false;
		} else if (ch === '"') {
			inString = true;
		} else if (ch === "\\" && i + 1 < value.length) {
			const next = value[i + 1];
			if (next === "n" || next === "t" || next === "r") {
				result += " ";
				i++;
				continue;
			}
		}
		result += ch;
	}
	return result;
}

function escapeRawControlsInJsonStrings(value: string): string {
	let result = "";
	let inString = false;
	let escaped = false;
	let changed = false;
	for (let i = 0; i < value.length; i++) {
		const ch = value[i];
		if (inString) {
			if (escaped) {
				result += ch;
				escaped = false;
				continue;
			}
			if (ch === "\\") {
				result += ch;
				escaped = true;
				continue;
			}
			if (ch === '"') {
				result += ch;
				inString = false;
				continue;
			}
			const code = ch.charCodeAt(0);
			if (code < 0x20) {
				changed = true;
				result +=
					ch === "\n"
						? "\\n"
						: ch === "\r"
							? "\\r"
							: ch === "\t"
								? "\\t"
								: ch === "\b"
									? "\\b"
									: ch === "\f"
										? "\\f"
										: `\\u${code.toString(16).padStart(4, "0")}`;
				continue;
			}
		} else if (ch === '"') {
			inString = true;
		}
		result += ch;
	}
	return changed ? result : value;
}

function tryHealMalformedJson(value: string): unknown | undefined {
	const direct = tryParseJson(value);
	if (direct.ok) return direct.value;
	const tailStart = Math.max(0, value.length - (MAX_HEAL_DISTANCE * 2 + 1));
	for (let i = tailStart; i < value.length; i++) {
		const p = tryParseJson(value.slice(0, i) + value.slice(i + 1));
		if (p.ok) return p.value;
	}
	for (let i = tailStart; i < value.length; i++) {
		for (const replacement of BRACKET_CHARS) {
			if (replacement === value[i]) continue;
			const p = tryParseJson(value.slice(0, i) + replacement + value.slice(i + 1));
			if (p.ok) return p.value;
		}
	}
	return undefined;
}

function tryParseLeadingJsonContainer(value: string): unknown | undefined {
	const first = value[0];
	const close = first === "{" ? "}" : first === "[" ? "]" : undefined;
	if (!close) return undefined;
	let depth = 0;
	let inString = false;
	let escaped = false;
	for (let i = 0; i < value.length; i++) {
		const ch = value[i];
		if (inString) {
			if (escaped) escaped = false;
			else if (ch === "\\") escaped = true;
			else if (ch === '"') inString = false;
			continue;
		}
		if (ch === '"') inString = true;
		else if (ch === first) depth++;
		else if (ch === close && --depth === 0) {
			const prefix = value.slice(0, i + 1);
			const p = tryParseJson(prefix);
			if (p.ok) return p.value;
			const cleaned = cleanLiteralEscapes(prefix);
			if (cleaned !== prefix) {
				const cp = tryParseJson(cleaned);
				if (cp.ok) return cp.value;
			}
			const esc = escapeRawControlsInJsonStrings(prefix);
			if (esc !== prefix) {
				const ep = tryParseJson(esc);
				if (ep.ok) return ep.value;
			}
			return tryHealMalformedJson(prefix);
		}
	}
	return undefined;
}

function looksLikeJsonContainerString(value: unknown): boolean {
	if (typeof value !== "string") return false;
	const trimmed = value.trimStart();
	if (trimmed.startsWith("{")) {
		const body = trimmed.slice(1);
		return body.trimStart().startsWith('"') || body.includes(":") || body.trimStart().startsWith("}");
	}
	if (!trimmed.startsWith("[")) return false;
	const first = trimmed.slice(1).trimStart();
	return (
		first.startsWith("{") ||
		first.startsWith("[") ||
		first.startsWith('"') ||
		first.startsWith("]") ||
		first.startsWith("true") ||
		first.startsWith("false") ||
		first.startsWith("null") ||
		/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?(?:\s*(?:,|\]|$))/.test(first)
	);
}

function acceptParsedJson(
	parsed: unknown,
	source: string,
	expectedTypes: string[],
	depth: number,
): { value: unknown; changed: boolean } {
	if (parsed === null && source.trim() === "null") return { value: null, changed: true };
	if (matchesJsonSchemaTypes(parsed, expectedTypes)) return { value: parsed, changed: true };
	if (typeof parsed === "string" && !expectedTypes.includes("string") && depth < MAX_NESTED_JSON_STRING_PARSE_DEPTH) {
		return tryParseJsonForTypes(parsed, expectedTypes, depth + 1);
	}
	return unchanged(source);
}

function tryParseJsonForTypes(value: string, expectedTypes: string[], depth = 0): { value: unknown; changed: boolean } {
	const trimmed = value.trim();
	if (!trimmed) return unchanged(value);
	const num = tryParseNumberString(trimmed, expectedTypes);
	if (num.changed) return num;
	const looksContainer = (trimmed.startsWith("{") || trimmed.startsWith("[")) && looksLikeJsonContainerString(trimmed);
	const looksString = trimmed.startsWith('"') && !expectedTypes.includes("string");
	const looksLiteral =
		trimmed === "true" || trimmed === "false" || trimmed === "null" || JSON_NUMBER_PATTERN.test(trimmed);
	if (!looksContainer && !looksString && !looksLiteral) return unchanged(value);

	const parsed = tryParseJson(trimmed);
	if (parsed.ok) {
		const accepted = acceptParsedJson(parsed.value, trimmed, expectedTypes, depth);
		if (accepted.changed) return accepted;
	} else if (looksContainer) {
		const esc = escapeRawControlsInJsonStrings(trimmed);
		if (esc !== trimmed) {
			const ep = tryParseJson(esc);
			if (ep.ok) {
				const accepted = acceptParsedJson(ep.value, esc, expectedTypes, depth);
				if (accepted.changed) return accepted;
			}
		}
		const leading = tryParseLeadingJsonContainer(trimmed);
		if (leading !== undefined) {
			const accepted = acceptParsedJson(leading, trimmed, expectedTypes, depth);
			if (accepted.changed) return accepted;
		}
		const healed = tryHealMalformedJson(trimmed);
		if (healed !== undefined) {
			const accepted = acceptParsedJson(healed, trimmed, expectedTypes, depth);
			if (accepted.changed) return accepted;
		}
	}
	return unchanged(value);
}

function pathToPointer(path: ReadonlyArray<PropertyKey>): string {
	return path.length === 0
		? ""
		: `/${path.map(seg => String(seg).replace(/~/g, "~0").replace(/\//g, "~1")).join("/")}`;
}

function decodeJsonPointer(pointer: string): string[] {
	return pointer
		? pointer
				.split("/")
				.slice(1)
				.map(seg => seg.replace(/~1/g, "/").replace(/~0/g, "~"))
		: [];
}

function walkToParent(root: unknown, segs: string[], limit: number): unknown {
	let current: unknown = root;
	for (let i = 0; i < limit; i++) {
		if (current === null || current === undefined || typeof current !== "object") return undefined;
		if (Array.isArray(current)) {
			const idx = Number(segs[i]);
			if (!Number.isInteger(idx)) return undefined;
			current = current[idx];
		} else {
			current = (current as Record<string, unknown>)[segs[i]!];
		}
	}
	return current;
}

function getValueAtPointer(root: unknown, pointer: string): unknown {
	if (!pointer) return root;
	const segs = decodeJsonPointer(pointer);
	return walkToParent(root, segs, segs.length);
}

function setValueAtPointer(root: unknown, pointer: string, value: unknown): unknown {
	if (!pointer) return value;
	const segs = decodeJsonPointer(pointer);
	const current = walkToParent(root, segs, segs.length - 1);
	const last = segs[segs.length - 1]!;
	if (Array.isArray(current)) {
		const idx = Number(last);
		if (Number.isInteger(idx)) current[idx] = value;
	} else if (typeof current === "object" && current !== null) {
		(current as Record<string, unknown>)[last] = value;
	}
	return root;
}

function deleteAtSegment(node: unknown, segments: string[], depth: number): unknown {
	const seg = segments[depth];
	const isLeaf = depth === segments.length - 1;
	if (Array.isArray(node)) {
		const idx = Number(seg);
		if (!Number.isInteger(idx) || idx < 0 || idx >= node.length) return node;
		if (isLeaf) {
			const next = node.slice();
			next.splice(idx, 1);
			return next;
		}
		const child = deleteAtSegment(node[idx], segments, depth + 1);
		if (child === node[idx]) return node;
		const next = node.slice();
		next[idx] = child;
		return next;
	}
	if (typeof node !== "object" || node === null) return node;
	const obj = node as Record<string, unknown>;
	if (!Object.hasOwn(obj, seg)) return node;
	if (isLeaf) {
		const { [seg]: _, ...rest } = obj;
		return rest;
	}
	const child = deleteAtSegment(obj[seg], segments, depth + 1);
	return child === obj[seg] ? node : { ...obj, [seg]: child };
}

function deleteValueAtPointer(root: unknown, pointer: string): unknown {
	const segs = decodeJsonPointer(pointer);
	return segs.length === 0 ? root : deleteAtSegment(root, segs, 0);
}

function normalizeArrayItems(
	items: unknown[],
	fn: (item: unknown, index: number) => { value: unknown; changed: boolean },
	limit = items.length,
): { value: unknown; changed: boolean } {
	let changed = false;
	let next = items;
	for (let i = 0; i < limit; i++) {
		const norm = fn(items[i], i);
		if (!norm.changed) continue;
		if (!changed) {
			next = [...items];
			changed = true;
		}
		next[i] = norm.value;
	}
	return { value: next, changed };
}

function normalizeDeclaredProps(
	obj: Record<string, unknown>,
	props: Record<string, unknown>,
	fn: (schema: unknown, value: unknown) => { value: unknown; changed: boolean },
): { value: unknown; changed: boolean } {
	let changed = false;
	let next = obj;
	for (const key in props) {
		if (!Object.hasOwn(props, key) || !(key in next)) continue;
		const norm = fn(props[key], next[key]);
		if (!norm.changed) continue;
		if (!changed) {
			next = { ...next };
			changed = true;
		}
		next[key] = norm.value;
	}
	return { value: next, changed };
}

function normalizeAllOf(
	branches: readonly unknown[],
	value: unknown,
	fn: (branch: unknown, value: unknown) => { value: unknown; changed: boolean },
): { value: unknown; changed: boolean } {
	let changed = false;
	let current = value;
	for (const branch of branches) {
		const norm = fn(branch, current);
		if (norm.changed) {
			current = norm.value;
			changed = true;
		}
	}
	return { value: current, changed };
}

function normalizeOptionalNullsForSchema(
	schema: unknown,
	value: unknown,
	isRoot = true,
	root: unknown = schema,
	insideContent = false,
	speculativeUnion = false,
): { value: unknown; changed: boolean } {
	if (value === null || value === undefined || schema === null || typeof schema !== "object") return unchanged(value);
	const s = schema as Record<string, unknown>;

	for (const kw of ["anyOf", "oneOf"] as const) {
		const branches = s[kw];
		if (!Array.isArray(branches)) continue;
		let matchedUnchanged = false;
		for (const branch of branches) {
			if (!isJsonSchemaValueValid(branch, value, root)) continue;
			const norm = normalizeOptionalNullsForSchema(branch, value, isRoot, root, insideContent, speculativeUnion);
			if (isJsonSchemaValueValid(branch, norm.value, root) && isJsonSchemaValueValid(s, norm.value, root)) {
				if (norm.changed) return norm;
				matchedUnchanged = true;
				break;
			}
		}
		if (matchedUnchanged) continue;
		const selected = getTagSelectedUnionBranch(branches, value);
		for (const branch of branches) {
			const norm = normalizeOptionalNullsForSchema(
				branch,
				value,
				isRoot,
				root,
				insideContent,
				speculativeUnion || selected !== branch,
			);
			if (!norm.changed) continue;
			const ctx: ValidationContext = {
				kind: "json",
				json: branch,
				root,
				union: s,
				unionBranches: branches,
				speculativeUnion,
			};
			const res = validateContext(ctx, norm.value);
			if (res.success && isJsonSchemaValueValid(branch, norm.value, root)) return norm;
			const repaired = runCoercionPasses(ctx, norm.value, res, isRoot, insideContent);
			if (repaired.result.success && isJsonSchemaValueValid(branch, repaired.args, root)) {
				return { value: repaired.args, changed: true };
			}
		}
	}

	if (Array.isArray(s.allOf)) {
		const allOf = normalizeAllOf(s.allOf, value, (b, cur) =>
			normalizeOptionalNullsForSchema(b, cur, isRoot, root, insideContent, speculativeUnion),
		);
		if (allOf.changed) return allOf;
	}
	if (Array.isArray(value)) {
		const items = s.items;
		if (!items || typeof items !== "object" || Array.isArray(items)) return unchanged(value);
		return normalizeArrayItems(value, item =>
			normalizeOptionalNullsForSchema(items, item, false, root, insideContent, speculativeUnion),
		);
	}
	if ((s.type === "number" || s.type === "integer") && typeof value === "string") {
		return tryParseNumberString(value, [s.type]);
	}
	if (s.type !== "object" || !isRecord(value) || !isRecord(s.properties)) return unchanged(value);

	const props = s.properties;
	const required = new Set(Array.isArray(s.required) ? (s.required as string[]) : []);
	let changed = false;
	let next = value;

	for (const key in props) {
		if (!Object.hasOwn(props, key) || !(key in next)) continue;
		const propSchema = props[key];
		const cur = next[key];
		const isNullish =
			cur === null ||
			(cur === "null" &&
				!(Object.hasOwn(CONTENT_CARRYING_KEYS, key) && isJsonSchemaValueValid(propSchema, cur, root)));
		const isInvalidEmpty = cur === "" && !required.has(key) && !isJsonSchemaValueValid(propSchema, cur, root);
		const isAcceptedNull = cur === null && isJsonSchemaValueValid(propSchema, null, root);

		if (((isNullish && !isAcceptedNull) || isInvalidEmpty) && !required.has(key)) {
			if (!changed) {
				next = { ...next };
				changed = true;
			}
			delete next[key];
			continue;
		}
		if (isAcceptedNull && !required.has(key)) continue;
		if (isNullish && isRecord(propSchema) && "default" in propSchema) {
			if (!changed) {
				next = { ...next };
				changed = true;
			}
			next[key] = structuredCloneJSON(propSchema.default);
			continue;
		}
		const norm = normalizeOptionalNullsForSchema(
			propSchema,
			cur,
			false,
			root,
			insideContent || Object.hasOwn(CONTENT_CARRYING_KEYS, key),
			speculativeUnion,
		);
		if (!norm.changed) continue;
		if (!changed) {
			next = { ...next };
			changed = true;
		}
		next[key] = norm.value;
	}

	if (!isRoot && !speculativeUnion && s.additionalProperties === false) {
		for (const key of Object.keys(next)) {
			if (Object.hasOwn(props, key) || (next[key] !== null && next[key] !== "null")) continue;
			if (!changed) {
				next = { ...next };
				changed = true;
			}
			delete next[key];
		}
	}
	return { value: next, changed };
}

function normalizeEnumStringWhitespace(
	schema: unknown,
	value: unknown,
	root: unknown = schema,
	refs: ReadonlySet<string> = new Set(),
): { value: unknown; changed: boolean } {
	if (value === null || value === undefined || schema === null || typeof schema !== "object") return unchanged(value);
	const s = schema as Record<string, unknown>;
	if (typeof s.$ref === "string") {
		if (refs.has(s.$ref)) return unchanged(value);
		const resolved = resolveLocalSchemaRef(root, s.$ref);
		return resolved === undefined
			? unchanged(value)
			: normalizeEnumStringWhitespace(resolved, value, root, new Set([...refs, s.$ref]));
	}
	for (const kw of ["anyOf", "oneOf"] as const) {
		const branches = s[kw];
		if (!Array.isArray(branches)) continue;
		if (branches.some(b => isJsonSchemaValueValid(b, value, root))) continue;
		for (const b of branches) {
			const norm = normalizeEnumStringWhitespace(b, value, root, refs);
			if (norm.changed && isJsonSchemaValueValid(b, norm.value, root)) return norm;
		}
	}
	if (Array.isArray(s.allOf)) {
		const allOf = normalizeAllOf(s.allOf, value, (b, cur) => normalizeEnumStringWhitespace(b, cur, root, refs));
		if (allOf.changed) return allOf;
	}
	if (typeof value === "string") {
		const trimmed = value.trim();
		if (trimmed !== value) {
			if (Array.isArray(s.enum) && !s.enum.includes(value) && s.enum.includes(trimmed))
				return { value: trimmed, changed: true };
			if (typeof s.const === "string" && trimmed === s.const) return { value: trimmed, changed: true };
		}
		return unchanged(value);
	}
	if (Array.isArray(value)) {
		const prefixItems = Array.isArray(s.prefixItems) ? s.prefixItems : [];
		const itemSchema = s.items && typeof s.items === "object" && !Array.isArray(s.items) ? s.items : undefined;
		return normalizeArrayItems(
			value,
			(item, i) => {
				const at = i < prefixItems.length ? prefixItems[i] : itemSchema;
				return at === undefined ? unchanged(item) : normalizeEnumStringWhitespace(at, item, root, refs);
			},
			itemSchema === undefined ? Math.min(value.length, prefixItems.length) : value.length,
		);
	}
	return isRecord(value) && isRecord(s.properties)
		? normalizeDeclaredProps(value, s.properties, (ps, cur) => normalizeEnumStringWhitespace(ps, cur, root, refs))
		: unchanged(value);
}

function trimIdentifierLeaf(input: unknown): unknown {
	if (typeof input === "string") {
		return TRAILING_LINE_TERMINATOR_RE.test(input) ? input.replace(TRAILING_LINE_TERMINATOR_RE, "") : input;
	}
	if (!Array.isArray(input)) return input;
	let next = input;
	for (let i = 0; i < input.length; i++) {
		const item = input[i];
		if (typeof item !== "string" || !TRAILING_LINE_TERMINATOR_RE.test(item)) continue;
		if (next === input) next = input.slice();
		next[i] = item.replace(TRAILING_LINE_TERMINATOR_RE, "");
	}
	return next;
}

function normalizeIdentifierStringWhitespace(
	value: unknown,
	insideContent = false,
): { value: unknown; changed: boolean } {
	if (insideContent) return unchanged(value);
	if (Array.isArray(value)) return normalizeArrayItems(value, item => normalizeIdentifierStringWhitespace(item));
	if (!isRecord(value)) return unchanged(value);
	let changed = false;
	let out = value;
	for (const key in value) {
		if (!Object.hasOwn(value, key) || Object.hasOwn(CONTENT_CARRYING_KEYS, key)) continue;
		const entry = value[key];
		let nextEntry = IDENTIFIER_STRING_KEYS.has(key) ? trimIdentifierLeaf(entry) : entry;
		const nested = normalizeIdentifierStringWhitespace(nextEntry);
		if (nested.changed) nextEntry = nested.value;
		if (nextEntry === entry) continue;
		if (!changed) {
			out = { ...value };
			changed = true;
		}
		out[key] = nextEntry;
	}
	return { value: out, changed };
}

function decodeDoubleEncodedKey(key: string): string | null {
	let current = key;
	let decoded: string | null = null;
	for (let depth = 0; depth < MAX_KEY_DECODE_DEPTH; depth++) {
		if (current.length < 2 || current[0] !== '"' || current[current.length - 1] !== '"') break;
		const parsed = tryParseJson(current);
		if (!parsed.ok || typeof parsed.value !== "string") break;
		current = parsed.value;
		decoded = current;
	}
	return decoded;
}

function normalizeDoubleEncodedKeys(value: unknown): { value: unknown; changed: boolean } {
	if (Array.isArray(value)) return normalizeArrayItems(value, item => normalizeDoubleEncodedKeys(item));
	if (!isRecord(value)) return unchanged(value);
	let changed = false;
	const out: Record<string, unknown> = {};
	for (const key in value) {
		if (!Object.hasOwn(value, key)) continue;
		const entry = value[key];
		const normChild = normalizeDoubleEncodedKeys(entry);
		const nextChild = normChild.changed ? normChild.value : entry;
		const decodedKey = decodeDoubleEncodedKey(key);
		const targetKey =
			decodedKey !== null &&
			decodedKey !== key &&
			!Object.hasOwn(value, decodedKey) &&
			!Object.hasOwn(out, decodedKey)
				? decodedKey
				: key;
		if (targetKey !== key || normChild.changed) changed = true;
		defineOwn(out, targetKey, nextChild);
	}
	return { value: changed ? out : value, changed };
}

const acceptsType = (schema: unknown, target: string): boolean => {
	if (!isRecord(schema)) return false;
	return schema.type === target || (Array.isArray(schema.type) && schema.type.includes(target));
};

function schemaAcceptsStringAndArray(schema: Record<string, unknown>): boolean {
	if (acceptsType(schema, "string") && acceptsType(schema, "array")) return true;
	for (const key of ["anyOf", "oneOf"] as const) {
		const branches = schema[key];
		if (!Array.isArray(branches)) continue;
		if (branches.some(b => acceptsType(b, "string")) && branches.some(b => acceptsType(b, "array"))) return true;
	}
	return false;
}

function normalizeStringEncodedArrayUnions(schema: unknown, value: unknown): { value: unknown; changed: boolean } {
	if (value === null || value === undefined || schema === null || typeof schema !== "object") return unchanged(value);
	const s = schema as Record<string, unknown>;
	if (typeof value === "string" && schemaAcceptsStringAndArray(s)) {
		const trimmed = value.trim();
		if (trimmed.startsWith("[")) {
			const parsed = tryParseJson(trimmed);
			if (parsed.ok && Array.isArray(parsed.value)) {
				const candidate = normalizeDoubleEncodedKeys(parsed.value).value as unknown[];
				const matches =
					(acceptsType(s, "array") && isJsonSchemaValueValid(s, candidate)) ||
					(["anyOf", "oneOf"] as const).some(
						k =>
							Array.isArray(s[k]) &&
							s[k].some(b => acceptsType(b, "array") && isJsonSchemaValueValid(b, candidate)),
					);
				if (matches) return { value: candidate, changed: true };
			}
		}
		return unchanged(value);
	}
	if (Array.isArray(value)) {
		return s.items && typeof s.items === "object" && !Array.isArray(s.items)
			? normalizeArrayItems(value, item => normalizeStringEncodedArrayUnions(s.items, item))
			: unchanged(value);
	}
	return s.type === "object" && isRecord(value) && isRecord(s.properties)
		? normalizeDeclaredProps(value, s.properties, normalizeStringEncodedArrayUnions)
		: unchanged(value);
}

function normalizeSingleStringField(schema: unknown, value: unknown): { value: unknown; changed: boolean } {
	if (!isRecord(schema) || schema.type !== "object" || !isRecord(schema.properties) || !isRecord(value)) {
		return unchanged(value);
	}
	const keys = Object.keys(schema.properties);
	if (keys.length !== 1) return unchanged(value);
	const key = keys[0];
	if (!Array.isArray(schema.required) || schema.required.length !== 1 || schema.required[0] !== key) {
		return unchanged(value);
	}
	const propSchema = schema.properties[key];
	if (!isRecord(propSchema) || propSchema.type !== "string" || value[key] !== undefined) return unchanged(value);
	let adopted: string | undefined;
	for (const candidate in value) {
		if (candidate === key || !Object.hasOwn(value, candidate) || typeof value[candidate] !== "string") continue;
		if (adopted !== undefined) return unchanged(value);
		adopted = candidate;
	}
	if (adopted === undefined) return unchanged(value);
	const next = { ...value, [key]: value[adopted] };
	delete next[adopted];
	return { value: next, changed: true };
}

interface FlattenedStep {
	kind: "prop" | "index";
	name?: string;
	index: number;
}

function parseFlattenedPath(key: string): FlattenedStep[] | null {
	const first = FLATTENED_IDENT_RE.exec(key);
	if (!first) return null;
	const steps: FlattenedStep[] = [{ kind: "prop", name: first[0], index: 0 }];
	let pos = first[0].length;
	let sawIndex = false;
	while (pos < key.length) {
		if (key[pos] === ".") {
			const m = FLATTENED_IDENT_RE.exec(key.slice(++pos));
			if (!m || m[0].length === 0) return null;
			steps.push({ kind: "prop", name: m[0], index: 0 });
			pos += m[0].length;
		} else if (key[pos] === "[") {
			const m = FLATTENED_INDEX_RE.exec(key.slice(pos));
			if (!m) return null;
			const index = Number(m[1]);
			if (!Number.isSafeInteger(index) || index < 0 || index > MAX_FLATTENED_INDEX) return null;
			steps.push({ kind: "index", index });
			sawIndex = true;
			pos += m[0].length;
		} else {
			return null;
		}
	}
	return sawIndex ? steps : null;
}

function buildFlattenedPath(root: Record<string, unknown>, steps: FlattenedStep[], value: unknown): boolean {
	let node: unknown = root;
	for (let i = 0; i < steps.length - 1; i++) {
		const step = steps[i];
		const nextIsArray = steps[i + 1].kind === "index";
		if (step.kind === "prop") {
			if (!isRecord(node)) return false;
			const has = Object.hasOwn(node, step.name!);
			const existing = has ? node[step.name!] : undefined;
			const child = has ? existing : nextIsArray ? [] : {};
			if (has && Array.isArray(existing) !== nextIsArray) return false;
			defineOwn(node, step.name!, child);
			node = child;
		} else {
			if (!Array.isArray(node)) return false;
			while (node.length <= step.index) node.push(undefined);
			let child = node[step.index];
			if (child === undefined) {
				child = nextIsArray ? [] : {};
				node[step.index] = child;
			} else if (typeof child !== "object" || child === null || Array.isArray(child) !== nextIsArray) {
				return false;
			}
			node = child;
		}
	}
	const last = steps[steps.length - 1];
	if (last.kind === "prop") {
		if (!isRecord(node)) return false;
		defineOwn(node, last.name!, value);
	} else {
		if (!Array.isArray(node)) return false;
		while (node.length <= last.index) node.push(undefined);
		node[last.index] = value;
	}
	return true;
}

function normalizeFlattenedArrayProperties(value: unknown): { value: unknown; changed: boolean } {
	if (!isRecord(value)) return unchanged(value);
	const out: Record<string, unknown> = {};
	let changed = false;
	for (const key in value) {
		if (!Object.hasOwn(value, key)) continue;
		const entry = value[key];
		const steps = parseFlattenedPath(key);
		if (!steps) {
			if (Object.hasOwn(out, key)) return unchanged(value);
			defineOwn(out, key, entry);
			continue;
		}
		if (entry === undefined) continue;
		if (!buildFlattenedPath(out, steps, entry)) return unchanged(value);
		changed = true;
	}
	return { value: changed ? out : value, changed };
}

interface FlatIssue {
	keyword: "type" | "unrecognized" | "other";
	instancePath: string;
	expectedTypes: string[];
	unionBranch: boolean;
}

function coerceArgsFromIssues(
	args: unknown,
	issues: FlatIssue[],
	droppedRootKeys?: Map<string, unknown>,
	keepUnknownKeys = false,
): { value: unknown; changed: boolean } {
	if (issues.length === 0) return unchanged(args);
	let changed = false;
	let owned = false;
	let nextArgs = args;
	for (const issue of issues) {
		if (issue.keyword === "unrecognized") {
			if (issue.unionBranch || keepUnknownKeys) continue;
			if (droppedRootKeys) {
				const segs = decodeJsonPointer(issue.instancePath);
				const dropped = segs.length === 1 ? getValueAtPointer(nextArgs, issue.instancePath) : undefined;
				if (dropped !== undefined) droppedRootKeys.set(segs[0]!, dropped);
			}
			const prev = nextArgs;
			nextArgs = deleteValueAtPointer(nextArgs, issue.instancePath);
			if (nextArgs !== prev) changed = true;
			continue;
		}
		if (issue.keyword !== "type" || issue.expectedTypes.length === 0) continue;
		const cur = getValueAtPointer(nextArgs, issue.instancePath);
		const res = tryCoerceForExpectedTypes(cur, issue.expectedTypes, !keepUnknownKeys);
		let coerced = res.changed ? res.value : undefined;
		if (
			coerced === undefined &&
			issue.expectedTypes.includes("array") &&
			!issue.unionBranch &&
			cur !== undefined &&
			!Array.isArray(cur)
		) {
			const obj = typeof cur === "string" ? tryParseJsonForTypes(cur, ["object"]) : unchanged(cur);
			if (obj.changed || !looksLikeJsonContainerString(cur)) coerced = [obj.changed ? obj.value : cur];
		}
		if (coerced === undefined) continue;
		if (!owned) {
			nextArgs = structuredCloneJSON(nextArgs);
			owned = true;
			changed = true;
		}
		nextArgs = setValueAtPointer(nextArgs, issue.instancePath, coerced);
	}
	return { value: changed ? nextArgs : args, changed };
}

type ValidationContext =
	| { kind: "arktype"; ark: Type; json: Record<string, unknown> }
	| {
			kind: "json";
			json: Record<string, unknown>;
			root?: unknown;
			union?: Record<string, unknown>;
			unionBranches?: readonly unknown[];
			speculativeUnion?: boolean;
	  };

const kValidationContext = Symbol("ai.validationContext");
function getValidationContext(tool: Tool): ValidationContext {
	return stamp(tool.parameters as object, kValidationContext, params =>
		isArkSchema(params)
			? { kind: "arktype", ark: params, json: arkToWireSchema(params) }
			: { kind: "json", json: upgradeJsonSchemaTo202012(params) as Record<string, unknown> },
	);
}

type ContextValidationResult =
	| { success: true; value: unknown }
	| { success: false; flatIssues: FlatIssue[]; messages: string[] };

const formatIssuePath = (path: ReadonlyArray<PropertyKey>): string =>
	path.length === 0 ? "root" : path.map(String).join("/");

function flattenIssues(issues: ReadonlyArray<JsonSchemaValidationIssue>, speculativeUnion = false): FlatIssue[] {
	return issues.map(issue => ({
		keyword: issue.keyword === "additionalProperties" ? "unrecognized" : issue.keyword === "type" ? "type" : "other",
		instancePath: pathToPointer(issue.path),
		expectedTypes: issue.keyword === "additionalProperties" ? [] : (issue.expectedTypes ?? []),
		unionBranch: speculativeUnion || issue.fromUnionBranch === true,
	}));
}

function validateContext(ctx: ValidationContext, value: unknown): ContextValidationResult {
	if (ctx.kind === "arktype") {
		const out = ctx.ark(value);
		if (!(out instanceof type.errors)) {
			return { success: true, value: isRecord(value) && isRecord(out) ? { ...value, ...out } : out };
		}
		const jr = validateJsonSchemaValue(ctx.json, value);
		return {
			success: false,
			flatIssues: jr.success ? [] : flattenIssues(jr.issues),
			messages: out.map(e => `  - ${formatIssuePath(e.path)}: ${e.message}`),
		};
	}
	const result = validateJsonSchemaValue(ctx.union ?? ctx.json, value, ctx.root);
	if (result.success) return { success: true, value };
	return {
		success: false,
		flatIssues: flattenIssues(result.issues, ctx.speculativeUnion),
		messages: result.issues.map(issue => `  - ${formatIssuePath(issue.path)}: ${issue.message}`),
	};
}

function restoreDroppedRootKeys(value: unknown, dropped: ReadonlyMap<string, unknown> | undefined): unknown {
	if (!dropped || dropped.size === 0 || !isRecord(value)) return value;
	const out: Record<string, unknown> = { ...value };
	for (const [key, entry] of dropped) if (!Object.hasOwn(out, key)) defineOwn(out, key, entry);
	return out;
}

const skipSpillWs = (text: string, from: number): number => {
	while (from < text.length && " \n\t\r".includes(text[from]!)) from++;
	return from;
};

function isSpillPairStart(text: string, at: number): boolean {
	if (!text.startsWith(SPILL_KEY_OPEN, at)) return false;
	const keyStart = at + SPILL_KEY_OPEN.length;
	const keyEnd = text.indexOf(SPILL_KEY_CLOSE, keyStart);
	if (keyEnd === -1 || !SPILL_KEY_PATTERN.test(text.slice(keyStart, keyEnd))) return false;
	return text.startsWith(SPILL_VALUE_OPEN, skipSpillWs(text, keyEnd + SPILL_KEY_CLOSE.length));
}

function findSpillValueEnd(text: string, from: number): { end: number; next: number } {
	const close = text.indexOf(SPILL_VALUE_CLOSE, from);
	let wrong = text.indexOf(SPILL_KEY_CLOSE, from);
	let open = text.indexOf(SPILL_KEY_OPEN, from);
	while (true) {
		const candidates = [close, wrong, open].filter(i => i !== -1);
		if (candidates.length === 0) return { end: text.length, next: text.length };
		const at = Math.min(...candidates);
		if (at === close) return { end: at, next: at + SPILL_VALUE_CLOSE.length };
		if (at === wrong) {
			const follow = skipSpillWs(text, at + SPILL_KEY_CLOSE.length);
			if (
				follow >= text.length ||
				text.startsWith(SPILL_KEY_OPEN, follow) ||
				text.startsWith(SPILL_TOOL_CLOSE, follow)
			) {
				return { end: at, next: at + SPILL_KEY_CLOSE.length };
			}
			wrong = text.indexOf(SPILL_KEY_CLOSE, at + 1);
			continue;
		}
		if (isSpillPairStart(text, at)) {
			let end = at;
			while (end > from && " \n\t\r".includes(text[end - 1]!)) end--;
			return { end, next: at };
		}
		open = text.indexOf(SPILL_KEY_OPEN, at + 1);
	}
}

function parseSpilledPairs(text: string): [string, string][] | null {
	const pairs: [string, string][] = [];
	let at = skipSpillWs(text, 0);
	while (at < text.length) {
		if (text.startsWith(SPILL_TOOL_CLOSE, at)) {
			return skipSpillWs(text, at + SPILL_TOOL_CLOSE.length) >= text.length ? pairs : null;
		}
		if (!text.startsWith(SPILL_KEY_OPEN, at)) return null;
		const keyStart = at + SPILL_KEY_OPEN.length;
		const keyEnd = text.indexOf(SPILL_KEY_CLOSE, keyStart);
		if (keyEnd === -1) return null;
		const key = text.slice(keyStart, keyEnd);
		if (!SPILL_KEY_PATTERN.test(key)) return null;
		at = skipSpillWs(text, keyEnd + SPILL_KEY_CLOSE.length);
		if (!text.startsWith(SPILL_VALUE_OPEN, at)) return null;
		const { end, next } = findSpillValueEnd(text, at + SPILL_VALUE_OPEN.length);
		pairs.push([key, text.slice(at + SPILL_VALUE_OPEN.length, end)]);
		at = skipSpillWs(text, next);
	}
	return pairs;
}

function healInbandArgSpill(value: unknown): { value: unknown; changed: boolean } {
	if (!isRecord(value)) return unchanged(value);
	let changed = false;
	const out: Record<string, unknown> = { ...value };
	const recovered: [string, string][] = [];
	for (const key in value) {
		const entry = value[key];
		if (typeof entry !== "string" || (!entry.includes(SPILL_KEY_OPEN) && !entry.includes(SPILL_KEY_CLOSE))) continue;
		let wrong = entry.indexOf(SPILL_KEY_CLOSE);
		let open = entry.indexOf(SPILL_KEY_OPEN);
		let split: { head: string; pairs: [string, string][] } | null = null;
		while (wrong !== -1 || open !== -1) {
			if (wrong !== -1 && (open === -1 || wrong < open)) {
				const pairs = parseSpilledPairs(entry.slice(wrong + SPILL_KEY_CLOSE.length));
				if (pairs) {
					split = { head: entry.slice(0, wrong), pairs };
					break;
				}
				wrong = entry.indexOf(SPILL_KEY_CLOSE, wrong + 1);
				continue;
			}
			if (isSpillPairStart(entry, open)) {
				const pairs = parseSpilledPairs(entry.slice(open));
				if (pairs?.length) {
					split = { head: entry.slice(0, open).trimEnd(), pairs };
					break;
				}
			}
			open = entry.indexOf(SPILL_KEY_OPEN, open + 1);
		}
		if (!split) continue;
		out[key] = split.head;
		recovered.push(...split.pairs);
		changed = true;
	}
	if (!changed) return unchanged(value);
	for (const [key, entry] of recovered) if (!(key in out)) out[key] = entry;
	return { value: out, changed: true };
}

function applySchemaNormalizations(
	ctx: ValidationContext,
	initialArgs: unknown,
	isRoot: boolean,
	insideContent: boolean,
	initialPass: boolean,
): { value: unknown; changed: boolean } {
	const { json } = ctx;
	const root = ctx.kind === "json" ? (ctx.root ?? json) : json;
	let args = initialArgs;
	let changed = false;
	const apply = (step: { value: unknown; changed: boolean }): void => {
		if (step.changed) {
			args = step.value;
			changed = true;
		}
	};

	apply(normalizeDoubleEncodedKeys(args));
	if (initialPass) apply(normalizeFlattenedArrayProperties(args));
	const speculativeUnion =
		!initialPass &&
		ctx.kind === "json" &&
		(ctx.speculativeUnion === true ||
			(ctx.unionBranches !== undefined && getTagSelectedUnionBranch(ctx.unionBranches, args) !== json));
	apply(normalizeOptionalNullsForSchema(json, args, isRoot, root, insideContent, speculativeUnion));
	apply(normalizeEnumStringWhitespace(json, args, root));
	apply(normalizeIdentifierStringWhitespace(args, insideContent));
	apply(normalizeStringEncodedArrayUnions(json, args));
	apply(normalizeIdentifierStringWhitespace(args, insideContent));
	if (initialPass || (isRoot && !(ctx.kind === "json" && ctx.union))) apply(normalizeSingleStringField(json, args));
	return { value: args, changed };
}

function runCoercionPasses(
	ctx: ValidationContext,
	args: unknown,
	initial: ContextValidationResult,
	isRoot = true,
	insideContent = false,
	droppedRootKeys?: Map<string, unknown>,
	keepUnknownKeys = false,
): { args: unknown; result: ContextValidationResult; changed: boolean } {
	let current = args;
	let result = initial;
	let changed = false;
	for (let pass = 0; pass < MAX_COERCION_PASSES && !result.success; pass++) {
		const coercion = coerceArgsFromIssues(current, result.flatIssues, droppedRootKeys, keepUnknownKeys);
		const norm = applySchemaNormalizations(ctx, coercion.value, isRoot, insideContent, false);
		if (!coercion.changed && !norm.changed) break;
		current = norm.value;
		changed = true;
		result = validateContext(ctx, current);
	}
	return { args: current, result, changed };
}

function truncateArgsForError(value: unknown): unknown {
	if (typeof value === "string") {
		return value.length <= MAX_ERROR_ARG_STRING_LENGTH
			? value
			: `${value.slice(0, MAX_ERROR_ARG_STRING_LENGTH)}… [truncated ${value.length - MAX_ERROR_ARG_STRING_LENGTH} chars]`;
	}
	if (Array.isArray(value)) return value.map(truncateArgsForError);
	if (value !== null && typeof value === "object") {
		const out: Record<string, unknown> = {};
		for (const key in value) {
			if (Object.hasOwn(value, key)) out[key] = truncateArgsForError((value as Record<string, unknown>)[key]);
		}
		return out;
	}
	return value;
}

/** Finds a tool by name and validates its call arguments. */
export function validateToolCall(tools: Tool[], toolCall: ToolCall): ToolCall["arguments"] {
	const tool = tools.find(t => t.name === toolCall.name);
	if (!tool) throw new AIError.ToolNotFoundError(toolCall.name);
	return validateToolArguments(tool, toolCall);
}

/** Options for {@link validateToolArguments}. */
export interface ValidateToolArgumentsOptions {
	/** Keep unknown root keys on the validated value for tools that own their refusal. */
	keepUnknownRootKeys?: boolean;
	/** Refuse lossy rewrites (unknown key deletion, container->string) so errors name the offending argument. */
	keepUnknownKeys?: boolean;
}

/** Validates tool call arguments against an ArkType or plain JSON Schema schema. */
export function validateToolArguments(
	tool: Tool,
	toolCall: ToolCall,
	options: ValidateToolArgumentsOptions = {},
): ToolCall["arguments"] {
	const originalArgs = toolCall.arguments;
	if (originalArgs && typeof originalArgs === "object" && "__parseError" in originalArgs) {
		throw new AIError.ValidationError(
			`Validation failed for tool "${toolCall.name}": Tool call arguments are not valid JSON.\nParse Error: ${originalArgs.__parseError}\nRaw JSON:\n${boundRawToolArguments(String(originalArgs.__rawJson ?? ""))}`,
		);
	}
	const ctx = getValidationContext(tool);
	const initial = applySchemaNormalizations(ctx, originalArgs, true, false, true);
	let normalizedArgs = initial.value;
	let changed = initial.changed;

	let result = validateContext(ctx, normalizedArgs);
	if (result.success) return result.value as ToolCall["arguments"];

	const droppedRootKeys = options.keepUnknownRootKeys ? new Map<string, unknown>() : undefined;
	const coercionOutcome = runCoercionPasses(
		ctx,
		normalizedArgs,
		result,
		true,
		false,
		droppedRootKeys,
		options.keepUnknownKeys,
	);
	normalizedArgs = coercionOutcome.args;
	changed ||= coercionOutcome.changed;
	result = coercionOutcome.result;
	if (result.success) return restoreDroppedRootKeys(result.value, droppedRootKeys) as ToolCall["arguments"];

	// Last resort: recover spilled in-band `<arg_key>`/`<arg_value>` syntax only after validation fails.
	const spillHeal = healInbandArgSpill(normalizedArgs);
	if (spillHeal.changed) {
		normalizedArgs = spillHeal.value;
		changed = true;
		result = validateContext(ctx, normalizedArgs);
		if (!result.success) {
			const healed = runCoercionPasses(
				ctx,
				normalizedArgs,
				result,
				true,
				false,
				droppedRootKeys,
				options.keepUnknownKeys,
			);
			normalizedArgs = healed.args;
			result = healed.result;
		}
		if (result.success) return restoreDroppedRootKeys(result.value, droppedRootKeys) as ToolCall["arguments"];
	}

	const errors = result.messages.join("\n") || "Unknown validation error";
	const receivedArgs = changed
		? { original: truncateArgsForError(originalArgs), normalized: truncateArgsForError(normalizedArgs) }
		: truncateArgsForError(originalArgs);
	throw new AIError.ValidationError(
		`Validation failed for tool "${toolCall.name}":\n${errors}\n\nReceived arguments:\n${JSON.stringify(receivedArgs, null, 2)}`,
	);
}
