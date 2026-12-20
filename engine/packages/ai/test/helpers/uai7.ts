import {
	type OpenAICompletionsOptions,
	streamOpenAICompletions,
} from "@lina-agent-runtime/ai/providers/openai-completions";
import type { Api, Context, FetchImpl, Model, ModelSpec, UserMessage } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";

export function testModel<TApi extends Api>(
	spec: Pick<ModelSpec<TApi>, "id" | "api" | "provider"> & Partial<ModelSpec<TApi>>,
): Model<TApi> {
	return buildModel({
		name: spec.id,
		baseUrl: "",
		reasoning: false,
		input: ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: 200_000,
		maxTokens: 8_192,
		...spec,
	});
}

export function userMessage(content: UserMessage["content"], timestamp = 0): UserMessage {
	return { role: "user", content, timestamp };
}

interface CapturedRequest {
	url: string;
	method: string;
	headers: Headers;
	body?: RequestInit["body"];
}

export function captureRequests(reply: (request: CapturedRequest) => Response) {
	const requests: CapturedRequest[] = [];
	const fetch: FetchImpl = async (input, init) => {
		const request: CapturedRequest = {
			url: input instanceof Request ? input.url : String(input),
			method: init?.method ?? (input instanceof Request ? input.method : "GET"),
			headers: new Headers(input instanceof Request ? input.headers : init?.headers),
			body: init?.body,
		};
		requests.push(request);
		return reply(request);
	};
	return { fetch, requests };
}

export async function scriptedChat(
	model: Model<"openai-completions">,
	{
		context = { messages: [userMessage("What is 2+2? Answer with just the number.")] },
		...options
	}: OpenAICompletionsOptions & { context?: Context } = {},
	deltas: Record<string, unknown>[] = [{ content: "4" }],
	usage?: Record<string, unknown>,
) {
	let request: { url: string; headers: Headers; payload: Record<string, unknown> } | undefined;
	const result = await streamOpenAICompletions(model, context, {
		apiKey: "test-key",
		...options,
		fetch: async (input, init) => {
			request = {
				url: String(input),
				headers: new Headers(init?.headers),
				payload: JSON.parse(String(init?.body)),
			};
			const common = { id: "chatcmpl-test", object: "chat.completion.chunk", created: 0, model: model.id };
			const events = [
				...deltas.map(delta => ({ ...common, choices: [{ index: 0, delta }] })),
				{ ...common, choices: [{ index: 0, delta: {}, finish_reason: "stop" }], usage },
			];
			return new Response(events.map(event => `data: ${JSON.stringify(event)}\n\n`).join("") + "data: [DONE]\n\n", {
				headers: { "content-type": "text/event-stream" },
			});
		},
	}).result();
	if (!request) throw new Error("Expected a serialized Completions request");
	return { ...request, result };
}
