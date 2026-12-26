/**
 * Typed accessors over the compiled catalog-provider entries
 * (`rules/providers/<id>.kdl`): default model, env keys, discovery flags, and
 * authored seed rows. `provider-models/descriptors.ts` pairs these with the
 * per-provider model-manager factories; the generator bundles seed rows per
 * each entry's `bundle` policy.
 */
import rules from "./rules.json";
import type { Api, ModelSpec } from "../types";
import type { CompiledProvider, EndpointKind } from "./types";

const EMPTY: readonly ModelSpec<Api>[] = [];

/** Every catalog provider entry keyed by id (sorted). */
export function providerEntries(): Readonly<Record<string, CompiledProvider>> {
	return rules.providers;
}

/** One provider's catalog entry, or `undefined` for ids without one. */
export function providerEntry(provider: string): CompiledProvider | undefined {
	return Object.hasOwn(rules.providers, provider) ? rules.providers[provider] : undefined;
}

/**
 * Provider ids declared as endpoint types (`endpoint-type` in
 * `providers/<id>.kdl`), keyed by id (sorted): the engines and gateways a
 * custom provider may name with models.yml `type`.
 */
export function endpointTypes(): Readonly<Record<string, EndpointKind>> {
	return rules.endpointTypes;
}

/** Engine names that share an endpoint type's wire, mapped to that type (`alias` under `endpoint-type`). */
export function endpointTypeAliases(): Readonly<Record<string, string>> {
	return rules.endpointTypeAliases;
}

/** The provider's own managed API base URL when its compiled entry declares one (`base-url` in `providers/<id>.kdl`). */
export function providerBaseUrl(provider: string): string | undefined {
	return providerEntry(provider)?.baseUrl;
}

/**
 * The authored seed rows for one provider (empty when it has none). Rows are
 * the compiled JSON verbatim; callers that mutate must copy.
 */
export function seedModels<TApi extends Api = Api>(provider: string): readonly ModelSpec<TApi>[] {
	// Compile-time validated JSON; the only untyped edge is `thinking`/`compat`
	// arriving as resolved-key records rather than the spec interfaces.
	return (providerEntry(provider)?.seed?.models ?? EMPTY) as unknown as readonly ModelSpec<TApi>[];
}
