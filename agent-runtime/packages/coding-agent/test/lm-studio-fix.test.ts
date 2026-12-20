import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { Agent } from "@lina-agent-runtime/agent-core";
import { createMockModel } from "@lina-agent-runtime/ai/providers/mock";
import type { FetchImpl } from "@lina-agent-runtime/ai/types";
import { kNoAuth, ModelRegistry } from "@lina-agent-runtime/coding-agent/config/model-registry";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { AgentSession } from "@lina-agent-runtime/coding-agent/session/agent-session";
import { AuthStorage } from "@lina-agent-runtime/coding-agent/session/auth-storage";
import { SessionManager } from "@lina-agent-runtime/coding-agent/session/session-manager";

const LM_NATIVE = "http://127.0.0.1:1234/api/v0/models";
const LM_OPENAI = "http://127.0.0.1:1234/v1/models";

/** A fetch answering URLs containing a key with its JSON body (re-evaluated per request); anything else 404s. */
const routes =
	(table: Record<string, () => unknown>): FetchImpl =>
	input => {
		const url = String(input);
		for (const key in table) if (url.includes(key)) return Promise.resolve(Response.json(table[key]!()));
		return Promise.resolve(new Response(null, { status: 404 }));
	};

/** LM Studio serving one `big-model` whose JIT-load state `isLoaded()` reports. */
const jitFetch = (isLoaded: () => boolean) =>
	routes({
		[LM_NATIVE]: () => ({
			data: [
				{
					id: "big-model",
					type: "llm",
					state: isLoaded() ? "loaded" : "not-loaded",
					max_context_length: 262144,
					loaded_context_length: isLoaded() ? 81920 : null,
				},
			],
		}),
		[LM_OPENAI]: () => ({ data: [{ id: "big-model", object: "model" }] }),
	});

describe("ModelRegistry LM Studio Fixes", () => {
	let tempDir: string;
	let authStorage: AuthStorage;
	const createRegistry = async (fetch: FetchImpl) => {
		const registry = new ModelRegistry(authStorage, path.join(tempDir, "models.json"), { fetch });
		await registry.refresh("online");
		return registry;
	};

	beforeEach(async () => {
		tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "pi-test-lm-studio-fixes-"));
		authStorage = await AuthStorage.create(path.join(tempDir, "testauth.db"));
	});

	afterEach(() => {
		authStorage.close();
		fs.rmSync(tempDir, { recursive: true, force: true });
	});

	test("an explicit refresh discovers both ollama and lm-studio models independently", async () => {
		const registry = await createRegistry(
			routes({
				":11434/api/tags": () => ({ models: [{ name: "ollama-model" }] }),
				[LM_OPENAI]: () => ({ data: [{ id: "lm-studio-model" }] }),
			}),
		);
		for (const [provider, id] of [
			["ollama", "ollama-model"],
			["lm-studio", "lm-studio-model"],
		]) {
			expect(registry.getAvailable().some(m => m.provider === provider && m.id === id)).toBe(true);
		}
	});

	test("marks LM Studio native VLM models as image-capable", async () => {
		const registry = await createRegistry(
			routes({
				[LM_NATIVE]: () => ({
					data: [
						{ id: "qwen/qwen3.6-27b", type: "vlm", capabilities: ["tool_use"], max_context_length: 262144 },
						{ id: "plain-llm", type: "llm" },
					],
				}),
				[LM_OPENAI]: () => ({ data: [{ id: "qwen/qwen3.6-27b" }, { id: "plain-llm" }] }),
			}),
		);
		expect(registry.find("lm-studio", "qwen/qwen3.6-27b")).toMatchObject({
			input: ["text", "image"],
			contextWindow: 262144,
		});
		expect(registry.find("lm-studio", "plain-llm")?.input).toEqual(["text"]);
	});

	test("LM_STUDIO_BASE_URL can target any local OpenAI-compatible /v1 server", async () => {
		const originalBaseUrl = Bun.env.LM_STUDIO_BASE_URL;
		Bun.env.LM_STUDIO_BASE_URL = "http://127.0.0.1:11434/v1";
		try {
			const registry = await createRegistry(
				routes({ ":11434/v1/models": () => ({ data: [{ id: "omlx-model" }] }) }),
			);
			// Implicit discovery stays under the built-in lm-studio provider even when the base URL points to oMLX.
			expect(registry.getAll().some(m => m.provider === "lm-studio" && m.id === "omlx-model")).toBe(true);
		} finally {
			if (originalBaseUrl === undefined) delete Bun.env.LM_STUDIO_BASE_URL;
			else Bun.env.LM_STUDIO_BASE_URL = originalBaseUrl;
		}
	});

	test("refreshSelectedModelMetadata tracks the LM Studio JIT-load lifecycle", async () => {
		let loaded = false;
		const registry = await createRegistry(jitFetch(() => loaded));
		// Discovery while unloaded records the architectural ceiling.
		const discovered = registry.find("lm-studio", "big-model")!;
		expect(discovered.contextWindow).toBe(262144);
		// JIT load adopts the loaded window; unload falls back to the max instead of retaining it.
		for (const [state, window] of [
			[true, 81920],
			[false, 262144],
		] as const) {
			loaded = state;
			expect((await registry.refreshSelectedModelMetadata(discovered)).contextWindow).toBe(window);
			expect(registry.find("lm-studio", "big-model")?.contextWindow).toBe(window);
		}
	});

	test("first successful inference refreshes the live session context window", async () => {
		let loaded = false;
		const modelRegistry = await createRegistry(jitFetch(() => loaded));
		// Registered while unloaded, then JIT-loaded on the first request.
		loaded = true;
		// The mock fires onResponse (via responseHeaders) with a 200, like a real provider after the JIT load.
		const mockModel = createMockModel({
			provider: "lm-studio",
			id: "big-model",
			baseUrl: "http://127.0.0.1:1234/v1",
			contextWindow: 262144,
			responses: [{ content: ["ok"], responseHeaders: {} }],
		});
		const session = new AgentSession({
			agent: new Agent({
				getApiKey: () => "test-key",
				initialState: { model: mockModel, systemPrompt: ["Test"], tools: [] },
				streamFn: mockModel.stream,
			}),
			sessionManager: SessionManager.inMemory(),
			settings: Settings.isolated({ "compaction.enabled": false }),
			modelRegistry,
		});
		try {
			expect(session.model?.contextWindow).toBe(262144);
			await session.prompt("hi");
			await session.waitForIdle();
			expect(session.model?.contextWindow).toBe(81920);
		} finally {
			await session.dispose();
		}
	});
});
