import { each } from "./helpers/keep-text";
import type { AgentTool, AgentToolContext } from "@lina-agent-runtime/agent-core";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { wrapToolWithMetaNotice } from "@lina-agent-runtime/coding-agent/tools/output-meta";
import { describe, expect, it } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { ArtifactManager } from "@lina-agent-runtime/coding-agent/session/artifacts";
import { formatOutputNotice } from "@lina-agent-runtime/coding-agent/tools/output-meta-format";
import { OutputSink } from "@lina-agent-runtime/coding-agent/tools/streaming-output";
import { TempDir } from "@lina-agent-runtime/utils";

const RAW = "RAW-VALUE",
	MASKED = "MASKED-VALUE";

async function filesIn(dir: string): Promise<Record<string, string>> {
	const found: Record<string, string> = {};
	for (const name of await fs.readdir(dir).catch(() => [])) found[name] = await Bun.file(path.join(dir, name)).text();
	return found;
}

describe("a folder whose host keeps its text", () => {
	it("writes what the host answers, and nothing before the answer", async () => {
		using dir = TempDir.createSync("@omp-keep-");
		const before: Array<Record<string, string>> = [];
		const manager = new ArtifactManager(
			dir.path(),
			null,
			undefined,
			each(async text => {
				before.push(await filesIn(dir.path()));
				return text.replaceAll(RAW, MASKED);
			}),
		);
		const id = await manager.save(`token ${RAW}`);
		expect(before).toEqual([{}]);
		expect(await filesIn(dir.path())).toEqual({ [`${id}.log`]: `token ${MASKED}` });
		expect(manager.streams).toBe(false);
	});

	it.each([
		["answers that it must not be kept", async () => undefined],
		["fails", async () => Promise.reject(new Error("no answer"))],
	])("writes no file when the host %s", async (_name, keep) => {
		using dir = TempDir.createSync("@omp-keep-");
		const manager = new ArtifactManager(dir.path(), null, undefined, keep);
		expect(await manager.save(`token ${RAW}`)).toBeUndefined();
		expect(await manager.keep(`token ${RAW}`)).toBeUndefined();
		expect(await filesIn(dir.path())).toEqual({});
	});

	it("masks a large tool result whole before it is cut, and shows none of one it cannot mask", async () => {
		using dir = TempDir.createSync("@omp-keep-");
		const secret = "Qz7vKx2WmR9tLp4Yc8Hd";
		const run = async (text: string, keep: (text: string) => Promise<string | undefined>) => {
			const manager = new ArtifactManager(dir.path(), null, undefined, each(keep));
			const tool = {
				name: "farm",
				label: "farm",
				description: "",
				parameters: { type: "object", properties: {} },
				execute: async () => ({ content: [{ type: "text", text }] }),
			} as unknown as AgentTool;
			const context = {
				settings: Settings.isolated({}),
				sessionManager: { getArtifactManager: () => manager, saveArtifact: (full: string) => manager.save(full) },
			} as unknown as AgentToolContext;
			const { content } = await wrapToolWithMetaNotice(tool).execute("call", {}, undefined, undefined, context);
			return content.map(part => (part.type === "text" ? part.text : "")).join("\n");
		};
		// One line, with the secret at every place, so both cuts fall into it.
		for (let shift = 0; shift < 24; shift++) {
			const shown = await run("y".repeat(shift) + `${secret}yyyy`.repeat(2500), async text =>
				text.replaceAll(secret, "#"),
			);
			expect(shown).toContain("#yyyy#");
			for (let at = 0; at + 4 <= secret.length; at++) expect(shown).not.toContain(secret.slice(at, at + 4));
		}
		const unmasked = await run(`${secret}\n`.repeat(2500), async () => undefined);
		expect(unmasked).toContain("is not shown");
		expect(unmasked).not.toContain(secret.slice(0, 4));
		// Without a secret the cut is the one a folder without a host gives.
		const plain = "plain line\n".repeat(5000);
		const kept = await run(plain, async text => text);
		expect(kept).toContain("elided");
		expect(kept.startsWith("plain line\nplain line\n")).toBe(true);
	});

	it("claims no file to stream into", async () => {
		using dir = TempDir.createSync("@omp-keep-");
		const manager = new ArtifactManager(
			dir.path(),
			null,
			undefined,
			each(async text => text),
		);
		await expect(manager.allocatePath()).rejects.toThrow();
		expect(await filesIn(dir.path())).toEqual({});
	});

	it("a folder without a host writes text as it is, and streams", async () => {
		using dir = TempDir.createSync("@omp-keep-");
		const manager = new ArtifactManager(dir.path(), null);
		const id = await manager.save(`token ${RAW}`);
		expect(await filesIn(dir.path())).toEqual({ [`${id}.log`]: `token ${RAW}` });
		expect(manager.streams).toBe(true);
	});
});

describe("an output sink that saves its capture whole", () => {
	const longOutput = `${RAW}\n${Array.from({ length: 20_000 }, (_, i) => `line ${i}`).join("\n")}\n`;

	it("claims nothing while output arrives and saves the whole capture once, at the end", async () => {
		const saved: string[] = [];
		const sink = new OutputSink({
			spillThreshold: 1024,
			allocateArtifact: async () => {
				throw new Error("a held capture claims no file");
			},
			saveArtifact: async text => {
				saved.push(text);
				return "7";
			},
		});
		sink.push(longOutput);
		expect(saved).toEqual([]);
		const summary = await sink.dump();
		expect(saved).toEqual([longOutput]);
		expect(summary.artifactId).toBe("7");
		expect(summary.artifactError).toBeUndefined();
	});

	it("names no saved copy and says the full output was not kept when the save answers none", async () => {
		const sink = new OutputSink({ spillThreshold: 1024, saveArtifact: async () => undefined });
		sink.push(longOutput);
		const summary = await sink.dump();
		expect(summary.artifactId).toBeUndefined();
		expect(summary.artifactError).toBe("not-kept");
		expect(formatOutputNotice({ artifactError: summary.artifactError })).toContain("The full output was not kept");
	});
});
