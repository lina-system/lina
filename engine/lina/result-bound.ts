/** Keeps every tool result under `open.result_max` bytes, as the core does for its own (`tools/budget.rs`, docs/core/engine.md). */
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { prompt } from "@oh-my-pi/pi-utils";
import type { ExtensionFactory } from "../packages/coding-agent/src/extensibility/extensions/types";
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

async function save(text: string): Promise<string | undefined> {
	const file = path.join(os.tmpdir(), "tool-results", `${crypto.randomUUID().replaceAll("-", "")}.txt`);
	try {
		await fs.mkdir(path.dirname(file), { recursive: true });
		await fs.writeFile(file, text, { mode: 0o600 });
		return file;
	} catch { return undefined; }
}

async function blockOf(text: string, max: number): Promise<string> {
	const saved = await save(text), total = Array.from(text).length;
	const render = (preview: string, more: boolean) => prompt.render(resultBlock, { total, saved, head: Array.from(preview).length, preview, more }).trim();
	// The numbers in the block count at most as many digits as their widest value, so a preview of the room left under that fits.
	const frame = prompt.render(resultBlock, { total, saved, head: PREVIEW_CHARS, preview: "", more: true }).trim();
	const { preview, more } = previewOf(text, max - Buffer.byteLength(frame));
	return render(preview, more);
}

export function createResultBoundExtension(max: number): ExtensionFactory {
	return pi => {
		pi.on("tool_result", async event => {
			const whole = event.content.flatMap(part => (part.type === "text" ? [part.text] : [])).join("\n");
			if (Buffer.byteLength(whole) <= max) return undefined;
			return { content: [{ type: "text", text: await blockOf(whole, max) }, ...event.content.filter(part => part.type !== "text")] };
		});
	};
}
