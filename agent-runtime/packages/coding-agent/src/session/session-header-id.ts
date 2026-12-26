import { jsonContainerEnd, peekFile, peekFileSync, tryParseJson } from "@lina-agent-runtime/utils";
import type { FileEntry, SessionHeader } from "./session-entries";
import { parseTitleSlotLine } from "./session-title-slot";

const SESSION_HEADER_READ_LIMIT = 1024 * 1024;
const SESSION_HEADER_FIRST_READ = 16 * 1024;
const HEADER_INCOMPLETE = Symbol("header-incomplete");
const utf8Decoder = new TextDecoder();

function isValidSessionHeader(entry: FileEntry | undefined): entry is SessionHeader {
	return entry?.type === "session" && typeof entry.id === "string";
}

interface SessionHeaderPrefix {
	header: SessionHeader;
	start: number;
	end: number;
}

/** Parse the first record after the optional title slot, including pretty-printed headers. */
export function sessionHeaderFromPrefix(prefix: Uint8Array): SessionHeaderPrefix | undefined {
	let offset = 0;
	const newline = prefix.indexOf(0x0a);
	if (newline !== -1) {
		const firstLine = utf8Decoder.decode(prefix.subarray(0, newline)).trim();
		if (firstLine && parseTitleSlotLine(firstLine)) offset = newline + 1;
	}
	while (offset < prefix.length) {
		const b = prefix[offset];
		if (b !== 0x20 && b !== 0x0a && b !== 0x0d && b !== 0x09) break;
		offset++;
	}
	if (prefix[offset] !== 0x7b) return undefined;
	const text = utf8Decoder.decode(prefix.subarray(offset));
	const end = jsonContainerEnd(text, 0);
	if (end === -1) return undefined;
	const json = text.slice(0, end);
	const header = tryParseJson<FileEntry>(json) ?? undefined;
	return isValidSessionHeader(header) ? { header, start: offset, end: offset + Buffer.byteLength(json) } : undefined;
}

/** Read just the first record and its byte range; retry with a larger window for large headers. */
export async function readSessionHeaderPrefix(file: string): Promise<SessionHeaderPrefix | undefined> {
	const header = await peekFile(
		file,
		SESSION_HEADER_FIRST_READ,
		prefix =>
			sessionHeaderFromPrefix(prefix) ??
			(prefix.length === SESSION_HEADER_FIRST_READ ? HEADER_INCOMPLETE : undefined),
	);
	return header === HEADER_INCOMPLETE ? peekFile(file, SESSION_HEADER_READ_LIMIT, sessionHeaderFromPrefix) : header;
}

/** The session id in `content`'s header, past the optional title slot. */
export function sessionIdFromContent(content: string): string | undefined {
	return sessionHeaderFromPrefix(Buffer.from(content, "utf8"))?.header.id;
}

/** Synchronous bounded-prefix header id reader; never throws. Keeps parity with `readSessionHeaderId`. */
export function readSessionHeaderIdSync(filePath: string): string | undefined {
	try {
		return peekFileSync(filePath, SESSION_HEADER_READ_LIMIT, prefix => sessionHeaderFromPrefix(prefix)?.header.id);
	} catch {
		return undefined;
	}
}
