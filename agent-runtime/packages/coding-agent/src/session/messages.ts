import { type AgentMessage, toProviderReplayMessage } from "@lina-agent-runtime/agent-core";
import { calculateContextTokens } from "@lina-agent-runtime/agent-core/compaction";
import {
	invalidateMessageCache,
	registerMessageCacheInvalidator,
} from "@lina-agent-runtime/agent-core/compaction/message-cache";
import { convertMessageToLlm } from "@lina-agent-runtime/agent-core/compaction/messages";
import type { AssistantMessage, ImageContent, Message, Model, TextContent, UserMessage } from "@lina-agent-runtime/ai";
import { copyPerCallContextMessage } from "@lina-agent-runtime/ai/utils/block-symbols";
import { providerErrorForLog } from "@lina-agent-runtime/ai/utils/http-inspector";
import { resolveCatalogPolicy } from "@lina-agent-runtime/catalog/compat/catalog-policy";
import { isRecord, logger, prompt } from "@lina-agent-runtime/utils";
import { COLLAB_PROMPT_MESSAGE_TYPE, type RichText } from "@lina-agent-runtime/wire";
import { richTextToLlmText } from "../atoms/format";
import userInterjectionTemplate from "../prompts/steering/user-interjection.md" with { type: "text" };
import type { SecretObfuscator } from "../secrets/obfuscator";
import { cleanTinyMessage, formatTitleConversationContext, type TitleConversationTurn } from "../tiny/message-preproc";
import { formatExitCodeNotice } from "../tools/details/bash";
import { formatOutputNotice } from "../tools/output-meta-format";
import {
	type BashExecutionMessage,
	type CustomMessage,
	type FileMentionMessage,
	type HookMessage,
	isCustomMessageContent,
	isUserInterruptAbort,
	isUserInvokedSkillPrompt,
	isUserTurnInitiator,
	LIVE_DELEGATION_MESSAGE_TYPE,
	LIVE_ENDED_MESSAGE_TYPE,
	type PythonExecutionMessage,
	type SkillPromptDetails,
} from "./transcript/messages";
import { titleTextFromSkillPrompt } from "./transcript/skill-title-input";

export * from "./transcript/messages";
export {
	type BranchSummaryMessage,
	type CompactionSummaryMessage,
	createBranchSummaryMessage,
	createCompactionSummaryMessage,
	createCustomMessage,
} from "@lina-agent-runtime/agent-core/compaction/messages";

export const INTERRUPTED_THINKING_MESSAGE_TYPE = "interrupted-thinking";
export const RESTORED_SUBAGENTS_MESSAGE_TYPE = "restored-subagents";
export const CHECKPOINT_ACTIVE_REMINDER_TYPE = "checkpoint-active-reminder";
export const REWIND_REPORT_MESSAGE_TYPE = "rewind-report";
export const INTERNAL_DETAILS_FIELDS = ["__queueChipText"] as const;

const EPHEMERAL_REPLY_MAX_BYTES = 4096;
const REPLAN_TITLE_CONTEXT_TURN_LIMIT = 6;
const REPLAN_TITLE_ANCHOR_CHARS = 400;
const TITLE_DRIFT_CONTEXT_CHARS = 3000;
const TITLE_DRIFT_TURN_CHARS = 1000;
const NO_LLM_MESSAGES: readonly Message[] = [];

export function readerIncludesThinking(model: Parameters<typeof resolveCatalogPolicy>[0]): boolean {
	return resolveCatalogPolicy(model).classifierCotExtraction !== true;
}

export function logProviderTurnError(msg: AssistantMessage): void {
	if (msg.stopReason !== "error") return;
	logger.warn("agent turn ended with provider error", {
		provider: msg.provider,
		model: msg.model,
		errorMessage: providerErrorForLog(msg),
		errorStatus: msg.errorStatus,
		errorId: msg.errorId,
		requestId: msg.requestId,
	});
}

/** Drop replay-bound provider state before reparenting an assistant turn. */
export function sanitizeAssistantForReparentedHistory(message: AssistantMessage): AssistantMessage {
	const content: AssistantMessage["content"] = [];
	for (const block of message.content) {
		if (block.type === "redactedThinking" || block.type === "anthropicServerTool") continue;
		if (block.type === "thinking") {
			content.push({
				type: "thinking",
				thinking: block.thinking,
				...(block.summary !== undefined && { summary: block.summary }),
				...(block.narration && { narration: true }),
			});
			continue;
		}
		content.push(block);
	}
	return { ...message, content, providerPayload: undefined };
}

