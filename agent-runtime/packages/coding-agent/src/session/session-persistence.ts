import type { CursorHistoryPayload } from "@lina-agent-runtime/ai";
import { isAnthropicServerToolHistoryBlock } from "@lina-agent-runtime/ai/providers/anthropic-wire";
import { countNewlines, isRecord, stringifyJson } from "@lina-agent-runtime/utils";
import {
	type BlobStore,
	externalizeImageDataSync,
	externalizeImageDataUrlSync,
	isBlobRef,
	isImageDataUrl,
} from "./blob-store";
import type { FileEntry } from "./session-entries";

const MAX_PERSIST_CHARS = 500_000;
const TRUNCATION_NOTICE = "\n\n[Session persistence truncated large content]";
const BLOB_EXTERNALIZE_THRESHOLD = 1024;
const SIGNATURE_KEYS = new Set(["thinkingSignature", "thoughtSignature", "textSignature"]);

function truncateString(value: string, maxLength: number): string {
	if (value.length <= maxLength) return value;
	const end = value.charCodeAt(maxLength - 1);
	return end >= 0xd800 && end <= 0xdbff ? value.slice(0, maxLength - 1) : value.slice(0, maxLength);
}

/** Detect strings damaged by an older persistence pass so loaders can migrate them safely. */
export function isPersistenceTruncatedString(value: unknown): value is string {
	return typeof value === "string" && value.endsWith(TRUNCATION_NOTICE);
}

export function isImageBlock(value: unknown): value is { type: "image"; data: string; mimeType?: string } {
	return (
		typeof value === "object" &&
		value !== null &&
		"type" in value &&
		value.type === "image" &&
		"data" in value &&
		typeof value.data === "string"
	);
}

/**
 * True when an image payload sits in a persistence position whose base64 is
 * externalized to the blob store instead of truncated as a generic string.
 */
export function isExternalizableImagePosition(
	value: unknown,
	key: string | undefined,
): value is { data: string; mimeType?: string } {
	if (typeof value !== "object" || value === null || !("data" in value) || typeof value.data !== "string") {
		return false;
	}
	if (key === "content") return isImageBlock(value);
	if (key !== "images") return false;
	return (
		isImageBlock(value) ||
		("mimeType" in value && typeof value.mimeType === "string" && value.mimeType.toLowerCase().startsWith("image/"))
	);
}

function isNonEmptyString(value: unknown): value is string {
	return typeof value === "string" && value.length > 0;
}

function isImageGenCallToExternalize(obj: object): obj is { type: "image_generation_call"; result: string } {
	return (
		"type" in obj &&
		obj.type === "image_generation_call" &&
		"result" in obj &&
		typeof obj.result === "string" &&
		!isBlobRef(obj.result) &&
		obj.result.length >= BLOB_EXTERNALIZE_THRESHOLD
	);
}

function shouldExternalizeImage(obj: unknown, key: string | undefined): obj is { data: string; mimeType?: string } {
	return (
		isExternalizableImagePosition(obj, key) && !isBlobRef(obj.data) && obj.data.length >= BLOB_EXTERNALIZE_THRESHOLD
	);
}

/**
 * Signed/encrypted/server-tool carriers persist verbatim: truncating them breaks
 * provider signature or replay validation. Shared by both scan and rewrite passes.
 */
function isAtomicPersistenceNode(obj: object, key?: string): boolean {
	if ("type" in obj) {
		const typed = obj as Record<string, unknown>;
		if (typed.type === "anthropicServerTool" && "block" in typed) {
			const block = typed.block;
			if (isRecord(block) && typeof block.type === "string") {
				const view = {
					type: block.type,
					...("name" in block ? { name: block.name } : {}),
					...("id" in block ? { id: block.id } : {}),
					...("tool_use_id" in block ? { tool_use_id: block.tool_use_id } : {}),
					...("content" in block ? { content: block.content } : {}),
				};
				if (isAnthropicServerToolHistoryBlock(view)) return true;
			}
			return false;
		}
		if (
			typed.type === "anthropicCompaction" ||
			typed.type === "cursorHistory" ||
			typed.type === "geminiNativeContent"
		) {
			return true;
		}
		if (
			(typed.type === "thinking" && isNonEmptyString(typed.thinkingSignature)) ||
			(typed.type === "text" && isNonEmptyString(typed.textSignature)) ||
			(typed.type === "toolCall" && isNonEmptyString(typed.thoughtSignature)) ||
			(typed.type === "redactedThinking" && isNonEmptyString(typed.data)) ||
			(typed.type === "reasoning" && isNonEmptyString(typed.encrypted_content))
		) {
			return true;
		}
	}
	return key === "anthropicCompaction" && "content" in obj && typeof obj.content === "string";
}

