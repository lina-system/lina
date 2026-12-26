import { buildDeepSeekDefinition } from "./deepseek";
import {
	buildGeminiDefinition,
	buildGemmaDefinition,
	buildHarmonyDefinition,
	buildHermesDefinition,
	buildKimiDefinition,
	buildQwen3Definition,
} from "./delimited";
import type { Dialect, DialectDefinition, InbandScanner, InbandScannerOptions } from "./types";
import {
	buildAnthropicDefinition,
	buildGlmDefinition,
	buildMinimaxDefinition,
	buildXmlDefinition,
} from "./xml-dialects";

let cache: Partial<Record<Dialect, DialectDefinition>> | undefined;

function buildDefinition(dialect: Dialect): DialectDefinition {
	switch (dialect) {
		case "glm":
			return buildGlmDefinition();
		case "hermes":
			return buildHermesDefinition();
		case "kimi":
			return buildKimiDefinition();
		case "xml":
			return buildXmlDefinition();
		case "anthropic":
			return buildAnthropicDefinition();
		case "deepseek":
			return buildDeepSeekDefinition();
		case "minimax":
			return buildMinimaxDefinition();
		case "harmony":
			return buildHarmonyDefinition();
		case "qwen3":
			return buildQwen3Definition();
		case "gemini":
			return buildGeminiDefinition();
		case "gemma":
			return buildGemmaDefinition();
	}
}

export function getDialectDefinition(dialect: Dialect): DialectDefinition {
	cache ??= {};
	return (cache[dialect] ??= buildDefinition(dialect));
}

export function createInbandScanner(dialect: Dialect, options: InbandScannerOptions = {}): InbandScanner {
	return getDialectDefinition(dialect).createScanner(options);
}
