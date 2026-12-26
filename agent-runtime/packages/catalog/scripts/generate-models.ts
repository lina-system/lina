#!/usr/bin/env bun

// Copilot model premium request multipliers by model identifier.
const COPILOT_PREMIUM_MULTIPLIERS: Record<string, number> = {
	"github-copilot/claude-haiku-4.5": 0.33,
	"github-copilot/claude-opus-4.6": 3,
	"github-copilot/gpt-4o": 0,
	"github-copilot/gpt-5.4-mini": 0.33,
	"github-copilot/grok-code-fast-1": 0.25,
};

import * as path from "node:path";
import { parseArgs } from "node:util";
import { AuthStorage } from "@lina-agent-runtime/ai";
import { getProviderDefinition } from "@lina-agent-runtime/ai/registry";
import { $env, getAgentDbPath } from "@lina-agent-runtime/utils";
import { buildModel } from "../src/build";
import { isExcludedModel, isRetiredProvider } from "../src/compat/behavior";
import { isBareIdReferenceProvider } from "../src/compat/behavior";
import { collapseVariants } from "../src/compat/collapse";
import { isKimiCodeEndpoint } from "../src/compat/kimi-code";
import { providerBaseUrl, providerEntries, providerEntry, seedModels } from "../src/compat/providers";
import type { CompiledProvider } from "../src/compat/types";
import { buildModelReferenceIndex, isZeroCostXaiOAuthReference } from "../src/identity/reference";
import {
	encodeModelCatalog,
	getCatalogProvider,
	getCatalogProviders,
	openModelCatalog,
} from "../src/model-catalog-format";
import { createModelManager } from "../src/model-manager";
import { resolveModelTokenizer } from "../src/model-tokenizer";
import { toModelSpec } from "../src/provider-models/bundled-references";
import {
	allowsUnauthenticatedCatalogDiscovery,
	type CatalogDiscoveryConfig,
	type CatalogProviderDescriptor,
	isCatalogDescriptor,
} from "../src/provider-models/descriptor-types";
import { PROVIDER_DESCRIPTORS } from "../src/provider-models/descriptors";
import { filterModelsDevCatalogRows } from "../src/provider-models/models-dev-policies";
import {
	buildFireworksFastSeed,
	buildXaiOAuthStaticSeed,
	fetchWellKnownModels,
	kimiCodeMaxTokens,
	MODELS_DEV_PROVIDER_DESCRIPTORS,
	mapModelsDevToModels,
	NANO_GPT_THINKING_SUFFIX_RE,
	openCodeProviderBaseUrlForApi,
	projectOpenAIProReasoningAliases,
	stripFireworksDeepSeekThinkingToggle,
} from "../src/provider-models/openai-compat";
import { type OpenAICodexAccount, openaiCodexModelManagerOptions } from "../src/provider-models/special";
import type { Api, Model, ModelSpec } from "../src/types";
import { cleanModelName } from "../src/utils";
import { mergeCopilotApiHeaders } from "../src/wire/github-copilot";
import {
	applyCanonicalLimitFallback,
	applyCatalogScores,
	applyGeneratedModelPolicies,
	applyOllamaCloudOutputCap,
	applyPricingPeerFallback,
	hasBillableCost,
	linkOpenAIPromotionTargets,
} from "./generated-policies";

const packageRoot = path.join(import.meta.dir, "..");

/**
 * Explicit allowlist controlling what `src/models.json` keeps after full catalog
 * generation. `true` retains every row for that provider; a list retains only
 * those model IDs. Unlisted providers stay out of `src/models.json` while
 * still feeding `src/bundled-references.json`.
 */
