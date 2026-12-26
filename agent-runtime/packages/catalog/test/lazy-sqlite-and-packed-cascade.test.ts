import { describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { packCascade } from "../scripts/compat-compiler/pack-cascade";
import { buildModel } from "../src/build";
import { unpackCascade } from "../src/compat/cascade";
import { resolveModelPolicy, resolveOpenAISamplingParameters } from "../src/compat/resolve";
import type { CompiledCascade } from "../src/compat/types";
import { Effort } from "../src/effort";
import type { ModelSpec } from "../src/types";
import {
	areModelCacheRowsAbsent,
	readCachedEndpointType,
	readCachedThinkingCapability,
	readComposedCatalog,
	readComposedCatalogDescriptor,
	readModelCache,
	readModelCaches,
	staticCatalogSources,
	writeCachedThinkingCapability,
	writeModelCache,
} from "../src/model-cache";

describe("lazy SQLite model-cache", () => {
	test("read-only queries do not create models.db and still observe later writes or external files", () => {
		const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lazy-sqlite-"));
		try {
			const dbPath = path.join(dir, "nested", "models.db");
			const key = {
				provider: "lina-0",
				api: "openai-completions",
				endpoint: "http://127.0.0.1:9999/v1",
				wireModelId: "m1",
			};
			expect(readComposedCatalogDescriptor(dbPath)).toBeNull();
			expect(readComposedCatalog("inputs", Date.now(), dbPath)).toBeUndefined();
			expect(readModelCache("openai", 60_000, () => Date.now(), dbPath)).toBeNull();
			expect(readModelCaches(["openai", "anthropic"], 60_000, () => Date.now(), dbPath).size).toBe(0);
			expect(areModelCacheRowsAbsent(["openai", "anthropic"], dbPath)).toBe(true);
			expect(readCachedThinkingCapability(key, dbPath)).toBeUndefined();
			expect(
				readCachedEndpointType({ provider: "lina-0", baseUrl: "http://127.0.0.1:9999/v1" }, dbPath),
			).toBeUndefined();
			const sources = staticCatalogSources(["openai"], 60_000, Date.now(), dbPath);
			expect(sources?.members.size).toBe(0);
			expect(sources?.updatedAt.size).toBe(0);
			expect(fs.existsSync(dbPath)).toBe(false);

			// External DB creation after missing-file checks is observed on the next read.
			const externalPath = path.join(dir, "external.db");
			expect(readModelCache("openai", 60_000, () => Date.now(), externalPath)).toBeNull();
			expect(fs.existsSync(externalPath)).toBe(false);
			const model = buildModel({
				id: "test-model",
				name: "Test Model",
				api: "openai-completions",
				provider: "lina-0",
				baseUrl: "http://127.0.0.1:9999/v1",
				reasoning: true,
				input: ["text"],
				cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
				contextWindow: 128_000,
				maxTokens: 16_384,
			});
			expect(writeModelCache("lina-0", Date.now(), [model], true, "fp", externalPath)).toBe("written");
			expect(fs.existsSync(externalPath)).toBe(true);
			expect(readModelCache("lina-0", 60_000, () => Date.now(), externalPath)?.models.map(m => m.id)).toEqual([
				"test-model",
			]);

			// Writes never create missing parent directories (directory mode stays owned by credential store).
			writeCachedThinkingCapability(key, '{"ok":true}', dbPath);
			expect(fs.existsSync(path.dirname(dbPath))).toBe(false);
			fs.mkdirSync(path.dirname(dbPath), { recursive: true, mode: 0o700 });
			writeCachedThinkingCapability(key, '{"ok":true}', dbPath);
			expect(fs.existsSync(dbPath)).toBe(true);
			expect(readCachedThinkingCapability(key, dbPath)).toBe('{"ok":true}');
		} finally {
			fs.rmSync(dir, { recursive: true, force: true });
		}
	});
});

describe("packed cascade round-trip", () => {
	test("preserves escaped tilde exact selectors, token selectors, globs, revisions, and source locations", () => {
		const files = ["classes/test.kdl", "providers/openrouter.kdl"];
		const original: CompiledCascade = {
			rules: [
				{
					source: "providers/openrouter.kdl:12",
					class: "gemini",
					providers: ["openrouter"],
					apis: ["openrouter-decisions"],
					family: "jev",
					revision: [{ op: ">=", revision: "1.13.0" }],
					models: [
						{ kind: "exact", value: "~typesafe/jev-latest" },
						{ kind: "token", value: "reasoning" },
						{ kind: "glob", value: "*flash*" },
					],
					priority: 5,
					wire: { sessionHeader: "session-id" },
					thinking: { efforts: ["low", "high"], requiresEffort: true },
					catalog: { toolCallNameMaxLength: 64 },
				},
			],
		};
		expect(unpackCascade(packCascade(original, files), files)).toEqual(original);
	});
});

describe("resolveModelPolicy cache isolation", () => {
	test("spread overrides and mutations never leak across cached policy entries", () => {
		const base: ModelSpec<"openai-completions"> = {
			id: "claude-sonnet-4-5",
			name: "Claude Sonnet 4.5",
			api: "openai-completions",
			provider: "lina-0",
			providerType: "lina",
			baseUrl: "http://127.0.0.1:9999/v1",
			reasoning: true,
			input: ["text"],
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
			contextWindow: 200_000,
			maxTokens: 16_384,
		};
		const first = resolveModelPolicy(base);
		(first.thinking?.efforts as Effort[] | undefined)?.splice(0, 1);
		first.compat.supportsStore = false;

		const second = resolveModelPolicy(base);
		expect(second.thinking?.efforts).toEqual([
			Effort.Minimal,
			Effort.Low,
			Effort.Medium,
			Effort.High,
			Effort.XHigh,
			Effort.Max,
		]);
		expect(second.compat.supportsStore).not.toBe(false);

		const overridden = resolveModelPolicy({ ...base, compat: { sessionHeader: "x-override", supportsStore: false } });
		expect(overridden.compat.sessionHeader).toBe("x-override");
		expect(overridden.compat.supportsStore).toBe(false);
	});

	test("a change to one answer does not reach the defaults of another model", () => {
		const model = (id: string, api: "openai-completions" | "openai-responses"): ModelSpec<typeof api> => ({
			id,
			name: id,
			api,
			provider: "lina-shared-defaults",
			baseUrl: "http://127.0.0.1:9999/v1",
			reasoning: true,
			input: ["text"],
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
			contextWindow: 200_000,
			maxTokens: 16_384,
		});
		for (const api of ["openai-completions", "openai-responses"] as const) {
			const first = resolveModelPolicy(model("unknown-first", api));
			const samplingParameters = [...first.compat.samplingParameters];
			const efforts = [...(first.thinking?.efforts ?? [])];
			expect(samplingParameters.length).toBeGreaterThan(0);
			expect(efforts.length).toBeGreaterThan(0);
			(first.compat.samplingParameters as string[]).length = 0;
			(resolveOpenAISamplingParameters(model("unknown-helper", api), undefined) as string[]).length = 0;
			(first.thinking?.efforts as Effort[]).length = 0;

			const other = resolveModelPolicy(model("unknown-other", api));
			expect(other.compat.samplingParameters).toEqual(samplingParameters as typeof other.compat.samplingParameters);
			expect(other.thinking?.efforts).toEqual(efforts);
		}
	});
});
