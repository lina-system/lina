import type {
	ImageContent,
	Message,
	MessageAttribution,
	ProviderPayload,
	TextContent,
	ToolResultMessage,
} from "@lina-agent-runtime/ai";
import { prompt } from "@lina-agent-runtime/utils";
import type { AgentMessage } from "../types";
import type { SessionEntry } from "./entries";
import branchSummaryContextPrompt from "./prompts/branch-summary-context.md" with { type: "text" };
import compactionSummaryContextPrompt from "./prompts/compaction-summary-context.md" with { type: "text" };
import handoffSummaryContextPrompt from "./prompts/handoff-summary-context.md" with { type: "text" };

export interface CustomMessage<T = unknown> {
	role: "custom";
	customType: string;
	content: string | (TextContent | ImageContent)[];
	display: boolean;
	details?: T;
	attribution?: MessageAttribution;
	excludeFromContext?: boolean;
	timestamp: number;
}

export interface HookMessage<T = unknown> {
	role: "hookMessage";
	customType: string;
	content: string | (TextContent | ImageContent)[];
	display: boolean;
	details?: T;
	attribution?: MessageAttribution;
	timestamp: number;
}

export interface BranchSummaryMessage {
	role: "branchSummary";
	summary: string;
	fromId: string;
	timestamp: number;
}

export interface CompactionSummaryMessage {
	role: "compactionSummary";
	liveVoiceOpen?: true;
	summary: string;
	shortSummary?: string;
	tokensBefore: number;
	tokensAfter?: number;
	method?: string;
	providerPayload?: ProviderPayload;
	blocks?: (TextContent | ImageContent)[];
	retainedPrompts?: TextContent[];
	images?: ImageContent[];
	warning?: string;
	historyRewriteAt?: number;
	timestamp: number;
}

export type CoreCompactionMessage = CustomMessage | HookMessage | BranchSummaryMessage | CompactionSummaryMessage;

declare module "../types" {
	interface CustomAgentMessages {
		custom: CustomMessage;
		hookMessage: HookMessage;
		branchSummary: BranchSummaryMessage;
		compactionSummary: CompactionSummaryMessage;
	}
}

export type ConvertToLlm = (messages: AgentMessage[]) => Message[];

export interface CompactionSummaryMessageOptions {
	shortSummary?: string;
	providerPayload?: ProviderPayload;
	images?: ImageContent[];
	blocks?: (TextContent | ImageContent)[];
	retainedPrompts?: TextContent[];
	warning?: string;
	method?: string;
	tokensAfter?: number;
	historyRewriteAt?: number;
}

export function renderBranchSummaryContext(summary: string): string {
	return prompt.render(branchSummaryContextPrompt, { summary });
}

export function renderCompactionSummaryContext(summary: string): string {
	return prompt.render(compactionSummaryContextPrompt, { summary });
}

export function renderHandoffSummaryContext(summary: string): string {
	return prompt.render(handoffSummaryContextPrompt, { summary });
}

export function createBranchSummaryMessage(summary: string, fromId: string, timestamp: string): BranchSummaryMessage {
	return { role: "branchSummary", summary, fromId, timestamp: new Date(timestamp).getTime() };
}

export function createCompactionSummaryMessage(
	summary: string,
	tokensBefore: number,
	timestamp: string,
	options: CompactionSummaryMessageOptions = {},
): CompactionSummaryMessage {
	const {
		shortSummary,
		providerPayload,
		images,
		blocks,
		retainedPrompts,
		warning,
		method,
		tokensAfter,
		historyRewriteAt,
	} = options;
	const imageBlocks =
		blocks?.filter((b): b is ImageContent => b.type === "image") ?? (images?.length ? images : undefined);
	return {
		role: "compactionSummary",
		summary,
		shortSummary,
		tokensBefore,
		tokensAfter,
		method,
		providerPayload,
		blocks: blocks?.length ? blocks : undefined,
		retainedPrompts: retainedPrompts?.length ? retainedPrompts : undefined,
		images: imageBlocks?.length ? imageBlocks : undefined,
		warning,
		historyRewriteAt,
		timestamp: new Date(timestamp).getTime(),
	};
}

