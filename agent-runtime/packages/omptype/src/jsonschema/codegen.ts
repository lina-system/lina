/**
 * Validator generator for planned JSON Schemas.
 *
 * Delegates directly to the single-pass plan interpreter (`interpret.ts`),
 * keeping execution CSP-safe with zero codegen duplication.
 */
import { validate } from "./interpret";
import type { Plan } from "./plan";

/** Return an allocation-free boolean validator for `plan`. */
export function generate(plan: Plan): ((value: unknown) => value is unknown) | undefined {
	return (value: unknown): value is unknown => validate(plan, value);
}
