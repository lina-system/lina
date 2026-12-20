import { afterAll, beforeAll, describe, expect, it, spyOn } from "bun:test";
import { type ChildProcess, execSync, spawn } from "node:child_process";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { type } from "@lina-agent-runtime/schema";
import { Effort } from "@lina-agent-runtime/ai";
import { getEnvApiKey } from "@lina-agent-runtime/ai/env-api-key";
import { complete, stream } from "@lina-agent-runtime/ai/stream";
import type {
	Api,
	AssistantMessage,
	Context,
	Model,
	OptionsForApi,
	Tool,
	ToolResultMessage,
} from "@lina-agent-runtime/ai/types";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { getBundledModel } from "@lina-agent-runtime/catalog/models";
import { $which } from "@lina-agent-runtime/utils";
import { removeWithRetries } from "../../utils/src/temp";
import { withEnv } from "./helpers";
import { e2eApiKey, resolveApiKey } from "./oauth";

const [anthropicOAuthToken, githubCopilotToken] = await Promise.all([
	resolveApiKey("anthropic"),
	resolveApiKey("github-copilot"),
]);

const calculatorSchema = type({ a: "number", b: "number", operation: "'add'|'subtract'|'multiply'|'divide'" });
const calculatorTool: Tool<typeof calculatorSchema> = {
	name: "math_operation",
	description: "Perform basic arithmetic operations",
	parameters: calculatorSchema,
};

const userMsg = (content: string) => ({ role: "user" as const, content, timestamp: Date.now() });
const textOf = (response: AssistantMessage) => response.content.map(b => (b.type === "text" ? b.text : "")).join("");

async function basicTextGeneration<TApi extends Api>(model: Model<TApi>, options?: OptionsForApi<TApi>) {
	const context: Context = {
		systemPrompt: ["You are a helpful assistant. Be concise."],
		messages: [userMsg("Reply with exactly: 'Hello test successful'")],
	};
	for (const [prompt, expected] of [
		[undefined, "Hello test successful"],
		["Now say 'Goodbye test successful'", "Goodbye test successful"],
	] as const) {
		if (prompt) context.messages.push(userMsg(prompt));
		const response = await complete(model, context, options);
		expect(response.errorMessage).toBeFalsy();
		expect(response.usage.input + response.usage.cacheRead).toBeGreaterThan(0);
		expect(response.usage.output).toBeGreaterThan(0);
		expect(textOf(response)).toContain(expected);
		context.messages.push(response);
	}
}

async function handleToolCall<TApi extends Api>(model: Model<TApi>, options?: OptionsForApi<TApi>) {
	const s = stream(
		model,
		{
			systemPrompt: ["You are a helpful assistant that uses tools when asked."],
			messages: [userMsg("Calculate 15 + 27 using the math_operation tool.")],
			tools: [calculatorTool],
		},
		options,
	);
	const seen = new Set<string>();
	let args = "";
	let index = -1;
	for await (const event of s) {
		if (event.type !== "toolcall_start" && event.type !== "toolcall_delta" && event.type !== "toolcall_end") continue;
		seen.add(event.type);
		if (event.type === "toolcall_start") index = event.contentIndex;
		expect(event.contentIndex).toBe(index);
		const toolCall = event.partial.content[event.contentIndex];
		if (toolCall.type !== "toolCall") throw new Error(`expected toolCall block, got ${toolCall.type}`);
		expect(toolCall.name).toBe("math_operation");
		// Arguments are a parsed object at every streaming step.
		expect(typeof toolCall.arguments).toBe("object");
		expect(toolCall.arguments).not.toBeNull();
		if (event.type === "toolcall_delta") args += event.delta;
		if (event.type === "toolcall_end") {
			JSON.parse(args);
			expect(toolCall.arguments).toMatchObject({ a: 15, b: 27 });
		}
	}
	expect([...seen].sort()).toEqual(["toolcall_delta", "toolcall_end", "toolcall_start"]);
	const response = await s.result();
	expect(response.stopReason).toBe("toolUse");
	const toolCall = response.content.find(b => b.type === "toolCall");
	expect(toolCall).toMatchObject({ name: "math_operation", id: expect.any(String) });
}

/** Streams `prompt` and asserts the start/delta/end lifecycle for `kind` blocks. */
async function expectBlockLifecycle<TApi extends Api>(
	model: Model<TApi>,
	options: OptionsForApi<TApi> | undefined,
	prompt: string,
	kind: "text" | "thinking",
) {
	const s = stream(model, { messages: [userMsg(prompt)] }, options);
	let started = false;
	let chunks = "";
	let ended = false;
	for await (const event of s) {
		if (event.type === `${kind}_start`) started = true;
		else if (event.type === `${kind}_end`) ended = true;
		else if ((event.type === "text_delta" || event.type === "thinking_delta") && event.type === `${kind}_delta`)
			chunks += event.delta;
	}
	const response = await s.result();
	if (kind === "thinking") expect(response.stopReason, `Error: ${response.errorMessage}`).toBe("stop");
	expect({ started, ended, hasChunks: chunks.length > 0 }).toEqual({ started: true, ended: true, hasChunks: true });
	expect(response.content.some(b => b.type === kind)).toBe(true);
}

