import { describe, expect, it } from "bun:test";
import {
	authPolicyFor,
	providerDisabledReason,
	providerListedFrom,
	providerLoginWarning,
} from "@lina-agent-runtime/catalog/compat/auth";
import { compileRuleDirectives } from "@lina-agent-runtime/catalog/compat/axes";
import { reviewedCollapseTable } from "@lina-agent-runtime/catalog/compat/collapse";
import { providerBaseUrl, providerEntry, seedModels } from "@lina-agent-runtime/catalog/compat/providers";
import { getClinePassModelMetadata } from "@lina-agent-runtime/catalog/provider-models/cline-pass";
import {
	projectOpenAIProReasoningAliases,
	simpleCompatModelManagerOptions,
} from "@lina-agent-runtime/catalog/provider-models/openai-compat";
import { mergeCopilotApiHeaders } from "@lina-agent-runtime/catalog/wire/github-copilot";
import { getDialectDefinition } from "../src/dialect/factory";
import { getEnvApiKey, getEnvApiKeyName } from "../src/env-api-key";
import { getJuiceValue } from "../src/providers/openai-shared";
import { schemaNeedsDraft202012Upgrade, upgradeJsonSchemaTo202012 } from "../src/utils/schema/draft";
import { isValidJsonSchema } from "../src/utils/schema/meta-validator";
import { sanitizeSchemaForStrictMode } from "../src/utils/schema/normalize";
import { findStrictToolSchemaViolation } from "../src/utils/schema/strict-tool-validation";

const PROTO_TAGS = [
	"constructor",
	"Constructor",
	"__proto__",
	"toString",
	"valueOf",
	"hasOwnProperty",
	"isPrototypeOf",
] as const;

function scan(dialect: "xml" | "minimax" | "anthropic", text: string, parseThinking: boolean) {
	const scanner = getDialectDefinition(dialect).createScanner({ parseThinking });
	return [...scanner.feed(text), ...scanner.flush()];
}

function collectText(dialect: "xml" | "minimax" | "anthropic", text: string, parseThinking: boolean): string {
	const events = scan(dialect, text, parseThinking);
	expect(events.every(event => event.type === "text")).toBe(true);
	return events.map(event => (event.type === "text" ? event.text : "")).join("");
}

describe("prototype-key tag preservation in xml, minimax, and anthropic dialects", () => {
	for (const dialect of ["xml", "minimax", "anthropic"] as const) {
		for (const parseThinking of [true, false] as const) {
			it(`${dialect} (parseThinking=${parseThinking}) preserves open, close, self-closing, and attributed prototype tags`, () => {
				for (const name of PROTO_TAGS) {
					const samples = [
						`Use the <${name}> tag. Then go on.`,
						`See </${name}> here. Then go on.`,
						`<${name}/> done.`,
						`<${name} a="1">x</${name}> end`,
					];
					for (const sample of samples) {
						expect(collectText(dialect, sample, parseThinking)).toBe(sample);
					}
				}
			});
		}
	}
});

describe("prototype-key lookup guards across audited ai and catalog modules", () => {
	it("env-api-key ignores Object.prototype keys", () => {
		for (const key of ["constructor", "toString", "valueOf", "hasOwnProperty", "__proto__"]) {
			expect(getEnvApiKey(key)).toBeUndefined();
			expect(getEnvApiKeyName(key)).toBeUndefined();
		}
	});

	it("getJuiceValue returns the default fallback for Object.prototype keys", () => {
		for (const key of ["constructor", "toString", "valueOf", "hasOwnProperty", "__proto__"]) {
			expect(getJuiceValue(key)).toBe(8);
		}
	});

	it("mergeCopilotApiHeaders preserves non-managed headers named like Object.prototype keys", () => {
		const headers: Record<string, string> = { "X-Custom": "ok", constructor: "keep-ctor", toString: "keep-str" };
		Object.defineProperty(headers, "__proto__", { value: "keep-proto", enumerable: true });
		const merged = mergeCopilotApiHeaders(headers);
		expect(merged["X-Custom"]).toBe("ok");
		expect(Object.getOwnPropertyDescriptor(merged, "constructor")?.value).toBe("keep-ctor");
		expect(Object.getOwnPropertyDescriptor(merged, "toString")?.value).toBe("keep-str");
		expect(Object.getOwnPropertyDescriptor(merged, "__proto__")?.value).toBe("keep-proto");
	});

	it("catalog auth, providers, collapse, cline-pass, and openai-compat ignore Object.prototype keys", () => {
		for (const key of ["constructor", "toString", "valueOf", "hasOwnProperty", "__proto__"]) {
			expect(authPolicyFor(key)).toBeUndefined();
			expect(providerDisabledReason(key)).toBeUndefined();
			expect(providerListedFrom(key)).toBeUndefined();
			expect(providerLoginWarning(key)).toBeUndefined();
			expect(providerEntry(key)).toBeUndefined();
			expect(providerBaseUrl(key)).toBeUndefined();
			expect(seedModels(key)).toEqual([]);
			expect(reviewedCollapseTable(key)).toBeUndefined();
			expect(getClinePassModelMetadata(key)).toBeUndefined();
			expect(() => compileRuleDirectives({ [key]: true })).toThrow(`unknown directive \`${key}\``);
			expect(() => simpleCompatModelManagerOptions(key)).toThrow(`unknown simple compat provider: ${key}`);
		}

		expect(() =>
			projectOpenAIProReasoningAliases([
				{
					id: "gpt-5",
					name: "GPT-5",
					api: "openai-completions",
					provider: "constructor",
					baseUrl: "https://example.invalid/v1",
					reasoning: false,
					input: ["text"],
					cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
					contextWindow: 128_000,
					maxTokens: 16_384,
				},
			]),
		).not.toThrow();
	});

	it("schema helpers do not treat Object.prototype keys as JSON Schema keywords or types", () => {
		expect(isValidJsonSchema({ type: "constructor" })).toBe(false);
		expect(isValidJsonSchema({ type: ["toString"] })).toBe(false);
		expect(schemaNeedsDraft202012Upgrade({ $schema: "constructor" })).toBe(false);
		expect(upgradeJsonSchemaTo202012({ $schema: "constructor" })).toEqual({ $schema: "constructor" });
		expect(findStrictToolSchemaViolation({ type: "constructor", const: 1 })).toBeNull();
		const sanitized = sanitizeSchemaForStrictMode({
			type: "object",
			properties: { a: { type: "string" } },
			constructor: "keep-me",
		});
		expect(Object.hasOwn(sanitized, "constructor")).toBe(true);
		expect(Object.getOwnPropertyDescriptor(sanitized, "constructor")?.value).toBe("keep-me");
	});
});
