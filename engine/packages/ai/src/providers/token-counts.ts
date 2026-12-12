import type { TokenField } from "@oh-my-pi/pi-catalog/types";

export function tokenCount(value: unknown): value is number {
	return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export function reportedCounts(counts: Record<TokenField, unknown>, previous: readonly TokenField[] = []) {
	const fields: TokenField[] = ["input", "output", "cache_read", "cache_write"];
	const provided = fields.filter(field => tokenCount(counts[field]) || previous.includes(field));
	return { provided, measured: provided.length > 0 };
}
