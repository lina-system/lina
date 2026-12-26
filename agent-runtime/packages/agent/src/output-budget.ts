import type { Context, Model, Tool } from "@lina-agent-runtime/ai";
import { stopsOutputAtContextWindow } from "@lina-agent-runtime/catalog/compat/output-limits";
import { stringifyJson } from "@lina-agent-runtime/utils";
import { findRequestUsageAnchor, usageTailStart } from "./compaction/transcript-tokens";
import type { Tokenizer } from "./tokenizer";

export const MIN_FITTED_OUTPUT_TOKENS = 1024;
// Local counts lack chat-template role markers and tool-result wrappers (~16 tokens/message).
export const MESSAGE_FRAMING_TOKENS = 16;
// Unconditional reserve for generation prompt and end markers unseen by message counts.
export const OUTPUT_FIT_HEADWAY_TOKENS = 64;

// Stable array identities let side turns/repeats reuse framing counts; length guards in-place appends.
const framingCounts = new WeakMap<readonly unknown[], { tokenizer: Tokenizer; length: number; tokens: number }>();

function countFraming(items: readonly unknown[] | undefined, tokenizer: Tokenizer, fragments: () => string[]): number {
	if (!items?.length) return 0;
	const cached = framingCounts.get(items);
	if (cached && cached.tokenizer === tokenizer && cached.length === items.length) return cached.tokens;
	const tokens = tokenizer.countTokens(fragments());
	framingCounts.set(items, { tokenizer, length: items.length, tokens });
	return tokens;
}

function toolFragments(tools: readonly Tool[]): string[] {
	const out: string[] = [];
	for (const t of tools) out.push(t.name, t.description, stringifyJson(t.parameters) ?? "");
	return out;
}

function countFramingTokens(context: Context, tokenizer: Tokenizer): number {
	return (
		countFraming(context.systemPrompt, tokenizer, () => [...(context.systemPrompt ?? [])]) +
		countFraming(context.tools, tokenizer, () => toolFragments(context.tools ?? [])) +
		// Anthropic replays retired tool definitions, so they count toward prompt framing.
		countFraming(context.inactiveTools, tokenizer, () => toolFragments(context.inactiveTools ?? []))
	);
}

// Pad local estimates by 10% because provider tokenizers can disagree with ours and undercounting overflows.
function withMargin(tokens: number): number {
	return tokens + Math.ceil(tokens / 10);
}

export function fitOutputTokensToContextWindow(
	model: Model,
	context: Context,
	maxTokens: number | undefined,
	tokenizer: Tokenizer,
): number | undefined {
	const compat = model.compat;
	if (
		maxTokens === undefined &&
		compat &&
		"isOpenRouterHost" in compat &&
		compat.isOpenRouterHost &&
		!compat.alwaysSendMaxTokens
	) {
		return undefined;
	}
	const requested = maxTokens ?? model.maxTokens;
	if (!requested || !model.contextWindow || model.contextWindow <= 0 || stopsOutputAtContextWindow(model))
		return maxTokens;
	const anchor = findRequestUsageAnchor(context.messages);
	let promptTokens: number;
	if (!anchor) {
		promptTokens =
			withMargin(countFramingTokens(context, tokenizer) + tokenizer.countMessages(context.messages)) +
			context.messages.length * MESSAGE_FRAMING_TOKENS;
	} else {
		const tailStart = usageTailStart(context.messages, anchor.index);
		let tail = 0;
		for (let i = tailStart; i < context.messages.length; i++) tail += tokenizer.countMessage(context.messages[i]);
		promptTokens = anchor.tokens + withMargin(tail) + (context.messages.length - tailStart) * MESSAGE_FRAMING_TOKENS;
	}
	const room = model.contextWindow - promptTokens - OUTPUT_FIT_HEADWAY_TOKENS;
	return room >= requested ? maxTokens : Math.max(MIN_FITTED_OUTPUT_TOKENS, room);
}

export function countContextOverrun(context: Context, model: Model, tokenizer: Tokenizer): number | undefined {
	if (!model.contextWindow || model.contextWindow <= 0) return undefined;
	const budget = model.contextWindow - OUTPUT_FIT_HEADWAY_TOKENS - MIN_FITTED_OUTPUT_TOKENS;
	let tokens = countFramingTokens(context, tokenizer);
	for (const m of context.messages) {
		if (tokens > budget) break;
		// Encrypted reasoning bytes overstate billed tokens; a floor omits them.
		tokens += tokenizer.countMessage(m, { excludeEncryptedReasoning: true });
	}
	return tokens > budget ? tokens : undefined;
}
