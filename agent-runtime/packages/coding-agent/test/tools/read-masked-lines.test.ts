import { each } from "../helpers/keep-text";
import { afterAll, beforeAll, expect, it } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { Database } from "bun:sqlite";
import { ArtifactManager } from "../../src/session/artifacts";
import { ReadTool } from "../../src/tools/read";
import { resultText, toolSession } from "../helpers/Ucodingagen5";

const SECRET = "Qz7vKx2WmR9tLp4Yc8Hd";
const LONG = "Jw3nBf6Gs1".repeat(300);
const leaks = (text: string) =>
	[SECRET, LONG.slice(0, 14)].some(secret =>
		Array.from({ length: secret.length - 3 }, (_, at) => secret.slice(at, at + 4)).some(piece =>
			text.includes(piece),
		),
	);
const mask = async (text: string) => text.replaceAll(LONG, "##").replaceAll(SECRET, "#");

let dir: string;
beforeAll(async () => {
	dir = await fs.mkdtemp(path.join(os.tmpdir(), "read-masked-lines-"));
});
afterAll(() => fs.rm(dir, { recursive: true, force: true }));

async function read(
	file: string,
	selector: string,
	keep?: (text: string, files?: readonly string[]) => Promise<string | undefined>,
) {
	const manager = keep && new ArtifactManager(path.join(dir, "kept"), null, undefined, each(keep));
	const session = toolSession(dir, manager && { getArtifactManager: () => manager });
	const shown = resultText(await new ReadTool(session).execute("read", { path: `${file}${selector}` }));
	// The host masks a whole result once more, after the tool.
	return keep ? ((await keep(shown)) ?? shown) : shown;
}

/** Lines that have a secret at each place around the width a line is cut at, and one with a value wider than that. */
const wide = [...Array.from({ length: 30 }, (_, n) => `${"x".repeat(742 + n)}${SECRET} end`), `key ${LONG} end`].join(
	"\n",
);

// The second size is past what a read holds in memory: it keeps only the start of a wide line.
it.each([
	["a small file", 0],
	["a large file", 5 << 20],
])("masks the wide lines of %s before it cuts them", async (_name, filler) => {
	const file = path.join(dir, `wide-${filler}.txt`);
	await Bun.write(file, `${wide}\n${"filler\n".repeat(filler / 7)}`);
	for (const selector of [":1-31", ":1-3,29-31"]) {
		const shown = await read(file, selector, mask);
		expect(shown).toContain("xxx#");
		expect(shown).toContain("key ## end");
		expect(leaks(shown)).toBe(false);
	}
	const unmasked = await read(file, ":5-31", async () => undefined);
	expect(unmasked).toContain("not shown");
	expect(leaks(unmasked)).toBe(false);
});

it("masks a line that block context adds", async () => {
	const file = path.join(dir, "block.ts");
	const body = Array.from({ length: 40 }, (_, n) => `\tcall(${n});`).join("\n");
	await Bun.write(
		file,
		`export function run(a = "${"x".repeat(738)}${SECRET}", b = "${"y".repeat(100)}") {\n${body}\n}\n`,
	);
	const shown = await read(file, ":40-42", mask);
	expect(shown).toContain("export function run");
	expect(leaks(shown)).toBe(false);
});

it.each([0, 5 << 20])("masks the start it shows of a line too long for a page (%d bytes after it)", async filler => {
	const file = path.join(dir, `long-${filler}.txt`);
	for (const before of [1, 9, 19]) {
		await Bun.write(
			file,
			`${"x".repeat(50 * 1024 - before)}${SECRET}${"y".repeat(20_000)}\n${"filler\n".repeat(filler / 7)}`,
		);
		const shown = await read(file, ":raw", mask);
		expect(shown).toContain("xxx");
		expect(leaks(shown)).toBe(false);
	}
});

it("shows a file without a secret as it does without a host that masks", async () => {
	const lines = Array.from({ length: 60 }, (_, n) => `${n} ${"wide é ".repeat(n * 9)}`).join("\n");
	for (const [name, text] of [
		["plain.txt", lines],
		["plain-large.txt", `${lines}\n${"filler\n".repeat(700_000)}`],
		["plain-line.txt", `${"é".repeat(60_000)}\nend\n`],
	] as const) {
		const file = path.join(dir, name);
		await Bun.write(file, text);
		for (const selector of [":1-60", ":1-5,50-60", ":raw"]) {
			expect(await read(file, selector, async full => full)).toBe(await read(file, selector));
		}
	}
});