export function dedupeEphemeralReply(text: string, maxBytes = EPHEMERAL_REPLY_MAX_BYTES): string {
	if (!text) return text;
	const lines = text.split("\n");
	const out: string[] = [];
	for (let i = 0; i < lines.length;) {
		let j = i + 1;
		while (j < lines.length && lines[j] === lines[i]) j++;
		if (j - i > 3) out.push(lines[i], `[…${j - i}×]`);
		else for (let k = i; k < j; k++) out.push(lines[k]);
		i = j;
	}
	const result = out.join("\n");
	if (Buffer.byteLength(result, "utf8") <= maxBytes) return result;
	const bytes = Buffer.from(result, "utf8");
	const suffix = "\n[…truncated]";
	let cut = Math.max(0, maxBytes - Buffer.byteLength(suffix, "utf8"));
	while (cut > 0 && (bytes[cut] & 0xc0) === 0x80) cut--;
	return bytes.toString("utf8", 0, cut) + suffix;
}

function contentBlockText(content: unknown, type: "text" | "thinking"): string {
	if (type === "text" && typeof content === "string") return content.trim();
	if (!Array.isArray(content)) return "";
	const parts: string[] = [];
	for (const block of content) {
		if (!isRecord(block) || block.type !== type || typeof block[type] !== "string") continue;
		const trimmed = (block[type] as string).trim();
		if (trimmed) parts.push(trimmed);
	}
	return parts.join("\n\n");
}

function arrayContentParts(content: (TextContent | ImageContent)[]): { text: string; images: ImageContent[] } {
	const texts: string[] = [];
	const images: ImageContent[] = [];
	for (const part of content) {
		if (part.type === "text") texts.push(part.text);
		else if (part.type === "image") images.push(part);
	}
	return { text: texts.join("\n"), images };
}

export function operatorTitleText(message: AgentMessage): string | undefined {
	if (message.role === "custom") {
		if (message.customType !== COLLAB_PROMPT_MESSAGE_TYPE) return titleTextFromSkillPrompt(message);
	} else if (message.role !== "user") {
		return undefined;
	}
	if (message.attribution !== "user") return undefined;
	return contentBlockText(message.content, "text") || undefined;
}

function titleConversationTurnFromMessage(message: AgentMessage): TitleConversationTurn | undefined {
	if (message.role === "custom") {
		const text = operatorTitleText(message);
		return text ? { role: "user", text } : undefined;
	}
	if (message.role !== "user" && message.role !== "assistant") return undefined;
	const text = contentBlockText(message.content, "text");
	const thinking = message.role === "assistant" ? contentBlockText(message.content, "thinking") : "";
	if (!text && !thinking) return undefined;
	return { role: message.role, ...(text ? { text } : {}), ...(thinking ? { thinking } : {}) };
}

export function buildReplanTitleContext(messages: AgentMessage[]): string {
	const recent: TitleConversationTurn[] = [];
	let i = messages.length - 1;
	for (; i >= 0 && recent.length < REPLAN_TITLE_CONTEXT_TURN_LIMIT; i--) {
		const turn = messages[i] && titleConversationTurnFromMessage(messages[i]);
		if (turn) recent.push(turn);
	}
	recent.reverse();
	let opening: TitleConversationTurn | undefined;
	let latest: TitleConversationTurn | undefined;
	for (let j = 0; j <= i; j++) {
		const turn = messages[j] && titleConversationTurnFromMessage(messages[j]);
		if (turn?.role === "user") {
			opening ??= turn;
			latest = turn;
		}
	}
	const anchors: TitleConversationTurn[] = [];
	if (opening) anchors.push({ ...opening, text: opening.text?.slice(0, REPLAN_TITLE_ANCHOR_CHARS) });
	if (latest && latest !== opening && !recent.some(t => t.role === "user")) {
		anchors.push({ ...latest, text: latest.text?.slice(0, REPLAN_TITLE_ANCHOR_CHARS) });
	}
	return formatTitleConversationContext([...anchors, ...recent]);
}

type TitleDriftTurn = { role: "user" | "assistant"; text: string };

function titleDriftTurn(message: AgentMessage | undefined): TitleDriftTurn | undefined {
	if (!message) return undefined;
	let role: TitleDriftTurn["role"];
	let raw: string | undefined;
	if (message.role === "assistant") {
		if (message.stopReason === "aborted" || message.stopReason === "error") return undefined;
		role = "assistant";
		raw = contentBlockText(message.content, "text");
	} else {
		role = "user";
		raw = operatorTitleText(message);
	}
	const text = raw ? cleanTinyMessage(raw).slice(0, TITLE_DRIFT_TURN_CHARS) : "";
	return text ? { role, text } : undefined;
}

export function buildTitleDriftTurns(messages: readonly AgentMessage[]): TitleDriftTurn[] {
	const turns: TitleDriftTurn[] = [];
	let chars = 0;
	let i = messages.length - 1;
	for (; i >= 0; i--) {
		const turn = titleDriftTurn(messages[i]);
		if (!turn) continue;
		if (turns.length > 0 && chars + turn.text.length > TITLE_DRIFT_CONTEXT_CHARS) break;
		turns.push(turn);
		chars += turn.text.length;
	}
	turns.reverse();
	if (turns.some(t => t.role === "user")) return turns;
	for (; i >= 0; i--) {
		const anchor = titleDriftTurn(messages[i]);
		if (anchor?.role !== "user") continue;
		let start = 0;
		while (start < turns.length - 1 && chars + anchor.text.length > TITLE_DRIFT_CONTEXT_CHARS) {
			chars -= turns[start++]!.text.length;
		}
		return [anchor, ...turns.slice(start)];
	}
	return turns;
}

