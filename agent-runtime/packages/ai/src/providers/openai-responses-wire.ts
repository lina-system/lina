/**
 * OpenAI Responses API wire types.
 *
 * Vendored from openai-node v6.42.0 (Apache-2.0), trimmed to the streaming
 * wire surface pi-ai reads, writes, or replays.
 */

export type FunctionParameters = { [key: string]: unknown };
export type Metadata = { [key: string]: string };
export type ReasoningEffort = "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | null;
export type ResponsesModel = string;
export type ResponseStatus = "completed" | "failed" | "in_progress" | "cancelled" | "queued" | "incomplete";
export type ToolChoiceOptions = "none" | "auto" | "required";

export interface Reasoning {
	effort?: ReasoningEffort | null;
	generate_summary?: "auto" | "concise" | "detailed" | null;
	mode?: string;
	summary?: "auto" | "concise" | "detailed" | null;
}

export interface ResponseError {
	code: string;
	message: string;
}

export interface ResponseUsage {
	input_tokens: number;
	input_tokens_details: { cached_tokens: number };
	output_tokens: number;
	output_tokens_details: { reasoning_tokens: number };
	total_tokens: number;
}

export interface ResponseTextConfig {
	format?:
		| { type: "text" | "json_object" }
		| {
				type: "json_schema";
				name: string;
				schema: Record<string, unknown>;
				description?: string;
				strict?: boolean | null;
		  };
	verbosity?: "low" | "medium" | "high" | null;
}

export interface CustomToolInputFormat {
	type: "text" | "grammar";
	definition?: string;
	syntax?: "lark" | "regex";
}

export interface ApplyPatchTool {
	type: "apply_patch";
}

export interface ComputerTool {
	type: "computer";
}

export interface FunctionTool {
	name: string;
	parameters: { [key: string]: unknown } | null;
	strict: boolean | null;
	type: "function";
	defer_loading?: boolean;
	description?: string | null;
}

export interface CustomTool {
	name: string;
	type: "custom";
	defer_loading?: boolean;
	description?: string;
	format?: { type: "text" } | { type: "grammar"; definition: string; syntax: "lark" | "regex" };
}

export interface ContainerNetworkPolicyDisabled {
	type: "disabled";
}

export interface ContainerNetworkPolicyDomainSecret {
	domain: string;
	name: string;
	value: string;
}

export interface ContainerNetworkPolicyAllowlist {
	allowed_domains: Array<string>;
	type: "allowlist";
	domain_secrets?: Array<ContainerNetworkPolicyDomainSecret>;
}

export interface SkillReference {
	skill_id: string;
	type: "skill_reference";
	version?: string;
}

export interface InlineSkill {
	description: string;
	name: string;
	source: { data: string; media_type: "application/zip"; type: "base64" };
	type: "inline";
}

export interface ContainerAuto {
	type: "container_auto";
	file_ids?: Array<string>;
	memory_limit?: "1g" | "4g" | "16g" | "64g" | null;
	network_policy?: ContainerNetworkPolicyDisabled | ContainerNetworkPolicyAllowlist;
	skills?: Array<SkillReference | InlineSkill>;
}

export interface ContainerReference {
	container_id: string;
	type: "container_reference";
}

export interface LocalSkill {
	description: string;
	name: string;
	path: string;
}

export interface LocalEnvironment {
	type: "local";
	skills?: Array<LocalSkill>;
}

export interface FunctionShellTool {
	type: "shell";
	environment?: ContainerAuto | LocalEnvironment | ContainerReference | null;
}

export interface ToolSearchTool {
	type: "tool_search";
	description?: string;
	execution?: "server" | "client";
	parameters?: unknown | null;
}

export interface NamespaceTool {
	description: string;
	name: string;
	tools: Array<NamespaceTool.Function | CustomTool>;
	type: "namespace";
}

export declare namespace NamespaceTool {
	interface Function {
		name: string;
		type: "function";
		defer_loading?: boolean;
		description?: string | null;
		parameters?: unknown | null;
		strict?: boolean | null;
	}
}

export declare namespace Tool {
	interface Mcp {
		server_label: string;
		type: "mcp";
		allowed_tools?: Array<string> | { read_only?: boolean; tool_names?: Array<string> } | null;
		authorization?: string;
		connector_id?: string;
		defer_loading?: boolean;
		headers?: { [key: string]: string } | null;
		require_approval?: Record<string, unknown> | "always" | "never" | null;
		server_description?: string;
		server_url?: string;
	}
}

export type Tool =
	| FunctionTool
	| ComputerTool
	| FunctionShellTool
	| CustomTool
	| NamespaceTool
	| ToolSearchTool
	| ApplyPatchTool
	| Tool.Mcp;

