import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { InternalUrlFilesystem } from "@lina-agent-runtime/coding-agent/internal-urls/url-filesystem";
import {
	expandDelimitedPathEntries,
	parseFindPattern,
	resolveToolSearchScope,
	splitDelimitedPathEntry,
} from "@lina-agent-runtime/coding-agent/tools/path-utils";
import { removeWithRetries } from "@lina-agent-runtime/utils";

describe("delimited path expansion", () => {
	let tempDir: string;

	beforeEach(async () => {
		tempDir = await fs.mkdtemp(path.join(os.tmpdir(), "delimited-paths-"));
		await fs.mkdir(path.join(tempDir, "apps"), { recursive: true });
		await fs.mkdir(path.join(tempDir, "packages"), { recursive: true });
		await fs.mkdir(path.join(tempDir, "src"), { recursive: true });
		await fs.mkdir(path.join(tempDir, "folder with spaces"), { recursive: true });
		await Bun.write(path.join(tempDir, "apps", "a.txt"), "apps\n");
		await Bun.write(path.join(tempDir, "packages", "b.txt"), "packages\n");
		await Bun.write(path.join(tempDir, "folder with spaces", "file.txt"), "spaces\n");
	});

	afterEach(async () => {
		await removeWithRetries(tempDir);
	});

	const pair = ["apps/a.txt", "packages/b.txt"];
	const missing = ["missing.txt", "packages/b.txt"];
	const spaced = "folder with spaces/file.txt";
	it.each<[string, string[] | null]>([
		["apps/a.txt, packages/b.txt", pair],
		["apps/a.txt;packages/b.txt", pair],
		["apps/a.txt packages/b.txt", pair],
		[spaced, null],
		["src/{a,b}.txt", null],
		["src/{a,b}.txt, packages/b.txt", ["src/{a,b}.txt", "packages/b.txt"]],
		[String.raw`apps/a.txt\,packages/b.txt`, null],
		[String.raw`apps/a.txt\;packages/b.txt`, null],
		[String.raw`folder\ with\ spaces/file.txt packages/b.txt`, null],
		["missing.txt, packages/b.txt", missing],
		["missing.txt;packages/b.txt", missing],
		["missing.txt packages/b.txt", null],
		["apps/**/*deep research*.txt", null],
		["apps/*.txt packages/*.txt", ["apps/*.txt", "packages/*.txt"]],
		["*.ts *.md", ["*.ts", "*.md"]],
	])("splits path list %s only at applicable delimiters", async (input, expected) => {
		expect(await splitDelimitedPathEntry(input, tempDir)).toEqual(expected);
	});

	it("cleans trailing strong delimiters and expands glob entries", async () => {
		expect(await expandDelimitedPathEntries([spaced, "apps/a.txt,"], tempDir)).toEqual([spaced, "apps/a.txt"]);
		expect(
			await expandDelimitedPathEntries(["apps/**/*.txt, packages/**/*.txt"], tempDir, {
				splitter: parseFindPattern,
			}),
		).toEqual(["apps/**/*.txt", "packages/**/*.txt"]);
	});

	it("splits a semicolon list whose joined string exceeds NAME_MAX (issue #7597)", async () => {
		// Joined bare names exceed NAME_MAX; probing the unsplit entry must not suppress expansion.
		const names: string[] = [];
		for (let i = 0; i < 20; i++) {
			const name = `enametoolong-probe-${String(i).padStart(2, "0")}.txt`;
			await Bun.write(path.join(tempDir, name), "needle\n");
			names.push(name);
		}
		const joined = names.join("; ");
		expect(joined.length).toBeGreaterThan(255);
		expect(await splitDelimitedPathEntry(joined, tempDir)).toEqual(names);
		expect(await expandDelimitedPathEntries([joined], tempDir)).toEqual(names);
	});

	it("normalizes Windows path separators before parsing find globs", async () => {
		expect(parseFindPattern("apps\\**\\*.txt")).toEqual({
			basePath: "apps",
			globPattern: "**/*.txt",
			hasGlob: true,
		});

		const parsed = parseFindPattern("C:\\work\\repo\\src\\**\\*.ts");
		expect(parsed).toEqual({
			basePath: "C:/work/repo/src",
			globPattern: "**/*.ts",
			hasGlob: true,
		});
	});

	it("normalizes Windows separators for search scope globs", async () => {
		const scope = await resolveToolSearchScope({
			rawPaths: ["apps\\**\\*.txt"],
			cwd: tempDir,
			internalUrlAction: "search",
			filesystem: new InternalUrlFilesystem({ context: {}, tier: "read" }),
		});

		expect(scope.searchPath).toBe(path.join(tempDir, "apps"));
		expect(scope.globFilter).toBe("**/*.txt");
	});
});