export function titleContextWordCount(message: AssistantMessage): number {
	if (message.stopReason === "aborted" || message.stopReason === "error") return 0;
	const text = `${contentBlockText(message.content, "thinking")} ${contentBlockText(message.content, "text")}`;
	return text.match(/\S+/g)?.length ?? 0;
}

function normalizeReplayValue(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(normalizeReplayValue);
	if (value && typeof value === "object") {
		return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, normalizeReplayValue(v)]));
	}
	return value;
}

function normalizeReplayMessage(message: AgentMessage): unknown {
	switch (message.role) {
		case "user":
		case "developer":
			return {
				role: message.role,
				content: normalizeReplayValue(message.content),
				providerPayload: message.providerPayload,
			};
		case "assistant": {
			const isResponses = message.api === "openai-responses" || message.api === "openai-codex-responses";
			const content =
				isResponses && Array.isArray(message.content)
					? message.content.flatMap(b => {
							if (b.type === "thinking") return [];
							if (b.type === "toolCall")
								return [{ type: b.type, id: b.id, name: b.name, arguments: b.arguments }];
							if (b.type === "text") return [{ type: b.type, text: b.text, textSignature: b.textSignature }];
							return [normalizeReplayValue(b)];
						})
					: normalizeReplayValue(message.content);
			return {
				role: message.role,
				content,
				api: message.api,
				provider: message.provider,
				model: message.model,
				stopReason: message.stopReason,
				errorMessage: message.errorMessage,
				providerPayload: isResponses ? undefined : message.providerPayload,
			};
		}
		case "toolResult":
			return {
				role: message.role,
				toolName: message.toolName,
				toolCallId: message.toolCallId,
				isError: message.isError,
				content: normalizeReplayValue(message.content),
			};
		case "bashExecution":
		case "pythonExecution": {
			const meta = message.meta && {
				truncation: normalizeReplayValue(message.meta.truncation),
				artifactError: message.meta.artifactError,
				limits: normalizeReplayValue(message.meta.limits),
				diagnostics: message.meta.diagnostics
					? normalizeReplayValue({
							summary: message.meta.diagnostics.summary,
							messages: message.meta.diagnostics.messages,
						})
					: undefined,
			};
			return message.role === "bashExecution"
				? {
						role: message.role,
						command: message.command,
						output: message.output,
						exitCode: message.exitCode,
						cancelled: message.cancelled,
						images: message.images ? normalizeReplayValue(message.images) : undefined,
						meta,
						excludeFromContext: message.excludeFromContext,
					}
				: {
						role: message.role,
						code: message.code,
						output: message.output,
						exitCode: message.exitCode,
						cancelled: message.cancelled,
						meta,
						excludeFromContext: message.excludeFromContext,
					};
		}
		case "custom":
		case "hookMessage":
			return {
				role: message.role,
				customType: message.customType,
				content: normalizeReplayValue(message.content),
				excludeFromContext: message.role === "custom" ? message.excludeFromContext : undefined,
			};
		case "branchSummary":
			return { role: message.role, summary: message.summary };
		case "compactionSummary":
			return { role: message.role, summary: message.summary, providerPayload: message.providerPayload };
		case "fileMention":
			return {
				role: message.role,
				files: message.files.map(f => ({ path: f.path, content: f.content, image: f.image })),
			};
		default:
			return normalizeReplayValue(message);
	}
}

export function didSessionMessagesChange(prev: AgentMessage[], next: AgentMessage[]): boolean {
	if (prev.length !== next.length) return true;
	return prev.some((m, i) => !Bun.deepEquals(normalizeReplayMessage(m), normalizeReplayMessage(next[i])));
}

export interface InterruptedThinkingDetails {
	interruptedAt: number;
	provider: AssistantMessage["provider"];
	model: string;
	blockCount: number;
}

/** Demote trailing unsigned non-empty thinking blocks from an aborted turn. */
export function demoteInterruptedThinking(
	message: Pick<AssistantMessage, "content">,
): { reasoning: string; strippedContent: AssistantMessage["content"]; blockCount: number } | undefined {
	const { content } = message;
	let scanEnd = content.length;
	while (scanEnd > 0) {
		const tail = content[scanEnd - 1]!;
		if (tail.type !== "text" || tail.text.trim().length > 0) break;
		scanEnd--;
	}
	let runStart = scanEnd;
	while (runStart > 0) {
		const b = content[runStart - 1]!;
		if (b.type !== "thinking" || b.thinking.trim().length === 0 || b.thinkingSignature) break;
		runStart--;
	}
	const blockCount = scanEnd - runStart;
	if (blockCount === 0) return undefined;
	const parts: string[] = [];
	for (let i = runStart; i < scanEnd; i++) {
		const b = content[i]!;
		if (b.type === "thinking") parts.push(b.thinking.trim());
	}
	return { reasoning: parts.join("\n\n"), strippedContent: content.slice(0, runStart), blockCount };
}

