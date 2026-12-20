import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { approvalCacheKeyForPath } from "../../src/tools/approval-cache";
import { touchesArtifactsDir } from "../../src/tools/earlier-calls";

let root: string;

beforeEach(async () => {
	root = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "lina-earlier-calls-")));
});

afterEach(async () => {
	await fs.rm(root, { recursive: true, force: true, maxRetries: 3 });
});

describe("touchesArtifactsDir", () => {
	test("matches canonical touchedFiles paths when artifactsDir traverses a symlink", async () => {
		const realHome = path.join(root, "real-home");
		const linkedHome = path.join(root, "linked-home");
		const realSession = path.join(realHome, "sessions", "c1");
		const linkedSession = path.join(linkedHome, "sessions", "c1");
		await fs.mkdir(path.join(realSession, "local"), { recursive: true });
		await fs.symlink(realHome, linkedHome);

		const canonicalTarget = approvalCacheKeyForPath(path.join(linkedSession, "local", "note.md"));
		expect(touchesArtifactsDir([canonicalTarget], linkedSession)).toBe(true);
		expect(touchesArtifactsDir([path.join(linkedSession, "local", "note.md")], realSession)).toBe(true);
		expect(touchesArtifactsDir(["local://note.md"], linkedSession)).toBe(true);

		const outside = approvalCacheKeyForPath(path.join(root, "project", "note.md"));
		expect(touchesArtifactsDir([outside], linkedSession)).toBe(false);
		expect(touchesArtifactsDir([canonicalTarget], null)).toBe(false);
	});
});
