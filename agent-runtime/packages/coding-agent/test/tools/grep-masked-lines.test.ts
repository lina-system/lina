import { afterAll, beforeAll, expect, it } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { ArtifactManager } from "@lina-agent-runtime/coding-agent/session/artifacts";
import { GrepTool } from "@lina-agent-runtime/coding-agent/tools/grep";
import { resultText, toolSession } from "../helpers/ucodingagen7";

const SECRET = "Qz7vKx2WmR9tLp4Yc8Hd";
const leaks = (text: string) =>
	Array.from({ length: SECRET.length - 3 }, (_, at) => SECRET.slice(at, at + 4)).some(piece => text.includes(piece));
const mask = async (text: string) => text.replaceAll(SECRET, "#");

let dir: string;
beforeAll(async () => {
	dir = await fs.mkdtemp(path.join(os.tmpdir(), "grep-masked-lines-"));
});
afterAll(() => fs.rm(dir, { recursive: true, force: true }));

async function grep(file: string, pattern: string, keep?: (text: string) => Promise<string | undefined>) {
	const manager = keep && new ArtifactManager(path.join(dir, "kept"), null, undefined, keep);
	const tool = new GrepTool(
		toolSession(dir, {
			settings: Settings.isolated({ "grep.contextBefore": 1, "grep.contextAfter": 1 }),
			...(manager && { getArtifactManager: () => manager }),
		}),
	);
	const shown = resultText(await tool.execute("grep", { pattern, path: file }));
	// The host masks a whole result once more, after the tool.
	return keep ? ((await keep(shown)) ?? shown) : shown;
}

// The distance puts either edge of the shown window into the secret; the last size is past what the search returns.
it.each([0, 3000, 40_000])(
	"masks a matched line and its context before they are cut (%d characters around)",
	async around => {
		const file = path.join(dir, `wide-${around}.txt`);
		for (let distance = 232; distance < 262; distance += 3) {
			const pad = "y".repeat(around);
			const line = `${pad}${SECRET}${"x".repeat(distance)}needle${"x".repeat(distance)}${SECRET}${pad}`;
			const context = `${"z".repeat(distance + 250)}${SECRET}${"z".repeat(100 + around)}`;
			await Bun.write(file, `${context}\n${line}\n${context}\n`);
			const shown = await grep(file, "needle", mask);
			expect(shown).toContain("needle");
			expect(shown).toContain("zzz");
			expect(leaks(shown)).toBe(false);
		}
		const unmasked = await grep(file, "needle", async () => undefined);
		expect(unmasked).toContain("not shown");
		expect(leaks(unmasked)).toBe(false);
	},
);

it("shows no part of a masked value that the pattern matches", async () => {
	const file = path.join(dir, "value.txt");
	await Bun.write(file, `${"y".repeat(700)}${SECRET}${"y".repeat(700)}\n`);
	const shown = await grep(file, SECRET.slice(4, 9), mask);
	expect(shown).toContain("not shown");
	expect(leaks(shown)).toBe(false);
});

it("shows lines without a secret as it does without a host that masks", async () => {
	const file = path.join(dir, "plain.txt");
	const lines: string[] = [];
	for (const before of [0, 1, 250, 400, 505, 506, 507, 512, 900, 9000, 20_000, 90_000])
		for (const after of [0, 3, 200, 520, 9000, 50_000])
			for (const letter of ["x", "é"]) lines.push(`${letter.repeat(before)}needle${letter.repeat(after)}`);
	for (const [index, line] of lines.entries()) {
		await Bun.write(file, `${"c".repeat(index * 60)}\n${line}\n...${"d".repeat(index * 30)}\n`);
		for (const pattern of ["needle", "ne+dle.*", "\\bneedle|needle$"])
			expect(await grep(file, pattern, async full => full)).toBe(await grep(file, pattern));
	}
});
