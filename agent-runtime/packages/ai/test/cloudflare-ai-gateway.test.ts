import { describe, expect, test } from "bun:test";
import { getProviderDefinition } from "@lina-agent-runtime/ai/registry";
import { stream } from "@lina-agent-runtime/ai/stream";
import type { Model } from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { serializeCloudflareCredential } from "@lina-agent-runtime/catalog/wire/cloudflare";
import {
	CLOUDFLARE_AI_GATEWAY_ANTHROPIC_BASE_URL,
	CLOUDFLARE_AI_GATEWAY_COMPAT_BASE_URL,
	CLOUDFLARE_AI_GATEWAY_OPENAI_BASE_URL,
} from "@lina-agent-runtime/catalog/wire/cloudflare-ai-gateway";
import { withEnv } from "./helpers";

const GATEWAY = "https://gateway.ai.cloudflare.com/v1/account-id/my-gateway";
const gatewayModel = (
	id: string,
	api: "anthropic-messages" | "openai-completions",
	baseUrl: string,
	requestModelId?: string,
): Model =>
	buildModel({
		id,
		name: id,
		api,
		provider: "cloudflare-ai-gateway",
		baseUrl,
		requestModelId,
		reasoning: false,
		input: ["text"],
		cost: { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 },
		contextWindow: 200_000,
		maxTokens: 64_000,
	});
const ANTHROPIC_MODEL = gatewayModel(
	"anthropic/claude-sonnet-4.5",
	"anthropic-messages",
	CLOUDFLARE_AI_GATEWAY_ANTHROPIC_BASE_URL,
	"claude-sonnet-4-5",
);
const OPENAI_MODEL = gatewayModel(
	"openai/gpt-5.4",
	"openai-completions",
	CLOUDFLARE_AI_GATEWAY_OPENAI_BASE_URL,
	"gpt-5.4",
);
const WORKERS_MODEL = gatewayModel(
	"workers-ai/@cf/meta/llama-4-scout-17b-16e-instruct",
	"openai-completions",
	CLOUDFLARE_AI_GATEWAY_COMPAT_BASE_URL,
);
const CREDENTIAL = serializeCloudflareCredential({
	token: "gateway-token",
	accountId: "account-id",
	gatewayId: "my-gateway",
});
const gateway = () => getProviderDefinition("cloudflare-ai-gateway");

function prepareGatewayRequest(model: Model, apiKey?: string) {
	return gateway()?.prepareRequest?.(gateway()?.prepareModel?.(model) ?? model, { apiKey });
}

/** Streams through the gateway and returns the first request (answered with a 400). */
async function streamedRequest(model: Model) {
	let request: { url: string; headers: Headers; model: unknown } | undefined;
	await stream(
		model,
		{ messages: [{ role: "user", content: "Say hello", timestamp: 0 }] },
		{
			apiKey: CREDENTIAL,
			maxTokens: 16,
			fetch: Object.assign(
				async (input: string | URL | Request, init?: RequestInit) => {
					request = {
						url: String(input),
						headers: new Headers(init?.headers),
						model: JSON.parse(String(init?.body)).model,
					};
					return Response.json({ error: { message: "captured" } }, { status: 400 });
				},
				{ preconnect: fetch.preconnect },
			),
		},
	).result();
	if (!request) throw new Error("expected a request");
	return request;
}

describe("Cloudflare AI Gateway", () => {
	test("stored login metadata materializes the gateway endpoint", () => {
		const prepared = prepareGatewayRequest(ANTHROPIC_MODEL, CREDENTIAL);
		expect(prepared?.model.baseUrl).toBe(`${GATEWAY}/anthropic`);
		expect(prepared?.model.requestModelId).toBe("claude-sonnet-4-5");
		expect(prepared?.options.apiKey).toBe("gateway-token");
	});

	test("uses gateway authorization without leaking it as OpenAI bearer auth", () => {
		const prepared = prepareGatewayRequest(
			{ ...OPENAI_MODEL, headers: { Authorization: "Bearer upstream-token", "X-Api-Key": "upstream-key" } },
			CREDENTIAL,
		);
		expect(prepared?.model).toMatchObject({
			api: "openai-completions",
			baseUrl: `${GATEWAY}/openai`,
			requestModelId: "gpt-5.4",
		});
		expect(prepared?.model.headers).toEqual({ "cf-aig-authorization": "Bearer gateway-token" });
		expect(prepared?.options.apiKey).toBe("N/A");
	});

	test.each([
		// Workers AI keeps its provider namespace on the compat route.
		[WORKERS_MODEL, `${GATEWAY}/compat/chat/completions`, "workers-ai/@cf/meta/llama-4-scout-17b-16e-instruct"],
		[OPENAI_MODEL, `${GATEWAY}/openai/chat/completions`, "gpt-5.4"],
	])("streams %#: gateway auth only, no upstream bearer", async (model, url, wireModel) => {
		const request = await streamedRequest(model);
		expect(request.url).toBe(url);
		expect(request.headers.get("cf-aig-authorization")).toBe("Bearer gateway-token");
		expect(request.headers.get("authorization")).toBeNull();
		expect(request.model).toBe(wireModel);
	});

	test("materializes environment-only gateway configuration", async () => {
		const env = {
			CLOUDFLARE_AI_GATEWAY_API_KEY: "environment-token",
			CLOUDFLARE_ACCOUNT_ID: "environment-account",
			CLOUDFLARE_GATEWAY_ID: "environment-gateway",
		};
		await withEnv(env, () => {
			const prepared = prepareGatewayRequest(ANTHROPIC_MODEL);
			expect(prepared?.model.baseUrl).toBe(
				"https://gateway.ai.cloudflare.com/v1/environment-account/environment-gateway/anthropic",
			);
			expect(prepared?.options.apiKey).toBe("environment-token");
		});
	});

	test("keeps legacy plain tokens working with an explicit base URL", () => {
		const baseUrl = "https://gateway.ai.cloudflare.com/v1/legacy-account/legacy-gateway/anthropic";
		const prepared = prepareGatewayRequest({ ...ANTHROPIC_MODEL, baseUrl }, "legacy-token");
		expect(prepared?.model.baseUrl).toBe(baseUrl);
		expect(prepared?.model.requestModelId).toBe("claude-sonnet-4-5");
		expect(prepared?.options.apiKey).toBe("legacy-token");
	});
});