export const BUNDLED_CATALOG_KEEP: Readonly<Record<string, true | readonly string[]>> = {
	"alibaba-coding-plan": ["qwen3.7-plus"],
	"alibaba-token-plan": ["qwen3.7-plus", "qwen3.8-flash", "qwen3.8-max", "qwen3.8-max-preview"],
	"amazon-bedrock": [
		"anthropic.claude-opus-4-6-v1",
		"anthropic.claude-opus-5",
		"au.anthropic.claude-opus-5",
		"eu.anthropic.claude-opus-5",
		"global.amazon.nova-2-lite-v1:0",
		"global.anthropic.claude-opus-4-6-v1",
		"global.anthropic.claude-opus-5",
		"global.anthropic.claude-opus-5-5",
		"global.moonshotai.kimi-k3.1",
		"global.openai.gpt-5.6-luna",
		"us-gov.anthropic.claude-opus-5",
		"us.amazon.nova-lite-v1:0",
		"us.amazon.nova-micro-v1:0",
		"us.amazon.nova-premier-v1:0",
		"us.amazon.nova-pro-v1:0",
		"us.anthropic.claude-opus-4-8",
		"us.anthropic.claude-opus-5",
		"us.anthropic.claude-opus-5-5",
	],
	anthropic: [
		"claude-fable-5",
		"claude-fable-5-1",
		"claude-haiku-4-5",
		"claude-haiku-4-5-20251001",
		"claude-haiku-5-5",
		"claude-mythos-5",
		"claude-opus-4-5",
		"claude-opus-4-6",
		"claude-opus-4-7",
		"claude-opus-4-8",
		"claude-opus-5",
		"claude-opus-5-5",
		"claude-sonnet-4-5",
		"claude-sonnet-4-5-20250929",
		"claude-sonnet-4-6",
		"claude-sonnet-5",
		"claude-sonnet-5-5",
	],
	azure: ["gpt-5.5"],
	"bedrock-mantle": ["openai.gpt-5.6-luna", "openai.gpt-5.6-terra"],
	cerebras: ["gemma-4-31b", "gpt-oss-120b", "llama3.1-8b", "zai-glm-4.7"],
	"cline-pass": ["deepseek-v4.1-flash-1017", "kimi-k3", "qwen3.8-max"],
	"cloudflare-ai-gateway": ["alibaba/qwen3-max", "anthropic/claude-opus-5"],
	commandcode: ["claude-sonnet-5", "deepseek/deepseek-v4.1-flash", "typesafe/jev"],
	coreweave: ["openai/gpt-oss-120b", "zai-org/GLM-5.2"],
	cursor: [
		"claude-opus-5-high",
		"composer-2.5",
		"cursor-grok-4.5",
		"cursor-grok-4.6",
		"default",
		"gemini-3.7-flash",
		"gpt-5.4-nano",
		"gpt-5.5",
		"gpt-5.6-sol-fast",
		"kimi-k2.7-code",
		"kimi-k3-max",
	],
	deepinfra: [
		"Qwen/Qwen3-TTS",
		"Qwen/Qwen3.7-Max",
		"black-forest-labs/FLUX-2-pro",
		"deepseek-ai/DeepSeek-V4-Flash-0731",
		"hexgrad/Kokoro-82M",
		"sesame/csm-1b",
	],
	deepseek: true,
	devin: true,
	firepass: true,
	fireworks: [
		"deepseek-v4-flash",
		"deepseek-v4-pro",
		"deepseek-v4.1-flash",
		"glm-5.1",
		"glm-5.2",
		"glm-5.3",
		"gpt-oss-120b",
		"kimi-k2.6",
		"kimi-k2.7-code",
		"kimi-k3",
		"kimi-k3-fast",
		"minimax-m2.7",
		"qwen3.7-plus",
	],
	"github-copilot": [
		"claude-fable-5.1",
		"claude-haiku-5.5",
		"claude-opus-4.6",
		"claude-sonnet-4",
		"claude-sonnet-4.5",
		"gpt-4o",
		"gpt-5.2",
		"gpt-5.3-codex",
		"gpt-5.6-luna",
		"gpt-5.6-sol",
		"gpt-5.6-sol-1m",
		"gpt-6-sol",
		"gpt-6.1-sol",
		"gpt-6.2-sol",
		"grok-4.6",
		"grok-4.7",
		"grok-code-fast-1",
	],
	"gitlab-duo": ["duo-chat-opus-4-6"],
	"gitlab-duo-agent": true,
	google: [
		"gemini-2.0-flash",
		"gemini-2.5-flash",
		"gemini-2.5-flash-lite-preview-06-17",
		"gemini-2.5-pro",
		"gemini-3-pro-preview",
		"gemini-3.5-flash",
		"gemini-3.7-flash",
		"gemini-3.8-flash",
		"gemini-4-argon",
		"gemini-4-carbon",
		"gemini-4-hydrogen",
		"gemini-4-neon",
		"gemini-decision-1",
	],
	"google-vertex": [
		"claude-fable-5-1@default",
		"deepseek-ai/deepseek-v4.1-flash-1017-maas",
		"gemini-3.1-pro-preview",
		"gemini-3.5-flash",
		"gemini-4-neon",
	],
	groq: [
		"moonshotai/kimi-k2-instruct",
		"moonshotai/kimi-k2-instruct-0905",
		"openai/gpt-oss-120b",
		"openai/gpt-oss-20b",
		"qwen/qwen3.6-27b",
		"qwen/qwen3.8-27b",
	],
	kilo: ["anthropic/claude-opus-5", "giga-potato", "~anthropic/claude-sonnet-latest"],
	"kimi-code": ["k3", "k3-256k", "k3.1-pro", "k3.1-pro-highspeed", "kimi-for-coding"],
	"kimi-code-global": ["k3", "kimi-for-coding"],
	local: [
		"falcon-h1-90m",
		"fluid-speech-pro",
		"gigaam-multilingual-v2",
		"lfm2.5-230m",
		"nemotron-streaming-en-0.6b",
		"parakeet-tdt-0.6b-v2",
		"phonon-31m",
		"whisper-base",
		"whisper-large-v3-turbo",
	],
	meta: ["muse-spark-1.1", "muse-spark-1.3", "muse-spark-1.3-contributor"],
	minimax: ["MiniMax-M3", "MiniMax-M4"],
	"minimax-cn": ["MiniMax-M4"],
	"minimax-code": ["MiniMax-M2.5", "MiniMax-M4"],
	"minimax-code-cn": ["MiniMax-M4"],
	mistral: [
		"devstral-medium-latest",
		"mistral-large-4",
		"mistral-large-4-0",
		"mistral-medium-2604",
		"mistral-medium-latest",
		"mistral-small-2603",
		"mistral-small-latest",
		"pixtral-12b",
		"zai-glm-5-3",
		"zai-glm-5-3-flash",
	],
	moonshot: ["kimi-k2-0905-preview", "kimi-k2-thinking", "kimi-k2.6", "kimi-k2.7-code", "kimi-k3"],
	"muse-code": ["muse-spark-1.1", "muse-spark-1.3", "muse-spark-1.3-contributor"],
	nanogpt: ["anthropic/claude-opus-latest", "deepseek/deepseek-v4-pro", "openai/gpt-5.5"],
	nvidia: ["nvidia/llama-3.1-nemotron-70b-instruct", "qwen/qwen3.5-397b-a17b"],
	"ollama-cloud": ["deepseek-v4-pro", "gpt-oss:120b"],
	openai: [
		"daybreak-blue-latest",
		"daybreak-red-latest",
		"gpt-4",
		"gpt-4o",
		"gpt-4o-mini",
		"gpt-4o-mini-transcribe",
		"gpt-4o-transcribe",
		"gpt-5",
		"gpt-5-mini",
		"gpt-5.1",
		"gpt-5.1-codex-max",
		"gpt-5.2",
		"gpt-5.2-codex",
		"gpt-5.4",
		"gpt-5.5",
		"gpt-5.6",
		"gpt-5.6-cyber",
		"gpt-5.6-luna",
		"gpt-5.6-luna-pro",
		"gpt-5.6-sol",
		"gpt-5.6-sol-pro",
		"gpt-5.6-terra",
		"gpt-5.6-terra-pro",
		"gpt-6-astra",
		"gpt-6-luna",
		"gpt-6-luna-decisions",
		"gpt-6-sol",
		"gpt-6.1-sol",
		"gpt-6.1-terra",
		"gpt-6.2-sol",
		"gpt-6.2-sol-healthcare",
		"gpt-6.3-astra",
		"gpt-image-1",
		"gpt-realtime-2.1",
		"gpt-transcribe",
		"o4-mini",
		"text-embedding-3-large",
		"text-embedding-3-small",
		"text-embedding-ada-002",
		"whisper-1",
	],
	"openai-codex": [
		"gpt-5.6-luna",
		"gpt-5.6-sol",
		"gpt-5.6-terra",
		"gpt-6-astra",
		"gpt-6-luna",
		"gpt-6-sol",
		"gpt-6.1-sol",
		"gpt-image-2",
	],
	"opencode-go": [
		"deepseek-v4-flash",
		"deepseek-v4-pro",
		"deepseek-v4.1-flash",
		"glm-5.3-flash",
		"gpt-5.6-luna",
		"gpt-6-luna",
		"grok-4.6",
		"jev-1.13-free",
		"kimi-k2.7-code",
		"longcat-2.5-preview-free",
		"mimo-v2.5-pro",
		"minimax-m2.7",
		"muse-spark-1.2-contributor",
		"muse-spark-1.3-contributor",
	],
	"opencode-zen": [
		"big-pickle",
		"claude-haiku-5-5",
		"claude-opus-5",
		"gemini-3-pro",
		"gemini-3.7-flash",
		"gemini-decision-1",
		"gpt-5.5",
		"gpt-6-luna-decision",
		"jev-1.13",
		"jev-1.13-free",
		"jev-1.14",
		"kimi-k2.7-code",
		"muse-spark-1.3-contributor-free",
	],
	openrouter: [
		"alibaba/wan-2.7",
		"anthropic/claude-fable-5.1",
		"anthropic/claude-opus-4.6",
		"anthropic/claude-opus-5.5",
		"anthropic/claude-sonnet-4.5",
		"anthropic/claude-sonnet-4.6",
		"assemblyai/universal-3-6-pro",
		"black-forest-labs/flux.2-flex",
		"bytedance-seed/seedream-5-0-pro",
		"cohere/rerank-v3.5",
		"deepgram/nova-3",
		"deepseek/deepseek-v4-flash",
		"deepseek/deepseek-v4-flash-0731",
		"deepseek/deepseek-v4-flash-vision-exp",
		"deepseek/deepseek-v4-pro",
		"deepseek/deepseek-v4.1-flash-1017",
		"elevenlabs/scribe-v2",
		"google/gemini-3-pro-image-preview",
		"google/gemini-3.5-flash",
		"google/veo-3.1",
		"meta/muse-spark-1.3",
		"microsoft/mai-transcribe-1.5",
		"microsoft/mai-transcribe-2",
		"minimax/hailuo-3",
		"nvidia/nemotron-3.5-transcribe",
		"openai/gpt-4o-transcribe",
		"openai/gpt-5",
		"openai/gpt-5.5",
		"openai/gpt-transcribe",
		"openai/text-embedding-3-small",
		"openai/whisper-1",
		"openai/whisper-large-v3",
		"openai/whisper-large-v3-turbo",
		"openrouter/auto",
		"qwen/qwen3-14b",
		"qwen/qwen3-asr-1.7b",
		"qwen/qwen3-coder",
		"qwen/qwen3-embedding-8b",
		"typesafe/jev-1.14",
		"typesafe/jev-router",
		"x-ai/grok-stt-2.0",
		"z-ai/glm-4.7",
		"z-ai/glm-5.2",
		"z-ai/glm-5.3-flash",
		"~anthropic/claude-fable-latest",
		"~anthropic/claude-opus-latest",
		"~google/gemini-flash-latest",
		"~typesafe/jev-latest",
	],
	synthetic: ["hf:zai-org/GLM-5.3", "hf:zai-org/GLM-5.3-Flash"],
	together: ["deepseek-ai/DeepSeek-V4.1-Flash", "moonshotai/Kimi-K2.7-Code"],
	typesafe: true,
	umans: ["umans-coder"],
	venice: ["llama-3.3-70b", "openai-gpt-55", "qwen3-6-35b-a3b"],
	"wafer-serverless": [
		"GLM-5.1",
		"Kimi-K2.6",
		"Qwen3.5-397B-A17B",
		"Qwen3.6-35B-A3B",
		"deepseek-v4-flash",
		"deepseek-v4-pro",
		"qwen3.7-max",
	],
	web: true,
	xai: ["grok-2", "grok-3-fast", "grok-4.5", "grok-4.6", "grok-4.7", "grok-imagine-image", "grok-tts"],
	"xai-oauth": [
		"grok-4.20-0309-reasoning",
		"grok-4.5",
		"grok-4.6",
		"grok-4.7",
		"grok-build",
		"grok-imagine-image",
		"grok-tts",
		"grok-voice-transcribe-2.0",
	],
	xiaomi: ["mimo-v2.6-flash", "mimo-v2.6-pro"],
	"xiaomi-token-plan-ams": ["mimo-v2.6-flash"],
	"xiaomi-token-plan-cn": ["mimo-v2.6-flash", "mimo-v2.6-pro", "mimo-v2.6-pro-ultraspeed"],
	"xiaomi-token-plan-sgp": ["mimo-v2.6-flash"],
	"yolo-auto": ["qwen3.8-27b", "yolo"],
	zai: ["glm-4.5-flash", "glm-5.2", "glm-5.3", "glm-5.3-flash", "glm-5.4", "glm-5v-turbo"],
	"zhipu-coding-plan": ["glm-5.1", "glm-5.2", "glm-5.3-flashx", "glm-5.4"],
};

