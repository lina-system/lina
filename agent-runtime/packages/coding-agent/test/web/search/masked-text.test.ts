import { afterEach, describe, expect, it, vi } from "bun:test";
import type { AuthStorage, FetchImpl } from "@lina-agent-runtime/ai";
import { buildModel } from "@lina-agent-runtime/catalog/build";
import { ModelRegistry } from "@lina-agent-runtime/coding-agent/config/model-registry";
import { resetSettingsForTest, Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { ArtifactManager } from "@lina-agent-runtime/coding-agent/session/artifacts";
import { cfgRetryFallbackChains } from "@lina-agent-runtime/coding-agent/session/settings";
import { maskedParts, NOT_SHOWN } from "@lina-agent-runtime/coding-agent/tools/streaming-output";
import { WebSearchTool } from "@lina-agent-runtime/coding-agent/web/search";
import * as provider from "@lina-agent-runtime/coding-agent/web/search/provider";
import { searchBrave } from "@lina-agent-runtime/coding-agent/web/search/providers/brave";
import { searchCodex } from "@lina-agent-runtime/coding-agent/web/search/providers/codex";
import { searchExa } from "@lina-agent-runtime/coding-agent/web/search/providers/exa";
import { searchOpenAIResponses } from "@lina-agent-runtime/coding-agent/web/search/providers/openai";
import { searchXAI } from "@lina-agent-runtime/coding-agent/web/search/providers/xai";
import { SearchProviderError, type SearchResponse } from "@lina-agent-runtime/coding-agent/web/search/types";
import { createInMemoryAuthStorage } from "../../helpers/agent-session-setup";
import { each } from "../../helpers/keep-text";
import { resultText, toolSession } from "../../helpers/Ucodingagen5";

const SECRET = "Qz7vKx2WmR9tLp4Yc8Hd";
const leaks = (value: unknown) =>
	Array.from({ length: SECRET.length - 3 }, (_, at) => SECRET.slice(at, at + 4)).some(piece =>
		JSON.stringify(value).includes(piece),
	);
type Keep = (text: string) => Promise<string | undefined>;
const mask: Keep = async text => text.replaceAll(SECRET, "#");
const same: Keep = async text => text;
const silent: Keep = async () => undefined;
const manager = (keep: Keep) => new ArtifactManager("/nonexistent", null, undefined, each(keep));

const open: AuthStorage[] = [];
afterEach(() => {
	for (const storage of open.splice(0)) storage.close();
	vi.restoreAllMocks();
	resetSettingsForTest();
});

describe("a web search masks text before it is shortened", () => {
	/** A search whose first engine fails with `reason` and whose second answers. */
	async function search(at: number, keep?: Keep) {
		const long = `${"x".repeat(at)}${SECRET} ${"y".repeat(300)}`;
		const response: SearchResponse = {
			provider: "exa",
			sources: [{ title: "Result", url: "https://example.com/r", snippet: long }],
			citations: [{ title: "Cited", url: "https://example.com/c", citedText: long }],
			searchQueries: [long.slice(at > 119 ? at - 119 : 0)],
		};
		const settings = await Settings.init({ inMemory: true });
		settings.setModelRole("web", "web/brave");
		cfgRetryFallbackChains.set(settings, { web: ["web/exa"] });
		const authStorage = createInMemoryAuthStorage();
		open.push(authStorage);
		const answers: Record<string, () => Promise<SearchResponse>> = {
			brave: () => Promise.reject(new SearchProviderError("brave", long, 500)),
			exa: () => Promise.resolve(response),
		};
		vi.spyOn(provider, "getSearchProvider").mockImplementation(async id => {
			const engine = {
				id,
				label: id,
				isAvailable: () => true,
				isExplicitlyAvailable: () => true,
				isKeyless: () => false,
				search: answers[id]!,
			};
			return engine as provider.SearchProvider;
		});
		const kept = keep && manager(keep);
		const session = toolSession("/tmp", {
			settings,
			authStorage,
			modelRegistry: new ModelRegistry(authStorage, undefined, { settings }),
			...(kept && { getArtifactManager: () => kept }),
		});
		return new WebSearchTool(session).execute("search", { query: "anything" });
	}

	it("in snippets, cited text, queries and failure reasons", async () => {
		for (let at = 215; at < 245; at++) {
			const result = await search(at, mask);
			expect(leaks(result)).toBe(false);
			expect(resultText(result)).toContain("xxx");
		}
		const early = resultText(await search(100, mask));
		expect(early.split("x# yyy")).toHaveLength(5);
	});

	it("and shows it as before without a secret, and not at all without an answer", async () => {
		expect(await search(230, same)).toEqual(await search(230));
		const text = resultText(await search(230, silent));
		expect(text.split(NOT_SHOWN)).toHaveLength(5);
		expect(leaks(text)).toBe(false);
	});
});

describe("an engine masks text before it is shortened", () => {
	const authStorage = createInMemoryAuthStorage();
	for (const name of ["brave", "exa", "openai", "xai"]) authStorage.keys.setRuntime(name, "test-key");
	const modelRegistry = new ModelRegistry(authStorage, undefined, { ignoreLocalModelConfig: true });
	const model = (provider: string, api: "openai-responses" | "openai-codex-responses", baseUrl: string) =>
		buildModel({
			id: "searcher",
			name: "searcher",
			api,
			provider,
			baseUrl,
			reasoning: true,
			input: ["text"],
			cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
			contextWindow: 200_000,
			maxTokens: 16_384,
		});
	/** An answer that cites `[from, to)` of `text`. */
	const message = (text: string, from: number, to: number) => ({
		type: "message",
		content: [
			{
				type: "output_text",
				text,
				annotations: [
					{ type: "url_citation", url: "https://example.com/c", title: "C", start_index: from, end_index: to },
				],
			},
		],
	});
	const parts = (keep?: Keep) => {
		if (!keep) return {};
		const kept = manager(keep);
		return {
			maskParts: (cuts: Parameters<typeof maskedParts>[1]) => maskedParts({ getArtifactManager: () => kept }, cuts),
		};
	};
	const common = { query: "q", systemPrompt: "s", authStorage, modelRegistry };
	const engines = {
		xai: (text: string, from: number, to: number, keep?: Keep) =>
			searchXAI({
				...common,
				model: model("xai", "openai-responses", "https://api.x.ai/v1"),
				fetch: async () => Response.json({ output: [message(text, from, to)] }),
				...parts(keep),
			}),
		codex: (text: string, from: number, to: number, keep?: Keep) => {
			vi.spyOn(authStorage.oauth, "access").mockResolvedValue({ accessToken: "t", accountId: "a" });
			const events = [
				{ type: "response.web_search_call.completed" },
				{ type: "response.output_item.done", item: message(text, from, to) },
				{ type: "response.completed", response: { id: "r", model: "searcher" } },
			];
			const fetch: FetchImpl = async () =>
				new Response(events.map(event => `data: ${JSON.stringify(event)}\n\n`).join(""), {
					headers: { "Content-Type": "text/event-stream" },
				});
			return searchCodex({
				...common,
				model: model("openai-codex", "openai-codex-responses", "https://chatgpt.com/backend-api"),
				fetch,
				...parts(keep),
			});
		},
	};

	it.each(["xai", "codex"] as const)("%s: around a citation, at both ends and at the limit", async name => {
		const { answer: _, ...rest } = await engines[name]("a cited b", 2, 7, mask);
		expect(rest.sources[0]!.snippet).toBe("a cited b");
		const snippet = async (text: string, from: number, to: number, keep?: Keep) => {
			const { sources, citations } = await engines[name](text, from, to, keep);
			return [sources[0]!.snippet, ...(citations ?? []).map(({ citedText }) => citedText)];
		};
		for (let shift = 0; shift <= SECRET.length; shift++) {
			// The secret lies across the start of the window, across its end, and across the 300th character.
			const start = `${"p".repeat(50)}${SECRET}${"q".repeat(80 + shift)}cited${"r".repeat(200)}`;
			const from = start.indexOf("cited");
			expect(leaks(await snippet(start, from, from + 5, mask))).toBe(false);
			const end = `cited${"r".repeat(80 + shift)}${SECRET}${"s".repeat(50)}`;
			expect(leaks(await snippet(end, 0, 5, mask))).toBe(false);
			const limit = `${"c".repeat(277 + shift)}${SECRET}${"d".repeat(100)}`;
			expect(leaks(await snippet(limit, 0, 380, mask))).toBe(false);
			for (const [text, a, b] of [
				[start, from, from + 5],
				[end, 0, 5],
				[limit, 0, 380],
			] as const) {
				expect(await snippet(text, a, b, same)).toEqual(await snippet(text, a, b));
			}
		}
		expect((await snippet("a cited b", 2, 7, silent))[0]).toBe(NOT_SHOWN);
	});

	it("brave: titles and snippets", async () => {
		const search = (shift: number, keep?: Keep) =>
			searchBrave({
				query: "q",
				authStorage,
				fetch: async () =>
					Response.json({
						web: {
							results: [
								{
									url: "https://example.com/b",
									title: `${"t".repeat(279 + shift)}${SECRET} t`,
									description: `${"d".repeat(7979 + shift)}${SECRET} d`,
									extra_snippets: ["more"],
									age: "2 days ago",
								},
								{ url: "https://example.com/plain", title: "plain" },
							],
						},
					}),
				...parts(keep),
			});
		for (let shift = 0; shift <= SECRET.length; shift++) {
			const { sources } = await search(shift, mask);
			expect(leaks(sources)).toBe(false);
			expect(sources[1]).toMatchObject({ title: "plain", snippet: undefined });
			expect(await search(shift, same)).toEqual(await search(shift));
		}
	});

	it("exa: snippets", async () => {
		const results = Array.from({ length: SECRET.length + 1 }, (_, shift) => ({
			url: `https://example.com/${shift}`,
			title: "E",
			text: `${"e".repeat(479 + shift)}${SECRET} e`,
		}));
		const search = (keep?: Keep) =>
			searchExa({
				query: "q",
				num_results: 50,
				authStorage,
				fetch: async () =>
					Response.json({ results: [...results, { url: "https://example.com/none", title: "none" }] }),
				...parts(keep),
			});
		const { sources } = await search(mask);
		expect(sources).toHaveLength(results.length + 1);
		expect(sources[0]!.snippet).toBe(`${"e".repeat(479)}# e`);
		expect(sources.at(-1)).toMatchObject({ title: "none", snippet: undefined });
		expect(leaks(sources)).toBe(false);
		expect(await search(same)).toEqual(await search());
		const unanswered = (await search(silent)).sources;
		expect(unanswered[0]!.snippet).toBe(NOT_SHOWN);
		expect(unanswered.at(-1)!.snippet).toBeUndefined();
	});

	it("openai: cited text that begins or ends within a secret", async () => {
		const text = `The key is ${SECRET} here.`;
		const at = text.indexOf(SECRET);
		const ranges = Array.from({ length: SECRET.length - 1 }, (_, n) => [
			[0, at + n + 1],
			[at + n + 1, text.length],
		]).flat();
		ranges.push([0, 7], [-1, 5], [5, 5], [500, 600]);
		const annotations = ranges.map(([start_index, end_index], n) => ({
			type: "url_citation",
			url: `https://example.com/${n}`,
			title: "O",
			start_index,
			end_index,
		}));
		const search = (keep?: Keep) =>
			searchOpenAIResponses({
				...common,
				limit: 100,
				model: model("openai", "openai-responses", "https://api.openai.com/v1"),
				fetch: async () =>
					Response.json({
						output: [
							{ type: "web_search_call", status: "completed", action: { type: "search", query: "q" } },
							{ type: "message", content: [{ type: "output_text", text, annotations }] },
						],
					}),
				...parts(keep),
			});
		const { sources, citations } = await search(mask);
		expect(leaks([sources, citations])).toBe(false);
		expect(sources.map(({ snippet }) => snippet).slice(-4)).toEqual(["The key", undefined, undefined, undefined]);
		expect(citations![0]!.citedText).toStartWith("The key is");
		expect(await search(same)).toEqual(await search());
		expect((await search(silent)).citations![0]!.citedText).toBe(NOT_SHOWN);
	});
});
