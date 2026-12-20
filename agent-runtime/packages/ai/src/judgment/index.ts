import type { Api } from "../types";

const JUDGMENT_APIS = new Set<string>([
	"typesafe",
	"openrouter-decisions",
	"workers-ai-systemone",
	"openai-decisions",
	"google-decisions",
	"liquid-systemone",
	"nace-systemone",
]);

/** Whether a catalog API answers judgments natively. */
export function isJudgmentApi(api: Api): boolean {
	return JUDGMENT_APIS.has(api);
}

export * from "./question-file";
export * from "./types";
