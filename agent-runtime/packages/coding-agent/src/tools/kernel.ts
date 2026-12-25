import type {
	AgentTool,
	AgentToolContext,
	AgentToolResult,
	AgentToolUpdateCallback,
} from "@lina-agent-runtime/agent-core";
import { type } from "@lina-agent-runtime/schema";
import { prompt } from "@lina-agent-runtime/utils";
import { raceJobSettlement } from "../async";
import {
	CodeKernels,
	type KernelCell,
	type KernelLanguage,
	type KernelState,
	MAX_RUNNING_CELLS,
} from "../exec/code-kernel";
import kernelDescription from "../prompts/tools/kernel.md" with { type: "text" };
import kernelSubagent from "../prompts/tools/kernel-subagent.md" with { type: "text" };
import type { ToolSession } from ".";
import { truncateForPrompt } from "./approval";
import { hostStreamMask, maskingHostValues, sessionCommandEnv } from "./bash";
import { formatWallTimeNotice, WALL_TIME_NOTICE_MIN_MS } from "./details/bash";
import {
	cellRecord,
	formatCellNotice,
	formatDetachedNotice,
	type KernelCellRecord,
	type KernelToolDetails,
} from "./details/kernel";
import { earlierCalls, OBSERVED_BY } from "./earlier-calls";
import {
	outputMeta,
	resolveInlineByteCapBudget,
	resolveOutputMaxColumns,
	resolveOutputSinkArtifactMaxBytes,
	resolveOutputSinkHeadBytes,
} from "./output-meta";
import { formatOutputNotice, type OutputMeta } from "./output-meta-format";
import { owningSessionId } from "./session-id";
import { cfgKernelCpuSeconds, cfgKernelDetachAfterMs, cfgKernelMemoryMb, cfgToolsMaxTimeout } from "./settings";
import { enforceInlineByteCap, OutputSink, outputSpill, saveOutputArtifact } from "./streaming-output";
import { ToolAbortError, ToolError } from "./tool-errors";
import { clampTimeout, TOOL_TIMEOUTS } from "./tool-timeouts";

const DETACHED_PREVIEW_CHARS = 1_000;
/** Session entry with the {@link KernelState}. A call cut short leaves no result to read it from. */
const KERNEL_STATE_ENTRY = "code-kernel-state";

const kernelSchema = type({
	"action?": type('"run" | "wait" | "cancel" | "restart" | "status"').describe("default run"),
	"language?": type('"python" | "javascript"').describe("for run and restart"),
	"code?": type("string").describe("the cell to run"),
	"cell?": type("string").describe("a cell's id, for wait and cancel"),
	"timeout?": type("number").describe(
		`seconds the cell may run, ${TOOL_TIMEOUTS.kernel.min}-${TOOL_TIMEOUTS.kernel.max}; default ${TOOL_TIMEOUTS.kernel.default}`,
	),
});

export interface KernelToolInput {
	action?: "run" | "wait" | "cancel" | "restart" | "status";
	language?: KernelLanguage;
	code?: string;
	cell?: string;
	timeout?: number;
}

const ended = (cell: KernelCell): boolean => cell.execution !== "queued" && cell.execution !== "running";

/** Where the kernels of an earlier process of this session left off. */
function leftOff(session: ToolSession): KernelState | undefined {
	const last = session.sessionManager
		?.getBranch()
		.findLast(entry => entry.type === "custom" && entry.customType === KERNEL_STATE_ENTRY);
	return last?.type === "custom" ? (last.data as KernelState) : undefined;
}

/** Runs cells in the session's code kernels ({@link CodeKernels}). */
export class KernelTool implements AgentTool<typeof kernelSchema, KernelToolDetails> {
	readonly name = "kernel";
	readonly label = "Kernel";
	readonly loadMode = "essential";
	readonly approval = "exec";
	readonly strict = true;
	readonly parameters = kernelSchema;
	#started: CodeKernels | undefined;