export interface ResponseInputText {
	text: string;
	type: "input_text";
	prompt_cache_breakpoint?: { mode: "explicit" };
}

export interface ResponseInputImage {
	detail: "low" | "high" | "auto" | "original";
	type: "input_image";
	file_id?: string | null;
	image_url?: string | null;
	prompt_cache_breakpoint?: { mode: "explicit" };
}

export interface ResponseInputFile {
	type: "input_file";
	detail?: "low" | "high";
	file_data?: string;
	file_id?: string | null;
	file_url?: string;
	filename?: string;
}

export type ResponseInputContent = ResponseInputText | ResponseInputImage | ResponseInputFile;
export type ResponseInputMessageContentList = Array<ResponseInputContent>;

export interface EasyInputMessage {
	content: string | ResponseInputMessageContentList;
	role: "user" | "assistant" | "system" | "developer";
	phase?: "commentary" | "final_answer" | "partial_answer" | null;
	type?: "message";
}

export interface ResponseOutputText {
	annotations: Array<Record<string, unknown>>;
	text: string;
	type: "output_text";
	logprobs?: Array<Record<string, unknown>>;
}

export interface ResponseOutputRefusal {
	refusal: string;
	type: "refusal";
}

export interface ResponseOutputMessage {
	id: string;
	content: Array<ResponseOutputText | ResponseOutputRefusal>;
	role: "assistant";
	status: "in_progress" | "completed" | "incomplete";
	type: "message";
	phase?: "commentary" | "final_answer" | "partial_answer" | null;
}

export interface ResponseFileSearchToolCall {
	id: string;
	queries: Array<string>;
	status: "in_progress" | "searching" | "completed" | "incomplete" | "failed";
	type: "file_search_call";
	results?: Array<{
		attributes?: { [key: string]: string | number | boolean } | null;
		file_id?: string;
		filename?: string;
		score?: number;
		text?: string;
	}> | null;
}

export interface ResponseFunctionWebSearch {
	id: string;
	action:
		| { type: "search"; queries?: Array<string>; query?: string; sources?: Array<{ type: "url"; url: string }> }
		| { type: "open_page"; url?: string | null }
		| { pattern: string; type: "find_in_page"; url: string };
	status: "in_progress" | "searching" | "completed" | "failed";
	type: "web_search_call";
}

export interface ResponseComputerToolCall {
	id: string;
	call_id: string;
	pending_safety_checks: Array<{ id: string; code?: string | null; message?: string | null }>;
	status: "in_progress" | "completed" | "incomplete";
	type: "computer_call";
	action?: Record<string, unknown> & { type: string };
	actions?: Array<Record<string, unknown> & { type: string }>;
}

export interface ResponseComputerToolCallOutputScreenshot {
	type: "computer_screenshot";
	file_id?: string;
	image_url?: string;
}

export interface ResponseComputerToolCallOutputItem {
	id: string;
	call_id: string;
	output: ResponseComputerToolCallOutputScreenshot;
	status: "completed" | "incomplete" | "failed" | "in_progress";
	type: "computer_call_output";
	acknowledged_safety_checks?: Array<{ id: string; code?: string | null; message?: string | null }>;
	created_by?: string;
}

export interface ResponseFunctionToolCall {
	arguments: string;
	call_id: string;
	name: string;
	type: "function_call";
	id?: string;
	namespace?: string;
	encrypted_function_args?: string[];
	status?: "in_progress" | "completed" | "incomplete";
}

export interface ResponseCustomToolCall {
	call_id: string;
	input: string;
	name: string;
	type: "custom_tool_call";
	id?: string;
	namespace?: string;
}

export interface ResponseCustomToolCallOutput {
	call_id: string;
	output: string | Array<ResponseInputContent>;
	type: "custom_tool_call_output";
	id?: string;
}

export interface ResponseReasoningItem {
	id: string;
	summary: Array<{ text: string; type: "summary_text" }>;
	type: "reasoning";
	content?: Array<{ text: string; type: "reasoning_text" }>;
	encrypted_content?: string | null;
	status?: "in_progress" | "completed" | "incomplete";
}

export interface ResponseCompactionItemParam {
	encrypted_content: string;
	type: "compaction";
	id?: string | null;
}

export interface ResponseToolSearchOutputItemParam {
	tools: Array<Tool>;
	type: "tool_search_output";
	id?: string | null;
	call_id?: string | null;
	execution?: "server" | "client";
	status?: "in_progress" | "completed" | "incomplete" | null;
}