async function handleStreaming<TApi extends Api>(model: Model<TApi>, options?: OptionsForApi<TApi>) {
	await expectBlockLifecycle(model, options, "Count from 1 to 3", "text");
}

async function handleThinking<TApi extends Api>(model: Model<TApi>, options?: OptionsForApi<TApi>) {
	const prompt = `Think long and hard about ${(Math.random() * 255) | 0} + 27. Think step by step. Then output the result.`;
	await expectBlockLifecycle(model, options, prompt, "thinking");
}

async function handleImage<TApi extends Api>(model: Model<TApi>, options?: OptionsForApi<TApi>) {
	const data = (await fs.readFile(path.join(import.meta.dir, "data", "red-circle.png"))).toBase64();
	const text =
		"What do you see in this image? Please describe the shape (circle, rectangle, square, triangle, ...) and color (red, blue, green, ...). You MUST reply in English.";
	const response = await complete(
		model,
		{
			messages: [
				{
					role: "user",
					content: [
						{ type: "text", text },
						{ type: "image", data, mimeType: "image/png" },
					],
					timestamp: Date.now(),
				},
			],
		},
		options,
	);
	const reply = textOf(response).toLowerCase();
	expect(reply).toContain("red");
	expect(reply).toContain("circle");
}

async function multiTurn<TApi extends Api>(model: Model<TApi>, options?: OptionsForApi<TApi>) {
	const context: Context = {
		systemPrompt: ["You are a helpful assistant that can use tools to answer questions."],
		messages: [
			userMsg("Think about this briefly, then calculate 42 * 17 and 453 + 434 using the math_operation tool."),
		],
		tools: [calculatorTool],
	};
	let allText = "";
	let sawThinkingOrTools = false;
	for (let turn = 0; turn < 5; turn++) {
		const response = await complete(model, context, options);
		context.messages.push(response);
		const results: ToolResultMessage[] = [];
		for (const block of response.content) {
			if (block.type === "text") allText += block.text;
			else sawThinkingOrTools = true;
			if (block.type !== "toolCall") continue;
			expect(block.name).toBe("math_operation");
			const a = Number(block.arguments.a);
			const b = Number(block.arguments.b);
			const result =
				block.arguments.operation === "add" ? a + b : block.arguments.operation === "multiply" ? a * b : 0;
			results.push({
				role: "toolResult",
				toolCallId: block.id,
				toolName: block.name,
				content: [{ type: "text", text: `${result}` }],
				isError: false,
				timestamp: Date.now(),
			});
		}
		context.messages.push(...results);
		expect(response.stopReason, `Error: ${response.errorMessage}`).not.toBe("error");
		if (response.stopReason === "stop") break;
	}
	expect(sawThinkingOrTools).toBe(true);
	expect(allText).toContain("714");
	expect(allText).toContain("887");
}

const CHECKS = {
	basic: basicTextGeneration,
	tools: handleToolCall,
	streaming: handleStreaming,
	thinking: handleThinking,
	multiTurn,
	image: handleImage,
} as const;
type Check = keyof typeof CHECKS;

/** One live suite per provider: each `plan` entry runs that check with its options. */
function describeE2E<TApi extends Api>(
	title: string,
	enabled: unknown,
	getModel: () => Model<TApi> | undefined,
	plan: Partial<Record<Check, OptionsForApi<TApi>>>,
	hooks?: () => void,
) {
	describe.skipIf(!enabled)(title, () => {
		hooks?.();
		for (const key in plan) {
			const check = key as Check;
			it(
				`should handle ${check}`,
				async () => {
					const model = getModel();
					if (model) await CHECKS[check](model, plan[check]);
				},
				{ retry: 3 },
			);
		}
	});
}

