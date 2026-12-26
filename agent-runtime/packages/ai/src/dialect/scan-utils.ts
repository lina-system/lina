import { parseJsonWithRepair } from "@lina-agent-runtime/utils";
import { scanToOpener } from "./coercion";
import { FencedThinkingScanner } from "./fenced-thinking";
import { TerminatorWait } from "./terminator-wait";
import { ThinkingBlock } from "./thinking-block";
import type { InbandScanEvent, InbandScanner } from "./types";

export function decodeValueWithRepair(raw: string, isString: boolean): unknown {
	if (isString) return raw;
	const trimmed = raw.trim();
	if (trimmed.length === 0) return raw;
	try {
		return parseJsonWithRepair<unknown>(trimmed);
	} catch {
		return raw;
	}
}

export function findEarliestToken(
	text: string,
	tokens: readonly string[],
	preferLongestOnTie = false,
): { index: number; token: string } | undefined {
	let bestIndex = -1;
	let bestToken = "";
	for (const token of tokens) {
		const index = text.indexOf(token);
		if (index === -1) continue;
		if (
			bestIndex === -1 ||
			index < bestIndex ||
			(preferLongestOnTie && index === bestIndex && token.length > bestToken.length)
		) {
			bestIndex = index;
			bestToken = token;
		}
	}
	return bestIndex === -1 ? undefined : { index: bestIndex, token: bestToken };
}

/** Shared buffer + O(n) TerminatorWait lifecycle for streaming in-band scanners. */
export abstract class BufferedScanner implements InbandScanner {
	buffer = "";
	readonly #wait = new TerminatorWait();

	feed(text: string): InbandScanEvent[] {
		if (text.length === 0) return [];
		if (this.#wait.absorb(text)) return [];
		this.buffer = this.#wait.release(this.buffer) + text;
		const events = this.consume(false);
		const tag = this.waitTag();
		if (tag) this.#wait.arm(tag, this.buffer);
		return events;
	}

	flush(): InbandScanEvent[] {
		this.buffer = this.#wait.release(this.buffer);
		return this.consume(true);
	}

	abstract consume(final: boolean): InbandScanEvent[];

	waitTag(): string | undefined {
		return undefined;
	}
}

export type FramedState = "outside" | "thinking" | "body";
export type FramedBodyResult = "body" | "outside" | "pause";

export interface FramedSpec {
	readonly openers: readonly string[];
	readonly hold?: readonly string[];
	readonly thinkOpen?: string;
	readonly thinkClose?: string;
	readonly fenced?: boolean;
	readonly closeThinkingOnFlush?: boolean;
	waitTag?: () => string | undefined;
	onOpener?: (scanner: FramedScanner, opener: string, events: InbandScanEvent[]) => FramedState | "stop";
	onBody: (scanner: FramedScanner, final: boolean, events: InbandScanEvent[]) => FramedBodyResult;
}

/** Parameterized `outside -> thinking | body` scanner shared by delimited and tag-based dialects. */
export class FramedScanner extends BufferedScanner {
	#state: FramedState = "outside";
	#fenced: FencedThinkingScanner | undefined;
	readonly #thinking = new ThinkingBlock();
	readonly #spec: FramedSpec;

	constructor(spec: FramedSpec) {
		super();
		this.#spec = spec;
	}

	override waitTag(): string | undefined {
		return this.#state === "body" ? this.#spec.waitTag?.() : undefined;
	}

	override consume(final: boolean): InbandScanEvent[] {
		const events: InbandScanEvent[] = [];
		const hold = this.#spec.hold ?? this.#spec.openers;
		for (;;) {
			if (this.#state === "thinking") {
				if (this.#spec.fenced) {
					const result = this.#fenced!.feed(this.buffer, final);
					this.buffer = result.closed ? result.rest : "";
					this.#thinking.append(result.thinking, events);
					if (result.closed || final) {
						this.#thinking.end(events);
						this.#fenced = undefined;
						this.#state = "outside";
					}
					if (this.#state === "thinking") break;
					continue;
				}
				if (this.buffer.length === 0) break;
				this.buffer = this.#thinking.consumeUntil(this.buffer, this.#spec.thinkClose!, final, events);
				if (this.#thinking.open) break;
				this.#state = "outside";
				continue;
			}
			if (this.buffer.length === 0) break;
			if (this.#state === "outside") {
				const { rest, opener } = scanToOpener(this.buffer, this.#spec.openers, final, events, hold);
				this.buffer = rest;
				if (!opener) break;
				const next = this.#spec.onOpener
					? this.#spec.onOpener(this, opener, events)
					: opener === this.#spec.thinkOpen
						? "thinking"
						: "body";
				if (next === "stop") break;
				if (next === "thinking") {
					if (this.#spec.fenced) this.#fenced = new FencedThinkingScanner();
					this.#thinking.start(events);
				}
				this.#state = next;
				continue;
			}
			const next = this.#spec.onBody(this, final, events);
			if (next === "pause") break;
			this.#state = next;
		}
		if (final && this.#spec.closeThinkingOnFlush && this.#thinking.open) {
			this.#thinking.end(events);
			this.#state = "outside";
		}
		return events;
	}
}
