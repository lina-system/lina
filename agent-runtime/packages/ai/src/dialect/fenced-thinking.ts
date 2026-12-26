/**
 * Line-oriented close-matcher for ` ```thinking ` blocks that respects nested
 * Markdown code fences. A top-level fence with a language-token info string
 * opens a nested block; bare ` ``` ` or ` ```<prose> ` closes thinking.
 *
 * Limitation: an info-less nested fence is indistinguishable from a closer.
 */

const FENCE_LINE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const BACKTICK_LEAD = /^ {0,3}(`*)([\s\S]*)$/;
const LANG_TOKEN = /^[A-Za-z0-9_+#-]+$/;

export interface FencedThinkingResult {
	readonly thinking: string;
	readonly closed: boolean;
	readonly rest: string;
}

export class FencedThinkingScanner {
	#buffer = "";
	#inner = "";
	#emitted = 0;
	#scanned = 0;

	feed(text: string, final: boolean): FencedThinkingResult {
		this.#buffer += text;
		let thinking = "";
		for (;;) {
			const nl = this.#buffer.indexOf("\n", this.#scanned);
			if (nl === -1) break;
			const line = this.#buffer.slice(0, nl);
			if (!this.#inner) {
				const close = closeRest(line, "line");
				if (close !== undefined) {
					const rest = close + this.#buffer.slice(nl);
					this.#reset();
					return { thinking, closed: true, rest };
				}
			}
			thinking += this.#buffer.slice(this.#emitted, nl + 1);
			this.#updateInner(line);
			this.#buffer = this.#buffer.slice(nl + 1);
			this.#emitted = 0;
			this.#scanned = 0;
		}

		const tail = this.#buffer;
		this.#scanned = tail.length;
		if (!this.#inner && this.#emitted === 0) {
			const close = closeRest(tail, final ? "final" : "tail");
			if (close !== undefined) {
				this.#reset();
				return { thinking, closed: true, rest: close };
			}
			if (!final && mustHold(tail)) return { thinking, closed: false, rest: "" };
		}
		thinking += tail.slice(this.#emitted);
		if (final) this.#reset();
		else this.#emitted = tail.length;
		return { thinking, closed: false, rest: "" };
	}

	#reset(): void {
		this.#buffer = "";
		this.#inner = "";
		this.#emitted = 0;
		this.#scanned = 0;
	}

	#updateInner(line: string): void {
		const fence = FENCE_LINE.exec(line);
		if (!fence) return;
		const run = fence[1]!;
		if (!this.#inner) {
			this.#inner = run;
		} else if (run[0] === this.#inner[0] && run.length >= this.#inner.length && fence[2]!.trim() === "") {
			this.#inner = "";
		}
	}
}

function closeRest(text: string, mode: "line" | "final" | "tail"): string | undefined {
	const m = BACKTICK_LEAD.exec(text);
	if (!m || m[1]!.length < 3) return undefined;
	const rest = m[2]!;
	const blank = rest.trim() === "";
	if (mode === "final") return blank ? "" : rest;
	if (blank) return mode === "line" ? "" : undefined;
	return LANG_TOKEN.test(rest) ? undefined : rest;
}

function mustHold(tail: string): boolean {
	const m = BACKTICK_LEAD.exec(tail);
	if (!m) return false;
	const ticks = m[1]!.length;
	const rest = m[2]!;
	if (rest.trim() === "") return ticks >= 1 || /^ {0,3}$/.test(tail);
	return ticks >= 3 && LANG_TOKEN.test(rest);
}
