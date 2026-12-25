import type { IR, PropIR } from "./ir";
import { subschemaKind } from "./jsonschema/subschema-keywords";

export interface JsonSchemaOptions {
	description?: string;
	target?: string;
	dialect?: string | null;
	io?: "input" | "output";
	fallback?: (context: { base: Record<string, unknown> }) => unknown;
}

type JsonSchema = Record<string, unknown>;
type LiteralIR = Extract<IR, { k: "lit" }>;
interface EmitCtx {
	options?: JsonSchemaOptions;
	defs: Map<string, JsonSchema>;
	refs: Map<() => IR, string>;
}

/** Emit the requested JSON Schema dialect represented by an IR tree. */
export function irToJsonSchema(ir: IR, options?: JsonSchemaOptions): JsonSchema {
	const ctx: EmitCtx = { options, defs: new Map(), refs: new Map() };
	let schema = emit(ir, ctx);
	if (ctx.defs.size > 0) schema.$defs = Object.fromEntries(ctx.defs);
	if (options?.target === "draft-07") schema = toDraft7(schema);
	const target = options?.target;
	const defaultDialect =
		target === "draft-2020-12"
			? "https://json-schema.org/draft/2020-12/schema"
			: target === "draft-07"
				? "http://json-schema.org/draft-07/schema#"
				: target?.startsWith("http://") || target?.startsWith("https://")
					? target
					: undefined;
	const dialect = options?.dialect === null ? undefined : (options?.dialect ?? defaultDialect);
	if (dialect !== undefined) schema.$schema = dialect;
	if (options?.description !== undefined) schema.description = options.description;
	return schema;
}

function fallback(schema: JsonSchema, ctx: EmitCtx): JsonSchema {
	const rep = ctx.options?.fallback?.({ base: schema });
	return rep === true
		? {}
		: rep === false
			? { not: {} }
			: typeof rep === "object" && rep !== null
				? (rep as JsonSchema)
				: schema;
}

const isObj = (v: unknown): v is JsonSchema => typeof v === "object" && v !== null && !Array.isArray(v);
const toDraft7Sub = (v: unknown): unknown => (isObj(v) ? toDraft7(v) : v);

function toDraft7(schema: JsonSchema): JsonSchema {
	const out: JsonSchema = {};
	for (const [k, v] of Object.entries(schema)) {
		const kind = subschemaKind(k);
		if (k === "$ref" && typeof v === "string") out.$ref = v.replace("#/$defs/", "#/definitions/");
		else if (k === "prefixItems" && Array.isArray(v)) out.items = v.map(toDraft7Sub);
		else if (k === "items" && Array.isArray(schema.prefixItems)) out.additionalItems = toDraft7Sub(v);
		else if (kind === "map" && isObj(v))
			out[k === "$defs" ? "definitions" : k] = Object.fromEntries(
				Object.entries(v).map(([n, c]) => [n, toDraft7Sub(c)]),
			);
		else if (kind === "schemas") out[k] = Array.isArray(v) ? v.map(toDraft7Sub) : toDraft7Sub(v);
		else out[k] = v;
	}
	return out;
}

function emit(ir: IR, ctx: EmitCtx): JsonSchema {
	let schema: JsonSchema;
	switch (ir.k) {
		case "unknown":
			schema = {};
			break;
		case "undefined":
		case "symbol":
			schema = fallback({}, ctx);
			break;
		case "null":
		case "boolean":
			schema = { type: ir.k };
			break;
		case "bigint":
			schema = { type: "integer" };
			break;
		case "never":
			schema = { not: {} };
			break;
		case "anyobject":
			schema = { type: "object" };
			break;
		case "string":
			schema = {
				type: "string",
				...(ir.min !== undefined ? { minLength: ir.min } : {}),
				...(ir.max !== undefined ? { maxLength: ir.max } : {}),
				...(ir.url ? { format: "uri" } : {}),
			};
			break;
		case "number":
			schema = {
				type: ir.int ? "integer" : "number",
				...(ir.min !== undefined ? { [ir.xmin ? "exclusiveMinimum" : "minimum"]: ir.min } : {}),
				...(ir.max !== undefined ? { [ir.xmax ? "exclusiveMaximum" : "maximum"]: ir.max } : {}),
				...(ir.divisor !== undefined ? { multipleOf: ir.divisor } : {}),
			};
			break;
		case "lit":
			schema = emitLiteral(ir.v);
			break;
		case "union":
			schema = emitUnion(ir.members, ctx);
			break;
		case "intersection":
			schema = { allOf: ir.members.map(m => emit(m, ctx)) };
			break;
		case "array":
			schema = {
				type: "array",
				items: emit(ir.el, ctx),
				...(ir.min !== undefined ? { minItems: ir.min } : {}),
				...(ir.max !== undefined ? { maxItems: ir.max } : {}),
			};
			break;
		case "tuple": {
			const prefixItems = ir.prefix.map(item => {
				const s = emit(item.val, ctx);
				if (item.hasDefault) s.default = item.defFactory && typeof item.def === "function" ? item.def() : item.def;
				return s;
			});
			const minItems = ir.prefix.reduce((n, item) => n + (item.opt || item.hasDefault ? 0 : 1), ir.postfix.length);
			schema = {
				type: "array",
				prefixItems,
				minItems,
				items: ir.variadic === undefined ? false : emit(ir.variadic, ctx),
			};
			break;
		}
		case "object":
			schema = emitObject(ir.props, ir.index, ir.extras, ctx);
			break;
		case "instance":
			schema = ir.ctor === Date ? { type: "string", format: "date-time" } : fallback({ type: "object" }, ctx);
			break;
		case "refine":
			schema = ir.json === undefined ? emit(ir.base, ctx) : Object.assign(emit(ir.base, ctx), ir.json);
			break;
		case "morph":
			schema = ctx.options?.io === "input" ? emit(ir.input, ctx) : fallback(emit(ir.out ?? ir.input, ctx), ctx);
			break;
		case "alias": {
			let name = ctx.refs.get(ir.resolve);
			if (name === undefined) {
				name = ir.name.replace(/[^\w.-]/g, "_");
				while ([...ctx.refs.values()].includes(name)) name = `${name}_`;
				ctx.refs.set(ir.resolve, name);
				ctx.defs.set(name, emit(ir.resolve(), ctx));
			}
			schema = { $ref: `#/$defs/${name}` };
			break;
		}
		case "sub":
			if (ctx.options?.io === "output" && ir.schema.opaqueOutput) schema = {};
			else if (ctx.options?.io === "output" && ir.schema.stepOut !== undefined)
				schema = emit(ir.schema.stepOut, ctx);
			else if (ctx.options?.io === "input") schema = emit(ir.schema.ir, ctx);
			else schema = ir.schema.hasSteps ? fallback(emit(ir.schema.ir, ctx), ctx) : emit(ir.schema.ir, ctx);
			if (ir.schema.ir.desc !== undefined) schema.description = ir.schema.ir.desc;
			else if (ir.schema.description !== undefined && ir.descAuto !== true)
				schema.description = ir.schema.description;
			break;
	}
	if (ir.desc !== undefined && ir.descAuto !== true) schema.description = ir.desc;
	return schema;
}

