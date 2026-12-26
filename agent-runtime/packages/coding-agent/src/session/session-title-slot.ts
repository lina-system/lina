import {
	SESSION_TITLE_SLOT_BYTES,
	SESSION_TITLE_SLOT_ENTRY_TYPE,
	type SessionTitleSlotEntry,
	type SessionTitleSource,
} from "./session-entries";

/** Semantic title update persisted by session storage backends. */
export interface SessionTitleUpdate {
	title?: string;
	source?: SessionTitleSource;
	updatedAt: string;
}

function byteLength(value: string): number {
	return Buffer.byteLength(value, "utf8");
}

function titleSlotLine(title: string, source: SessionTitleSource | undefined, updatedAt: string, pad: string): string {
	const slot: SessionTitleSlotEntry = source
		? { type: SESSION_TITLE_SLOT_ENTRY_TYPE, v: 1, title, source, updatedAt, pad }
		: { type: SESSION_TITLE_SLOT_ENTRY_TYPE, v: 1, title, updatedAt, pad };
	return `${JSON.stringify(slot)}\n`;
}

function truncateTitleForSlot(title: string, source: SessionTitleSource | undefined, updatedAt: string): string {
	const codePoints = [...title];
	let low = 0;
	let high = codePoints.length;
	let best = "";
	while (low <= high) {
		const mid = (low + high) >>> 1;
		const candidate = codePoints.slice(0, mid).join("");
		if (byteLength(titleSlotLine(candidate, source, updatedAt, "")) <= SESSION_TITLE_SLOT_BYTES) {
			best = candidate;
			low = mid + 1;
		} else {
			high = mid - 1;
		}
	}
	return best;
}

/** Parse a physical title slot JSONL line. Returns undefined for legacy headers. */
export function parseTitleSlotLine(line: string): SessionTitleSlotEntry | undefined {
	if (!line.includes(`"${SESSION_TITLE_SLOT_ENTRY_TYPE}"`)) return undefined;
	let parsed: unknown;
	try {
		parsed = JSON.parse(line);
	} catch {
		return undefined;
	}
	if (typeof parsed !== "object" || parsed === null) return undefined;
	const rec = parsed as Record<string, unknown>;
	if (
		rec.type !== SESSION_TITLE_SLOT_ENTRY_TYPE ||
		rec.v !== 1 ||
		typeof rec.title !== "string" ||
		typeof rec.updatedAt !== "string" ||
		typeof rec.pad !== "string"
	) {
		return undefined;
	}
	const source = rec.source;
	if (source !== undefined && source !== "auto" && source !== "user") return undefined;
	const slot: SessionTitleSlotEntry = {
		type: SESSION_TITLE_SLOT_ENTRY_TYPE,
		v: 1,
		title: rec.title,
		updatedAt: rec.updatedAt,
		pad: rec.pad,
	};
	if (source) slot.source = source;
	return slot;
}

/** Parse the fixed-width title slot from a physical session body. */
export function parseTitleSlotFromContent(content: string): SessionTitleSlotEntry | undefined {
	const nl = content.indexOf("\n");
	return nl < 0 ? undefined : parseTitleSlotLine(content.slice(0, nl));
}

export function titleUpdateFromSlot(slot: SessionTitleSlotEntry | undefined): SessionTitleUpdate | undefined {
	return slot ? { title: slot.title, source: slot.source, updatedAt: slot.updatedAt } : undefined;
}

/** Serialize the fixed-width first-line title slot, exactly 256 UTF-8 bytes including newline. */
export function serializeTitleSlot(options: SessionTitleUpdate): string {
	const title = truncateTitleForSlot(options.title ?? "", options.source, options.updatedAt);
	const unpadded = titleSlotLine(title, options.source, options.updatedAt, "");
	const padBytes = SESSION_TITLE_SLOT_BYTES - byteLength(unpadded);
	if (padBytes < 0) throw new Error("Session title slot metadata exceeds fixed slot size");
	const line = titleSlotLine(title, options.source, options.updatedAt, " ".repeat(padBytes));
	if (byteLength(line) !== SESSION_TITLE_SLOT_BYTES) {
		throw new Error("Session title slot serialization failed to produce fixed-width output");
	}
	return line;
}

/** Replace the physical fixed-width title slot in a full session body. */
export function overlayTitleSlotContent(content: string, update: SessionTitleUpdate): string {
	const slot = Buffer.from(serializeTitleSlot(update), "utf8");
	const existing = Buffer.from(content, "utf8");
	return existing.length <= slot.length
		? slot.toString("utf8")
		: Buffer.concat([slot, existing.subarray(slot.length)]).toString("utf8");
}

/** Replace the physical fixed-width title slot in a prefix byte window. */
export function overlayTitleSlotPrefix(prefix: string, prefixBytes: number, update: SessionTitleUpdate): string {
	if (prefixBytes <= 0) return "";
	const slot = Buffer.from(serializeTitleSlot(update), "utf8");
	if (prefixBytes <= slot.length) return slot.subarray(0, prefixBytes).toString("utf8");
	return Buffer.concat([slot, Buffer.from(prefix, "utf8").subarray(slot.length)])
		.subarray(0, prefixBytes)
		.toString("utf8");
}
