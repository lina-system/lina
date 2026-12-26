/**
 * Render a JSON Schema as a simplified TypeScript type for model/human display.
 */
import { isJsonObject } from "./types";

export interface JsonSchemaToTsOptions {
	readonly indent?: string;
	readonly comments?: boolean;
	readonly style?: "default" | "harmony";
}

interface Ctx {
	readonly indent: string;
	readonly comments: boolean;
	readonly harmony: boolean;
	readonly defs: Record<string, unknown> | undefined;
	readonly seen: Set<unknown>;
}

const SAFE_KEY = /^[A-Za-z_$][A-Za-z0-9_$]*$/;
const LOCAL_REF = /^#\/(?:\$defs|definitions)\/(.+)$/;
const INLINE_ARRAY_LIMIT = 40;

const literal = (v: unknown): string =>
	typeof v === "string" || typeof v === "number" || typeof v === "boolean" || v === null
		? JSON.stringify(v)
		: (JSON.stringify(v) ?? "unknown");

const joinUnion = (parts: readonly string[]): string => {
	const unique = [...new Set(parts)];
	return unique.length > 0 ? unique.join(" | ") : "never";
};

function emitDescription(lines: string[], description: string, ctx: Ctx, pad: string): void {
	if (ctx.harmony) {
		for (const line of description.split("\n")) lines.push(`${pad}// ${line}`.trimEnd());
		return;
	}
	// Avoid closing the JSDoc block prematurely on embedded `*/`.
	const safe = description.replace(/\*\//g, "* /");
	if (!safe.includes("\n")) {
		lines.push(`${pad}/** ${safe} */`);
		return;
	}
	lines.push(`${pad}/**`, ...safe.split("\n").map(line => `${pad} * ${line}`), `${pad} */`);
}

function convertArray(node: Record<string, unknown>, ctx: Ctx, pad: string): string {
	if (Array.isArray(node.prefixItems)) {
		return `[${node.prefixItems.map(item => convert(item, ctx, pad)).join(", ")}]`;
	}
	if (node.items === undefined || node.items === true) return "unknown[]";
	if (node.items === false) return "never[]";
	const inner = convert(node.items, ctx, pad);
	return inner.includes("\n") || inner.includes(" | ") || inner.length > INLINE_ARRAY_LIMIT
		? `Array<${inner}>`
		: `${inner}[]`;
}

function convertObject(node: Record<string, unknown>, ctx: Ctx, pad: string): string {
	const properties = isJsonObject(node.properties) ? node.properties : undefined;
	const additional = node.additionalProperties;
	const childPad = pad + ctx.indent;
	const delimiter = ctx.harmony ? "," : ";";
	const body: string[] = [];

	if (properties) {
		const required = new Set(
			Array.isArray(node.required) ? node.required.filter((k): k is string => typeof k === "string") : [],
		);
		for (const key in properties) {
			const value = properties[key];
			if (
				ctx.comments &&
				isJsonObject(value) &&
				typeof value.description === "string" &&
				value.description.length > 0
			) {
				emitDescription(body, value.description, ctx, childPad);
			}
			const name = SAFE_KEY.test(key) ? key : JSON.stringify(key);
			body.push(`${childPad}${name}${required.has(key) ? "" : "?"}: ${convert(value, ctx, childPad)}${delimiter}`);
		}
	}
	if (body.length === 0) {
		if (isJsonObject(additional)) return `Record<string, ${convert(additional, ctx, pad)}>`;
		return additional === true ? "Record<string, unknown>" : "{}";
	}
	if (isJsonObject(additional)) {
		body.push(`${childPad}[key: string]: ${convert(additional, ctx, childPad)}${delimiter}`);
	}
	return `{\n${body.join("\n")}\n${pad}}`;
}

function convertType(type: string, node: Record<string, unknown>, ctx: Ctx, pad: string): string {
	switch (type) {
		case "string":
		case "boolean":
		case "null":
			return type;
		case "integer":
		case "number":
			return "number";
		case "array":
			return convertArray(node, ctx, pad);
		case "object":
			return convertObject(node, ctx, pad);
		default:
			return "unknown";
	}
}

function convert(node: unknown, ctx: Ctx, pad: string): string {
	if (node === true) return "unknown";
	if (node === false) return "never";
	if (!isJsonObject(node)) return "unknown";
	if (typeof node.$ref === "string") {
		const match = LOCAL_REF.exec(node.$ref);
		const resolved = match && ctx.defs ? ctx.defs[match[1]] : undefined;
		if (isJsonObject(resolved) && !ctx.seen.has(resolved)) {
			ctx.seen.add(resolved);
			const out = convert(resolved, ctx, pad);
			ctx.seen.delete(resolved);
			return out;
		}
		return node.$ref.slice(node.$ref.lastIndexOf("/") + 1);
	}
	if ("const" in node) return literal(node.const);
	if (Array.isArray(node.enum)) return node.enum.length > 0 ? joinUnion(node.enum.map(literal)) : "never";
	const union = Array.isArray(node.anyOf) ? node.anyOf : Array.isArray(node.oneOf) ? node.oneOf : undefined;
	if (union) return joinUnion(union.map(v => convert(v, ctx, pad)));
	if (Array.isArray(node.allOf)) return node.allOf.map(v => convert(v, ctx, pad)).join(" & ");
	if (Array.isArray(node.type)) return joinUnion(node.type.map(e => convertType(String(e), node, ctx, pad)));
	return typeof node.type === "string" ? convertType(node.type, node, ctx, pad) : "unknown";
}

export function jsonSchemaToTypeScript(schema: unknown, options?: JsonSchemaToTsOptions): string {
	let defs: Record<string, unknown> | undefined;
	if (isJsonObject(schema)) {
		for (const key of ["definitions", "$defs"] as const) {
			if (isJsonObject(schema[key])) Object.assign((defs ??= {}), schema[key]);
		}
	}
	const harmony = options?.style === "harmony";
	return convert(
		schema,
		{
			indent: options?.indent ?? (harmony ? "" : "  "),
			comments: options?.comments ?? true,
			harmony,
			defs,
			seen: new Set(),
		},
		"",
	);
}
