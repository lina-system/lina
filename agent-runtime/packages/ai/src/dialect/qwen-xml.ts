import { FramedScanner } from "./scan-utils";
import type { InbandScanEvent, InbandScanner } from "./types";

const SECTION_OPEN = "<tool_calls>";
const SECTION_CLOSE = "</tool_calls>";
const OPEN_TAGS = [SECTION_OPEN] as const;
const TOOL_ELEMENT = /^<([A-Za-z_][\w.-]*)(\s[^<>]*?)?\s*\/>$/s;
const ATTRIBUTE = /([A-Za-z_][\w.-]*)\s*=\s*("([^"]*)"|'([^']*)')/g;

export class QwenXmlInbandScanner implements InbandScanner {
	readonly #inner = new FramedScanner({
		openers: OPEN_TAGS,
		waitTag: () => SECTION_CLOSE,
		onBody: (scanner, flush, events) => {
			const close = scanner.buffer.indexOf(SECTION_CLOSE);
			if (close < 0) {
				if (flush) scanner.buffer = "";
				return "pause";
			}
			for (const element of scanner.buffer.slice(0, close).match(/<[^<>]+\/>/gs) ?? []) {
				const match = TOOL_ELEMENT.exec(element);
				if (!match) continue;
				const args: Record<string, unknown> = {};
				for (const attr of match[2]?.matchAll(ATTRIBUTE) ?? []) args[attr[1]!] = attr[3] ?? attr[4] ?? "";
				const id = `call_${crypto.randomUUID().replace(/-/g, "").slice(0, 24)}`;
				events.push({ type: "toolStart", id, name: match[1]! });
				events.push({ type: "toolEnd", id, name: match[1]!, arguments: args, rawBlock: element });
			}
			scanner.buffer = scanner.buffer.slice(close + SECTION_CLOSE.length);
			return "outside";
		},
	});

	feed(chunk: string): InbandScanEvent[] {
		return this.#inner.feed(chunk);
	}

	flush(): InbandScanEvent[] {
		return this.#inner.flush();
	}
}