function emitLiteral(v: unknown): JsonSchema {
	if (v instanceof Date) return { type: "string", format: "date-time", const: v.toISOString() };
	if (isJsonValue(v)) return { const: v };
	const t = typeof v;
	return t === "string" || t === "number" || t === "boolean" || t === "object"
		? { type: t }
		: t === "bigint"
			? { type: "integer" }
			: {};
}

function emitUnion(members: IR[], ctx: EmitCtx): JsonSchema {
	const defined = members.filter(m => m.k !== "undefined");
	if (defined.length === 0) return {};
	if (defined.length === 1) return emit(defined[0], ctx);
	const collapsible = defined.filter(
		(m): m is LiteralIR => m.k === "lit" && isJsonValue(m.v) && (m.desc === undefined || m.descAuto === true),
	);
	if (collapsible.length === defined.length) return emitEnum(collapsible);
	if (collapsible.length < 2) return { anyOf: defined.map(m => emit(m, ctx)) };
	const collapsed = new Set<IR>(collapsible);
	return {
		anyOf: defined.flatMap(m =>
			m === collapsible[0] ? [emitEnum(collapsible)] : collapsed.has(m) ? [] : [emit(m, ctx)],
		),
	};
}

function emitEnum(literals: LiteralIR[]): JsonSchema {
	const values = literals.map(m => m.v);
	const first = values[0] === null ? "null" : typeof values[0];
	const sameType =
		(first === "null" || first === "string" || first === "number" || first === "boolean") &&
		values.every(v => (v === null ? "null" : typeof v) === first);
	return sameType ? { enum: values, type: first } : { enum: values };
}

function emitObject(
	props: PropIR[],
	index: IR | undefined,
	extras: "keep" | "reject" | "delete",
	ctx: EmitCtx,
): JsonSchema {
	const properties: Record<string, unknown> = {};
	const required: string[] = [];
	const filled = (p: PropIR): boolean => !p.opt && (ctx.options?.io === "output" || !p.hasDefault);
	// ArkType emits required properties first (each group in declaration order).
	for (const p of [...props.filter(filled), ...props.filter(p => !filled(p))]) {
		if (typeof p.key === "symbol") throw new TypeError("Cannot convert a symbol to a string");
		const key = String(p.key);
		const ps = emit(p.val, ctx);
		if (p.hasDefault) ps.default = p.defFactory ? (p.def as () => unknown)() : p.def;
		properties[key] = ps;
		if (filled(p)) required.push(key);
	}
	const schema: JsonSchema = { type: "object", properties };
	if (required.length > 0) schema.required = required;
	if (index !== undefined) schema.additionalProperties = emit(index, ctx);
	else if (extras === "reject") schema.additionalProperties = false;
	return schema;
}

function isJsonValue(value: unknown, seen = new Set<object>()): boolean {
	if (value === null || typeof value === "string" || typeof value === "boolean") return true;
	if (typeof value === "number") return Number.isFinite(value);
	if (typeof value !== "object" || seen.has(value)) return false;
	seen.add(value);
	const ok = Array.isArray(value)
		? value.every(item => isJsonValue(item, seen))
		: (Object.getPrototypeOf(value) === Object.prototype || Object.getPrototypeOf(value) === null) &&
			Object.keys(value).every(k => isJsonValue((value as Record<string, unknown>)[k], seen));
	seen.delete(value);
	return ok;
}
