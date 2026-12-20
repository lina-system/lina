import type { PipeStreamInfo, PipeStreams } from "@lina-agent-runtime/natives";
import { truncate } from "@lina-agent-runtime/utils";
import { shortenPath } from "../utils/render-utils";
import { shellStreamId } from "../tools/shell-steps";
import type { AgentProgress } from "../task/task-details";
import type { SubagentToolResult } from "../task/executor";
import type { AsyncJobManagerApi } from "./job-manager";
import type { JobTextSource } from "./notify";

export interface JobTextChunk {
	start: number;
	end: number;
	text: string;
	open: boolean;
}

export interface NamedJobTextSource extends JobTextSource {
	readonly id: string;
	readonly label: string;
}

export const TOOLS_SOURCE_ID = "tools";
export const TOOL_CALL_MARK = "» ";
export const TOOLS_SOURCE_LABEL = `subagent tool calls: \`${TOOL_CALL_MARK}<tool-name> <intent>\` (omp's marker) then the result text`;
const DEFAULT_CAPACITY = 256 * 1024;
const MAX_LABEL_CHARS = 80;
const MAX_TOOL_RESULT_CHARS = 64 * 1024;

export interface JobWidgetBrief {
	kind: "bash" | "task";
	command?: string;
	timeoutSec?: number;
	task?: string;
	intent?: string;
	watch?: string;
	stage?: string;
}

export interface JobWidgetInputs {
	sources(): readonly NamedJobTextSource[];
	brief(): JobWidgetBrief;
}

export function appendToolResult(tap: TextTap, result: SubagentToolResult): void {
	const head = result.intent ? `${result.tool} ${result.intent}` : result.tool;
	const text = result.text.length > MAX_TOOL_RESULT_CHARS ? result.text.slice(-MAX_TOOL_RESULT_CHARS) : result.text;
	tap.append(`\n${TOOL_CALL_MARK}${head}\n${text}\n`);
}

class ChildJobSource implements NamedJobTextSource {
	readonly id: string;
	readonly label: string;

	constructor(
		jobId: string,
		readonly source: NamedJobTextSource,
	) {
		this.id = `${jobId}:${source.id}`;
		this.label = `${jobId} ${source.label}`;
	}

	read(from: number): JobTextChunk {
		return this.source.read(from);
	}
}

export interface TaskWidgetInputsOptions {
	manager: AsyncJobManagerApi;
	agentId: string;
	tools: () => TextTap | undefined;
	progress: AgentProgress;
	intent?: string;
}

export function createTaskWidgetInputs(options: TaskWidgetInputsOptions): JobWidgetInputs {
	const { manager, agentId, progress, intent } = options;
	const children = new Map<string, ChildJobSource>();
	return {
		sources: () => {
			const sources: NamedJobTextSource[] = [];
			const tools = options.tools();
			if (tools) sources.push(tools);
			const live = new Set<string>();
			for (const job of manager.getAllJobs({ ownerId: agentId })) {
				const inputs = job.widgetInputs;
				if (!inputs) continue;
				for (const source of inputs.sources()) {
					const id = `${job.id}:${source.id}`;
					let child = children.get(id);
					if (child?.source !== source) {
						child = new ChildJobSource(job.id, source);
						children.set(id, child);
					}
					live.add(id);
					sources.push(child);
				}
			}
			for (const id of children.keys()) {
				if (!live.has(id)) children.delete(id);
			}
			return sources;
		},
		brief: (): JobWidgetBrief => ({
			kind: "task",
			task: progress.assignment ?? progress.task,
			...(intent ? { intent } : {}),
			...(progress.watch ? { watch: progress.watch } : {}),
			...(progress.stage ? { stage: progress.stage } : {}),
		}),
	};
}

export interface JobTextChunk {
	start: number;
	end: number;
	text: string;
	open: boolean;
}

const collapseCommand = (s: string): string => s.replace(/\s+/g, " ").trim();

/** Text appended over time and kept as its newest `capacity` UTF-16 units. */
export class TextTap implements NamedJobTextSource {
	#text = "";
	#start = 0;
	#open = true;
	readonly #capacity: number;

	constructor(
		readonly id: string,
		readonly label: string,
		capacity = DEFAULT_CAPACITY,
	) {
		this.#capacity = Math.max(1, capacity);
	}

	append(text: string): void {
		if (!this.#open || text.length === 0) return;
		this.#text += text;
		const excess = this.#text.length - this.#capacity;
		if (excess > this.#capacity / 4) {
			this.#text = this.#text.slice(excess);
			this.#start += excess;
		}
	}

	updateSnapshot(text: string): void {
		if (!this.#open) return;
		if (text.startsWith(this.#text)) {
			this.append(text.slice(this.#text.length));
			return;
		}
		this.#start += this.#text.length + 1;
		this.#text = "";
		this.append(text);
	}

	close(): void {
		this.#open = false;
	}

	read(from: number): JobTextChunk {
		const end = this.#start + this.#text.length;
		const kept = Math.max(this.#start, end - this.#capacity);
		const start = Math.min(Math.max(from, kept), end);
		return { start, end, text: this.#text.slice(start - this.#start), open: this.#open };
	}
}

export class PipeTextSource implements NamedJobTextSource {
	readonly id: string;
	readonly label: string;
	readonly streamId: number;
	#decoder = new TextDecoder();
	#decodedTo = -1;
	#binary = false;

	constructor(
		readonly streams: PipeStreams,
		info: PipeStreamInfo,
	) {
		this.id = shellStreamId(info);
		this.streamId = info.id;
		this.label = truncate(
			info.file
				? `file ${shortenPath(info.consumer)} ← ${collapseCommand(info.producer)}`
				: `${collapseCommand(info.producer)} → ${collapseCommand(info.consumer)}`,
			MAX_LABEL_CHARS,
		);
	}

	read(from: number): JobTextChunk {
		const chunk = this.streams.read(this.streamId, from);
		if (!chunk) return { start: from, end: from, text: "", open: false };
		this.#binary ||= chunk.data.indexOf(0) !== -1;
		if (this.#binary) return { start: chunk.start, end: chunk.end, text: "", open: chunk.open };
		if (chunk.start !== this.#decodedTo) this.#decoder = new TextDecoder();
		const text = this.#decoder.decode(chunk.data, { stream: chunk.open });
		this.#decodedTo = chunk.end;
		return { start: chunk.start, end: chunk.end, text, open: chunk.open };
	}
}

export class PipeTextSources {
	readonly #sources = new Map<number, PipeTextSource>();

	constructor(readonly streams: PipeStreams) {}

	list(): PipeTextSource[] {
		const out: PipeTextSource[] = [];
		for (const info of this.streams.list()) {
			let source = this.#sources.get(info.id);
			if (!source) {
				source = new PipeTextSource(this.streams, info);
				this.#sources.set(info.id, source);
			}
			out.push(source);
		}
		return out;
	}
}
