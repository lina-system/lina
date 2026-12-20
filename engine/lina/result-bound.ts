/**
 * Keeps every tool result under `open.result_max` bytes, as the core does for its own (`tools/budget.rs`,
 * docs/core/engine.md). It is the session's last word on a result (`boundToolResult`), so it also bounds the results
 * the loop makes itself, which no extension sees: a validation error quotes the arguments the model sent.
 */
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { prompt } from "@lina-agent-runtime/utils";
import type { AgentToolResult } from "@lina-agent-runtime/agent-core";
import resultBlock from "./result-block.md" with { type: "text" };

const PREVIEW_CHARS = 1_500;

/** The block's preview: the first lines that fit `room` bytes, or the first characters when no line break falls in their second half. */
function previewOf(text: string, room: number): { preview: string; more: boolean } {
	let kept = 0, bytes = 0, end = 0;
	for (const char of text) {
		bytes += Buffer.byteLength(char);
		if (kept === PREVIEW_CHARS || bytes > room) break;
		kept++;
		end += char.length;
	}
	if (end === text.length) return { preview: text, more: false };
	const head = text.slice(0, end), newline = head.lastIndexOf("\n");
	const cut = newline >= 0 && Array.from(head.slice(0, newline)).length > PREVIEW_CHARS / 2 ? newline + 1 : end;
	return { preview: head.slice(0, cut), more: true };
}

function save(text: string): string | undefined {
	const file = path.join(os.tmpdir(), "tool-results", `${crypto.randomUUID().replaceAll("-", "")}.txt`);
	try {
		fs.mkdirSync(path.dirname(file), { recursive: true });
		fs.writeFileSync(file, text, { mode: 0o600 });
		return file;
	} catch { return undefined; }
}

function blockOf(text: string, max: number): string {
	const saved = save(text), total = Array.from(text).length;
	const render = (preview: string, more: boolean) => prompt.render(resultBlock, { total, saved, head: Array.from(preview).length, preview, more }).trim();
	// The numbers in the block count at most as many digits as their widest value, so a preview of the room left under that fits.
	const frame = prompt.render(resultBlock, { total, saved, head: PREVIEW_CHARS, preview: "", more: true }).trim();
	const { preview, more } = previewOf(text, max - Buffer.byteLength(frame));
	return render(preview, more);
}

export function resultBound(max: number): (result: AgentToolResult<unknown>) => AgentToolResult<unknown> {
	return result => {
		const whole = result.content.flatMap(part => (part.type === "text" ? [part.text] : [])).join("\n");
		if (Buffer.byteLength(whole) <= max) return result;
		return { ...result, content: [{ type: "text", text: blockOf(whole, max) }, ...result.content.filter(part => part.type !== "text")] };
	};
}
