/** Partial grep timeout results still pass through file-level read checks and secret masking. */
import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { Settings } from "../../packages/coding-agent/src/config/settings";
import type { ExtensionFactory } from "../../packages/coding-agent/src/extensibility/extensions/types";
import type { ToolSession } from "../../packages/coding-agent/src/tools";
import { GrepTool } from "../../packages/coding-agent/src/tools/grep";
import { setSearchGate } from "../../packages/coding-agent/src/tools/search-gate";
import { removeWithRetries } from "../../packages/utils/src";
import type { EngineFrame, MaskedFrame, VerdictFrame } from "../frames";
import { createMaskExtension, createSearchGate, Replies } from "../host-tools";

type Handler = (event: Record<string, unknown>, ctx: Record<string, unknown>) => unknown;

class VerdictStub extends Replies<VerdictFrame> {
	constructor(private readonly blockedFile: string) {
		super("a");
	}
	override async request(build: (id: string) => EngineFrame): Promise<VerdictFrame> {
		const frame = build("a1") as { id: string; targets?: string[] };
		const denied = (frame.targets ?? []).includes(this.blockedFile);
		return { type: "verdict", id: frame.id, verdict: denied ? "block" : "allow" };
	}
}

class MaskStub extends Replies<MaskedFrame> {
	constructor() {
		super("m");
	}
	override async request(build: (id: string) => EngineFrame): Promise<MaskedFrame> {
		const frame = build("m1") as { id: string; texts?: string[] };
		return {
			type: "masked",
			id: frame.id,
			texts: (frame.texts ?? []).map(text => text.replaceAll("RAW_TOKEN_1234", "[MASKED]")),
		};
	}
}

let root: string;
beforeEach(async () => {
	root = await fs.mkdtemp(path.join(os.tmpdir(), "lina-grep-partial-mask-"));
});
afterEach(async () => {
	setSearchGate(undefined);
	await removeWithRetries(root);
});

describe("partial grep timeout results", () => {
	test("still drop refused files and mask secrets in permitted earlier hits", async () => {
		const dirA = path.join(root, "a");
		const dirB = path.join(root, "b");
		const allowedFile = path.join(dirA, "ok.txt");
		const blockedFile = path.join(dirA, "blocked.txt");
		await Bun.write(allowedFile, "needle token=RAW_TOKEN_1234\n");
		await Bun.write(blockedFile, "needle FORBIDDEN_LINE\n");
		await Bun.write(path.join(dirB, "late.txt"), "needle late\n");

		const searched = new Map<string, Set<string>>();
		setSearchGate(createSearchGate(new VerdictStub(blockedFile), searched));

		const session: ToolSession = {
			cwd: root,
			hasUI: false,
			getSessionFile: () => null,
			getSessionSpawns: () => "*",
			settings: Settings.isolated({}),
		};
		const tool = new GrepTool(session, {
			timeoutMs: 30_000,
			nativeGrep: async options => {
				if (options.path === dirA) {
					return {
						matches: [
							{ path: "ok.txt", lineNumber: 1, line: "needle token=RAW_TOKEN_1234" },
							{ path: "blocked.txt", lineNumber: 1, line: "needle FORBIDDEN_LINE" },
						],
						totalMatches: 2,
						filesWithMatches: 2,
						filesSearched: 2,
						limitReached: false,
					};
				}
				throw new Error("GenericFailure, Aborted: Timeout");
			},
		});

		const result = await tool.execute("call-1", { pattern: "needle", path: `${dirA}; ${dirB}` });
		expect(result.details?.timedOut).toBe(true);
		expect(searched.get("call-1")).toEqual(new Set([allowedFile]));

		const handlers = new Map<string, Handler>();
		const factory: ExtensionFactory = createMaskExtension(new Set(), new MaskStub(), searched, new Set());
		factory({ on: (name: string, handler: Handler) => void handlers.set(name, handler) } as never);
		const ctx = { agent: { id: "Main" }, sessionManager: { getArtifactsDir: () => null } };
		const masked = (await handlers.get("tool_result")!(
			{
				toolName: "grep",
				toolCallId: "call-1",
				content: result.content,
				details: result.details,
			},
			ctx,
		)) as { content: Array<{ type: string; text: string }>; details: { displayContent?: string } };

		const text = masked.content.map(part => part.text).join("\n");
		expect(text).toContain("token=[MASKED]");
		expect(text).not.toContain("RAW_TOKEN_1234");
		expect(text).not.toContain("FORBIDDEN_LINE");
		expect(masked.details.displayContent).toContain("token=[MASKED]");
		expect(masked.details.displayContent).not.toContain("RAW_TOKEN_1234");
		expect(text).toContain("Grep timed out after 30s");
	});
});
