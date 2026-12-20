import type { CacheEvidence, TokenField } from "@lina-agent-runtime/catalog/types";

export function tokenCount(value: unknown): value is number {
	return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export function reportedCounts(counts: Record<TokenField, unknown>, previous: readonly TokenField[] = []) {
	const fields: TokenField[] = ["input", "output", "cache_read", "cache_write"];
	const provided = fields.filter(field => tokenCount(counts[field]) || previous.includes(field));
	return { provided, measured: provided.length > 0 };
}

export function reportedCache(raw: unknown): CacheEvidence | undefined {
	if (typeof raw !== "object" || raw === null) return undefined;
	const fields = raw as Record<string, unknown>;
	const { provider, eligible_prefix_tokens, new_suffix_write_tokens, write_micro_usd_per_mtok, expires_at } = fields;
	const cache: CacheEvidence = {};
	if (typeof provider === "string" && provider.length > 0) cache.provider = provider;
	if (tokenCount(eligible_prefix_tokens)) cache.eligiblePrefixTokens = eligible_prefix_tokens;
	if (tokenCount(new_suffix_write_tokens)) cache.newSuffixWriteTokens = new_suffix_write_tokens;
	if (tokenCount(write_micro_usd_per_mtok)) cache.writeMicroUsdPerMtok = write_micro_usd_per_mtok;
	const expiresAt = typeof expires_at === "string" ? Date.parse(expires_at) : Number.NaN;
	// The core reads epoch milliseconds as an unsigned count: an instant before 1970 is no evidence.
	if (tokenCount(expiresAt)) cache.expiresAt = expiresAt;
	return Object.keys(cache).length > 0 ? cache : undefined;
}
