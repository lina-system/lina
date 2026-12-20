import type { Api, ModelSpec, Provider } from "@lina-agent-runtime/catalog/types";
import { TempDir } from "@lina-agent-runtime/utils";

export function fixtureModel<T extends Api>(
	id: string,
	api: T,
	provider: Provider,
	overrides: Partial<ModelSpec<T>> = {},
): ModelSpec<T> {
	return {
		id,
		name: id,
		api,
		provider,
		baseUrl: "https://example.com/v1",
		reasoning: true,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 128_000,
		maxTokens: 16_384,
		...overrides,
	} as ModelSpec<T>;
}

export async function withTempDir(run: (dir: string) => Promise<void>): Promise<void> {
	await using temp = await TempDir.create("@catalog-test-");
	await run(temp.path());
}