	constructor(private readonly session: ToolSession) {
		session.registerDisposeCallback?.(() => this.#started?.dispose());
	}

	get description(): string {
		const { settings } = this.session;
		return prompt.render(kernelDescription, {
			detachSeconds: cfgKernelDetachAfterMs.get(settings) / 1000,
			defaultTimeout: TOOL_TIMEOUTS.kernel.default,
			maxTimeout: TOOL_TIMEOUTS.kernel.max,
			maxRunning: MAX_RUNNING_CELLS,
			memoryMb: cfgKernelMemoryMb.get(settings),
			cpuSeconds: cfgKernelCpuSeconds.get(settings),
		});
	}

	readonly formatApprovalDetails = (args: unknown): string[] => {
		const { action = "run", language, code, cell } = args as KernelToolInput;
		return action === "run"
			? [`Code (${language}): ${truncateForPrompt(code ?? "(missing)")}`]
			: [`${action} ${cell ?? language ?? ""}`.trim()];
	};

	get #kernels(): CodeKernels {
		this.#started ??= new CodeKernels({
			limits: {
				memoryMb: cfgKernelMemoryMb.get(this.session.settings),
				cpuSeconds: cfgKernelCpuSeconds.get(this.session.settings),
			},
			place: () => ({
				cwd: this.session.cwd,
				env: sessionCommandEnv(this.session),
				sessionId: owningSessionId(this.session) ?? "",
			}),
			mask: hostStreamMask,
			resumed: leftOff(this.session),
			record: state => void this.session.sessionManager?.appendCustomEntry(KERNEL_STATE_ENTRY, state),
		});
		return this.#started;
	}

	async execute(
		_toolCallId: string,
		input: KernelToolInput,
		signal?: AbortSignal,
		_onUpdate?: AgentToolUpdateCallback<KernelToolDetails>,
		ctx?: AgentToolContext,
	): Promise<AgentToolResult<KernelToolDetails>> {
		// One set of kernels for the run: its limits hold for the whole run, and nothing stays behind a subagent.
		if ((this.session.taskDepth ?? 0) > 0) throw new ToolError(kernelSubagent.trim());
		switch (input.action ?? "run") {
			case "run":
				return this.#run(input, signal, ctx);
			case "wait":
				return this.#wait(input.cell, signal, ctx);
			case "cancel": {
				const cell = this.#cell(input.cell);
				if (!ended(cell)) await this.#kernels.cancel(cell);
				return this.#answer([await this.#take(cell)], [cell]);
			}
			case "restart": {
				const language = this.#language(input.language);
				const generation = await this.#kernels.restart(language);
				return this.#answer(
					[`[${language} is at generation ${generation}: the next cell starts it, with nothing defined]`],
					[],
				);
			}
			case "status":
				return this.#status();
		}
	}

	#language(language: KernelLanguage | undefined): KernelLanguage {
		if (language === undefined) throw new ToolError('Name the `language`: "python" or "javascript".');
		return language;
	}

	#cell(id: string | undefined): KernelCell {
		const cell = this.#kernels.cells.find(known => known.id === id);
		if (cell) return cell;
		throw new ToolError(
			id === undefined
				? "Name the `cell` by its id."
				: `No cell ${id} in this process of the session. \`status\` lists the cells.`,
		);
	}

	async #run(input: KernelToolInput, signal: AbortSignal | undefined, ctx: AgentToolContext | undefined) {
		const language = this.#language(input.language);
		if (!input.code?.trim()) throw new ToolError("Give the cell's `code`.");
		const { settings } = this.session;
		const sink = new OutputSink({
			...outputSpill(this.session),
			mask: hostStreamMask(),
			sanitizeOutput: maskingHostValues(ctx?.toolSecrets?.sanitizeText),
			headBytes: resolveOutputSinkHeadBytes(settings),
			artifactMaxBytes: resolveOutputSinkArtifactMaxBytes(settings),
			maxColumns: resolveOutputMaxColumns(settings),
		});
		const timeout = clampTimeout("kernel", input.timeout, cfgToolsMaxTimeout.get(settings));
		// The place in line is taken before the first await, so cells of one message keep their order.
		const cell = this.#kernels.submit(
			language,
			input.code,
			timeout * 1000,
			sink,
			earlierCalls(ctx, signal, OBSERVED_BY.exec),
		);
		const waited = await this.#settlement([cell], signal, ctx);
		if (waited === "aborted") {
			await this.#kernels.cancel(cell);
			throw new ToolAbortError(await this.#take(cell));
		}
		if (ended(cell)) {
			// A `cancel` of the same message can have taken the result.
			if (cell.delivery === "delivered") return { ...this.#answer([await this.#take(cell)], [cell]), isError: true };
			cell.delivery = "delivered";
			const { text, meta } = await this.#report(cell);
			return {
				content: [{ type: "text" as const, text }],
				details: { ...this.#details([cell]), ...(meta && { meta }) },
				...(cell.execution !== "completed" && { isError: true }),
			};
		}
		cell.delivery = "detached";
		// The stop that ends the turn also ends what the turn left running.
		const stop = () => void this.#kernels.cancel(cell);
		signal?.addEventListener("abort", stop, { once: true });
		void cell.settled.promise.then(() => signal?.removeEventListener("abort", stop));
		void this.#deliverLater(cell);
		return this.#answer([this.#progress(cell)], [cell]);
	}

	async #wait(id: string | undefined, signal: AbortSignal | undefined, ctx: AgentToolContext | undefined) {
		const cells =
			id === undefined
				? this.#kernels.cells.filter(cell => cell.delivery === "detached" || cell.delivery === "queued")
				: [this.#cell(id)];
		if (cells.length === 0) return this.#answer(["[no detached cell]"], []);
		// The call takes the results: one already on its way as a background result is dropped there.
		for (const cell of cells) if (cell.delivery !== "delivered") cell.delivery = "attached";
		const waited = await this.#settlement(cells, signal, ctx);
		for (const cell of cells) {
			if (cell.delivery === "attached" && (waited === "aborted" || !ended(cell))) cell.delivery = "detached";
		}
		if (waited === "aborted") throw new ToolAbortError();
		const texts: string[] = [];
		for (const cell of cells) texts.push(ended(cell) ? await this.#take(cell) : this.#progress(cell));
		return this.#answer(texts, cells);
	}

	/** Waits until every cell ended, no longer than a call may block. */
	async #settlement(
		cells: readonly KernelCell[],
		signal: AbortSignal | undefined,
		ctx: AgentToolContext | undefined,
	): Promise<"ended" | "running" | "aborted"> {
		const all = Promise.all(cells.map(cell => cell.settled.promise)).then(() => ({ kind: "ended" as const }));
		const limit = cfgKernelDetachAfterMs.get(this.session.settings);
		const { kind } = await raceJobSettlement(all, limit, signal, ctx?.toolCall?.steeringSignal);
		return kind === "steer" ? "running" : kind;
	}

	/** Hands a detached cell's result to the host once it ends, unless a `wait` took it. */
	async #deliverLater(cell: KernelCell): Promise<void> {
		await cell.settled.promise;
		const deliver = this.session.deliverBackground;
		if (cell.delivery !== "detached" || !deliver) return;
		cell.delivery = "queued";
		const { text, meta } = await this.#report(cell);
		try {
			await deliver({
				id: crypto.randomUUID(),
				order: cell.order,
				label: `Kernel cell ${cell.id}`,
				status: cell.execution === "completed" ? "completed" : "failed",
				text: text + formatOutputNotice(meta),
				observedAt: cell.endedAt!,
				isStale: () => cell.delivery !== "queued",
			});
			cell.delivery = "delivered";
		} catch {
			// Not delivered: the turn ended first, or a `wait` took the result. In the first case `wait` still can.
			if (cell.delivery === "queued") cell.delivery = "detached";
		}
	}

	/** An ended cell's result as text, which the model has from now on. */
	async #take(cell: KernelCell): Promise<string> {
		if (cell.delivery === "delivered") return `[${cell.id} ${cell.execution}; its result was already delivered]`;
		// Taken before the first await: another call of the same message may ask for the cell meanwhile.
		cell.delivery = "delivered";
		const { text, meta } = await this.#report(cell);
		return text + formatOutputNotice(meta);
	}

	/** An ended cell's result, bounded as the bash tool bounds a command's. */
	async #report(cell: KernelCell): Promise<{ text: string; meta: OutputMeta | undefined }> {
		await cell.settled.promise;
		const output = cell.output!;
		const lines = [output.output || "(no output)"];
		const tookMs = cell.endedAt! - (cell.startedAt ?? cell.endedAt!);
		if (tookMs >= WALL_TIME_NOTICE_MIN_MS) lines.push(formatWallTimeNotice(tookMs));
		lines.push(formatCellNotice(cell, this.#kernels.generation(cell.language)));
		const text = await enforceInlineByteCap(lines.join("\n\n"), {
			maxBytes: resolveInlineByteCapBudget(this.session.settings),
			saveArtifact: output.artifactError
				? undefined
				: full => output.artifactId ?? saveOutputArtifact(this.session, full),
		});
		return { text, meta: outputMeta().truncationFromSummary(output, { direction: "tail" }).get() };
	}

	#progress(cell: KernelCell): string {
		const printed = cell.sink.preview().slice(-DETACHED_PREVIEW_CHARS).trim();
		const notice = formatDetachedNotice(cell, this.session.deliverBackground !== undefined);
		return printed ? `${printed}\n\n${notice}` : notice;
	}

	#status(): AgentToolResult<KernelToolDetails> {
		const kernels = this.#kernels;
		const lines = (["python", "javascript"] as const).map(
			language =>
				`${language}: generation ${kernels.generation(language)}, ${kernels.running(language) ? "running" : "not started"}`,
		);
		for (const cell of kernels.cells) {
			lines.push(`${cell.id}: ${cell.execution}, ${cell.delivery}, ${cell.language} generation ${cell.generation}`);
		}
		return this.#answer([lines.join("\n")], kernels.cells);
	}

	#details(cells: readonly KernelCell[]): { generations: Record<KernelLanguage, number>; cells: KernelCellRecord[] } {
		const kernels = this.#kernels;
		return {
			generations: { python: kernels.generation("python"), javascript: kernels.generation("javascript") },
			cells: cells.map(cellRecord),
		};
	}

	#answer(texts: readonly string[], cells: readonly KernelCell[]): AgentToolResult<KernelToolDetails> {
		return { content: [{ type: "text", text: texts.join("\n\n") }], details: this.#details(cells) };
	}
}