function hasText(block: { text?: unknown }): boolean {
	return typeof block.text === "string" && block.text.trim().length > 0;
}

function isActionableContent(block: AssistantMessage["content"][number] | undefined): boolean {
	switch (block?.type) {
		case "toolCall":
		case "image":
		case "redactedThinking":
		case "anthropicServerTool":
			return true;
		case "text":
			return hasText(block);
		case "thinking":
			return typeof block.thinkingSignature === "string" && block.thinkingSignature.trim().length > 0;
		default:
			return false;
	}
}

export function isEmptyErrorTurn(message: Pick<AssistantMessage, "stopReason" | "content">): boolean {
	if (message.stopReason !== "error") return false;
	return !message.content.some(b => {
		switch (b.type) {
			case "text":
				return b.text.trim().length > 0;
			case "thinking":
				return b.thinking.trim().length > 0 || (b.thinkingSignature?.trim().length ?? 0) > 0;
			case "redactedThinking":
				return b.data.trim().length > 0;
			case "fallback":
				return false;
			default:
				return true;
		}
	});
}

export function isEmptyAssistantStop(message: Pick<AssistantMessage, "stopReason" | "content">): boolean {
	if (message.stopReason === "stop") return !message.content.some(isActionableContent);
	if (message.stopReason === "toolUse") {
		return !message.content.some(b => b?.type === "toolCall" || (b?.type === "text" && hasText(b)));
	}
	return false;
}

export function assistantTurnProducedOutput(message: Pick<AssistantMessage, "stopReason" | "content">): boolean {
	return (
		message.stopReason !== "error" &&
		message.stopReason !== "aborted" &&
		!isEmptyAssistantStop(message) &&
		message.content.some(isActionableContent)
	);
}

export function assistantTurnDelivered(message: Pick<AssistantMessage, "content">): boolean {
	return message.content.some(
		b => b?.type === "toolCall" || b?.type === "image" || (b?.type === "text" && hasText(b)),
	);
}

export function usageContextTokens(raw: unknown): number {
	if (!isRecord(raw)) return 0;
	const num = (rec: Record<string, unknown>, key: string): number => {
		const v = rec[key];
		return typeof v === "number" && Number.isFinite(v) ? v : 0;
	};
	const orch = isRecord(raw.orchestration) ? raw.orchestration : undefined;
	return calculateContextTokens({
		input: num(raw, "input"),
		output: num(raw, "output"),
		cacheRead: num(raw, "cacheRead"),
		cacheWrite: num(raw, "cacheWrite"),
		totalTokens: num(raw, "totalTokens"),
		...(typeof raw.contextTokens === "number" && Number.isFinite(raw.contextTokens)
			? { contextTokens: raw.contextTokens }
			: {}),
		...(orch
			? {
					orchestration: {
						input: num(orch, "input"),
						cacheRead: num(orch, "cacheRead"),
						output: num(orch, "output"),
					},
				}
			: {}),
	});
}

export function readQueueChipText(details: unknown): string | undefined {
	if (typeof details !== "object" || details === null) return undefined;
	const v = (details as { __queueChipText?: unknown }).__queueChipText;
	return typeof v === "string" ? v : undefined;
}

export function stripInternalDetailsFields<T>(details: T | undefined): T | undefined {
	if (details == null || typeof details !== "object") return details;
	const obj = details as Record<string, unknown>;
	if (!INTERNAL_DETAILS_FIELDS.some(k => k in obj)) return details;
	const cleaned = { ...obj };
	for (const k of INTERNAL_DETAILS_FIELDS) delete cleaned[k];
	return cleaned as T;
}

type SteeringUserMessage =
	| (UserMessage & { steering: true })
	| (CustomMessage & { customType: typeof COLLAB_PROMPT_MESSAGE_TYPE; attribution: "user" });

function isSteeringUserMessage(message: AgentMessage | undefined): message is SteeringUserMessage {
	if (message?.role === "user") return message.steering === true;
	return (
		message?.role === "custom" && message.customType === COLLAB_PROMPT_MESSAGE_TYPE && message.attribution === "user"
	);
}

function renderSteeringEnvelope(message: string): string {
	return prompt.render(userInterjectionTemplate, { message });
}

const richSteeringEnvelopes = new WeakSet<UserMessage>();
const steeringWrapperCache = new WeakMap<AgentMessage, UserMessage>();