export function createCustomMessage(
	customType: string,
	content: string | (TextContent | ImageContent)[],
	display: boolean,
	details: unknown | undefined,
	timestamp: string,
	attribution?: MessageAttribution,
	excludeFromContext?: boolean,
): CustomMessage {
	return {
		role: "custom",
		customType,
		content,
		display,
		details,
		attribution,
		...(excludeFromContext ? { excludeFromContext: true } : {}),
		timestamp: new Date(timestamp).getTime(),
	};
}

function prunedToolContent(message: ToolResultMessage): (TextContent | ImageContent)[] {
	if (message.prunedAt === undefined) return message.content;
	const text = message.content.flatMap(b => (b.type === "text" ? [b.text] : [])).join("") || "[Output truncated]";
	const firstIdx = message.content.findIndex(b => b.type === "text");
	if (firstIdx < 0) return [{ type: "text", text }, ...message.content];
	return message.content
		.filter((b, i) => b.type !== "text" || i === firstIdx)
		.map(b => (b.type === "text" ? { type: "text", text } : b));
}

export function convertMessageToLlm(message: AgentMessage): Message | undefined {
	switch (message.role) {
		case "custom":
		case "hookMessage": {
			const m = message as CustomMessage | HookMessage;
			if (m.role === "custom" && m.excludeFromContext) return undefined;
			return {
				role: "developer",
				content: typeof m.content === "string" ? [{ type: "text", text: m.content }] : m.content,
				attribution: m.attribution,
				timestamp: m.timestamp,
			};
		}
		case "branchSummary": {
			const m = message as BranchSummaryMessage;
			return {
				role: "user",
				content: [{ type: "text", text: renderBranchSummaryContext(m.summary) }],
				attribution: "agent",
				historyRewriteAt: m.timestamp,
				timestamp: m.timestamp,
			};
		}
		case "compactionSummary": {
			const m = message as CompactionSummaryMessage;
			const content =
				m.blocks !== undefined || m.retainedPrompts !== undefined
					? [{ type: "text" as const, text: m.summary }, ...(m.retainedPrompts ?? []), ...(m.blocks ?? [])]
					: [
							{
								type: "text" as const,
								text:
									m.method === "handoff"
										? renderHandoffSummaryContext(m.summary)
										: renderCompactionSummaryContext(m.summary),
							},
							...(m.images ?? []),
						];
			return {
				role: "user",
				content,
				attribution: "agent",
				historyRewriteAt: m.historyRewriteAt ?? m.timestamp,
				providerPayload: m.providerPayload,
				timestamp: m.timestamp,
			};
		}
		case "user": {
			const { richText: _richText, ...user } = message;
			return { ...user, attribution: user.attribution ?? "user" };
		}
		case "developer":
			return { ...message, attribution: message.attribution ?? "agent" };
		case "assistant":
			return message;
		case "toolResult":
			return {
				...message,
				content: prunedToolContent(message as ToolResultMessage),
				attribution: message.attribution ?? "agent",
			};
		default:
			return undefined;
	}
}

export function defaultConvertToLlm(messages: AgentMessage[]): Message[] {
	return messages.map(convertMessageToLlm).filter((m): m is Message => m !== undefined);
}

export function getMessageFromEntry(entry: SessionEntry): AgentMessage | undefined {
	if (entry.type === "message") return entry.message;
	if (entry.type === "custom_message" && !entry.excludeFromContext) {
		return createCustomMessage(
			entry.customType,
			entry.content,
			entry.display,
			entry.details,
			entry.timestamp,
			entry.attribution,
		);
	}
	if (entry.type === "branch_summary") return createBranchSummaryMessage(entry.summary, entry.fromId, entry.timestamp);
	return undefined;
}
