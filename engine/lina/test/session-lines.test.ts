/** Unit tests for FrameSessionStorage line/rewrite/blob synchronization. */
import { afterEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { getAgentDir, setAgentDir } from "@lina-agent-runtime/utils";
import { SessionManager } from "../../packages/coding-agent/src/session/session-manager";
import type { EngineFrame } from "../frames";
import { FrameSessionStorage } from "../session-lines";
import { coreLines, type Frame } from "./engine-process";

const cleanup: string[] = [];
afterEach(async () => { for (const dir of cleanup.splice(0)) await fs.rm(dir, { recursive: true, force: true }); });

const replay = (frames: readonly EngineFrame[]) => coreLines(frames as readonly Frame[]);
const user = (text: string) => ({ role: "user" as const, content: text, timestamp: Date.now() });

async function makeSession(agentInRoot = false) {
	const root = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "lina-lines-")));
	cleanup.push(root);
	// The session takes the agent folder when it is made, so it is set first.
	if (agentInRoot) setAgentDir(path.join(root, "agent"));
	const frames: EngineFrame[] = [];
	const failNext: { type: EngineFrame["type"] | undefined } = { type: undefined };
	const send = (frame: EngineFrame): void => {
		if (frame.type === failNext.type) { failNext.type = undefined; throw new Error("the pipe is broken"); }
		frames.push(frame);
	};
	const storage = new FrameSessionStorage(send);
	const manager = SessionManager.create(root, path.join(root, "sessions"), storage);
	return { root, frames, failNext, send, storage, manager };
}

function expectCoreHolds(storage: FrameSessionStorage, file: string, frames: readonly EngineFrame[]): void {
	const stored = storage.readTextSync(file).split("\n").filter(l => l.length > 0);
	const held = replay(frames);
	expect(held).toEqual(stored);
	expect(frames.filter(f => f.type === "rewrite").at(-1)?.size).toBe(storage.statSync(file).size);
	expect(held.reduce((s, l) => s + Buffer.byteLength(l, "utf8") + 1, 0)).toBe(storage.statSync(file).size);
}

describe("an image's bytes are in the core's lines", () => {
	test("also after a reopen, which rewrites no line and needs no file of the engine", async () => {
		const agentDir = getAgentDir();
		try {
			const { root, frames, manager } = await makeSession(true);
			const data = "A".repeat(4000);
			await manager.ensureOnDisk();
			manager.appendMessage({ role: "user", content: [{ type: "image", mimeType: "image/png", data }], timestamp: Date.now() });
			await manager.flush();
			const held = replay(frames);
			expect(held.some(line => line.includes(data))).toBe(true);
			expect(held.some(line => line.includes("blob:sha256:"))).toBe(false);

			await fs.rm(path.join(root, "agent"), { recursive: true });
			const sent = frames.length;
			await manager.rewriteEntries();
			expect(frames).toHaveLength(sent);

			const reopened: EngineFrame[] = [];
			const next = new FrameSessionStorage(f => reopened.push(f));
			const file = path.join(root, "sessions", "session.jsonl");
			next.seed(file, held);
			const again = await SessionManager.open(file, path.join(root, "sessions"), next);
			await again.rewriteEntries();
			expect(reopened).toEqual([]);
		} finally {
			setAgentDir(agentDir);
		}
	});
});

describe("every whole write of the session reaches the core as one rewrite", () => {
	test("the first write sends the title slot, the header and the entries so far", async () => {
		const { frames, storage, manager } = await makeSession();
		manager.appendMessage(user("Is the build green?"));
		await manager.ensureOnDisk();
		expect(frames.filter(f => f.type === "rewrite")).toHaveLength(1);
		expectCoreHolds(storage, manager.getSessionFile()!, frames);
		expect(replay(frames).some(line => line.includes("Is the build green?"))).toBe(true);
	});

	test("after one line failed to send, the next write repairs the tail and sends no line twice", async () => {
		const { frames, failNext, storage, manager } = await makeSession();
		manager.appendMessage(user("First."));
		await manager.ensureOnDisk();
		const sentBefore = frames.length;
		failNext.type = "line";
		manager.appendMessage(user("Second."));
		await manager.flush().catch(() => {});
		manager.appendMessage(user("Third."));
		await manager.flush();
		expectCoreHolds(storage, manager.getSessionFile()!, frames);
		const held = replay(frames);
		for (const text of ["First.", "Second.", "Third."]) expect(held.filter(l => l.includes(text))).toHaveLength(1);
		const repair = frames.slice(sentBefore).find(f => f.type === "rewrite");
		expect(repair?.type === "rewrite" && repair.from).toBeGreaterThan(0);
	});

	test("a write at another path is the same session, diffed against what the core holds", async () => {
		const { frames, storage, manager } = await makeSession();
		manager.appendMessage(user("Before the fork."));
		await manager.ensureOnDisk();
		const before = manager.getSessionFile()!;
		await manager.fork();
		await manager.flush();
		const after = manager.getSessionFile()!;
		expect(after).not.toBe(before);
		expectCoreHolds(storage, after, frames);
		expect(replay(frames).filter(l => l.includes("Before the fork."))).toHaveLength(1);
	});

	test("a file beside the session, even an empty marker, is not the session and sends nothing", async () => {
		const { frames, storage, manager } = await makeSession();
		manager.appendMessage(user("Keep me."));
		await manager.ensureOnDisk();
		const sent = frames.length;
		const marker = path.join(manager.getArtifactsDir()!, ".draft-only-session");
		storage.writeTextSync(marker, "");
		storage.appendSync(marker, "a draft line\n");
		expect(frames).toHaveLength(sent);
		expect(storage.readTextSync(marker)).toBe("a draft line\n");
		expectCoreHolds(storage, manager.getSessionFile()!, frames);
	});

	test("a new title reaches the core although the title line keeps its width", async () => {
		const { frames, storage, manager } = await makeSession();
		manager.appendMessage(user("Name this."));
		await manager.ensureOnDisk();
		await manager.setSessionName("Quarterly plan", "user");
		await manager.flush();
		expectCoreHolds(storage, manager.getSessionFile()!, frames);
		expect(replay(frames)[0]).toContain("Quarterly plan");
	});
});