function wrapSteeringUserMessage(message: SteeringUserMessage): UserMessage {
	let userMessage: UserMessage;
	if (message.role === "user") {
		const { steering: _s, ...rest } = message;
		userMessage = rest;
	} else {
		userMessage = {
			role: "user",
			content: message.content,
			...(isRecord(message.details) && message.details.duringLiveCall === true
				? { duringLiveCall: true as const }
				: {}),
			attribution: "user",
			timestamp: message.timestamp,
		};
	}
	copyPerCallContextMessage(userMessage, message);
	if (userMessage.richText) {
		richSteeringEnvelopes.add(userMessage);
		return userMessage;
	}
	if (typeof message.content === "string") {
		if (message.content.length === 0) return message.role === "user" ? message : userMessage;
		return { ...userMessage, content: renderSteeringEnvelope(message.content) };
	}
	const { text, images } = arrayContentParts(message.content);
	if (text.length === 0) return message.role === "user" ? message : userMessage;
	return { ...userMessage, content: [{ type: "text", text: renderSteeringEnvelope(text) }, ...images] };
}

/** Wrap every steering message consistently so later turns never rewrite cached prefix bytes. */
export function wrapSteeringForModel(messages: AgentMessage[]): AgentMessage[] {
	let wrapped: AgentMessage[] | undefined;
	for (let i = 0; i < messages.length; i++) {
		const message = messages[i];
		if (!isSteeringUserMessage(message)) continue;
		let cached = steeringWrapperCache.get(message);
		if (cached === undefined) {
			cached = wrapSteeringUserMessage(message);
			steeringWrapperCache.set(message, cached);
		}
		if (cached === message) continue;
		wrapped ??= messages.slice();
		wrapped[i] = cached;
	}
	return wrapped ?? messages;
}

function stripImagesFromArray(content: (TextContent | ImageContent)[]): {
	content: (TextContent | ImageContent)[];
	removed: number;
} {
	let removed = 0;
	const kept: (TextContent | ImageContent)[] = [];
	for (const part of content) {
		if (part.type === "image") removed++;
		else kept.push(part);
	}
	if (removed === 0) return { content, removed };
	if (kept.length === 0) kept.push({ type: "text", text: "[image removed]" });
	return { content: kept, removed };
}

export function stripImagesFromMessage(message: AgentMessage): number {
	let removed = 0;
	switch (message.role) {
		case "bashExecution":
			removed = message.images?.length ?? 0;
			if (removed > 0) message.images = undefined;
			break;
		case "user":
		case "developer":
		case "custom":
		case "hookMessage":
			if (typeof message.content !== "string") {
				const res = stripImagesFromArray(message.content);
				removed = res.removed;
				if (removed > 0) (message as { content: typeof res.content }).content = res.content;
			}
			break;
		case "toolResult": {
			const res = stripImagesFromArray(message.content);
			removed = res.removed;
			if (removed > 0) message.content = res.content;
			const details = message.details as { images?: unknown } | null | undefined;
			if (details && Array.isArray(details.images)) {
				const kept = (details.images as unknown[]).filter(
					c => !(c && typeof c === "object" && (c as { type?: unknown }).type === "image"),
				);
				if (kept.length !== details.images.length) {
					removed += details.images.length - kept.length;
					details.images = kept;
				}
			}
			break;
		}
		case "fileMention":
			for (const file of message.files) {
				if (file.image) {
					file.image = undefined;
					removed++;
				}
			}
			break;
	}
	if (removed > 0) invalidateMessageCache(message);
	return removed;
}

export function replaceLlmImagesWithText(messages: Message[], placeholder: string): Message[] {
	let out: Message[] | undefined;
	for (let i = 0; i < messages.length; i++) {
		const msg = messages[i];
		if (
			(msg.role !== "user" && msg.role !== "developer" && msg.role !== "toolResult") ||
			!Array.isArray(msg.content)
		) {
			continue;
		}
		if (!msg.content.some(p => p.type === "image")) continue;
		const replaced: (TextContent | ImageContent)[] = [];
		for (const part of msg.content) {
			if (part.type !== "image") {
				replaced.push(part);
				continue;
			}
			const prev = replaced[replaced.length - 1];
			if (prev?.type === "text" && prev.text === placeholder) continue;
			replaced.push({ type: "text", text: placeholder });
		}
		out ??= messages.slice();
		out[i] = { ...msg, content: replaced } as Message;
	}
	return out ?? messages;
}