const BUNDLED_CATALOG_KEEP_SETS = new Map<string, true | ReadonlySet<string>>(
	Object.entries(BUNDLED_CATALOG_KEEP).map(([provider, rule]) => [provider, rule === true ? true : new Set(rule)]),
);

function setCatalogEntry<V>(record: Record<string, V>, key: string, value: V): void {
	if (key === "__proto__") {
		Object.defineProperty(record, key, { value, writable: true, enumerable: true, configurable: true });
	} else {
		record[key] = value;
	}
}

/** Materialize an `encodeModelCatalog`-encoded JSON file into cloned provider maps. */
export async function readCatalogFile(filePath: string): Promise<Record<string, Record<string, Model<Api>>>> {
	const catalog = openModelCatalog(await Bun.file(filePath).json());
	const out: Record<string, Record<string, Model<Api>>> = {};
	for (const provider of getCatalogProviders(catalog)) {
		const models = getCatalogProvider(catalog, provider);
		if (!models) continue;
		const cloned: Record<string, Model<Api>> = {};
		for (const id in models) {
			if (!Object.hasOwn(models, id)) continue;
			setCatalogEntry(cloned, id, structuredClone(models[id]!));
		}
		setCatalogEntry(out, provider, cloned);
	}
	return out;
}

/** Prune a full catalog to the exact providers and model IDs listed in {@link BUNDLED_CATALOG_KEEP}. */
export function pruneBundledCatalogModels(
	catalog: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>,
): Record<string, Record<string, Model<Api>>> {
	const out: Record<string, Record<string, Model<Api>>> = {};
	for (const provider of Object.keys(catalog).sort()) {
		if (DISCOVERY_ONLY_PROVIDERS.has(provider) || isRetiredProvider(provider)) continue;
		const rule = BUNDLED_CATALOG_KEEP_SETS.get(provider);
		if (!rule) continue;
		const providerModels = catalog[provider];
		if (!providerModels) continue;
		const kept: Record<string, Model<Api>> = {};
		for (const id of Object.keys(providerModels).sort()) {
			if (rule !== true && !rule.has(id)) continue;
			const model = providerModels[id];
			if (model) setCatalogEntry(kept, id, model);
		}
		if (Object.keys(kept).length > 0) setCatalogEntry(out, provider, kept);
	}
	return out;
}

/**
 * Merge freshly generated provider rows into the committed reference catalog,
 * carrying forward rows for providers that were not fetched during this run.
 */
export function mergeReferenceCatalog(
	generatedCatalog: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>,
	previousReferenceCatalog: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>,
	replacedProviders: ReadonlySet<string>,
): Record<string, Record<string, Model<Api>>> {
	const merged: Record<string, Record<string, Model<Api>>> = {};
	for (const provider of Object.keys(previousReferenceCatalog)) {
		if (DISCOVERY_ONLY_PROVIDERS.has(provider) || isRetiredProvider(provider)) continue;
		if (replacedProviders.has(provider)) continue;
		const models = previousReferenceCatalog[provider];
		if (models && Object.keys(models).length > 0) setCatalogEntry(merged, provider, { ...models });
	}
	for (const provider of replacedProviders) {
		if (DISCOVERY_ONLY_PROVIDERS.has(provider) || isRetiredProvider(provider)) continue;
		const models = generatedCatalog[provider];
		if (models && Object.keys(models).length > 0) setCatalogEntry(merged, provider, { ...models });
		else delete merged[provider];
	}
	return merged;
}

/**
 * Select the minimal bare-id reference rows so `encodeModelCatalog` +
 * `buildModelReferenceIndex` reproduces the full catalog's `exact` and
 * `suffixAlias` maps in sorted `(provider, id)` order with zero custom tie-break metadata.
 */
