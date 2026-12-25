/**
 * omptype — ArkType-compatible schema validation with a lazy JIT runtime.
 *
 * ArkType-compatible `type()`/`Type`, keyword modules, recursive scopes,
 * composition and morph APIs, structured errors, input/output inference, and
 * JSON Schema emission.
 */
export * from "./errors";
export * from "./from-json-schema";
export type * from "./infer";
export * from "./ir";
export type { JsonSchemaOptions } from "./json-schema";
export * from "./local-ref";
export * from "./type";

import type { IR } from "./ir";
import type * as JsonSchemaMod from "./json-schema";
import type { JsonSchemaOptions } from "./json-schema";

/** Lazily load and run `irToJsonSchema` so plain `type()` imports skip JSON Schema emission code. */
export function irToJsonSchema(ir: IR, options?: JsonSchemaOptions): Record<string, unknown> {
	const mod = require("./json-schema") as typeof JsonSchemaMod;
	return mod.irToJsonSchema(ir, options);
}
