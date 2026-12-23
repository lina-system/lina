import type { CellDelivery, CellExecution, KernelCell, KernelLanguage } from "../../exec/code-kernel";
import type { OutputMeta } from "../output-meta-format";

/** One cell as a result records it: how it runs and where its result is are two facts. */
export interface KernelCellRecord {
	id: string;
	order: number;
	language: KernelLanguage;
	generation: number;
	execution: CellExecution;
	delivery: CellDelivery;
}

export interface KernelToolDetails {
	meta?: OutputMeta;
	/** The generation each language's kernel is at after the call; a later process of the session goes on from it. */
	generations: Record<KernelLanguage, number>;
	/** The cells the call is about. */
	cells: KernelCellRecord[];
}

export function cellRecord({ id, order, language, generation, execution, delivery }: KernelCell): KernelCellRecord {
	return { id, order, language, generation, execution, delivery };
}

/** The line that ends a cell's result: which cell, how it ended and in which generation. */
export function formatCellNotice(cell: KernelCell, nextGeneration: number): string {
	const kernel = `${cell.language} generation ${cell.generation}`;
	const ended = {
		queued: "waiting for a free place",
		running: "running",
		completed: "completed",
		failed: "failed",
		timed_out: `timed out after ${Math.round(cell.timeoutMs / 1000)}s`,
		cancelled: "cancelled",
		lost: "lost",
	}[cell.execution];
	const lines = [`[${cell.id} ${ended}; ${kernel}]`];
	if (cell.fresh) lines.unshift(`[${kernel} is new: nothing from an earlier generation is defined]`);
	if (cell.reason !== undefined) {
		lines.push(
			`[${kernel} ended with all its objects: ${cell.reason}. The next cell starts generation ${nextGeneration}]`,
		);
	}
	return lines.join("\n");
}

/** Notice on a call that returned while its cell goes on. */
export function formatDetachedNotice(cell: KernelCell, delivered: boolean): string {
	const arrives = delivered ? "its result arrives after a later tool call" : "`wait` returns its result";
	return `[${cell.id} detached and keeps running (time limit ${Math.round(cell.timeoutMs / 1000)}s); ${arrives}. It ends when you finish: \`wait\` for it if you need it]`;
}
