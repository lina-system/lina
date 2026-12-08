/**
 * The core's copy of a session is the lines it received, in order, with each `rewrite` replacing the
 * lines from its index on. A real session manager drives the storage, and each test replays the frames
 * onto an empty list: if the storage sends too little or too much, the core would reopen a session
 * that differs from the one the engine held.
 */
import { afterEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { getAgentDir, setAgentDir } from "@oh-my-pi/pi-utils";
import { SessionManager } from "../../packages/coding-agent/src/session/session-manager";
import type { EngineFrame } from "../frames";
import { FrameSessionStorage } from "../session-lines";

const cleanup: string[] = [];

afterEach(async () => {
	for (const dir of cleanup.splice(0)) await fs.rm(dir, { recursive: true, force: true });
});

async function folder(): Promise<string> {
	const dir = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "lina-lines-")));
	cleanup.push(dir);
	return dir;
}

/** The frames the storage sends, and a way to make the next `rewrite` fail to send. */
function sender() {
	const frames: EngineFrame[] = [];
	const failNext: { type: EngineFrame["type"] | undefined } = { type: undefined };
	const send = (frame: EngineFrame): void => {
		if (frame.type === failNext.type) {
			failNext.type = undefined;
			throw new Error("the pipe is broken");
		}
		frames.push(frame);
	};
	return { frames, failNext, send };
}

/** What the core holds after these frames. */
function replay(frames: readonly EngineFrame[]): string[] {
	const held: string[] = [];
	for (const frame of frames) {
		if (frame.type === "line") held.push(frame.line);
		else if (frame.type === "rewrite") held.splice(frame.from, held.length - frame.from, ...frame.lines);
	}
	return held;
}

function bytesOf(lines: readonly string[]): number {
	return lines.reduce((size, line) => size + Buffer.byteLength(line, "utf8") + 1, 0);
}

function lastRewriteSize(frames: readonly EngineFrame[]): number | undefined {
	const rewrites = frames.filter(frame => frame.type === "rewrite");
	return rewrites.at(-1)?.size;
}

function user(text: string) {
	return { role: "user" as const, content: text, timestamp: Date.now() };
}

/** The core's copy equals the storage's lines, and the size the last `rewrite` named is the true size. */
function expectCoreHolds(storage: FrameSessionStorage, file: string, frames: readonly EngineFrame[]): void {
	const stored = storage.readTextSync(file).split("\n").filter(line => line.length > 0);
	const held = replay(frames);
	expect(held).toEqual(stored);
	expect(lastRewriteSize(frames)).toBe(storage.statSync(file).size);
	expect(bytesOf(held)).toBe(storage.statSync(file).size);
}

describe("an image's bytes are in the core's lines", () => {
	test("also after a reopen, which rewrites no line and needs no file of the engine", async () => {
		const root = await folder();
		const agentDir = getAgentDir();
		setAgentDir(path.join(root, "agent"));
		try {
			const data = "A".repeat(4000);
			const { frames, send } = sender();
			const storage = new FrameSessionStorage(send);
			const manager = SessionManager.create(root, path.join(root, "sessions"), storage);
			await manager.ensureOnDisk();
			manager.appendMessage({
				role: "user",
				content: [{ type: "image", mimeType: "image/png", data }],
				timestamp: Date.now(),
			});
			await manager.flush();
			const held = replay(frames);
			expect(held.some(line => line.includes(data))).toBe(true);
			expect(held.some(line => line.includes("blob:sha256:"))).toBe(false);

			await fs.rm(path.join(root, "agent"), { recursive: true });
			const sent = frames.length;
			await manager.rewriteEntries();
			expect(frames).toHaveLength(sent);

			const reopened = sender();
			const next = new FrameSessionStorage(reopened.send);
			const file = path.join(root, "sessions", "session.jsonl");
			next.seed(file, held);
			const again = await SessionManager.open(file, path.join(root, "sessions"), next);
			await again.rewriteEntries();
			expect(reopened.frames).toEqual([]);
		} finally {
			setAgentDir(agentDir);
		}
	});
});