function bashExecutionToText(msg: BashExecutionMessage): string {
	let text = `Ran \`${msg.command}\`\n${msg.output ? `\`\`\`\n${msg.output}\n\`\`\`` : "(no output)"}`;
	if (msg.cancelled) text += "\n\n(command cancelled)";
	else if (msg.exitCode !== null && msg.exitCode !== undefined && msg.exitCode !== 0)
		text += `\n\n${formatExitCodeNotice(msg.exitCode)}`;
	return text + formatOutputNotice(msg.meta);
}

function pythonExecutionToText(msg: PythonExecutionMessage): string {
	let text = `Ran Python:\n\`\`\`python\n${msg.code}\n\`\`\`\n${msg.output ? `Output:\n\`\`\`\n${msg.output}\n\`\`\`` : "(no output)"}`;
	if (msg.cancelled) text += "\n\n(execution cancelled)";
	else if (msg.exitCode !== null && msg.exitCode !== undefined && msg.exitCode !== 0)
		text += `\n\nExecution failed with code ${msg.exitCode}`;
	return text + formatOutputNotice(msg.meta);
}

export function sanitizeRehydratedOpenAIResponsesAssistantMessage(message: AssistantMessage): AssistantMessage {
	// Only GitHub Copilot rejects replayed assistant-side native history on resume with HTTP 401.
	if (message.providerPayload?.type !== "openaiResponsesHistory" || message.provider !== "github-copilot") {
		return message;
	}
	let changed = false;
	const content = message.content.map(b => {
		if (b.type !== "thinking" || b.thinkingSignature === undefined) return b;
		changed = true;
		return { ...b, thinkingSignature: undefined };
	});
	return { ...message, ...(changed ? { content } : {}), providerPayload: undefined };
}

export function readSkillPromptDetails(details: unknown): Partial<SkillPromptDetails> | undefined {
	if (!isRecord(details)) return undefined;
	return {
		args: typeof details.args === "string" ? details.args : undefined,
		richText: Array.isArray(details.richText) ? details.richText : undefined,
		argsRichText: Array.isArray(details.argsRichText) ? details.argsRichText : undefined,
		bodyRichText: Array.isArray(details.bodyRichText) ? details.bodyRichText : undefined,
		steering: details.steering === true ? true : undefined,
	};
}

export function projectSkillPromptText(
	content: CustomMessage["content"],
	details?: Partial<SkillPromptDetails>,
	obfuscator?: SecretObfuscator,
): string {
	const text = typeof content === "string" ? content : arrayContentParts(content).text;
	const body = details?.bodyRichText;
	const model: RichText | undefined =
		details?.argsRichText === undefined ? body : [body ?? text, details.argsRichText];
	return model === undefined ? text : richTextToLlmText(model, { obfuscator });
}

function convertImageBearingCustomMessage(message: CustomMessage | HookMessage): Message[] | undefined {
	if (!isCustomMessageContent(message.content) || typeof message.content === "string") return undefined;
	const textBlocks = message.content.filter((c): c is TextContent => c.type === "text");
	const imageBlocks = message.content.filter((c): c is ImageContent => c.type === "image");
	if (imageBlocks.length === 0) return undefined;
	const converted: Message[] = [];
	if (textBlocks.length > 0) {
		converted.push({
			role: "developer",
			content: textBlocks,
			attribution: message.attribution,
			timestamp: message.timestamp,
		});
	}
	converted.push({
		role: "user",
		content: [{ type: "text", text: `Images attached to ${message.customType}.` }, ...imageBlocks],
		attribution: message.attribution,
		timestamp: message.timestamp,
	});
	return converted;
}

// Per-message cache keyed on identity and neighbor `interruptedNext` state; owner
// mutations (prune/shake/strip-images) invalidate via the shared registry.
interface ConvertMemoEntry {
	interruptedNext: boolean;
	projection?: object;
	fragment: Message[];
}
interface ConvertArrayMemo {
	generation: number;
	projection?: object;
	includeInterruptedThinking: boolean;
	length: number;
	output: Message[];
	tail: AgentMessage | undefined;
	prefixOutputLen: number;
	prefixVoiceOpen: boolean;
}

const convertCache = new WeakMap<AgentMessage, ConvertMemoEntry>();
let convertGeneration = 0;
const convertArrayCache = new WeakMap<AgentMessage[], ConvertArrayMemo>();

export function replaceLiveMessages(live: AgentMessage[], replacement: AgentMessage[]): void {
	live.splice(0, live.length, ...replacement);
	convertArrayCache.delete(live);
}

registerMessageCacheInvalidator(message => {
	steeringWrapperCache.delete(message);
	convertCache.delete(message);
	convertGeneration++;
});

function convertOne(m: AgentMessage, interruptedNext: boolean, obfuscator?: SecretObfuscator): Message[] {
	switch (m.role) {
		case "bashExecution":
			return m.excludeFromContext
				? []
				: [
						{
							role: "user",
							content: [{ type: "text", text: bashExecutionToText(m) }, ...(m.images ?? [])],
							attribution: "user",
							timestamp: m.timestamp,
						},
					];
		case "pythonExecution":
			return m.excludeFromContext
				? []
				: [
						{
							role: "user",
							content: [{ type: "text", text: pythonExecutionToText(m) }],
							attribution: "user",
							timestamp: m.timestamp,
						},
					];
		case "fileMention": {
			const wrap = (f: FileMentionMessage["files"][number]) =>
				`<file path="${f.path}">${f.content ? `\n${f.content}\n` : "\n"}</file>`;
			const textFiles = m.files.filter(f => !f.image);
			const imageFiles = m.files.filter(f => f.image);
			const out: Message[] = [];
			if (textFiles.length > 0) {
				out.push({
					role: "developer",
					content: [{ type: "text", text: textFiles.map(wrap).join("\n") }],
					attribution: "user",
					timestamp: m.timestamp,
				});
			}
			if (imageFiles.length > 0) {
				const content: (TextContent | ImageContent)[] = [{ type: "text", text: imageFiles.map(wrap).join("\n") }];
				for (const f of imageFiles) if (f.image) content.push(f.image);
				out.push({ role: "user", content, attribution: "user", timestamp: m.timestamp });
			}
			return out;
		}
		case "custom": {
			if (m.excludeFromContext || !isCustomMessageContent(m.content)) return [];
			if (isSteeringUserMessage(m)) {
				const c = convertMessageToLlm(wrapSteeringUserMessage(m));
				return c ? [c] : [];
			}
			const ircIncoming = m.customType === "irc:incoming";
			if (ircIncoming || isUserInvokedSkillPrompt(m)) {
				const details = ircIncoming ? undefined : (m as CustomMessage<SkillPromptDetails>).details;
				let content: (TextContent | ImageContent)[];
				if (
					details &&
					(details.argsRichText !== undefined || details.bodyRichText !== undefined || details.steering)
				) {
					const projected = projectSkillPromptText(m.content, details, obfuscator);
					content = [
						{ type: "text", text: details.steering && projected ? renderSteeringEnvelope(projected) : projected },
					];
					if (typeof m.content !== "string") content.push(...arrayContentParts(m.content).images);
				} else {
					content = typeof m.content === "string" ? [{ type: "text", text: m.content }] : m.content;
				}
				return [{ role: "user", content, attribution: ircIncoming ? "agent" : "user", timestamp: m.timestamp }];
			}
			if (m.customType === LIVE_DELEGATION_MESSAGE_TYPE && typeof m.content === "string") {
				const c = convertMessageToLlm(m);
				return c ? [c] : [];
			}
			const split = convertImageBearingCustomMessage(m);
			if (split) return split;
			const c = convertMessageToLlm(m);
			return c ? [c] : [];
		}
		case "hookMessage": {
			if (!isCustomMessageContent(m.content)) return [];
			const split = convertImageBearingCustomMessage(m);
			if (split) return split;
			const c = convertMessageToLlm(m);
			return c ? [c] : [];
		}
		case "assistant": {
			const userInterrupted = m.stopReason === "aborted" && isUserInterruptAbort(m);
			const demoted = interruptedNext || userInterrupted ? demoteInterruptedThinking(m) : undefined;
			const source = demoted ? { ...m, content: demoted.strippedContent } : m;
			if (userInterrupted && !interruptedNext && source.content.length === 0 && m.requestControls === undefined)
				return [];
			const c = convertMessageToLlm(source);
			return c ? [c] : [];
		}
		case "user": {
			if (!m.richText) {
				const c = convertMessageToLlm(m);
				return c ? [c] : [];
			}
			const { richText, steering: _s, ...user } = m;
			const projected = richTextToLlmText(richText, { obfuscator });
			const text = richSteeringEnvelopes.has(m) && projected ? renderSteeringEnvelope(projected) : projected;
			const content =
				typeof user.content === "string"
					? text
					: [{ type: "text" as const, text }, ...arrayContentParts(user.content).images];
			const c = convertMessageToLlm({ ...user, content });
			return c ? [c] : [];
		}
		case "branchSummary":
		case "compactionSummary":
		case "developer":
		case "toolResult": {
			const c = convertMessageToLlm(m);
			return c ? [c] : [];
		}
		default:
			m satisfies never;
			return [];
	}
}

interface VoiceScope {
	open: boolean;
}

function isUserWrittenPrompt(m: AgentMessage): boolean {
	return m.role === "user"
		? m.attribution !== "agent" && m.synthetic !== true
		: m.role === "custom" && !m.excludeFromContext && isUserTurnInitiator(m);
}

export function markDuringLiveCall(m: AgentMessage): void {
	if (!isUserWrittenPrompt(m)) return;
	if (m.role === "user") m.duringLiveCall = true;
	else if (m.role === "custom") m.details = { ...(isRecord(m.details) ? m.details : {}), duringLiveCall: true };
}

export function liveVoiceScopeChange(m: AgentMessage): boolean | undefined {
	if (m.role === "compactionSummary") return m.liveVoiceOpen;
	if (m.role === "custom" && !m.excludeFromContext) {
		if (m.customType === LIVE_DELEGATION_MESSAGE_TYPE) return true;
		if (m.customType === LIVE_ENDED_MESSAGE_TYPE) return false;
	}
	if (!isUserWrittenPrompt(m)) return undefined;
	const inCall =
		m.role === "user"
			? m.duringLiveCall
			: m.role === "custom" && isRecord(m.details) && m.details.duringLiveCall === true;
	return inCall ? undefined : false;
}

// Keep `convertMessageAt` shared between `convertToLlm` and `convertMessagesForContextView`
// so `/context` never drifts from what gets sent to the provider.
function convertMessageAt(
	messages: AgentMessage[],
	index: number,
	includeInterruptedThinking: boolean,
	voice: VoiceScope,
	convert: (m: AgentMessage, interruptedNext: boolean) => Message[],
): readonly Message[] {
	const m = messages[index];
	if (m.role === "assistant") {
		const next = messages[index + 1];
		return convert(m, next?.role === "custom" && next.customType === INTERRUPTED_THINKING_MESSAGE_TYPE);
	}
	if (!includeInterruptedThinking && m.role === "custom" && m.customType === INTERRUPTED_THINKING_MESSAGE_TYPE) {
		return NO_LLM_MESSAGES;
	}
	const change = liveVoiceScopeChange(m);
	if (change !== undefined) {
		const wasOpen = voice.open;
		voice.open = change;
		if (m.role === "custom" && m.customType === LIVE_ENDED_MESSAGE_TYPE && !wasOpen) return NO_LLM_MESSAGES;
	}
	return convert(m, false);
}

export interface ContextViewMessage {
	message: Message;
	sourceIndex: number;
	convertedIndex: number;
}

export function convertMessagesForContextView(messages: AgentMessage[], model?: Model): ContextViewMessage[] {
	const modelMessages = wrapSteeringForModel(messages);
	const includeInterruptedThinking = model !== undefined && readerIncludesThinking(model);
	const result: ContextViewMessage[] = [];
	const voice: VoiceScope = { open: false };
	for (let i = 0; i < modelMessages.length; i++) {
		for (const message of convertMessageAt(modelMessages, i, includeInterruptedThinking, voice, convertOne)) {
			const replay = toProviderReplayMessage(message);
			if (replay) result.push({ message: replay, sourceIndex: i, convertedIndex: result.length });
		}
	}
	return result;
}

function convertOneCached(
	m: AgentMessage,
	interruptedNext: boolean,
	obfuscator: SecretObfuscator | undefined,
	projection: object | undefined,
): Message[] {
	let key: object | undefined;
	if (projection) {
		if (m.role === "user" && m.richText) key = projection;
		else if (m.role === "custom" && isUserInvokedSkillPrompt(m)) {
			const d = (m as CustomMessage<SkillPromptDetails>).details;
			if (d?.bodyRichText !== undefined || d?.argsRichText !== undefined) key = projection;
		}
	}
	const cached = convertCache.get(m);
	if (cached && cached.interruptedNext === interruptedNext && cached.projection === key) return cached.fragment;
	const fragment = convertOne(m, interruptedNext, obfuscator);
	for (const message of fragment) copyPerCallContextMessage(message, m);
	convertCache.set(m, { interruptedNext, projection: key, fragment });
	return fragment;
}

export function isUserAuthoredMessage(message: AgentMessage): boolean {
	return message.role === "user" || (message.role === "custom" && isUserTurnInitiator(message));
}

export function convertToLlm(messages: AgentMessage[], model?: Model, obfuscator?: SecretObfuscator): Message[] {
	const projection = obfuscator?.projectionKey;
	const len = messages.length;
	const includeInterruptedThinking = model !== undefined && readerIncludesThinking(model);
	const memo = convertArrayCache.get(messages);
	const reusable =
		memo !== undefined &&
		memo.generation === convertGeneration &&
		memo.projection === projection &&
		memo.includeInterruptedThinking === includeInterruptedThinking;
	const tail = len > 0 ? messages[len - 1] : undefined;
	// Tail identity rejects streaming snapshot swaps (same array/length, fresh settled tail).
	if (reusable && memo.length === len && tail === memo.tail) return memo.output;

	// Append-only growth reuses the unchanged interior prefix and reconverts only the old
	// boundary (neighbor-sensitive for interrupted-thinking markers) plus appended suffix.
	let out: Message[];
	let start: number;
	const voice: VoiceScope = { open: false };
	if (
		reusable &&
		len > memo.length &&
		memo.length > 0 &&
		messages[memo.length - 1] === memo.tail &&
		memo.prefixOutputLen <= memo.output.length
	) {
		out = memo.output.slice(0, memo.prefixOutputLen);
		start = memo.length - 1;
		voice.open = memo.prefixVoiceOpen;
	} else {
		out = [];
		start = 0;
	}

	let prefixOutputLen = 0;
	let prefixVoiceOpen = false;
	const convert = (m: AgentMessage, interruptedNext: boolean) =>
		convertOneCached(m, interruptedNext, obfuscator, projection);
	for (let i = start; i < len; i++) {
		if (i === len - 1) {
			prefixOutputLen = out.length;
			prefixVoiceOpen = voice.open;
		}
		for (const msg of convertMessageAt(messages, i, includeInterruptedThinking, voice, convert)) out.push(msg);
	}
	// `out` is always a fresh array so earlier callers holding memo output never see it grow.
	convertArrayCache.set(messages, {
		generation: convertGeneration,
		projection,
		includeInterruptedThinking,
		length: len,
		output: out,
		tail,
		prefixOutputLen,
		prefixVoiceOpen,
	});
	return out;
}
