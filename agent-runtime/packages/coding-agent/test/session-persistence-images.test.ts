import { afterAll, describe, expect, it } from "bun:test";
import * as fs from "node:fs";
import * as path from "node:path";
import type { AgentMessage } from "@lina-agent-runtime/agent-core";
import type { ImageContent, TextContent } from "@lina-agent-runtime/ai";
import { BlobStore, isBlobRef, parseBlobRef } from "@lina-agent-runtime/coding-agent/session/blob-store";
import type { SessionMessageEntry } from "@lina-agent-runtime/coding-agent/session/session-entries";
import { resolveBlobRefsInEntries } from "@lina-agent-runtime/coding-agent/session/session-loader";
import {
	forgetExternalizedBlobs,
	prepareEntryForPersistence,
} from "@lina-agent-runtime/coding-agent/session/session-persistence";
import { TempDir } from "@lina-agent-runtime/utils";
import { assistantMsg } from "./utilities";

type Block = TextContent | ImageContent;

const root = TempDir.createSync("@session-image-persistence-");
afterAll(() => root.removeSync());
let storeCount = 0;
const newStore = () => new BlobStore(path.join(root.path(), String(storeCount++)));

const png = (data: string): ImageContent => ({ type: "image", data, mimeType: "image/png" });
const b64 = (bytes: number, fill: number): string => Buffer.alloc(bytes, fill).toString("base64");

function messageEntry(message: AgentMessage, id = "entry-1"): SessionMessageEntry {
	return { type: "message", id, parentId: null, timestamp: new Date(0).toISOString(), message };
}

/** Every image payload a message carries: content images, tool detail images, Responses image results. */
function imagePayloads({ message }: SessionMessageEntry): unknown[] {
	const content = "content" in message && Array.isArray(message.content) ? (message.content as Block[]) : [];
	const details = message.role === "toolResult" ? (message.details as { images?: Block[] } | undefined)?.images : [];
	const payload = message.role === "assistant" ? message.providerPayload : undefined;
	const items = payload?.type === "openaiResponsesHistory" ? payload.items : [];
	const images = [...content, ...(details ?? [])].flatMap(block => (block.type === "text" ? [] : [block.data]));
	return [...images, ...items.map(item => item.result)];
}

const toolResult = (content: Block[], details?: unknown) =>
	messageEntry({
		role: "toolResult",
		toolCallId: "tc1",
		toolName: "t",
		content,
		details,
		isError: false,
		timestamp: 0,
	});

describe("session image persistence", () => {
	it("externalizes tool and native Responses images, resolving only entries that hold blob refs", async () => {
		const store = newStore();
		const [contentData, untypedData, typedData, nativeData] = [1, 2, 3, 4].map(fill => b64(1500, fill));
		const tool = toolResult([{ type: "text", text: "generated" }, png(contentData)], {
			images: [{ data: untypedData, mimeType: "image/png" }, png(typedData)],
		});
		const native = messageEntry({
			...assistantMsg(""),
			content: [png(nativeData)],
			api: "openai-responses",
			provider: "openai",
			model: "gpt-image-test",
			providerPayload: {
				type: "openaiResponsesHistory",
				provider: "openai",
				items: [{ type: "image_generation_call", id: "ig_1", status: "completed", result: nativeData }],
			},
		});
		const persisted = [tool, native].map(entry => prepareEntryForPersistence(entry, store) as SessionMessageEntry);
		expect(persisted.flatMap(imagePayloads).map(ref => isBlobRef(String(ref)))).toEqual(Array(5).fill(true));

		const get = store.get.bind(store);
		const gets: string[] = [];
		store.get = async (hash: string) => {
			gets.push(hash);
			return get(hash);
		};
		const plain = [0, 1, 2].map(i =>
			messageEntry({ role: "user", content: [{ type: "text", text: `plain ${i}` }], timestamp: 0 }, `text-${i}`),
		);
		const loaded: SessionMessageEntry[] = [...plain, ...persisted.map(entry => structuredClone(entry))];
		await resolveBlobRefsInEntries(loaded, store);

		// Only blob refs reach the async resolver; the plain text entries never do.
		expect(gets).toHaveLength(4);
		expect(loaded.slice(-2).flatMap(imagePayloads)).toEqual([
			contentData,
			untypedData,
			typedData,
			nativeData,
			nativeData,
		]);
	});

	it("re-externalizes an image mutated in place, into each blob store, and after a forgotten write", () => {
		const [first, second] = [newStore(), newStore()];
		const image = png(b64(1500, 5));
		const entry = toolResult([image]);
		const persistedRef = (store: BlobStore) =>
			String(imagePayloads(prepareEntryForPersistence(entry, store) as SessionMessageEntry)[0]);

		const ref = persistedRef(first);
		const hash = parseBlobRef(ref) ?? "";
		expect(persistedRef(first)).toBe(ref);
		expect(persistedRef(second)).toBe(ref);
		expect(second.getSync(hash)?.toString("base64")).toBe(image.data);

		fs.rmSync(path.join(first.dir, hash));
		forgetExternalizedBlobs(first);
		expect(persistedRef(first)).toBe(ref);
		expect(first.getSync(hash)?.toString("base64")).toBe(image.data);

		image.data = b64(1500, 6);
		const mutatedRef = persistedRef(first);
		expect(mutatedRef).not.toBe(ref);
		expect(first.getSync(parseBlobRef(mutatedRef) ?? "")?.toString("base64")).toBe(image.data);
	});
});
