import type { AuthStorage, FetchImpl } from "@lina-agent-runtime/ai";
import { ModelRegistry } from "@lina-agent-runtime/coding-agent/config/model-registry";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import type { ToolSession } from "@lina-agent-runtime/coding-agent/tools";

export function toolSession(cwd: string, overrides: Partial<ToolSession> = {}): ToolSession {
	return {
		cwd,
		hasUI: false,
		getSessionFile: () => null,
		getSessionSpawns: () => null,
		settings: overrides.settings ?? Settings.isolated(),
		...overrides,
	};
}

interface ResultBlocks {
	content: ReadonlyArray<{ type: string; text?: string }>;
}

export function resultText(result: ResultBlocks): string {
	return result.content
		.filter(block => block.type === "text" && typeof block.text === "string")
		.map(block => block.text)
		.join("\n");
}

export function searchFixture(provider: string, authStorage: AuthStorage) {
	const modelRegistry = new ModelRegistry(authStorage);
	const model = modelRegistry.find("web", provider);
	if (!model) throw new Error(`Expected bundled web/${provider} model`);
	return (query: string) => ({ query, authStorage, model, modelRegistry, systemPrompt: `${provider} test prompt` });
}

export interface SearchRequest {
	url: string;
	headers: Headers;
	body: Record<string, unknown>;
}

export function captureJson(captured: SearchRequest[], reply: () => Response): FetchImpl {
	return async (input, init) => {
		captured.push({
			url: input instanceof Request ? input.url : String(input),
			headers: new Headers(init?.headers),
			body: JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>,
		});
		return reply();
	};
}
