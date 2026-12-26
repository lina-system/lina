/**
 * OpenAI Chat Completions API wire types.
 *
 * Vendored from openai-node v6.42.0 (Apache-2.0), trimmed to the streaming
 * wire surface pi-ai speaks.
 */

export type FunctionParameters = { [key: string]: unknown };

export interface FunctionDefinition {
	name: string;
	description?: string;
	parameters?: FunctionParameters;
	strict?: boolean | null;
}

export type ReasoningEffort = "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | null;

export interface CompletionUsage {
	completion_tokens: number;
	prompt_tokens: number;
	total_tokens: number;
	completion_tokens_details?: {
		accepted_prediction_tokens?: number;
		audio_tokens?: number;
		reasoning_tokens?: number;
		rejected_prediction_tokens?: number;
	};
	prompt_tokens_details?: {
		audio_tokens?: number;
		cached_tokens?: number;
	};
}

export interface ChatCompletionContentPartText {
	text: string;
	type: "text";
	prompt_cache_breakpoint?: { mode: "explicit" };
}

export interface ChatCompletionContentPartImage {
	image_url: { url: string; detail?: "auto" | "low" | "high" };
	type: "image_url";
	prompt_cache_breakpoint?: { mode: "explicit" };
}

export interface ChatCompletionContentPartRefusal {
	refusal: string;
	type: "refusal";
	prompt_cache_breakpoint?: { mode: "explicit" };
}

export type ChatCompletionContentPart = ChatCompletionContentPartText | ChatCompletionContentPartImage;

export interface ChatCompletionMessageFunctionToolCall {
	id: string;
	function: { arguments: string; name: string };
	type: "function";
}

export interface ChatCompletionDeveloperMessageParam {
	content: string | Array<ChatCompletionContentPartText>;
	role: "developer";
	name?: string;
}

export interface ChatCompletionSystemMessageParam {
	content: string | Array<ChatCompletionContentPartText>;
	role: "system";
	name?: string;
}

export interface ChatCompletionUserMessageParam {
	content: string | Array<ChatCompletionContentPart>;
	role: "user";
	name?: string;
}

/** Mistral Medium 3.5 reasoning content part on assistant history. */
export interface ChatCompletionMistralThinkingPart {
	type: "thinking";
	thinking: ChatCompletionContentPartText[];
}

export interface ChatCompletionAssistantMessageParam {
	role: "assistant";
	content?:
		| string
		| Array<ChatCompletionContentPartText | ChatCompletionContentPartRefusal | ChatCompletionMistralThinkingPart>
		| null;
	name?: string;
	refusal?: string | null;
	tool_calls?: Array<ChatCompletionMessageFunctionToolCall>;
}

export interface ChatCompletionToolMessageParam {
	content: string | Array<ChatCompletionContentPartText>;
	role: "tool";
	tool_call_id: string;
}

export type ChatCompletionMessageParam =
	| ChatCompletionDeveloperMessageParam
	| ChatCompletionSystemMessageParam
	| ChatCompletionUserMessageParam
	| ChatCompletionAssistantMessageParam
	| ChatCompletionToolMessageParam;

export interface ChatCompletionFunctionTool {
	function: FunctionDefinition;
	type: "function";
}

export type ChatCompletionTool = ChatCompletionFunctionTool;

export type ChatCompletionToolChoiceOption =
	| "none"
	| "auto"
	| "required"
	| { type: "function"; function: { name: string } };

export interface ChatCompletionChunk {
	id: string;
	choices: Array<ChatCompletionChunkChoice>;
	created: number;
	model: string;
	object: "chat.completion.chunk";
	service_tier?: "auto" | "default" | "flex" | "scale" | "priority" | "ultrafast" | null;
	system_fingerprint?: string;
	usage?: CompletionUsage | null;
}

export declare namespace ChatCompletionChunk {
	export type Choice = ChatCompletionChunkChoice;
}

export interface ChatCompletionChunkChoice {
	delta: ChatCompletionChunkChoiceDelta;
	finish_reason: "stop" | "length" | "tool_calls" | "content_filter" | "function_call" | null;
	index: number;
}

export interface ChatCompletionChunkChoiceDelta {
	content?: string | null;
	refusal?: string | null;
	role?: "developer" | "system" | "user" | "assistant" | "tool";
	tool_calls?: Array<{
		index: number;
		id?: string;
		function?: { arguments?: string; name?: string };
		type?: "function";
	}>;
}

export interface ChatCompletionStreamOptions {
	include_obfuscation?: boolean;
	include_usage?: boolean;
}

export interface ChatCompletionCreateParamsStreaming {
	messages: Array<ChatCompletionMessageParam>;
	model: string;
	frequency_penalty?: number | null;
	max_completion_tokens?: number | null;
	max_tokens?: number | null;
	metadata?: { [key: string]: string } | null;
	parallel_tool_calls?: boolean;
	presence_penalty?: number | null;
	prompt_cache_key?: string;
	prompt_cache_retention?: "in_memory" | "24h" | null;
	prompt_cache_options?: { mode: "implicit" | "explicit"; ttl?: "30m" };
	reasoning_effort?: ReasoningEffort | null;
	service_tier?: "auto" | "default" | "flex" | "scale" | "priority" | "ultrafast" | null;
	stop?: string | null | Array<string>;
	store?: boolean | null;
	stream: true;
	stream_options?: ChatCompletionStreamOptions | null;
	temperature?: number | null;
	tool_choice?: ChatCompletionToolChoiceOption;
	tools?: Array<ChatCompletionTool>;
	top_p?: number | null;
	user?: string;
}