export type ResponseInputItem =
	| EasyInputMessage
	| ResponseInputItem.Message
	| ResponseOutputMessage
	| ResponseFileSearchToolCall
	| ResponseComputerToolCall
	| ResponseInputItem.ComputerCallOutput
	| ResponseFunctionWebSearch
	| ResponseFunctionToolCall
	| ResponseInputItem.FunctionCallOutput
	| ResponseInputItem.ToolSearchCall
	| ResponseToolSearchOutputItemParam
	| ResponseInputItem.AdditionalTools
	| ResponseReasoningItem
	| ResponseCompactionItemParam
	| ResponseInputItem.ImageGenerationCall
	| ResponseInputItem.McpListTools
	| ResponseCustomToolCallOutput
	| ResponseCustomToolCall
	| ResponseInputItem.ConfigurationUpdate
	| ResponseInputItem.ItemReference;

export declare namespace ResponseInputItem {
	interface ImageGenerationCall {
		id: string;
		result: string | null;
		status: "in_progress" | "completed" | "generating" | "failed";
		type: "image_generation_call";
	}
	interface Message {
		content: ResponseInputMessageContentList;
		role: "user" | "system" | "developer";
		status?: "in_progress" | "completed" | "incomplete";
		type?: "message";
	}
	interface ComputerCallOutput {
		call_id: string;
		output: ResponseComputerToolCallOutputScreenshot;
		type: "computer_call_output";
		id?: string | null;
		acknowledged_safety_checks?: Array<{ id: string; code?: string | null; message?: string | null }> | null;
		status?: "in_progress" | "completed" | "incomplete" | null;
	}
	interface FunctionCallOutput {
		call_id: string;
		output: string | Array<ResponseInputContent>;
		type: "function_call_output";
		id?: string | null;
		status?: "in_progress" | "completed" | "incomplete" | null;
	}
	interface ToolSearchCall {
		arguments: unknown;
		type: "tool_search_call";
		id?: string | null;
		call_id?: string | null;
		execution?: "server" | "client";
		status?: "in_progress" | "completed" | "incomplete" | null;
	}
	interface AdditionalTools {
		role: "developer";
		tools: Array<Tool>;
		type: "additional_tools";
		id?: string | null;
	}
	interface McpListTools {
		id: string;
		server_label: string;
		tools: Array<{ input_schema: unknown; name: string; annotations?: unknown | null; description?: string | null }>;
		type: "mcp_list_tools";
		error?: string | null;
	}
	interface ConfigurationUpdate {
		type: "configuration_update";
		reasoning: { effort: string };
	}
	interface ItemReference {
		id: string;
		type?: "item_reference" | null;
	}
}

export type ResponseInput = Array<ResponseInputItem>;

export type ResponseOutputItem =
	| ResponseOutputMessage
	| ResponseFileSearchToolCall
	| ResponseFunctionToolCall
	| ResponseFunctionWebSearch
	| ResponseComputerToolCall
	| ResponseComputerToolCallOutputItem
	| ResponseReasoningItem
	| ResponseCustomToolCall
	| ResponseOutputItem.ImageGenerationCall;

export declare namespace ResponseOutputItem {
	interface ImageGenerationCall {
		id: string;
		result: string | null;
		status: "in_progress" | "completed" | "generating" | "failed";
		type: "image_generation_call";
	}
}

export interface Response {
	id: string;
	created_at: number;
	output_text: string;
	error: ResponseError | null;
	incomplete_details: { reason?: "max_output_tokens" | "content_filter" } | null;
	instructions: string | Array<ResponseInputItem> | null;
	metadata: Metadata | null;
	model: ResponsesModel;
	object: "response";
	output: Array<ResponseOutputItem>;
	parallel_tool_calls: boolean;
	temperature: number | null;
	tool_choice: ToolChoiceOptions | Record<string, unknown>;
	tools: Array<Tool>;
	top_p: number | null;
	background?: boolean | null;
	completed_at?: number | null;
	max_output_tokens?: number | null;
	previous_response_id?: string | null;
	prompt_cache_key?: string;
	prompt_cache_retention?: "in_memory" | "24h" | null;
	reasoning?: Reasoning | null;
	safety_identifier?: string;
	service_tier?: "auto" | "default" | "flex" | "scale" | "priority" | "ultrafast" | null;
	status?: ResponseStatus;
	text?: ResponseTextConfig;
	top_logprobs?: number | null;
	truncation?: "auto" | "disabled" | null;
	usage?: ResponseUsage;
	input_transformations?: unknown[];
	user?: string;
}