describe("Generate E2E Tests", () => {
	const medium = { reasoning: Effort.Medium };
	const high = { reasoning: Effort.High };

	const openai = e2eApiKey("OPENAI_API_KEY");
	const gpt4oMiniCompletions = (): Model<"openai-completions"> => ({
		...(getBundledModel("openai", "gpt-4o-mini") as Model<"openai-completions">),
		api: "openai-completions",
	});
	const basicSet = { basic: {}, tools: {}, streaming: {} };
	describeE2E("OpenAI Completions Provider (gpt-4o-mini)", openai, gpt4oMiniCompletions, { ...basicSet, image: {} });
	describeE2E(
		"OpenAI Responses Provider (gpt-5-mini)",
		openai,
		() => getBundledModel("openai", "gpt-5-mini") as Model<"openai-responses">,
		{ ...basicSet, thinking: high, multiTurn: high, image: {} },
	);
	describeE2E(
		"Anthropic Provider (claude-haiku-4-5-20251001)",
		e2eApiKey("ANTHROPIC_API_KEY"),
		() => getBundledModel("anthropic", "claude-haiku-4-5-20251001"),
		{ basic: { thinkingEnabled: true }, tools: {}, streaming: {}, image: {} },
	);

	const multiTurnSet = { ...basicSet, multiTurn: medium };
	const reasoningSet = { ...multiTurnSet, thinking: medium };
	const visionSet = { ...reasoningSet, image: {} };
	for (const [title, key, provider, id, plan] of [
		["xAI Provider (grok-code-fast-1 via OpenAI Responses)", "XAI_API_KEY", "xai", "grok-code-fast-1", reasoningSet],
		[
			"Groq Provider (gpt-oss-20b via OpenAI Completions)",
			"GROQ_API_KEY",
			"groq",
			"openai/gpt-oss-20b",
			reasoningSet,
		],
		[
			"Cerebras Provider (gpt-oss-120b via OpenAI Completions)",
			"CEREBRAS_API_KEY",
			"cerebras",
			"gpt-oss-120b",
			reasoningSet,
		],
		["OpenRouter Provider (glm-4.5v)", "OPENROUTER_API_KEY", "openrouter", "z-ai/glm-4.5v", visionSet],
		["zAI Provider (glm-4.5-air)", "ZAI_API_KEY", "zai", "glm-4.5-air", multiTurnSet],
		["zAI Provider (glm-4.5v)", "ZAI_API_KEY", "zai", "glm-4.5v", visionSet],
		[
			"Mistral Provider (devstral-medium-latest)",
			"MISTRAL_API_KEY",
			"mistral",
			"devstral-medium-latest",
			multiTurnSet,
		],
	] as const) {
		describeE2E(title, e2eApiKey(key), () => getBundledModel(provider, id) as Model<Api>, plan);
	}
	describeE2E(
		"Mistral Provider (pixtral-12b)",
		e2eApiKey("MISTRAL_API_KEY"),
		() => getBundledModel("mistral", "pixtral-12b"),
		{
			...basicSet,
			image: {},
		},
	);

	const oauth = { apiKey: anthropicOAuthToken };
	describeE2E(
		"Anthropic OAuth Provider (claude-sonnet-4-5-20250929)",
		anthropicOAuthToken,
		() => getBundledModel("anthropic", "claude-sonnet-4-5-20250929"),
		{
			basic: oauth,
			tools: oauth,
			streaming: oauth,
			thinking: { ...oauth, thinkingEnabled: true },
			multiTurn: { ...oauth, thinkingEnabled: true },
			image: oauth,
		},
	);

	const copilot = { apiKey: githubCopilotToken };
	describeE2E(
		"GitHub Copilot Provider (gpt-4o)",
		githubCopilotToken,
		() => getBundledModel("github-copilot", "gpt-4o"),
		{
			basic: copilot,
			tools: copilot,
			streaming: copilot,
			image: copilot,
		},
	);
	describeE2E(
		"GitHub Copilot Provider (gpt-5.2)",
		githubCopilotToken,
		() => getBundledModel("github-copilot", "gpt-5.2"),
		{
			thinking: { ...copilot, ...high },
			multiTurn: { ...copilot, ...high },
		},
	);

	// Ollama tests require PI_LOCAL_LLM=1 and ollama installed
	const ollamaInstalled = !!Bun.env.PI_LOCAL_LLM && !!$which("ollama");
	let ollamaModel: Model<"openai-completions"> | undefined;
	let ollamaProcess: ChildProcess | null = null;
	const ollama = { apiKey: "test" };
	describeE2E(
		"Ollama Provider (gpt-oss-20b via OpenAI Completions)",
		ollamaInstalled,
		() => ollamaModel,
		{
			basic: ollama,
			tools: ollama,
			streaming: ollama,
			thinking: { ...ollama, ...medium },
			multiTurn: { ...ollama, ...medium },
		},
		() => {
			beforeAll(async () => {
				try {
					execSync("ollama list | grep -q 'gpt-oss:20b'", { stdio: "ignore" });
				} catch {
					try {
						execSync("ollama pull gpt-oss:20b", { stdio: "inherit" });
					} catch {
						console.warn("Failed to pull gpt-oss:20b model, tests will be skipped");
						return;
					}
				}
				ollamaProcess = spawn("ollama", ["serve"], { stdio: "ignore" });
				// Polls a real external server until it accepts connections; no signal to await.
				await Bun.sleep(1000);
				while (
					!(await fetch("http://localhost:11434/api/tags").then(
						r => r.ok,
						() => false,
					))
				)
					await Bun.sleep(500);
				ollamaModel = buildModel({
					id: "gpt-oss:20b",
					name: "Ollama GPT-OSS 20B",
					api: "openai-completions",
					provider: "ollama",
					baseUrl: "http://localhost:11434/v1",
					reasoning: true,
					input: ["text"],
					contextWindow: 128000,
					maxTokens: 16000,
					cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
				});
			}, 30000);
			afterAll(() => {
				ollamaProcess?.kill("SIGTERM");
				ollamaProcess = null;
			});
		},
	);
});