export function selectMinimalReferenceCatalog(
	catalog: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>,
): Record<string, Record<string, Model<Api>>> {
	const bare: Model<Api>[] = [];
	for (const provider of Object.keys(catalog).sort()) {
		if (!isBareIdReferenceProvider(provider)) continue;
		const providerModels = catalog[provider];
		if (!providerModels) continue;
		for (const id of Object.keys(providerModels).sort()) {
			const model = providerModels[id];
			if (model && !isZeroCostXaiOAuthReference(model)) bare.push(model);
		}
	}
	const fullIndex = buildModelReferenceIndex(bare);
	const firstByKey = new Map<string, Model<Api>>();
	for (const model of bare) {
		const key = model.id.trim().toLowerCase();
		if (!firstByKey.has(key)) firstByKey.set(key, model);
	}
	const selected = new Map<string, Model<Api>>();
	const add = (model: Model<Api>) => selected.set(`${model.provider}\0${model.id}`, model);
	for (const model of fullIndex.exact.values()) add(model);

	// JS Map preserves the key position of the first inserter, even after a higher-ranked
	// row replaces its value. Keep any earlier slot-reserver needed for tied suffix aliases.
	for (let pass = 0; pass < 8; pass++) {
		const sorted = [...selected.values()].sort(
			(a, b) =>
				(a.provider < b.provider ? -1 : a.provider > b.provider ? 1 : 0) ||
				(a.id < b.id ? -1 : a.id > b.id ? 1 : 0),
		);
		const current = buildModelReferenceIndex(sorted);
		let added = 0;
		for (const [alias, expected] of fullIndex.suffixAlias) {
			const actual = current.suffixAlias.get(alias);
			if (actual?.provider === expected.provider && actual?.id === expected.id) continue;
			const first = firstByKey.get(expected.id.trim().toLowerCase());
			if (first && !selected.has(`${first.provider}\0${first.id}`)) {
				add(first);
				added++;
			}
		}
		if (added === 0) break;
	}

	const out: Record<string, Record<string, Model<Api>>> = {};
	for (const model of selected.values()) {
		let bucket = out[model.provider];
		if (!bucket) {
			bucket = {};
			setCatalogEntry(out, model.provider, bucket);
		}
		setCatalogEntry(bucket, model.id, model);
	}
	return out;
}

export interface GeneratedCatalogInput {
	models: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>;
	previousReferences: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>;
	replacedReferenceProviders: ReadonlySet<string>;
}

export interface CatalogProviderBatchLike {
	descriptor: Pick<CatalogProviderDescriptor, "providerId" | "dynamicModelsAuthoritative">;
	models: readonly ModelSpec[];
	succeeded: boolean;
}

/**
 * A provider is authoritative once its endpoint snapshot can replace the
 * stencil.so / previous-snapshot rows. Requiring fetched models keeps a
 * flaky empty-but-200 discovery from silently wiping another provider's
 * bundled catalog; only alibaba-token-plan treats an empty success as
 * authoritative, because its `/models` allowlist reflects the subscribed
 * edition and must not be widened by the curated seed below.
 */
export function isAuthoritativeCatalogBatch(batch: CatalogProviderBatchLike): boolean {
	return (
		batch.descriptor.dynamicModelsAuthoritative === true &&
		(batch.models.length > 0 || (batch.succeeded && batch.descriptor.providerId === "alibaba-token-plan"))
	);
}

export interface ReplacedReferenceProvidersInput {
	selectedProvider?: string;
	modelsDevModels: readonly ModelSpec[];
	catalogProviderModelBatches: readonly CatalogProviderBatchLike[];
	authoritativeSpecialDiscoveryProviders: ReadonlySet<string>;
	kimiCodeGlobalDiscovered: boolean;
	seededProviderEntries?: readonly CompiledProvider[];
	generatedModels: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>;
	previousReferences: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>;
}

/**
 * Select providers whose generated rows replace their committed entries in
 * `src/bundled-references.json`. Single-provider runs use the exact same
 * authority rules as full runs so a failed fetch or empty 200 discovery never
 * shrinks reference rows down to pruned `src/models.json` fallbacks.
 */
export function selectReplacedReferenceProviders(input: ReplacedReferenceProvidersInput): Set<string> {
	const { selectedProvider } = input;
	if (selectedProvider !== undefined && isRetiredProvider(selectedProvider)) {
		return new Set([selectedProvider]);
	}

	const replaced = new Set<string>();
	for (const model of input.modelsDevModels) replaced.add(model.provider);
	for (const batch of input.catalogProviderModelBatches) {
		if (isAuthoritativeCatalogBatch(batch)) replaced.add(batch.descriptor.providerId);
	}
	for (const provider of input.authoritativeSpecialDiscoveryProviders) replaced.add(provider);
	if (input.kimiCodeGlobalDiscovered || replaced.has("kimi-code")) {
		replaced.add("kimi-code-global");
	}
	const seededEntries = input.seededProviderEntries ?? [...seededProviders("upstream"), ...seededProviders("seed")];
	for (const entry of seededEntries) {
		const models = input.generatedModels[entry.id];
		const hasRows = models !== undefined && Object.keys(models).length > 0;
		if (
			hasRows &&
			(STATIC_SEED_COMPLETE_PROVIDERS.has(entry.id) ||
				(entry.seed?.bundle === "empty" && !input.previousReferences[entry.id]))
		) {
			replaced.add(entry.id);
		}
	}

	if (selectedProvider !== undefined) {
		return replaced.has(selectedProvider) ? new Set([selectedProvider]) : new Set();
	}
	return replaced;
}

/** Encode both `src/models.json` and `src/bundled-references.json` deterministically via `encodeModelCatalog`. */
export function buildGeneratedCatalogFiles(input: GeneratedCatalogInput): {
	modelsJson: string;
	referencesJson: string;
} {
	const prunedModels = pruneBundledCatalogModels(input.models);
	const mergedReferences = mergeReferenceCatalog(
		input.models,
		input.previousReferences,
		input.replacedReferenceProviders,
	);
	const minimalReferences = selectMinimalReferenceCatalog(mergedReferences);
	return {
		modelsJson: encodeModelCatalog(prunedModels),
		referencesJson: encodeModelCatalog(minimalReferences),
	};
}

/** Write both generated catalog JSON files under `outputDir/src/`. */
export async function writeGeneratedCatalogFiles(outputDir: string, input: GeneratedCatalogInput): Promise<void> {
	const { modelsJson, referencesJson } = buildGeneratedCatalogFiles(input);
	await Bun.write(path.join(outputDir, "src/models.json"), modelsJson);
	await Bun.write(path.join(outputDir, "src/bundled-references.json"), referencesJson);
}

/**
 * Local/self-hosted providers (Ollama, vLLM, LM Studio, LiteLLM, Bifrost). Their model
 * catalogs are whatever happens to be running on the machine that invokes the
 * generator — bundling them would leak machine-specific endpoints (e.g.
 * `http://localhost:4000/v1`) into the committed snapshot. They are discovered
 * dynamically at runtime instead, so they are never fetched during generation
 * and never written to models.json.
 */
const DISCOVERY_ONLY_PROVIDERS = new Set(["ollama", "vllm", "lm-studio", "litellm", "bifrost"]);
/**
 * Credential-scoped catalogs (Devin's Cascade roster is gated per account/team
 * via `allowed_model_uids`). Fetching them during generation would bake one
 * private account's entitlements into the shared bundle, and those rows then
 * survive forever as previous-snapshot zombies: a later regen without that
 * credential can never mark the provider authoritative to prune them. These
 * providers are never fetched at generation time and their previous-snapshot
 * rows are dropped — the curated static seed is the only bundled surface, and
 * runtime discovery is authoritative per credential (mirrors the GitLab Duo
 * fallback-only policy below).
 */
