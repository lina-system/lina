/**
 * Projects one compiled auth policy (`rules/auth/<id>.kdl`) plus the
 * provider's optional TypeScript transport hooks into the
 * {@link ProviderDefinition} the rest of `@lina-agent-runtime/ai` consumes.
 */
import type { CompiledAuthProvider } from "@lina-agent-runtime/catalog/compat/types";
import { $pickenv } from "@lina-agent-runtime/utils";
import * as AIError from "../error";
import { loadSignOutHook } from "./engine/common";
import { HOOKS } from "./hooks";
import type { SignOutOptions } from "./hooks/types";
import type { OAuthCredentials } from "./oauth/types";
import type { KeyResolver, ProviderDefinition } from "./types";

/** Request/model shaping a provider implements in TypeScript beside its KDL auth policy. */
export type ProviderTransport = Pick<
	ProviderDefinition,
	"prepareModel" | "prepareRequest" | "mapSimpleOptions" | "prepareModelDiscovery" | "getApiKey"
>;

function envResolver(env: CompiledAuthProvider["env"]): KeyResolver | undefined {
	if (!env) return undefined;
	if ("hook" in env) {
		const hook = HOOKS.env[env.hook];
		if (!hook) throw new AIError.ConfigurationError(`auth rules reference unknown env hook "${env.hook}"`);
		return hook;
	}
	return env.vars.length === 1 ? env.vars[0] : () => $pickenv(...env.vars);
}

/**
 * Materializes the registry definition for one compiled policy. LINA reaches models only
 * through its gateway, so no definition carries a login or a token refresh (#98).
 */
export function buildProviderDefinition(
	policy: CompiledAuthProvider,
	transport?: ProviderTransport,
): ProviderDefinition {
	const envKeys = envResolver(policy.env);
	const signOutHook = policy.signOut?.hook;
	return {
		id: policy.id,
		name: policy.name,
		...transport,
		...(envKeys !== undefined ? { envKeys } : {}),
		...(policy.allowsMissingApiKey !== undefined ? { allowsMissingApiKey: policy.allowsMissingApiKey } : {}),
		...(policy.nativeAuthApis !== undefined ? { nativeAuthApis: policy.nativeAuthApis } : {}),
		...(policy.available !== undefined ? { available: policy.available } : {}),
		...(policy.showInLoginList !== undefined ? { showInLoginList: policy.showInLoginList } : {}),
		...(policy.storeAs !== undefined ? { storeCredentialsAs: policy.storeAs } : {}),
		...(policy.callbackPort !== undefined ? { callbackPort: policy.callbackPort } : {}),
		...(policy.pasteCode ? { pasteCodeFlow: true } : {}),
		...(signOutHook
			? {
					signOut: async (credentials: OAuthCredentials, options: SignOutOptions) =>
						(await loadSignOutHook(signOutHook))(credentials, options),
				}
			: {}),
	};
}