it("shows the masks of a wide line in a large file that holds little else", async () => {
	const file = path.join(dir, "masks.txt");
	for (const [length, expected] of [
		[8, "# # #"],
		[200, "begins with a long masked value"],
	] as const) {
		const value = SECRET.repeat(length);
		await Bun.write(file, `${`${value} `.repeat(200)}\n${"filler\n".repeat(800_000)}`);
		const shown = await read(file, ":1-1", async text => text.replaceAll(value, "#"));
		expect(shown).toContain(expected);
		expect(leaks(shown)).toBe(false);
	}
});

it("names the read file to the host that masks", async () => {
	const file = path.join(dir, "key-lines.txt");
	await Bun.write(file, `${`${"k".repeat(1600)}\n`.repeat(6)}`);
	const shown = await read(file, ":4-4", async (text, files) =>
		files?.includes(file) ? text.replaceAll(/k{1600}/g, "#") : text,
	);
	expect(shown).toContain("#");
	expect(shown).not.toContain("kkkk");
});

it("masks the cells of a database before a table cuts them", async () => {
	const file = path.join(dir, "cells.sqlite");
	const db = new Database(file);
	db.run("CREATE TABLE conn (id INTEGER PRIMARY KEY, url TEXT, note TEXT)");
	const url = `https://${SECRET.repeat(2)}@git.example/app`;
	db.run("INSERT INTO conn VALUES (1, ?, 'plain'), (2, ?, NULL)", [url, `${"w".repeat(40_000)}${SECRET}`]);
	db.close();
	const byAddress = async (text: string) => text.replaceAll(/\/\/[^@\s]+@/g, "//#@");
	for (const selector of [":conn", ":conn:1", ":conn?limit=1", "?q=SELECT url FROM conn"]) {
		const shown = await read(file, selector, byAddress);
		expect(shown).toContain("//#@");
		expect(leaks(shown)).toBe(false);
		expect(await read(file, selector, async full => full)).toBe(await read(file, selector));
	}
});

it("masks the column names of a database before a table cuts them, and keeps equal ones apart", async () => {
	const file = path.join(dir, "columns.sqlite");
	const db = new Database(file);
	const names = [SECRET, `${"c".repeat(12)}${SECRET}`, `${"c".repeat(12)}${SECRET}${SECRET}`];
	db.run(`CREATE TABLE t (id INTEGER PRIMARY KEY, ${names.map(name => `"${name}" TEXT`).join(", ")})`);
	db.run("INSERT INTO t VALUES (1, 'first', 'second', 'third')");
	db.close();
	// Both long names become the same text.
	const same = async (text: string) => text.replaceAll(new RegExp(`(${SECRET})+`, "g"), "#");
	for (const selector of [":t", ":t:1", ":t?limit=1", "?q=SELECT * FROM t"]) {
		const shown = await read(file, selector, same);
		expect(leaks(shown)).toBe(false);
		for (const value of ["first", "second", "third"]) expect(shown).toContain(value);
		expect(await read(file, selector, async full => full)).toBe(await read(file, selector));
	}
	expect(await read(file, ":t:1", same)).toContain("cccccccccccc#: second\ncccccccccccc#: third");
	const unmasked = await read(file, ":t:1", async () => undefined);
	expect(leaks(unmasked)).toBe(false);
});

it("masks the table definition and the table names of a database before it cuts them", async () => {
	const file = path.join(dir, "schema.sqlite");
	const db = new Database(file);
	db.run(`CREATE TABLE "${"n".repeat(105)}${SECRET}" (id INTEGER)`);
	db.run(`CREATE TABLE s2 (id INTEGER, address TEXT DEFAULT '${"d".repeat(60)}${SECRET}', other TEXT)`);
	db.close();
	for (const selector of ["", ":s2"]) {
		const shown = await read(file, selector, mask);
		expect(shown).toContain("#");
		expect(leaks(shown)).toBe(false);
		expect(await read(file, selector, async full => full)).toBe(await read(file, selector));
	}
});