const CREDENTIAL_SCOPED_PROVIDERS = new Set([
	"arkanecloud",
	"devin",
	"sambanova",
	"otari",
	"modal",
	"refuseless",
	"verda",
]);
/**
 * Providers whose authored seed is the complete documented fallback
 * catalog: their previous-snapshot rows are never resurrected, so an id
 * the host retired (e.g. CoralBricks' GLM 5.3 Flash, 2026-10-07) cannot
 * return as a previous-snapshot zombie. `local` lists exactly the on-device
 * workers this build ships, so a replaced one (Kokoro → Phonon) drops out.
 */
const STATIC_SEED_COMPLETE_PROVIDERS = new Set(["yolo-auto", "coralbricks", "local"]);

/**
 * The rows one provider's authored seed (`rules/providers/<id>.kdl`) contributes
 * to this regeneration, per its `bundle` policy:
 * - `always`: every regen (same-id upstream/discovery rows still win dedup).
 * - `fallback`: only when the provider's authoritative discovery did not succeed.
 * - `empty`: only when no other source produced a row for the provider.
 * - `never`: runtime-only rows the provider's model manager serves itself.
 *
 * xai-oauth projects curated chat rows into Responses specs while preserving
 * runner seed transports. The bundle carries both so configured roles resolve
 * synchronously before live discovery completes.
 */
function bundledSeedRows(
	entry: CompiledProvider,
	models: readonly ModelSpec[],
	authoritativeProviders: ReadonlySet<string>,
): readonly ModelSpec[] {
	switch (entry.seed?.bundle) {
		case undefined:
		case "never":
			return [];
		case "fallback":
			if (authoritativeProviders.has(entry.id)) return [];
			break;
		case "empty":
			if (models.some(model => model.provider === entry.id)) return [];
			break;
		case "always":
			break;
	}
	return entry.id === "xai-oauth" ? buildXaiOAuthStaticSeed() : seedModels(entry.id);
}

/** Catalog providers whose seed rows carry the given precedence. */
function seededProviders(precedence: "upstream" | "seed"): CompiledProvider[] {
	const entries = providerEntries();
	const out: CompiledProvider[] = [];
	for (const id in entries) {
		const entry = entries[id];
		if (entry.seed?.precedence === precedence) out.push(entry);
	}
	return out;
}

/**
 * Restores unfetched rows from a previous generated catalog while pruning
 * providers whose snapshots are no longer valid and ids `exclude-models` now
 * drops. The current regen re-adds authored seed rows itself.
 */
export function mergePreviousSnapshotModels(
	models: readonly ModelSpec[],
	previousModels: Readonly<Record<string, Readonly<Record<string, Model<Api>>>>>,
	excludedProviders: ReadonlySet<string>,
): ModelSpec[] {
	const merged = [...models];
	const fetchedKeys = new Set(models.map(model => `${model.provider}/${model.id}`));
	for (const provider in previousModels) {
		const providerModels = previousModels[provider];
		for (const id in providerModels) {
			const model = toModelSpec(providerModels[id]);
			if (
				!fetchedKeys.has(`${model.provider}/${model.id}`) &&
				!DISCOVERY_ONLY_PROVIDERS.has(model.provider) &&
				!CREDENTIAL_SCOPED_PROVIDERS.has(model.provider) &&
				!STATIC_SEED_COMPLETE_PROVIDERS.has(model.provider) &&
				!isRetiredProvider(model.provider) &&
				!excludedProviders.has(model.provider) &&
				!isExcludedModel(model.provider, model.id)
			) {
				merged.push(model);
			}
		}
	}
	return merged;
}

async function resolveProviderApiKey(providerId: string, catalog: CatalogDiscoveryConfig): Promise<string | undefined> {
	for (const envVar of catalog.envVars ?? []) {
		const value = $env[envVar as keyof typeof $env];
		if (typeof value === "string" && value.length > 0) {
			return value;
		}
	}

	try {
		const authStorage = await AuthStorage.create(getAgentDbPath());
		try {
			const storedApiKey = await authStorage.keys.get(providerId);
			if (storedApiKey) {
				return storedApiKey;
			}
			if (catalog.oauthProvider) {
				// AuthStorage.keys.get refreshes through the broker-aware
				// single-flighted machinery, so a build-time invocation no
				// longer silently falls back to bundled models when an
				// expired-but-refreshable OAuth credential is on disk.
				const oauthKey = await authStorage.keys.get(catalog.oauthProvider);
				if (oauthKey) {
					return oauthKey;
				}
			}
		} finally {
			authStorage.close();
		}
	} catch (err) {
		console.warn(
			`Warning: Failed to retrieve credentials for ${providerId}:`,
			err instanceof Error ? err.message : String(err),
		);
	}

	return undefined;
}
type CatalogProviderFetchResult = { models: ModelSpec[]; succeeded: boolean };

async function fetchProviderModelsFromCatalog(
	descriptor: CatalogProviderDescriptor,
): Promise<CatalogProviderFetchResult> {
	const apiKey = await resolveProviderApiKey(descriptor.providerId, descriptor.catalogDiscovery);

	if (!apiKey && !allowsUnauthenticatedCatalogDiscovery(descriptor)) {
		console.log(`No ${descriptor.catalogDiscovery.label} credentials found (env or agent.db), using fallback models`);
		return { models: [], succeeded: false };
	}

	try {
		console.log(`Fetching models from ${descriptor.catalogDiscovery.label} model manager...`);
		const discoveryConfig = { apiKey };
		const preparedConfig =
			getProviderDefinition(descriptor.providerId)?.prepareModelDiscovery?.(discoveryConfig) ?? discoveryConfig;
		const managerOptions = descriptor.createModelManagerOptions(preparedConfig);
		const manager = createModelManager(managerOptions);
		const result = await manager.refresh("online");
		// `stale: true` means the dynamic fetch failed and the manager fell back
		// to merging the local agent.db model cache over the static catalog —
		// fine for a live session ("stale state remains visible"), poison for a
		// committed bundle: cache rows written by older code leak outdated
		// limits into models.json (e.g. the xai-oauth maxTokens regression).
		// Treat it like missing credentials so the prev-snapshot/curated-seed
		// fallback applies instead.
		if (result.stale) {
			console.warn(
				`${descriptor.catalogDiscovery.label} dynamic fetch failed (stale cache merge), using fallback models`,
			);
			return { models: [], succeeded: false };
		}
		const models = result.models.filter(model => model.provider === descriptor.providerId);
		if (models.length === 0) {
			console.warn(`${descriptor.catalogDiscovery.label} discovery returned no models`);
			return { models: [], succeeded: true };
		}
		console.log(`Fetched ${models.length} models from ${descriptor.catalogDiscovery.label} model manager`);
		// Keep discovery rows as specs until policies finish; the final bundle is fully materialized below.
		return { models: models.map(model => toModelSpec(model)), succeeded: true };
	} catch (error) {
		console.error(`Failed to fetch ${descriptor.catalogDiscovery.label} models:`, error);
		return { models: [], succeeded: false };
	}
}

async function loadModelsDevData(): Promise<ModelSpec[]> {
	try {
		console.log("Fetching stencil.so catalog from catalog.stencil.so...");
		const data = await fetchWellKnownModels();
		const models = mapModelsDevToModels(data as Record<string, unknown>, MODELS_DEV_PROVIDER_DESCRIPTORS);
		models.sort((a, b) => a.id.localeCompare(b.id));
		console.log(`Loaded ${models.length} models from stencil.so`);
		return models;
	} catch (error) {
		console.error("Failed to load stencil.so data:", error);
		return [];
	}
}