export interface ResponseCreateParamsBase {
	background?: boolean | null;
	context_management?: Array<{ type: string; [key: string]: unknown }> | null;
	include?: Array<string> | null;
	input?: ResponseInput;
	instructions?: string | null;
	max_output_tokens?: number | null;
	metadata?: Metadata | null;
	model?: ResponsesModel;
	parallel_tool_calls?: boolean | null;
	previous_response_id?: string | null;
	prompt_cache_key?: string;
	prompt_cache_retention?: "in_memory" | "24h" | null;
	prompt_cache_options?: { mode: "implicit" | "explicit"; ttl?: "30m" | "12h" } | null;
	reasoning?: Reasoning | null;
	safety_identifier?: string;
	service_tier?: "auto" | "default" | "flex" | "scale" | "priority" | "ultrafast" | null;
	store?: boolean | null;
	stream?: boolean | null;
	stream_options?: { include_obfuscation?: boolean } | null;
	temperature?: number | null;
	text?: ResponseTextConfig;
	tool_choice?: ToolChoiceOptions | Record<string, unknown>;
	tools?: Array<Tool>;
	top_logprobs?: number | null;
	top_p?: number | null;
	truncation?: "auto" | "disabled" | null;
	user?: string;
}

export interface ResponseCreateParamsStreaming extends ResponseCreateParamsBase {
	stream: true;
}

export interface ResponseContentPartAddedEvent {
	content_index: number;
	item_id: string;
	output_index: number;
	part: ResponseOutputText | ResponseOutputRefusal | { text: string; type: "reasoning_text" };
	sequence_number: number;
	type: "response.content_part.added";
}

export interface ResponseContentPartDoneEvent {
	content_index: number;
	item_id: string;
	output_index: number;
	part: ResponseOutputText | ResponseOutputRefusal | { text: string; type: "reasoning_text" };
	sequence_number: number;
	type: "response.content_part.done";
}

export type ResponseStreamEvent =
	| { response: Response; sequence_number: number; type: "response.created" }
	| { response: Response; sequence_number: number; type: "response.in_progress" }
	| { response: Response; sequence_number: number; type: "response.queued" }
	| { response: Response; sequence_number: number; type: "response.completed" }
	| { response: Response; sequence_number: number; type: "response.failed" }
	| { response: Response; sequence_number: number; type: "response.incomplete" }
	| { item: ResponseOutputItem; output_index: number; sequence_number: number; type: "response.output_item.added" }
	| { item: ResponseOutputItem; output_index: number; sequence_number: number; type: "response.output_item.done" }
	| ResponseContentPartAddedEvent
	| ResponseContentPartDoneEvent
	| {
			content_index: number;
			delta: string;
			item_id: string;
			output_index: number;
			sequence_number: number;
			type: "response.output_text.delta";
	  }
	| {
			content_index: number;
			item_id: string;
			output_index: number;
			sequence_number: number;
			text: string;
			type: "response.output_text.done";
	  }
	| {
			content_index: number;
			delta: string;
			item_id: string;
			output_index: number;
			sequence_number: number;
			type: "response.refusal.delta";
	  }
	| {
			content_index: number;
			item_id: string;
			output_index: number;
			sequence_number: number;
			refusal: string;
			type: "response.refusal.done";
	  }
	| {
			item_id: string;
			output_index: number;
			part: { text: string; type: "summary_text" };
			sequence_number: number;
			summary_index: number;
			type: "response.reasoning_summary_part.added";
	  }
	| {
			item_id: string;
			output_index: number;
			part: { text: string; type: "summary_text" };
			sequence_number: number;
			summary_index: number;
			type: "response.reasoning_summary_part.done";
	  }
	| {
			delta: string;
			item_id: string;
			output_index: number;
			sequence_number: number;
			summary_index: number;
			type: "response.reasoning_summary_text.delta";
	  }
	| {
			item_id: string;
			output_index: number;
			sequence_number: number;
			summary_index: number;
			text: string;
			type: "response.reasoning_summary_text.done";
	  }
	| {
			content_index: number;
			delta: string;
			item_id: string;
			output_index: number;
			sequence_number: number;
			type: "response.reasoning_text.delta";
	  }
	| {
			content_index: number;
			item_id: string;
			output_index: number;
			sequence_number: number;
			text: string;
			type: "response.reasoning_text.done";
	  }
	| {
			delta: string;
			item_id: string;
			output_index: number;
			sequence_number: number;
			type: "response.function_call_arguments.delta";
	  }
	| {
			arguments: string;
			item_id: string;
			name: string;
			output_index: number;
			sequence_number: number;
			type: "response.function_call_arguments.done";
	  }
	| {
			delta: string;
			item_id: string;
			output_index: number;
			sequence_number: number;
			type: "response.custom_tool_call_input.delta";
	  }
	| {
			input: string;
			item_id: string;
			output_index: number;
			sequence_number: number;
			type: "response.custom_tool_call_input.done";
	  }
	| { code: string | null; message: string; param: string | null; sequence_number: number; type: "error" };