interface ExternalizedImage {
	readonly data: string;
	readonly mimeType: string | undefined;
	readonly ref: string;
}

const externalizedImageRefs = new WeakMap<BlobStore, WeakMap<object, ExternalizedImage>>();
const externalizedCursorHistories = new WeakMap<
	BlobStore,
	WeakMap<CursorHistoryPayload, { records: readonly string[]; persisted: CursorHistoryPayload }>
>();

function externalizeImagePayloadSync(
	blobStore: BlobStore,
	payload: object,
	data: string,
	mimeType: string | undefined,
): string {
	let refs = externalizedImageRefs.get(blobStore);
	const cached = refs?.get(payload);
	if (cached && cached.data === data && cached.mimeType === mimeType) return cached.ref;
	const ref = externalizeImageDataSync(blobStore, data, mimeType);
	if (!refs) {
		refs = new WeakMap();
		externalizedImageRefs.set(blobStore, refs);
	}
	refs.set(payload, { data, mimeType, ref });
	return ref;
}

/** Drop cached blob refs for `blobStore` after a failed write so gc cannot strand live refs. */
export function forgetExternalizedBlobs(blobStore: BlobStore): void {
	externalizedImageRefs.delete(blobStore);
	externalizedCursorHistories.delete(blobStore);
}

function externalizeCursorHistoryRecords(entry: FileEntry, blobStore: BlobStore): FileEntry {
	if (entry.type !== "message" || entry.message.role !== "assistant") return entry;
	const payload = entry.message.providerPayload;
	if (payload?.type !== "cursorHistory" || !Array.isArray(payload.records)) return entry;
	let memo = externalizedCursorHistories.get(blobStore);
	const cached = memo?.get(payload);
	let persisted = cached?.records === payload.records ? cached.persisted : undefined;
	if (!persisted) {
		let changed = false;
		const records = payload.records.map(record => {
			if (record.length < BLOB_EXTERNALIZE_THRESHOLD || isBlobRef(record)) return record;
			changed = true;
			return blobStore.putSync(Buffer.from(record, "utf8")).ref;
		});
		persisted = changed ? { ...payload, records } : payload;
		if (!memo) {
			memo = new WeakMap();
			externalizedCursorHistories.set(blobStore, memo);
		}
		memo.set(payload, { records: payload.records, persisted });
	}
	return persisted === payload ? entry : { ...entry, message: { ...entry.message, providerPayload: persisted } };
}

function persistenceNodeNeedsRewrite(obj: unknown, key?: string): boolean {
	if (obj === null || obj === undefined) return false;
	if (typeof obj === "string") {
		return (
			(obj.length > MAX_PERSIST_CHARS && (key === undefined || !SIGNATURE_KEYS.has(key))) ||
			(key === "image_url" && isImageDataUrl(obj))
		);
	}
	if (Array.isArray(obj)) {
		for (const item of obj) {
			if (persistenceNodeNeedsRewrite(item, key)) return true;
		}
		return false;
	}
	if (typeof obj !== "object") return false;
	if ("jsonlEvents" in obj || isImageGenCallToExternalize(obj) || shouldExternalizeImage(obj, key)) return true;
	if (isAtomicPersistenceNode(obj, key)) return false;
	for (const childKey in obj) {
		if (
			Object.hasOwn(obj, childKey) &&
			persistenceNodeNeedsRewrite((obj as Record<string, unknown>)[childKey], childKey)
		) {
			return true;
		}
	}
	return false;
}

/**
 * Truncate oversized non-signed strings, strip transient `jsonlEvents`, and
 * externalize images synchronously so bytes hit page cache before the line writes.
 */