function createGlobalModelsDevReferenceMap(modelsDevModels: readonly ModelSpec[]): Map<string, ModelSpec> {
	// NanoGPT publishes a model's thinking route as a separate `<id>:thinking`
	// row, so its base row carries `reasoning: false`. The base is still
	// reasoning-capable when that sibling exists; without this the sibling's
	// larger limits make the non-thinking row the cross-provider reference and
	// its `reasoning: false` overwrites every same-id row (#18673).
	const thinkingBaseKeys = new Set<string>();
	for (const model of modelsDevModels) {
		const match = NANO_GPT_THINKING_SUFFIX_RE.exec(model.id);
		if (match && model.reasoning) {
			thinkingBaseKeys.add(`${model.provider}/${model.id.slice(0, match.index)}`);
		}
	}
	const references = new Map<string, ModelSpec>();
	for (const row of modelsDevModels) {
		const model =
			!row.reasoning && thinkingBaseKeys.has(`${row.provider}/${row.id}`) ? { ...row, reasoning: true } : row;
		const existing = references.get(model.id);
		if (!existing) {
			references.set(model.id, model);
			continue;
		}
		if ((model.contextWindow ?? 0) > (existing.contextWindow ?? 0)) {
			references.set(model.id, model);
			continue;
		}
		if (
			(model.contextWindow ?? 0) === (existing.contextWindow ?? 0) &&
			(model.maxTokens ?? 0) > (existing.maxTokens ?? 0)
		) {
			references.set(model.id, model);
		}
	}
	return references;
}

export function applyGlobalModelsDevFallback(
	models: readonly ModelSpec[],
	modelsDevModels: readonly ModelSpec[],
): ModelSpec[] {
	const providerScopedKeys = new Set(modelsDevModels.map(model => `${model.provider}/${model.id}`));
	const globalReferences = createGlobalModelsDevReferenceMap(modelsDevModels);
	return models.map(model => {
		if (
			providerScopedKeys.has(`${model.provider}/${model.id}`) ||
			model.provider === "devin" ||
			model.provider === "baseten" ||
			// Meta's first-party rows come from the reviewed seed; a same-id
			// gateway row would overwrite their display names.
			model.provider === "meta" ||
			// Providers whose discovery is the deployment truth and whose
			// corrections live in KDL opt out of same-id reference fills.
			providerEntry(model.provider)?.skipCrossProviderReferenceFills === true
		) {
			return model;
		}
		// ClinePass free-tier entries arrive manager-complete: enriched from the
		// bundled upstream reference and carrying a tier-marked name. The same-id
		// overlay would overwrite their names with the reference's display name
		// (dropping the "(free)" marker) and flip reasoning from unrelated
		// same-id data, diverging the bundle from the runtime roster. Their raw
		// wire tag marks them as manager-complete. (`.api` equality narrows the
		// generic, making the compat field access sound.)
		if (
			model.provider === "cline-pass" &&
			model.api === "openai-completions" &&
			(model as ModelSpec<"openai-completions">).compat?.wireModelIdMode === "raw"
		) {
			return model;
		}
		const reference = globalReferences.get(model.id);
		if (!reference) {
			return model;
		}
		return {
			...model,
			name: reference.name,
			reasoning: reference.reasoning,
			input: reference.input,
			// Fill unknown endpoint limits from same-id stencil.so references, but keep
			// provider-specific values when discovery returned them explicitly.
			contextWindow: model.contextWindow ?? reference.contextWindow,
			maxTokens: model.maxTokens ?? reference.maxTokens,
			int: model.int ?? reference.int,
			tps: model.tps ?? reference.tps,
		};
	});
}

function applyPremiumMultiplierOverrides(models: readonly ModelSpec[]): ModelSpec[] {
	return models.map(model => {
		const premiumMultiplier = COPILOT_PREMIUM_MULTIPLIERS[`${model.provider}/${model.id}`];
		if (premiumMultiplier === undefined) {
			return model;
		}
		if (model.premiumMultiplier === premiumMultiplier) {
			return model;
		}
		return {
			...model,
			premiumMultiplier,
		};
	});
}

function applyUmansPricingFallback(models: readonly ModelSpec[], modelsDevModels: readonly ModelSpec[]): ModelSpec[] {
	const paygCosts = new Map<string, ModelSpec["cost"]>();
	for (const model of modelsDevModels) {
		if (model.provider === "umans" && hasBillableCost(model.cost)) {
			paygCosts.set(model.id, model.cost);
		}
	}

	// The public endpoint exposes this technical alias for Umans Flash, but
	// stencil.so publishes pricing only for the recommended `umans-flash` id.
	const flashCost = paygCosts.get("umans-flash");
	if (flashCost) {
		paygCosts.set("umans-qwen3.6-35b-a3b", flashCost);
	}

	return models.map(model => {
		if (model.provider !== "umans" || hasBillableCost(model.cost)) {
			return model;
		}
		const cost = paygCosts.get(model.id);
		return cost ? { ...model, cost: { ...cost } } : model;
	});
}

function applyCodexPricingFallback(models: readonly ModelSpec[]): ModelSpec[] {
	const openAIModels = new Map(
		models
			.filter(model => model.provider === "openai" && hasBillableCost(model.cost))
			.map(model => [model.id, model.cost]),
	);

	return models.map(model => {
		if (model.provider !== "openai-codex" || model.api !== "openai-codex-responses") {
			return model;
		}
		if (hasBillableCost(model.cost)) {
			return model;
		}

		// Daybreak standard pricing is rule-owned (`providers/openai-codex.kdl`
		// cost-patch); only same-id openai mirrors remain generator-applied.
		const openAICost = openAIModels.get(model.id);
		if (!openAICost) {
			return model;
		}

		return {
			...model,
			cost: { ...openAICost },
		};
	});
}

/**
 * Kimi Code discovery snapshots carried maxTokens=32000 uniformly (#6711); pin
 * the documented per-family output ceilings and leave legacy K2 rows as-is.
 * Other hosts' Kimi output caps are rule-owned (`max-tokens-ceiling`).
 */
function applyKimiCodeMaxTokens(models: readonly ModelSpec[]): ModelSpec[] {
	return models.map(model => {
		if (!isKimiCodeEndpoint(model)) return model;
		const capped = kimiCodeMaxTokens(model.provider, model.id, model.maxTokens);
		return capped === model.maxTokens ? model : { ...model, maxTokens: capped };
	});
}

/**
 * Both Kimi Code regions serve the same roster from region-scoped hosts, and
 * generation usually holds a credential for at most one of them. When the
 * global provider was not discovered live, mirror the mainland `kimi-code`
 * rows onto the global host so `kimi-code-global` still ships a usable bundled
 * roster. A live global `/models` snapshot is authoritative and is kept as-is.
 */
function projectKimiCodeGlobalModels(models: ModelSpec[]): ModelSpec[] {
	// The global host is rule-owned (`base-url` node in providers/kimi-code-global.kdl).
	const globalBaseUrl = providerBaseUrl("kimi-code-global");
	if (!globalBaseUrl) {
		throw new Error("kimi-code-global declares no managed base URL (`base-url` in providers/kimi-code-global.kdl)");
	}
	const projected = models
		.filter(model => model.provider === "kimi-code")
		.map(model => ({ ...model, provider: "kimi-code-global", baseUrl: globalBaseUrl }));
	return [...models, ...projected];
}

