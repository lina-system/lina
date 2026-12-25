import { each } from "../helpers/keep-text";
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

async function grep(
	file: string,
	pattern: string,
	keep?: (text: string, files?: readonly string[]) => Promise<string | undefined>,
) {
	const manager = keep && new ArtifactManager(path.join(dir, "kept"), null, undefined, each(keep));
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

it("shows the mask, and no part of the value, where the pattern matches within it", async () => {
	const file = path.join(dir, "value.txt");
	await Bun.write(file, `${"y".repeat(700)}${SECRET}${"y".repeat(700)}\n`);
	const shown = await grep(file, SECRET.slice(4, 9), mask);
	expect(shown).toContain("y#y");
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

const MARK = "«redacted-secret»";
/** As a host that knows values by their form: only a whole one is recognised. */
const byForm = async (text: string) =>
	text.replaceAll(/"(?:eyJ)?[A-Za-z0-9_-]{40}(?:\.[A-Za-z0-9_-]{1700})?"/g, `"${MARK}"`);
const token = (n: number, length: number) =>
	Array.from({ length }, (_, i) => "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"[(n * 7 + i * i + i * 3) % 32]).join("");
const tornTokens = (shown: string) => shown.replaceAll(/needle|secret|rotation|redacted/g, "").match(/[A-Z0-9]{8,}/g);

it("shows no torn value where masks shorten the text around a match", async () => {
	const file = path.join(dir, "tokens.json");
	for (let pad = 0; pad < 40; pad++) {
		const long = Array.from({ length: 15 }, (_, n) => `{"t":"${token(n, 40)}.${token(n + 1, 1700)}"}`).join(",");
		await Bun.write(file, `["${"p ".repeat(pad)}",${long},{"needle":1},${long}]\n`);
		const wide = await grep(file, "needle", byForm);
		expect(wide).toContain('{"needle":1}');
		expect(tornTokens(wide)).toBeNull();

		const short = Array.from({ length: 450 }, (_, n) => `{"token":"${token(n, 40)}"}`).join(",");
		await Bun.write(file, `["${"p ".repeat(pad)}",${short},{"note":"the secret rotation"},${short}]\n`);
		const named = await grep(file, "secret", byForm);
		// The match itself, not the word within a mask.
		expect(named).toContain("the secret rotation");
		expect(tornTokens(named)).toBeNull();
	}
});

it("masks a value torn by the start of a match wider than the window", async () => {
	const file = path.join(dir, "wide-match.txt");
	for (const before of [100, 9000, 30_000]) {
		await Bun.write(file, `first\n${"é ".repeat(before)}${SECRET} ${"x".repeat(20_000)} end ${"y".repeat(20_000)}\n`);
		const shown = await grep(file, `${SECRET.slice(6)}.*end`, mask);
		expect(shown).toContain("# xxx");
		expect(leaks(shown)).toBe(false);
	}
});

it("shows a match wider than what the search returns as it does without a host that masks", async () => {
	const file = path.join(dir, "function.js");
	for (const before of ["", "a;".repeat(30), "a;".repeat(20_000)]) {
		await Bun.write(file, `${before}function a(){${"x".repeat(17_000)}return 1}${"z".repeat(20_000)}\n`);
		const shown = await grep(file, "function.*return", async full => full);
		expect(shown).toContain("function a(){xxx");
		expect(shown).toBe(await grep(file, "function.*return"));
	}
});

it("names the searched file to the host that masks", async () => {
	const file = path.join(dir, "named.txt");
	await Bun.write(file, `${"k".repeat(1600)}\n`);
	const shown = await grep(file, "kkk", async (text, files) =>
		files?.includes(file) ? text.replaceAll(/k{1600}/g, MARK) : text,
	);
	expect(shown).toContain(MARK);
	expect(shown).not.toContain("kkkk");
});

/** As a host that knows a value by the name of its field, whose quoted value may run over the end of a line. */
const byField = async (text: string) =>
	text.replaceAll(/"(\w+)"\s*:\s*"(?:\\.|[^"\\])*"/g, (field, name) =>
		/token/.test(name) ? `"${name}":"${MARK}"` : field,
	);

it("masks each line by itself where the cut of one ends within a quoted value", async () => {
	const file = path.join(dir, "fields.jsonl");
	const long = token(3, 1600);
	await Bun.write(file, `{"id":1,"text":"${"word ".repeat(5000)}"}\n{"access_token":"${long}","scope":"mail"}\n`);
	const shown = await grep(file, 'access_token|"id"', byField);
	expect(shown).toContain('{"id":1,"text":"word');
	expect(shown).toContain(`{"access_token":"${MARK}"`);
	expect(tornTokens(shown)).toBeNull();

	const many = Array.from({ length: 450 }, (_, n) => `{"token":"${token(n, 40)}"}`).join(",");
	for (let pad = 0; pad < 52; pad++) {
		await Bun.write(file, `[${" ".repeat(pad)}${many},{"note":"the needle"},${many}]\n`);
		const inner = await grep(file, "needle", byField);
		expect(inner).toContain("the needle");
		expect(inner).not.toContain("not shown");
		expect(tornTokens(inner)).toBeNull();
	}
});

it("shows a line that begins with dots, or a file with a byte order mark, as without a host that masks", async () => {
	const file = path.join(dir, "dots.txt");
	for (const text of [
		`... foo needle${"x".repeat(17_000)}`,
		`...needle${"x".repeat(17_000)}`,
		`...${"y".repeat(20_000)}needle${"x".repeat(17_000)}`,
	]) {
		await Bun.write(file, `${text}\n`);
		expect(await grep(file, "needle", async full => full)).toBe(await grep(file, "needle"));
	}
	await Bun.write(
		file,
		`\uFEFF${"a;".repeat(20_000)}function a(){${"x".repeat(17_000)}return 1}${"z".repeat(20_000)}\n`,
	);
	expect(await grep(file, "function.*return", async full => full)).toBe(await grep(file, "function.*return"));
});

it("keeps the margin behind a match wherever it stands in a long line", async () => {
	const file = path.join(dir, "deep.jsonl");
	for (const before of [8_000, 8_800, 9_000, 12_000, 16_000, 16_300, 16_640, 16_700, 16_800, 16_880, 17_500]) {
		const words = "word ".repeat(before / 5);
		await Bun.write(
			file,
			`{"text":"${words}","kind":"needle","token":"${token(5, 900)}","rest":"${"word ".repeat(9000)}"}\n`,
		);
		const torn = await grep(file, "needle", byField);
		expect(torn).toContain('"kind":"needle"');
		expect(tornTokens(torn)).toBeNull();

		await Bun.write(file, `{"token":"${token(5, 40)}","text":"${words}the needle here ${"word ".repeat(9000)}"}\n`);
		const masked = await grep(file, "needle", byField);
		expect(masked).toContain("the needle here");

		await Bun.write(file, `${words}the needle here ${"word ".repeat(9000)}\n`);
		expect(await grep(file, "needle", async full => full)).toBe(await grep(file, "needle"));
		await Bun.write(file, `${"😀".repeat(before)}needle${"😀".repeat(20_000)}\n`);
		expect(await grep(file, "needle", async full => full)).toBe(await grep(file, "needle"));
	}
});

it("shows no unmasked text of a long line that it cannot read whole", async () => {
	// Over the size a search reads again.
	const file = path.join(dir, "large.jsonl");
	const filler = "filler\n".repeat(700_000);
	for (const before of [8_000, 12_000, 16_000, 16_300, 16_800]) {
		const words = "word ".repeat(before / 5);
		await Bun.write(
			file,
			`{"text":"${words}","kind":"needle","token":"${token(5, 900)}","rest":"${"word ".repeat(9000)}"}\n${filler}`,
		);
		const shown = await grep(file, "needle", byField);
		expect(shown).toContain(before < 8_500 ? '"kind":"needle"' : "too far into a long line");
		expect(tornTokens(shown)).toBeNull();
	}
});

it("shows no unmasked text of a multiline match that it cannot read whole", async () => {
	const file = path.join(dir, "large-lines.txt");
	const filler = "filler\n".repeat(700_000);
	const value = token(5, 900);
	const words = (length: number) => "word ".repeat(length / 5);
	for (const first of [6_000, 7_600])
		for (let before = 8_300; before <= 8_800; before += 50) {
			await Bun.write(
				file,
				`bb function a(){${words(first)}\n${words(before)}"kind":"note","token":"${value}"${words(30_000)}\nreturn 1}\n${filler}`,
			);
			expect(tornTokens(await grep(file, "function(?:.|\\n)*return|note", byField))).toBeNull();
		}
});

it("shows no start of a torn value where a match stands just before it", async () => {
	const file = path.join(dir, "large-edge.txt");
	const filler = "filler\n".repeat(700_000);
	for (const length of [7_800, 8_000, 8_100])
		for (let before = 8_300; before <= 8_700; before += 20) {
			const line = `... ${"w".repeat(before)}needle ${"w".repeat(180)}"token":"${token(5, length)}"${"w".repeat(30_000)}`;
			await Bun.write(file, `${line}\n${filler}`);
			expect(tornTokens(await grep(file, "needle", byField))).toBeNull();
		}
});

it("shows no unmasked text behind a cut start that it cannot read whole", async () => {
	const file = path.join(dir, "large-cut.jsonl");
	const filler = "filler\n".repeat(700_000);
	const value = token(5, 900);
	const rest = "word ".repeat(9000);
	for (let before = 15_800; before <= 17_000; before += 100) {
		const words = "word ".repeat(before / 5);
		// The dots of the line itself look like the mark of a cut start.
		await Bun.write(file, `... {"text":"${words}","kind":"needle","token":"${value}","rest":"${rest}"}\n${filler}`);
		expect(tornTokens(await grep(file, "needle", byField))).toBeNull();
		// What the search returned holds the second alternative only.
		await Bun.write(
			file,
			`{"text":"${"word ".repeat(4000)}function ${words}","kind":"note","token":"${value}","rest":"${rest}return"}\n${filler}`,
		);
		expect(tornTokens(await grep(file, "function.*return|note", byField))).toBeNull();
	}
});