function truncateForPersistence(obj: unknown, blobStore: BlobStore | undefined, key?: string): unknown {
	if (obj === null || obj === undefined) return obj;
	if (typeof obj === "string") {
		if (key === "image_url" && isImageDataUrl(obj))
			return blobStore ? externalizeImageDataUrlSync(blobStore, obj) : obj;
		if (obj.length > MAX_PERSIST_CHARS && (key === undefined || !SIGNATURE_KEYS.has(key))) {
			return `${truncateString(obj, Math.max(0, MAX_PERSIST_CHARS - TRUNCATION_NOTICE.length))}${TRUNCATION_NOTICE}`;
		}
		return obj;
	}
	if (Array.isArray(obj)) {
		let changed = false;
		const result: unknown[] = new Array(obj.length);
		for (let i = 0; i < obj.length; i++) {
			const item = obj[i];
			const next = truncateForPersistence(item, blobStore, key);
			if (next !== item) changed = true;
			result[i] = next;
		}
		return changed ? result : obj;
	}
	if (typeof obj !== "object") return obj;
	if (isImageGenCallToExternalize(obj)) {
		return blobStore ? { ...obj, result: externalizeImagePayloadSync(blobStore, obj, obj.result, undefined) } : obj;
	}
	if (shouldExternalizeImage(obj, key)) {
		return blobStore ? { ...obj, data: externalizeImagePayloadSync(blobStore, obj, obj.data, obj.mimeType) } : obj;
	}
	if (isAtomicPersistenceNode(obj, key) || !persistenceNodeNeedsRewrite(obj, key)) return obj;

	let changed = false;
	const out: Record<string, unknown> = {};
	for (const childKey in obj) {
		if (!Object.hasOwn(obj, childKey)) continue;
		if (childKey === "jsonlEvents") {
			changed = true;
			continue;
		}
		const val = (obj as Record<string, unknown>)[childKey];
		const next = truncateForPersistence(val, blobStore, childKey);
		if (next !== val) changed = true;
		out[childKey] = next;
	}
	if (!changed) return obj;
	if (typeof out.content === "string" && typeof out.lineCount === "number") {
		out.lineCount = countNewlines(out.content) + 1;
	}
	return out;
}

function readReasoningItem(item: unknown): { encrypted_content?: string; id?: string } | undefined {
	if (!isRecord(item) || item.type !== "reasoning") return undefined;
	const out: { encrypted_content?: string; id?: string } = {};
	if (isNonEmptyString(item.encrypted_content)) out.encrypted_content = item.encrypted_content;
	if (isNonEmptyString(item.id)) out.id = item.id;
	return out;
}

/**
 * Drop duplicate `thinkingSignature` from OpenAI Responses turns whose reasoning
 * item is already stored verbatim in `providerPayload.items`.
 */
function stripReplayedReasoningSignatures(entry: FileEntry): FileEntry {
	if (entry.type !== "message" || entry.message.role !== "assistant") return entry;
	const { message } = entry;
	const payload = message.providerPayload;
	if (payload?.type !== "openaiResponsesHistory" || !Array.isArray(payload.items)) return entry;
	if (!message.content.some(b => b.type === "thinking" && isNonEmptyString(b.thinkingSignature))) return entry;

	const encrypted = new Set<string>();
	const ids = new Set<string>();
	for (const raw of payload.items) {
		const r = readReasoningItem(raw);
		if (!r) continue;
		if (r.encrypted_content) encrypted.add(r.encrypted_content);
		if (r.id) ids.add(r.id);
	}
	if (encrypted.size === 0 && ids.size === 0) return entry;

	let changed = false;
	const content = message.content.map(block => {
		if (block.type !== "thinking" || !isNonEmptyString(block.thinkingSignature)) return block;
		let parsed: unknown;
		try {
			parsed = JSON.parse(block.thinkingSignature);
		} catch {
			return block;
		}
		const r = readReasoningItem(parsed);
		if (!r || !(r.encrypted_content ? encrypted.has(r.encrypted_content) : r.id ? ids.has(r.id) : false))
			return block;
		changed = true;
		return { ...block, thinkingSignature: undefined };
	});
	return changed ? { ...entry, message: { ...message, content } } : entry;
}

function stripSpilledMcpStructuredContent(entry: FileEntry): FileEntry {
	if (entry.type !== "message" || entry.message.role !== "toolResult") return entry;
	const details = entry.message.details;
	if (
		!isRecord(details) ||
		typeof details.serverName !== "string" ||
		typeof details.mcpToolName !== "string" ||
		!Object.hasOwn(details, "structuredContent") ||
		!isRecord(details.meta) ||
		!isRecord(details.meta.truncation) ||
		!isNonEmptyString(details.meta.truncation.artifactId)
	) {
		return entry;
	}
	const persistedDetails = { ...details };
	delete persistedDetails.structuredContent;
	return { ...entry, message: { ...entry.message, details: persistedDetails } };
}

export function prepareEntryForPersistence(entry: FileEntry, blobStore: BlobStore | undefined): FileEntry {
	const stripped = stripSpilledMcpStructuredContent(stripReplayedReasoningSignatures(entry));
	const projected = blobStore ? externalizeCursorHistoryRecords(stripped, blobStore) : stripped;
	try {
		return truncateForPersistence(projected, blobStore) as FileEntry;
	} catch (error) {
		// Tool details can hold objects with throwing getters; retry once on plain JSON.
		let json: string | undefined;
		try {
			json = stringifyJson(projected);
		} catch {
			throw error;
		}
		if (json === undefined) throw error;
		try {
			return truncateForPersistence(JSON.parse(json), blobStore) as FileEntry;
		} catch {
			throw error;
		}
	}
}
