/**
 * Environment-variable API key fallbacks.
 *
 * Lives outside `stream.ts` so auth code (AuthStorage, credential cascade,
 * usage) can resolve env keys without importing the whole provider stack.
 */
import { providerEntries } from "@lina-agent-runtime/catalog/compat/providers";
import { UNREGISTERED_PROVIDERS } from "@lina-agent-runtime/catalog/compat/unregistered-providers";
import { $env, $pickenv } from "@lina-agent-runtime/utils";
import { PROVIDER_REGISTRY } from "./registry";

type KeyResolver = string | (() => string | undefined);

const LEGACY_ENV_KEYS: Record<string, KeyResolver> = {
	"azure-openai-responses": "AZURE_OPENAI_API_KEY",
	jina: "JINA_API_KEY",
	brave: "BRAVE_API_KEY",
	tinyfish: "TINYFISH_API_KEY",
	keenable: "KEENABLE_API_KEY",
	sofya: "SOFYA_API_KEY",
	firecrawl: "FIRECRAWL_API_KEY",
};

let cachedServiceProviderMap: Record<string, KeyResolver> | undefined;

function getServiceProviderMap(): Record<string, KeyResolver> {
	if (cachedServiceProviderMap) return cachedServiceProviderMap;
	const catalogEnvKeys = Object.values(providerEntries()).flatMap(provider => {
		const envVars = provider.envVars;
		if (!envVars || envVars.length === 0 || UNREGISTERED_PROVIDERS.has(provider.id)) return [];
		const resolver: KeyResolver = envVars.length === 1 ? envVars[0] : () => $pickenv(...envVars);
		return [[provider.id, resolver] as [string, KeyResolver]];
	});
	cachedServiceProviderMap = {
		...Object.fromEntries(catalogEnvKeys),
		...Object.fromEntries(
			PROVIDER_REGISTRY.flatMap(provider =>
				provider.envKeys != null ? [[provider.id, provider.envKeys] as [string, KeyResolver]] : [],
			),
		),
		...LEGACY_ENV_KEYS,
	};
	return cachedServiceProviderMap;
}

/** Get API key for provider from known environment variables, e.g. OPENAI_API_KEY. */
export function getEnvApiKey(provider: string): string | undefined {
	const map = getServiceProviderMap();
	const resolver = Object.hasOwn(map, provider) ? map[provider] : undefined;
	if (typeof resolver === "string") {
		return $env[resolver];
	}
	return resolver?.();
}

/** Name of the single env var backing `getEnvApiKey` for a provider, if static. */
export function getEnvApiKeyName(provider: string): string | undefined {
	const map = getServiceProviderMap();
	const resolver = Object.hasOwn(map, provider) ? map[provider] : undefined;
	return typeof resolver === "string" ? resolver : undefined;
}

/** Enumerate every provider that has an env-var fallback for `getEnvApiKey`. */
export function listProvidersWithEnvKey(): string[] {
	return Object.keys(getServiceProviderMap());
}
