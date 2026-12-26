import { authProviders } from "@lina-agent-runtime/catalog/compat/auth";
import { amazonBedrockTransport } from "./amazon-bedrock";
import { buildProviderDefinition, type ProviderTransport } from "./build";
import { cloudflareAiGatewayTransport } from "./cloudflare-ai-gateway";
import { kiroTransport } from "./kiro";
import { museCodeTransport } from "./muse-code";
import { snowflakeTransport } from "./snowflake";
import type { ProviderDefinition } from "./types";

const TRANSPORTS: Record<string, ProviderTransport> = {
	"amazon-bedrock": amazonBedrockTransport,
	"cloudflare-ai-gateway": cloudflareAiGatewayTransport,
	kiro: kiroTransport,
	"muse-code": museCodeTransport,
	snowflake: snowflakeTransport,
};

let cachedRegistry: readonly ProviderDefinition[] | undefined;
let cachedById: Record<string, ProviderDefinition> | undefined;

function loadRegistry(): readonly ProviderDefinition[] {
	if (!cachedRegistry) {
		cachedRegistry = authProviders().map(policy => buildProviderDefinition(policy, TRANSPORTS[policy.id]));
		cachedById = Object.fromEntries(cachedRegistry.map(p => [p.id, p]));
	}
	return cachedRegistry;
}

/**
 * Single per-provider list derived lazily from `@lina-agent-runtime/catalog`
 * `rules/auth/*.kdl`. The array Proxy defers catalog decoding until first access
 * while preserving array semantics (`Array.isArray`, `.length`, iteration).
 */
export const PROVIDER_REGISTRY: readonly ProviderDefinition[] = new Proxy([] as ProviderDefinition[], {
	get(_target, prop, receiver) {
		const list = loadRegistry();
		const value = Reflect.get(list, prop, receiver === PROVIDER_REGISTRY ? list : receiver);
		return typeof value === "function" ? value.bind(list) : value;
	},
	has(_target, prop) {
		return prop in loadRegistry();
	},
	ownKeys() {
		return Reflect.ownKeys(loadRegistry());
	},
	getOwnPropertyDescriptor(_target, prop) {
		return Reflect.getOwnPropertyDescriptor(loadRegistry(), prop);
	},
});

export function getProviderDefinition(id: string): ProviderDefinition | undefined {
	if (!cachedById) loadRegistry();
	return cachedById![id];
}