/**
 * Fireworks' DeepSeek V4 endpoint accepts the user's effort through
 * `reasoning_effort` and rejects the DeepSeek-native binary `thinking` toggle
 * when both are present. Strip stale reference metadata from generated fallbacks.
 */
function applyFireworksDeepSeekReasoningShape(models: readonly ModelSpec[]): ModelSpec[] {
	return models.map(model => {
		if (model.provider !== "fireworks" || model.api !== "openai-completions") return model;
		// `.api` equality doesn't narrow the generic; the guard makes this cast sound.
		return stripFireworksDeepSeekThinkingToggle(model as ModelSpec<"openai-completions">, model.id);
	});
}

async function generateModels(selectedProvider?: string) {
	// Generator policies may mutate nested specs, so each snapshot row owns its values.
	const prevModelsJson = await readCatalogFile(path.join(packageRoot, "src/models.json"));
	const prevReferencesJson = await readCatalogFile(path.join(packageRoot, "src/bundled-references.json"));
	// Retire a single provider without refreshing unrelated model rows.
	if (selectedProvider !== undefined && isRetiredProvider(selectedProvider)) {
		const models = { ...prevModelsJson };
		delete models[selectedProvider];
		await writeGeneratedCatalogFiles(packageRoot, {
			models,
			previousReferences: prevReferencesJson,
			replacedReferenceProviders: new Set([selectedProvider]),
		});
		console.log(`Removed ${selectedProvider} from src/models.json and src/bundled-references.json`);
		return;
	}
	// Fetch models from dynamic sources.
	const modelsDevModels = await loadModelsDevData();
	const catalogProviderDescriptors = PROVIDER_DESCRIPTORS.filter(
		(descriptor): descriptor is CatalogProviderDescriptor =>
			isCatalogDescriptor(descriptor) &&
			!DISCOVERY_ONLY_PROVIDERS.has(descriptor.providerId) &&
			!CREDENTIAL_SCOPED_PROVIDERS.has(descriptor.providerId) &&
			(selectedProvider === undefined || descriptor.providerId === selectedProvider),
	);
	const catalogProviderModelBatches = await Promise.all(
		catalogProviderDescriptors.map(async descriptor => ({
			descriptor,
			...(await fetchProviderModelsFromCatalog(descriptor)),
		})),
	);
	const authoritativeCatalogProviders = new Set(
		catalogProviderModelBatches.filter(isAuthoritativeCatalogBatch).map(batch => batch.descriptor.providerId),
	);
	const catalogProviderModels = catalogProviderModelBatches.flatMap(batch => batch.models);
	const bundledModelsDevModels = modelsDevModels.filter(model => !authoritativeCatalogProviders.has(model.provider));
	// Combine models. stencil.so has priority unless a provider's successful endpoint
	// discovery is authoritative; those endpoint snapshots replace stencil.so rows.
	// `exclude-models` filters upstream rows as they enter (here, special
	// discovery, previous snapshot); authored seed rows never pass through it, so
	// a family exclusion cannot drop a provider's own seeded row.
	let allModels = applyGlobalModelsDevFallback(
		filterModelsDevCatalogRows([...bundledModelsDevModels, ...catalogProviderModels]),
		modelsDevModels,
	);

	// Authored seed rows (`rules/providers/<id>.kdl`) whose upstream rows win
	// dedup. Pushed before the previous-snapshot merge so the current seed, not
	// a stale snapshot copy, is the fallback row.
	for (const entry of seededProviders("upstream")) {
		allModels.push(...bundledSeedRows(entry, allModels, authoritativeCatalogProviders));
	}
	// Seed Fireworks "Fast" serving-path variants (`<id>-fast`). Fast routers are
	// not enumerated by the serverless control-plane list, so discovery never
	// surfaces them; the seed projects each base entry into a fast variant.
	// Deduped behind any identical previous-snapshot entry.
	allModels.push(...buildFireworksFastSeed());

	const specialDiscoveries: Array<{
		label: string;
		providerId: string;
		authoritative: boolean;
		models: ReturnType<typeof filterModelsDevCatalogRows>;
	}> = [];
	const authoritativeSpecialDiscoveryProviders = new Set<string>();
	for (const discovery of specialDiscoveries) {
		if (discovery.models.length > 0) {
			console.log(`Added ${discovery.models.length} models from ${discovery.label} discovery`);
			allModels.push(...filterModelsDevCatalogRows(discovery.models));
			if (discovery.authoritative) {
				authoritativeSpecialDiscoveryProviders.add(discovery.providerId);
			}
		}
	}

	const modelsDevSnapshotExcludedProviders = new Set<string>();
	for (const model of modelsDevModels) {
		if (model.provider === "google-vertex") {
			modelsDevSnapshotExcludedProviders.add(model.provider);
		}
	}
	// Merge previous models.json entries as fallback for provider/model pairs not
	// fetched dynamically. Providers covered by authoritative endpoint discovery
	// or authoritative stencil.so sources keep that upstream list exactly, so
	// retired entries from the previous snapshot do not reappear during regeneration.
	// Discovery-only providers (local inference servers) — never bundle static models.
	const previousSnapshotExcludedProviders = new Set([
		...authoritativeCatalogProviders,
		...authoritativeSpecialDiscoveryProviders,
		...modelsDevSnapshotExcludedProviders,
		"firepass",
		// Live-discovered or re-projected from `kimi-code` below; never resurrected from the previous snapshot.
		"kimi-code-global",
	]);

	// Previous-snapshot entries may carry an older ThinkingConfig vocabulary;
	// applyGeneratedModelPolicies re-bakes `thinking` for every model, so the
	// inbound shape is irrelevant beyond identity/pricing/compat fields.
	allModels = mergePreviousSnapshotModels(allModels, prevModelsJson, previousSnapshotExcludedProviders);
	const kimiCodeGlobalDiscovered = catalogProviderModelBatches.some(
		batch => batch.descriptor.providerId === "kimi-code-global" && batch.succeeded && batch.models.length > 0,
	);
	if (!kimiCodeGlobalDiscovered) {
		allModels = projectKimiCodeGlobalModels(allModels);
	}
	allModels = applyGlobalModelsDevFallback(allModels, modelsDevModels);
	// Previous-snapshot fallbacks can retain a retired client fingerprint. Force
	// every bundled Copilot model onto the same identity used by live discovery.
	allModels = allModels.map(model =>
		model.provider === "github-copilot" ? { ...model, headers: mergeCopilotApiHeaders(model.headers) } : model,
	);
	// Seed rows that outrank upstream: prepended after the snapshot merge and
	// reference fills, so dedup keeps the authored row and same-id rows from
	// other providers never overwrite its name/capabilities.
	for (const entry of seededProviders("seed")) {
		allModels.unshift(...bundledSeedRows(entry, allModels, authoritativeCatalogProviders));
	}
	allModels = applyUmansPricingFallback(allModels, modelsDevModels);
	allModels = applyPremiumMultiplierOverrides(allModels);
	allModels = applyCodexPricingFallback(allModels);
	allModels = applyPricingPeerFallback(allModels);
	allModels = applyKimiCodeMaxTokens(allModels);
	allModels = applyFireworksDeepSeekReasoningShape(allModels);
	// Previous-snapshot fallbacks keep their old baseUrl; re-base every OpenCode
	// Go and Console row so retained rows follow gateway endpoint moves (#15722,
	// Zen → Console `/inference`). System One judge rows keep their seeded endpoint.
	allModels = allModels.map(model =>
		(model.provider === "opencode-go" || model.provider === "opencode-zen") && model.api !== "typesafe"
			? { ...model, baseUrl: openCodeProviderBaseUrlForApi(model.provider, model.api) }
			: model,
	);
	// Normalize display names: gateway author prefixes ("OpenAI: …"), alias
	// markers ("(latest)"), and
	// price/promo tags are model-extrinsic — strip them from the bundle.
	allModels = allModels.map(model => {
		const name = cleanModelName(model.name);
		return name === model.name ? model : { ...model, name };
	});
	// Re-derive the first-party gpt-5.6 pro-reasoning aliases from the current
	// base rows (stale previous-snapshot aliases are dropped inside), before the
	// policy re-bake so the aliases get the same baked thinking metadata.
	allModels = projectOpenAIProReasoningAliases(allModels);
	applyGeneratedModelPolicies(allModels);
	linkOpenAIPromotionTargets(allModels);
	// Collapse effort-tier variants AFTER the policy re-bake: live-discovery
	// entries are already collapsed (rebake skips them); this pass folds
	// previous-snapshot raw members into their logical families.
	allModels = collapseVariants(allModels);
	// Fill remaining null endpoint limits from each model's canonical-family
	// reference. Runs last so canonical ids and explicit policy limits are final.
	applyCanonicalLimitFallback(allModels);
	// Pin every Ollama Cloud model's max-output to the enforced ceiling; runs
	// after canonical fallback so finalized context windows drive the cap.
	applyOllamaCloudOutputCap(allModels);

	for (const model of allModels) {
		canonicalizeModelCompat(model);
	}

	// Group by provider and sort each provider's models
	const providers: Record<string, Record<string, ModelSpec>> = {};
	for (const model of allModels) {
		if (DISCOVERY_ONLY_PROVIDERS.has(model.provider) || isRetiredProvider(model.provider)) continue;
		if (!providers[model.provider]) {
			providers[model.provider] = {};
		}
		// Use model ID as key to deduplicate the ordered sources assembled above.
		// Earlier sources win.
		if (!providers[model.provider][model.id]) {
			providers[model.provider][model.id] = model;
		}
	}

	// Sort providers alphabetically and models within each provider by ID
	const sortObj = <V>(o: Record<string, V>): Record<string, V> => {
		return Object.fromEntries(
			Object.entries(o)
				.sort(([a], [b]) => a.localeCompare(b))
				.map(([id, model]) => [id, model]),
		);
	};

	const modelSpecs: Record<string, Record<string, ModelSpec>> = sortObj(providers);
	// Validated against the generated rows, not a descriptor list, so every
	// source kind (descriptor, special discovery, models.dev, seed) is selectable
	// and a typo fails before models.json is rewritten.
	if (selectedProvider !== undefined && modelSpecs[selectedProvider] === undefined) {
		throw new Error(`No catalog rows generated for provider: ${selectedProvider}`);
	}
	// A provider-only update must not re-bake unrelated snapshot metadata.
	// Keep cross-provider inputs above for reference fills, but replace only
	// the requested provider in the generated output.
	const MODELS: Record<string, Record<string, Model<Api>>> = selectedProvider === undefined
		? {}
		: { ...prevModelsJson };
	if (selectedProvider !== undefined) delete MODELS[selectedProvider];
	const regenerated: Model<Api>[] = [];
	for (const [provider, models] of Object.entries(modelSpecs)) {
		if (selectedProvider !== undefined && provider !== selectedProvider) continue;
		MODELS[provider] = Object.fromEntries(
			Object.entries(sortObj(models)).map(([id, spec]) => {
				const model = buildGeneratedModel(spec);
				regenerated.push(model);
				return [id, model];
			}),
		);
	}
	// Without the catalog (fetch failed) rows keep the scores they came with rather than lose all.
	if (modelsDevModels.length > 0) {
		applyCatalogScores(
			regenerated,
			modelsDevModels.map(spec => buildModel(spec)),
		);
	}

	// Track providers refreshed in this run so unfetched providers carry forward
	// their committed reference rows in src/bundled-references.json.
	const replacedReferenceProviders = selectReplacedReferenceProviders({
		selectedProvider,
		modelsDevModels,
		catalogProviderModelBatches,
		authoritativeSpecialDiscoveryProviders,
		kimiCodeGlobalDiscovered,
		generatedModels: MODELS,
		previousReferences: prevReferencesJson,
	});

	// Generate JSON files
	const sortedModels = sortObj(MODELS);
	await writeGeneratedCatalogFiles(packageRoot, {
		models: sortedModels,
		previousReferences: prevReferencesJson,
		replacedReferenceProviders,
	});
	console.log("Generated src/models.json");
	console.log("Generated src/bundled-references.json");

	// Print statistics for the rows this run regenerated.
	const writtenModels = selectedProvider === undefined ? allModels : Object.values(MODELS[selectedProvider] ?? {});
	const totalModels = writtenModels.length;
	const reasoningModels = writtenModels.filter(m => m.reasoning).length;

	console.log(`
Model Statistics:`);
	console.log(`  Total models: ${totalModels}`);
	console.log(`  Reasoning-capable models: ${reasoningModels}`);

	for (const [provider, models] of Object.entries(MODELS)) {
		if (selectedProvider !== undefined && provider !== selectedProvider) continue;
		console.log(`  ${provider}: ${Object.keys(models).length} models`);
	}
}

