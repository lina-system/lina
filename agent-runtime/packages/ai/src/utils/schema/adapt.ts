import { $flag } from "@lina-agent-runtime/utils";
import { upgradeJsonSchemaTo202012 } from "./draft";
import { tryEnforceStrictSchema } from "./normalize";

/**
 * Set when callers want to globally bypass OpenAI strict-mode enforcement
 * (e.g. for debugging a provider that misreports strict support).
 */
export const NO_STRICT = $flag("PI_NO_STRICT");

/**
 * Enforce OpenAI-style strict schema mode after upgrading to draft 2020-12.
 * Falls back to `{ strict: false, schema }` when unrepresentable.
 */
export function adaptSchemaForStrict(
	schema: Record<string, unknown>,
	strict: boolean,
): { schema: Record<string, unknown>; strict: boolean } {
	const upgraded = upgradeJsonSchemaTo202012(schema) as Record<string, unknown>;
	return strict ? tryEnforceStrictSchema(upgraded) : { schema: upgraded, strict: false };
}