describe("every whole write of the session reaches the core as one rewrite", () => {
	test("the first write sends the title slot, the header and the entries so far", async () => {
		const root = await folder();
		const { frames, send } = sender();
		const storage = new FrameSessionStorage(send);
		const manager = SessionManager.create(root, path.join(root, "sessions"), storage);
		manager.appendMessage(user("Is the build green?"));
		await manager.ensureOnDisk();
		const file = manager.getSessionFile()!;
		expect(frames.filter(frame => frame.type === "rewrite")).toHaveLength(1);
		expectCoreHolds(storage, file, frames);
		expect(replay(frames).some(line => line.includes("Is the build green?"))).toBe(true);
	});

	test("after one line failed to send, the next write repairs the tail and sends no line twice", async () => {
		const root = await folder();
		const { frames, failNext, send } = sender();
		const storage = new FrameSessionStorage(send);
		const manager = SessionManager.create(root, path.join(root, "sessions"), storage);
		manager.appendMessage(user("First."));
		await manager.ensureOnDisk();
		const sentBefore = frames.length;
		failNext.type = "line";
		manager.appendMessage(user("Second."));
		await manager.flush().catch(() => {});
		manager.appendMessage(user("Third."));
		await manager.flush();
		const file = manager.getSessionFile()!;
		expectCoreHolds(storage, file, frames);
		const held = replay(frames);
		for (const text of ["First.", "Second.", "Third."]) {
			expect(held.filter(line => line.includes(text))).toHaveLength(1);
		}
		const repair = frames.slice(sentBefore).find(frame => frame.type === "rewrite");
		expect(repair?.type === "rewrite" && repair.from).toBeGreaterThan(0);
	});

	test("a write at another path is the same session, diffed against what the core holds", async () => {
		const root = await folder();
		const { frames, send } = sender();
		const storage = new FrameSessionStorage(send);
		const manager = SessionManager.create(root, path.join(root, "sessions"), storage);
		manager.appendMessage(user("Before the fork."));
		await manager.ensureOnDisk();
		const before = manager.getSessionFile()!;
		await manager.fork();
		await manager.flush();
		const after = manager.getSessionFile()!;
		expect(after).not.toBe(before);
		expectCoreHolds(storage, after, frames);
		expect(replay(frames).filter(line => line.includes("Before the fork."))).toHaveLength(1);
	});

	test("a file beside the session, even an empty marker, is not the session and sends nothing", async () => {
		const root = await folder();
		const { frames, send } = sender();
		const storage = new FrameSessionStorage(send);
		const manager = SessionManager.create(root, path.join(root, "sessions"), storage);
		manager.appendMessage(user("Keep me."));
		await manager.ensureOnDisk();
		const file = manager.getSessionFile()!;
		const sent = frames.length;
		const marker = path.join(manager.getArtifactsDir()!, ".draft-only-session");
		storage.writeTextSync(marker, "");
		storage.appendSync(marker, "a draft line\n");
		expect(frames).toHaveLength(sent);
		expect(storage.readTextSync(marker)).toBe("a draft line\n");
		expectCoreHolds(storage, file, frames);
	});

	test("a new title reaches the core although the title line keeps its width", async () => {
		const root = await folder();
		const { frames, send } = sender();
		const storage = new FrameSessionStorage(send);
		const manager = SessionManager.create(root, path.join(root, "sessions"), storage);
		manager.appendMessage(user("Name this."));
		await manager.ensureOnDisk();
		await manager.setSessionName("Quarterly plan", "user");
		await manager.flush();
		const file = manager.getSessionFile()!;
		expectCoreHolds(storage, file, frames);
		expect(replay(frames)[0]).toContain("Quarterly plan");
	});
});
