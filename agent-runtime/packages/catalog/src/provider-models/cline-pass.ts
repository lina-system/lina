import { Effort } from "../effort";
import type { ModelSpec, ThinkingConfig } from "../types";

type ClinePassCost = ModelSpec<"openai-completions">["cost"];
type ClinePassInput = ModelSpec<"openai-completions">["input"];

export interface ClinePassModelMetadata {
	name: string;
	contextWindow: number;
	maxTokens: number;
	input: ClinePassInput;
	cost: ClinePassCost;
	reasoning: boolean;
	thinking?: ThinkingConfig;
	tier: "subscription" | "free";
}

const LOW_HIGH_MAX: ThinkingConfig = {
	mode: "effort",
	efforts: [Effort.Low, Effort.High, Effort.Max],
	defaultLevel: Effort.High,
	requiresEffort: false,
};
const HIGH_XHIGH: ThinkingConfig = { mode: "effort", efforts: [Effort.High, Effort.XHigh], requiresEffort: false };
const LOW_TO_MAX: ThinkingConfig = {
	mode: "effort",
	efforts: [Effort.Low, Effort.Medium, Effort.High, Effort.XHigh, Effort.Max],
	requiresEffort: false,
};
const MINIMAL_TO_XHIGH: ThinkingConfig = {
	mode: "effort",
	efforts: [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High, Effort.XHigh],
	defaultLevel: Effort.Medium,
	requiresEffort: false,
};
const QWEN_38_EFFORTS: ThinkingConfig = {
	mode: "effort",
	efforts: [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High, Effort.XHigh],
	requiresEffort: true,
};
const QWEN_37_BUDGETS: ThinkingConfig = {
	mode: "budget",
	efforts: [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High, Effort.XHigh, Effort.Max],
	defaultLevel: Effort.High,
	requiresEffort: false,
	// Cline derives 10/20/50/80/95/100% of the 131,072 output ceiling, capped by 262,144 max reasoning.
	effortBudgets: {
		[Effort.Minimal]: 13_107,
		[Effort.Low]: 26_214,
		[Effort.Medium]: 65_536,
		[Effort.High]: 104_857,
		[Effort.XHigh]: 124_518,
		[Effort.Max]: 131_072,
	},
};

type Row = readonly [
	id: string,
	name: string,
	ctx: number,
	max: number,
	img: 0 | 1,
	cost: readonly [number, number, number, number],
	tier: "subscription" | "free",
	thinking?: ThinkingConfig,
];

const ZERO: readonly [number, number, number, number] = [0, 0, 0, 0];
const TI: ClinePassInput = ["text", "image"];
const T: ClinePassInput = ["text"];

const ROWS: readonly Row[] = [
	["kimi-k3", "Kimi K3", 1_048_576, 1_048_576, 1, [3, 15, 0.3, 0], "subscription", LOW_HIGH_MAX],
	["qwen3.8-max", "Qwen3.8 Max", 1_000_000, 131_072, 1, [2, 6, 0.25, 2.5], "subscription", QWEN_38_EFFORTS],
	[
		"deepseek-v4-flash",
		"DeepSeek V4 Flash",
		1_048_576,
		384_000,
		0,
		[0.056, 0.112, 0.0112, 0],
		"subscription",
		HIGH_XHIGH,
	],
	["glm-5.2", "GLM-5.2", 1_048_576, 131_072, 0, [0.966, 3.036, 0.1932, 0], "subscription", LOW_HIGH_MAX],
	["deepseek-v4-pro", "DeepSeek V4 Pro", 1_048_576, 384_000, 0, [0.522, 1.044, 0.0435, 0], "subscription", HIGH_XHIGH],
	["qwen3.7-max", "Qwen3.7 Max", 1_000_000, 131_072, 0, [1.475, 4.425, 0.295, 1.84375], "subscription", HIGH_XHIGH],
	["qwen3.7-plus", "Qwen3.7 Plus", 1_000_000, 131_072, 1, [0.32, 1.28, 0.064, 0.4], "subscription", QWEN_37_BUDGETS],
	["minimax-m3", "MiniMax-M3", 1_048_576, 512_000, 1, [0.3, 1.2, 0.06, 0], "subscription"],
	["kimi-k2.7-code", "Kimi K2.7 Code", 262_144, 262_144, 1, [0.67, 3.4, 0.19, 0], "subscription"],
	["kimi-k2.6", "Kimi K2.6", 262_144, 262_144, 1, [0.95, 4, 0.16, 0], "subscription"],
	["glm-5.3", "GLM-5.3", 1_048_576, 131_072, 0, [1.4, 4.4, 0.26, 0], "subscription", LOW_HIGH_MAX],
	["mimo-v2.5-pro", "MiMo-V2.5-Pro", 1_050_000, 131_072, 0, [0.435, 0.87, 0.0036, 0], "subscription"],
	["mimo-v2.5", "MiMo-V2.5", 1_050_000, 131_072, 1, [0.14, 0.28, 0.0028, 0], "subscription"],
	["stealth/ox-alpha", "Ox Alpha (free)", 1_048_576, 131_072, 1, ZERO, "free", LOW_TO_MAX],
	["deepseek/deepseek-v4-flash", "DeepSeek V4 Flash (free)", 1_048_576, 384_000, 0, ZERO, "free", HIGH_XHIGH],
	["poolside/laguna-s-2.1:free", "Laguna S 2.1 (free)", 262_144, 32_768, 0, ZERO, "free"],
	["cline-free/deepseek-v4.1-flash", "DeepSeek V4.1 Flash (free)", 1_048_576, 384_000, 1, ZERO, "free", LOW_HIGH_MAX],
	[
		"cline-free/muse-spark-1.3-contributor",
		"Muse Spark 1.3 (C) (free)",
		1_048_576,
		131_072,
		1,
		ZERO,
		"free",
		MINIMAL_TO_XHIGH,
	],
];

const entries: Record<string, ClinePassModelMetadata> = Object.create(null);
for (const [id, name, contextWindow, maxTokens, img, [input, output, cacheRead, cacheWrite], tier, thinking] of ROWS) {
	entries[id] = {
		name,
		contextWindow,
		maxTokens,
		input: (img ? TI : T) as ClinePassInput,
		cost: { input, output, cacheRead, cacheWrite },
		reasoning: true,
		...(thinking ? { thinking } : {}),
		tier,
	};
}
entries["deepseek/deepseek-v4.1-flash"] = entries["cline-free/deepseek-v4.1-flash"];
entries["meta/muse-spark-1.3-contributor"] = entries["cline-free/muse-spark-1.3-contributor"];

/**
 * ClinePass metadata published by Cline CLI 3.0.58 / @cline/llms 0.0.79; the
 * public recommended-models endpoint stays authoritative for membership.
 */
export const CLINE_PASS_MODEL_METADATA: Readonly<Record<string, ClinePassModelMetadata>> = entries;

export function getClinePassModelMetadata(id: string): ClinePassModelMetadata | undefined {
	return Object.hasOwn(CLINE_PASS_MODEL_METADATA, id) ? CLINE_PASS_MODEL_METADATA[id] : undefined;
}
