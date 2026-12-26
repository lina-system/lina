import type { Provider } from "../types";
import type { CredentialRankingStrategy, UsageProvider } from "../usage";
import { claudeRankingStrategy } from "./claude";
import { opencodeGoRankingStrategy, opencodeGoUsageProvider } from "./opencode-go";
import { syntheticUsageProvider } from "./synthetic";

/** Resolves the usage-based ranking strategy for a provider. */
export type RankingStrategyResolver = (provider: Provider) => CredentialRankingStrategy | undefined;

let cachedProviders: readonly UsageProvider[] | undefined;
let cachedProviderMap: Map<Provider, UsageProvider> | undefined;
let cachedStrategies: Map<Provider, CredentialRankingStrategy> | undefined;

/** Built-in usage providers, constructed lazily on first query. */
export function defaultUsageProviders(): readonly UsageProvider[] {
	cachedProviders ??= [opencodeGoUsageProvider, syntheticUsageProvider];
	return cachedProviders;
}

/** Built-in usage provider for `provider`. */
export function defaultUsageProvider(provider: Provider): UsageProvider | undefined {
	cachedProviderMap ??= new Map(defaultUsageProviders().map(entry => [entry.id, entry]));
	return cachedProviderMap.get(provider);
}

/** Built-in ranking strategy for `provider`. */
export function defaultRankingStrategy(provider: Provider): CredentialRankingStrategy | undefined {
	cachedStrategies ??= new Map<Provider, CredentialRankingStrategy>([
		["anthropic", claudeRankingStrategy],
		["opencode-go", opencodeGoRankingStrategy],
	]);
	return cachedStrategies.get(provider);
}