function canonicalizeModelCompat(model: ModelSpec<Api>): void {
	if (!model.compat) return;

	if ("disableStrictTools" in model.compat && model.compat.disableStrictTools === false) {
		delete model.compat.disableStrictTools;
	}

	let hasKeys = false;
	for (const _ in model.compat) {
		hasKeys = true;
		break;
	}
	if (!hasKeys) {
		delete model.compat;
	}
}

/**
 * Materialize one bundled row. Prompt-cache lifetimes are rule-owned output,
 * not snapshot input: stale lifetimes and configuration provenance from a
 * previous snapshot (or a copied reference row) are dropped so `buildModel`
 * reapplies only the current KDL policy. A tokenizer the row's own id resolves
 * is policy output too; a copied one survives only for ids policy cannot
 * classify (e.g. GitLab Duo aliases of Claude models).
 */
export function buildGeneratedModel(model: ModelSpec<Api>): Model<Api> {
	const spec = { ...model };
	if (resolveModelTokenizer(spec.requestModelId ?? spec.id, spec.provider) !== undefined) delete spec.tokenizer;
	delete spec.promptCache;
	delete spec.promptCacheConfig;
	delete spec.kindConfig;
	return buildModel(spec);
}

if (import.meta.main) {
	const { values } = parseArgs({ args: Bun.argv.slice(2), options: { provider: { type: "string" } } });
	generateModels(values.provider).catch(error => {
		console.error(error);
		process.exitCode = 1;
	});
}
