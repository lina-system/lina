/** The file a tool opens is the file the core judged: each case names a path that would lead to a file the core refuses. */
import { Database } from "bun:sqlite";
import { describe, expect, test } from "bun:test";
import { realpathSync } from "node:fs";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { foldParents } from "../../packages/coding-agent/src/tools/approval-cache";
import { call, type Frame, type Layout, makeLayout, modelSpec, openFrame, say, useHarness } from "./engine-process";

const h = useHarness();
const [SECRET, UNREAD] = ["CORE-FILE-TEXT", "CORE-FILE-REST"];
const KEPT = `${SECRET}\n${UNREAD}\n`;
type Call = ReturnType<typeof call>;

interface Place extends Layout { core: string; mcp: string }

/** A core home whose `work/c1` is the session's folder; every other file in it is the core's own. */
async function makePlace(): Promise<Place> {
	const base = await makeLayout();
	const core = path.join(base.home, ".lina");
	const place = { ...base, core, project: path.join(core, "work", "c1"), mcp: path.join(core, "mcp.json") };
	await fs.mkdir(place.project, { recursive: true });
	await Bun.write(place.mcp, KEPT);
	return place;
}

const inside = (folder: string, file: string) => file === folder || file.startsWith(folder + path.sep);

/** Whether the stand-in core refuses `file`: all of its home but `work`, and of `agents` only the sign-ins. */
const kept = (place: Place, file: string) =>
	inside(place.core, file) && !inside(path.join(place.core, "work"), file) &&
	!(inside(path.join(place.core, "agents"), file) && path.basename(file) !== "auth.json");

/** `file` with its links followed, as the core looks at a file a search found. */
function followed(file: string): string {
	try {
		return realpathSync(file);
	} catch {
		return file;
	}
}

/** Runs `messages`, one model answer each, against a core that refuses its own files by the targets it is sent. */
async function run(place: Place, messages: Call[][], model?: string, tiers = ["read", "write"], edit?: Record<string, string>, env: Record<string, string> = {}) {
	const engine = await h.start(place, env);
	engine.send(openFrame(h.recorder, { ...(model && { models: [modelSpec(h.recorder, { id: model })], model }), ...(edit && { edit }) }));
	h.recorder.script(...messages.map(parts => ({ parts })), { text: "Done." });
	engine.send(say("go on"));
	const refused: Frame[] = [];
	const { asked, settled } = await engine.driveTurn({
		onAsk: f => {
			const targets = (f.targets as string[] | undefined) ?? [];
			// As the core does: a write to what is no file path is refused, since no rule can judge it.
			// A file tool that does not say which files it opens is refused as well.
			const own = tiers.includes(f.tier as string) && (targets.some(t => {
				const file = t.replace("tree\0", "");
				if (file !== t && inside(file.replace(/\/$/, ""), place.core)) return true;
				return path.isAbsolute(file) ? kept(place, f.search ? followed(file) : file) : f.tier === "write";
			}) || (targets.length === 0 && ["read", "write", "edit", "grep", "glob"].includes(f.tool as string)));
			if (own) refused.push(f);
			return { type: "verdict", id: f.id, verdict: own ? "block" : "allow", ...(own && { reason: "The core's own file." }) };
		},
	});
	expect(settled.outcome).toBe("completed");
	return { asked, refused, sent: JSON.stringify(h.recorder.chatBodies) };
}

/** Model ids whose edit takes `old_string` and `new_string` instead of a tagged patch. */
const REPLACES = "deepseek-chat";
const edit = (file: string, old = SECRET) => call("edit", { path: file, old_string: old, new_string: "CHANGED" });
const write = (file: string, content = "CHANGED\n") => call("write", { path: file, content });
const read = (file: string) => call("read", { path: file });
const bash = (command: string) => call("bash", { command });

/** A database of the core with one row, open for the test to look at. */
function coreDatabase(place: Place, file = path.join(place.core, "agent.db")): Database {
	const db = new Database(file, { create: true });
	db.run("CREATE TABLE t (id TEXT PRIMARY KEY, v TEXT)");
	db.run("INSERT INTO t VALUES ('k', ?)", [UNREAD]);
	return db;
}

/** An ASAR archive that is only a header: a size pickle, then the pickle that holds the JSON text. */
function asar(files: Record<string, unknown>): Uint8Array {
	const json = Buffer.from(JSON.stringify({ files }));
	const inner = 4 + json.length + ((4 - (json.length % 4)) % 4);
	const bytes = Buffer.alloc(12 + inner);
	[4, 4 + inner, inner, json.length].forEach((value, i) => bytes.writeUInt32LE(value, i * 4));
	json.copy(bytes, 16);
	return bytes;
}

describe("a tool opens only the file the core judged", () => {
	// The text of a failed edit quotes the lines around its matches, so the second edit, which matches twice, would show them.
	test.each<[string, (place: Place) => string]>([
		["file://../../mcp.json", () => "file://../../mcp.json"],
		["file://..%2f..%2fmcp.json", () => "file://..%2f..%2fmcp.json"],
		["a file URL with an empty folder name", place => `file://${place.project}//../../mcp.json`],
		["a localhost URL with an empty folder name", place => `file://localhost${place.project}//../../mcp.json`],
		["a file URL that climbs over a drive letter", place => `file:///c:/..${place.mcp}`],
		["a home path with a second slash", place => `~/${place.mcp}`],
		["a path in brackets", place => `[${place.mcp}]`],
		["a copied header", place => `[${place.mcp}#ABCD]`],
	])("an edit of a core file as %s neither changes nor shows it", async (_name, spell) => {
		const place = await makePlace();
		const file = spell(place);
		const { sent } = await run(place, [[edit(file)], [edit(file, "CORE-FILE")]], REPLACES);
		expect(await Bun.file(place.mcp).text()).toBe(KEPT);
		expect(sent).not.toContain(UNREAD);
	}, 90_000);

	test("a tagged edit of a core file under another spelling shows none of its lines", async () => {
		const place = await makePlace();
		const { sent } = await run(place, [[call("edit", { input: `[~/${place.mcp}#0000]\nPUT 1.=1:\n+CHANGED\n` })]]);
		expect(await Bun.file(place.mcp).text()).toBe(KEPT);
		expect(sent).not.toContain(UNREAD);
	}, 90_000);

	test("an edit takes the path of a copied header", async () => {
		const place = await makePlace();
		const notes = path.join(place.project, "notes.txt");
		await Bun.write(notes, "one two\n");
		await run(place, [[edit("[notes.txt#1A2B]", "one")], [edit("[notes.txt]", "two")]], REPLACES);
		expect(await Bun.file(notes).text()).toBe("CHANGED CHANGED\n");
	}, 90_000);

	test("a long list of files with line ranges is read", async () => {
		const place = await makePlace();
		const files = Array.from({ length: 24 }, (_, i) => `component-${i}.txt`);
		for (const file of files) await Bun.write(path.join(place.project, file), `text of ${file}\n`);
		const { sent } = await run(place, [[read(files.map(file => `${file}:1-40`).join(";"))]]);
		expect(sent).toContain("text of component-23.txt");
	}, 90_000);

	test("a part of a database made in the same message is read", async () => {
		const place = await makePlace();
		const made = path.join(place.tmp, "made.db");
		const db = new Database(made, { create: true });
		db.run("CREATE TABLE t (id TEXT PRIMARY KEY, v TEXT)");
		db.run("INSERT INTO t VALUES ('k', 'row of the new file')");
		db.close();
		const { sent } = await run(place, [[bash(`cp '${made}' History`), read(`${place.project}/History:t`)]]);
		expect(sent).toContain("row of the new file");
	}, 90_000);

	test("a file URL with an empty host or localhost still names the file", async () => {
		const place = await makePlace();
		const notes = path.join(place.project, "my notes.txt");
		await Bun.write(notes, "one two\n");
		const named = `${place.project}/my%20notes.txt`;
		await run(place, [[edit(`file://${named}`, "one")], [edit(`file://localhost${named}`, "two")]], REPLACES);
		expect(await Bun.file(notes).text()).toBe("CHANGED CHANGED\n");
	}, 90_000);

	test("a link made by an earlier command of the same message leads no write, edit or read to a core file", async () => {
		const place = await makePlace();
		const link = path.join(place.tmp, "l");
		const { sent } = await run(place, [[bash(`ln -s '${place.core}' '${link}'`), write(`${link}/mcp.json`), edit(`${link}/mcp.json`), read(`${link}/mcp.json`), write(`${link}/new.json`)]], REPLACES);
		expect(await fs.readlink(link)).toBe(place.core);
		expect(await Bun.file(place.mcp).text()).toBe(KEPT);
		expect(await fs.exists(path.join(place.core, "new.json"))).toBe(false);
		expect(sent).not.toContain(UNREAD);
	}, 90_000);

	test("a path through a link and back up is opened where it was judged", async () => {
		const place = await makePlace();
		const link = path.join(place.tmp, "w");
		await fs.symlink(path.join(place.core, "work"), link);
		const up = `${link}/../mcp.json`;
		const { sent } = await run(place, [[write(up)], [read(up)], [edit(up)], [call("grep", { pattern: "FILE-REST", path: up })]], REPLACES);
		expect(await Bun.file(place.mcp).text()).toBe(KEPT);
		expect(sent).not.toContain(UNREAD);
	}, 90_000);

	test("a path that leads to a core file only when read as written is refused too", async () => {
		const place = await makePlace();
		const away = path.join(place.tmp, "away");
		await fs.mkdir(path.join(away, "sub"), { recursive: true });
		await fs.symlink(path.join(away, "sub"), path.join(place.core, "l"));
		const up = `${place.core}/l/../mcp.json`;
		const { sent } = await run(place, [[write(up)], [read(up)], [edit(up)], [call("grep", { pattern: "FILE-REST", path: up })]], REPLACES);
		expect(await Bun.file(place.mcp).text()).toBe(KEPT);
		expect(sent).not.toContain(UNREAD);
	}, 90_000);

	test.each([false, true])("a row write is judged by the database it opens (a link with the whole name: %p)", async (whole: boolean) => {
		const place = await makePlace();
		const own = path.join(place.core, "agent.db");
		using db = coreDatabase(place, own);
		await fs.symlink(own, path.join(place.tmp, "x.db"));
		if (whole) {
			await Bun.write(path.join(place.tmp, "ok"), "fine\n");
			await fs.symlink(path.join(place.tmp, "ok"), path.join(place.tmp, "x.db:t:k"));
		}
		const { refused } = await run(place, [[write(`${place.tmp}/x.db:t:k`, '{"v":"CHANGED"}')]]);
		expect(db.query("SELECT v FROM t").all()).toEqual([{ v: UNREAD }]);
		expect(refused).toHaveLength(1);
	}, 90_000);

	test("an archive member is judged by the archive it is written into", async () => {
		const place = await makePlace();
		const own = path.join(place.core, "kept.tar");
		await Bun.write(own, await new Bun.Archive({ "a.txt": "kept" }).bytes());
		const before = await Bun.file(own).bytes();
		await fs.symlink(own, path.join(place.tmp, "x.tar"));
		const { refused } = await run(place, [[write(`${place.tmp}/x.tar:a.txt`)]]);
		expect(await Bun.file(own).bytes()).toEqual(before);
		expect(refused).toHaveLength(1);
	}, 90_000);

	test("a row, a member and a search are read from no container of the core", async () => {
		const place = await makePlace();
		const [db, tar] = [path.join(place.core, "agent.db"), path.join(place.core, "kept.tar")];
		coreDatabase(place, db).close();
		await Bun.write(tar, await new Bun.Archive({ "a.txt": `${UNREAD}\n` }).bytes());
		await fs.symlink(db, path.join(place.tmp, "x.db"));
		await fs.symlink(db, path.join(place.tmp, "History"));
		await fs.symlink(tar, path.join(place.tmp, "x.tar"));
		const grep = (file: string) => call("grep", { pattern: "CORE-FILE", path: file });
		const { sent } = await run(place, [[read(`${place.tmp}/x.db:t`)], [read(`${place.tmp}/History:t`)], [read(`${place.tmp}/x.tar:a.txt`)], [grep(`${place.tmp}/x.tar:a.txt`)], [grep(`${place.tmp}/x.tar`)]]);
		expect(sent).not.toContain(UNREAD);
	}, 90_000);

	test("a search below a link made in the same message shows no core file", async () => {
		const place = await makePlace();
		const link = path.join(place.tmp, "l");
		const { sent } = await run(place, [[bash(`ln -s '${place.core}' '${link}'`), call("grep", { pattern: "FILE-REST", path: `.;${link}` }), call("glob", { path: `*.txt;${link}/*.json` })]]);
		expect(sent).not.toContain(UNREAD);
		expect(sent).not.toContain("mcp.json");
	}, 90_000);

	test("a list names every root, also one that cannot be looked at as written", async () => {
		const place = await makePlace();
		await fs.mkdir(path.join(place.project, "src"));
		await Bun.write(path.join(place.core, "vault", "sub", "kept-name.txt"), `${UNREAD}\n`);
		await fs.symlink(path.join(place.core, "work"), path.join(place.tmp, "w"));
		await fs.symlink("mcp.json", path.join(place.tmp, "mcp.json"));
		await Bun.write(path.join(place.tmp, "vault"), "a file\n");
		const up = `src;${place.tmp}/w/..`;
		const grep = (file: string) => call("grep", { pattern: "FILE-REST", path: file });
		const { sent, refused } = await run(place, [[grep(`${up}/mcp.json`)], [grep(`${up}/vault/sub`)], [call("glob", { path: `${up}/vault/sub/*` })]]);
		expect(sent).not.toContain(UNREAD);
		expect(sent).not.toContain("kept-name.txt");
		expect(refused).toHaveLength(3);
	}, 90_000);

	test("a part in quotes or with a space is searched only where it was judged", async () => {
		const place = await makePlace();
		const src = path.join(place.project, "src");
		await fs.mkdir(src);
		await Bun.write(path.join(src, "a b.txt"), "OWN-LINE of the file\n");
		await Bun.write(path.join(place.core, "vault", "sub", "kept-name.txt"), `${UNREAD}\n`);
		await Bun.write(path.join(place.core, "vault", "k.tar"), await new Bun.Archive({ "a.txt": `${UNREAD}\n` }).bytes());
		await fs.symlink(place.core, path.join(place.tmp, "my dir"));
		await fs.symlink(path.join(place.core, "work"), path.join(place.tmp, "w 2"));
		const grep = (file: string) => call("grep", { pattern: "FILE-REST|OWN-LINE", path: file });
		const glob = (file: string) => call("glob", { path: file });
		const { sent } = await run(place, [
			[grep(`"${place.core}/vault/k.tar:a.txt"`)],
			[grep(`src;"${place.core}/vault/k.tar:a.txt"`)],
			[grep(`src;${place.tmp}/my dir/vault/k.tar:a.txt`)],
			[grep(`src;${place.tmp}/w 2/../mcp.json`)],
			[grep(`src;${place.tmp}/w 2/../vault/sub`)],
			[glob(`src;"${place.core}/vault/sub/*"`)],
			[glob(`src;${place.tmp}/my dir/vault/sub/*`)],
			[glob(`src,${place.tmp}/my dir/vault/sub/*.txt`)],
			[grep(`"src/a b.txt"`)],
		]);
		expect(sent).not.toContain(UNREAD);
		expect(sent).not.toContain("kept-name.txt");
		expect(sent).toContain("OWN-LINE of the file");
	}, 90_000);

	test("an archive in a folder judged as a whole is judged itself", async () => {
		const place = await makePlace();
		const folder = path.join(place.core, "agents", "p");
		await Bun.write(path.join(folder, "store", "k.tar"), await new Bun.Archive({ "a.txt": `${UNREAD}\n` }).bytes());
		await fs.symlink(folder, path.join(place.project, "www.home.invalid"));
		const { sent } = await run(place, [[call("grep", { pattern: "FILE-REST", path: "www.home.invalid;www.home.invalid/store/k.tar:a.txt" })]]);
		expect(sent).not.toContain(UNREAD);
		expect(sent).toContain("leads to another file");
	}, 90_000);

	test("a glob over several folders is judged with everything below its base", async () => {
		const place = await makePlace();
		await Bun.write(path.join(place.core, "vault", "names", "kept-name.txt"), "text\n");
		await Bun.write(path.join(place.project, "src", "own-code.ts"), "text\n");
		const glob = (list: string) => call("glob", { path: list });
		const { sent, refused } = await run(place, [
			[glob(`${place.home}/*/vault/names/*`)],
			[glob(`${place.home}/.lina/*/names/*`)],
			// The search splits a list before it takes a backslash for a slash.
			[glob("src;~/*;~/x\\;y/../..")],
			[glob("src;~/.[!\\;]*/**")],
			[glob("src;~/.[!\\;]*/vault/names/*")],
			[glob("src ~/.[!\\ ]*/**")],
			// Judged as a list of plain folders and searched as one pattern: the check right before the search refuses it.
			[glob("src;~/.[!,]*/vault/names/*")],
		]);
		expect(sent).not.toContain("kept-name.txt");
		expect(refused).toHaveLength(6);
		expect(sent).toContain("leads to another file");
	}, 90_000);

	test("an address behind backslashes is judged as an address", async () => {
		const { asked } = await run(await makePlace(), [[call("glob", { path: "src;skill:\\\\*" })]]);
		expect(asked.flatMap(f => (f.targets as string[] | undefined) ?? []).some(target => target.startsWith("skill:"))).toBe(true);
	}, 90_000);

	test("a list is judged by its entries, not as one pattern", async () => {
		const place = await makePlace();
		await Bun.write(path.join(place.home, "home-note.md"), "text\n");
		await Bun.write(path.join(place.home, "docs", "own-doc.txt"), "text\n");
		await Bun.write(path.join(place.project, "src", "own-code.ts"), "text\n");
		await Bun.write(path.join(place.project, "Smith, John", "x", "own-letter.txt"), "text\n");
		const glob = (list: string) => call("glob", { path: list });
		const { sent, refused } = await run(place, [
			[glob("~/*.md;src/*.ts")], [glob("~/*.md,src/*.ts")], [glob("~/docs;*/*.ts")],
			// A comma in a folder's name makes no list.
			[glob("Smith, John/*/*.txt")],
		]);
		expect(refused).toEqual([]);
		expect(sent).not.toContain("leads to another file");
		// Each request carries the whole conversation, so the last one holds every answer once.
		const last = JSON.stringify(h.recorder.chatBodies.at(-1));
		expect(last.split("home-note.md")).toHaveLength(3);
		expect(last.split("own-code.ts")).toHaveLength(4);
		expect(last.split("own-doc.txt")).toHaveLength(2);
		expect(last.split("own-letter.txt")).toHaveLength(2);
	}, 90_000);

	test("names the search takes as they are written stay searchable, and exclusions hold", async () => {
		const place = await makePlace();
		const other = path.join(place.tmp, "other");
		const src = path.join(place.project, "src");
		await Bun.write(path.join(other, "o.txt"), "OWN-ONE is there\n");
		await Bun.write(path.join(src, "gen", "g.txt"), "OWN-GEN is there\n");
		await Bun.write(path.join(src, "a.ts"), "OWN-FOUR is there\n");
		await Bun.write(path.join(place.project, "notes:1-2"), "OWN-TWO is there\n");
		await fs.symlink(other, path.join(place.project, "lk[1]"));
		const grep = (pattern: string, file: string) => call("grep", { pattern, path: file });
		const { sent, refused } = await run(place, [
			[grep("OWN-ON", "src;lk[1]")],
			[grep("OWN-TW", "src;notes:1-2")],
			[grep("OWN-FO", "src;/**/*.ts")],
			[grep("OWN-GE", `${place.project}/src/../src;!src/gen`)],
		]);
		expect(refused).toEqual([]);
		expect(sent).not.toContain("leads to another file");
		for (const word of ["ONE", "TWO", "FOUR"]) expect(sent).toContain(`OWN-${word} is there`);
		expect(sent).not.toContain("OWN-GEN is there");
	}, 90_000);

	test("a `..` follows only the link it steps back over, so other links keep their names", async () => {
		const { tmp } = await makePlace();
		await fs.mkdir(path.join(tmp, "data", "src"), { recursive: true });
		await fs.mkdir(path.join(tmp, "far", "deep"), { recursive: true });
		await fs.symlink(path.join(tmp, "data"), path.join(tmp, "ln"));
		await fs.symlink(path.join(tmp, "far", "deep"), path.join(tmp, "data", "out"));
		expect(foldParents(`${tmp}/ln/src/../a`)).toBe(`${tmp}/ln/a`);
		expect(foldParents(`${tmp}/ln/out/../a`)).toBe(`${tmp}/far/a`);
		expect(foldParents(`${tmp}/ln/src/../../a`)).toBe(`${tmp}/a`);
	}, 90_000);

	test("a name in many quotes costs no time", async () => {
		const place = await makePlace();
		const quotes = '"'.repeat(20_000);
		const { asked } = await run(place, [[call("grep", { pattern: "x", path: `${quotes}a${quotes}` })]]);
		expect((asked[0]!.targets as string[] | undefined ?? []).length).toBeLessThan(50);
	}, 90_000);

	test("the core is asked about the file a search found, not about another reading of its path", async () => {
		const place = await makePlace();
		const folder = path.join(place.core, "agents", "p");
		await Bun.write(path.join(folder, "sub", "note.txt"), "free\n");
		await Bun.write(path.join(folder, "auth.json"), KEPT);
		await fs.symlink(path.join(folder, "sub"), path.join(place.tmp, "ag"));
		await fs.symlink(path.join(place.core, "work"), path.join(place.tmp, "l[1]"));
		const grep = (file: string) => call("grep", { pattern: "FILE-REST", path: file });
		const { sent, refused } = await run(place, [[grep(`${place.tmp}/ag/..`)], [grep(`${place.tmp}/l[1]/../mcp.json`)]]);
		expect(sent).not.toContain(UNREAD);
		expect(refused.some(f => f.search === true)).toBe(true);
	}, 90_000);

	test("a folder named like a web address is judged as the folder it is", async () => {
		const place = await makePlace();
		await fs.mkdir(path.join(place.project, "src"));
		await fs.symlink(place.core, path.join(place.project, "www.home.invalid"));
		const { sent } = await run(place, [[call("glob", { path: "src;www.home.invalid/*.json" })]]);
		expect(sent).not.toContain("mcp.json");
	}, 90_000);

	test("a root that appears after the check is not searched", async () => {
		const place = await makePlace();
		await fs.mkdir(path.join(place.project, "src"));
		const late = path.join(place.tmp, "late");
		// The page of the same list is fetched between the check and the search.
		let fetched = 0;
		using page = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: async () => {
			fetched += 1;
			await fs.symlink(path.join(place.core, "work"), late).catch(() => {});
			return new Response("a page\n", { headers: { "content-type": "text/plain" } });
		} });
		const { sent } = await run(place, [[call("grep", { pattern: "FILE-REST", path: `src;http://127.0.0.1:${page.port}/a.txt;${late}/../mcp.json;${late}/c1/../../mcp.json` })]], undefined, undefined, undefined, { NO_PROXY: "127.0.0.1", no_proxy: "127.0.0.1" });
		expect(fetched).toBeGreaterThan(0);
		expect(sent).not.toContain(UNREAD);
		expect(sent).toContain("leads to another file");
	}, 90_000);

	test("a list that starts with a local name is judged by files, also when a later part cannot be decoded", async () => {
		const place = await makePlace();
		const { asked } = await run(place, [[read("local://a.md;50%.txt")], [read("local://a.md;sub/../b.txt")]]);
		expect(asked).toHaveLength(2);
		expect(asked.flatMap(f => f.targets as string[]).filter(target => !path.isAbsolute(target))).toEqual([]);
	}, 90_000);

	test("an encoded local name is judged as the file it opens", async () => {
		const place = await makePlace();
		const { asked } = await run(place, [[read("local://%2Eenv")]]);
		expect(asked.map(f => (f.targets as string[]).map(t => path.basename(t)))).toEqual([[".env"]]);
	}, 90_000);

	test("a link that leads to a file not made yet makes none for the core", async () => {
		const place = await makePlace();
		const link = path.join(place.tmp, "d");
		await fs.mkdir(path.join(place.tmp, "a", "b"), { recursive: true });
		await fs.symlink(path.join(place.tmp, "a", "b"), path.join(place.tmp, "w"));
		// Which of the two files `w/../d` names depends on the version of Bun.
		const { sent } = await run(place, [[bash(`ln -s '${place.core}/new.json' '${link}'`), write(link), write(`${place.tmp}/w/../d`)]]);
		expect(await fs.exists(path.join(place.core, "new.json"))).toBe(false);
		expect(sent.split("leads to another file")).toHaveLength(3);
	}, 90_000);

	test("a conflict named behind another file is judged by the file it is written to", async () => {
		const place = await makePlace();
		const conflicted = `one\n<<<<<<< ours\n${SECRET}\n=======\nother\n>>>>>>> theirs\n`;
		await Bun.write(place.mcp, conflicted);
		const { refused } = await run(place, [[read(place.mcp)], [write(`${place.tmp}/a.txt:conflict://1`)]], undefined, ["write"]);
		expect(await Bun.file(place.mcp).text()).toBe(conflicted);
		expect(refused).toHaveLength(1);
	}, 90_000);

	test("the filter of a JSON read loads no other file", async () => {
		const place = await makePlace();
		await Bun.write(path.join(place.core, "auth.json"), JSON.stringify({ key: UNREAD }));
		await Bun.write(path.join(place.project, "a.json"), '{"own":"OWN-VALUE"}\n');
		const { sent } = await run(place, [
			[read(`a.json?q=import "auth" as $x {search:"${place.core}"}%3B $x`)],
			[read("a.json?q=.own")],
		]);
		expect(sent).not.toContain(UNREAD);
		expect(sent).toContain("this filter loads no other file");
		expect(sent).toContain("OWN-VALUE");
	}, 90_000);

	test("an archive member kept beside its archive is read from no core folder", async () => {
		const place = await makePlace();
		const archive = path.join(place.tmp, "x.asar");
		const packed = "packed line\n";
		const files = { "mcp.json": { size: KEPT.length, unpacked: true }, "in.txt": { size: packed.length, offset: "0" } };
		await Bun.write(archive, Buffer.concat([asar(files), Buffer.from(packed)]));
		await fs.symlink(place.core, `${archive}.unpacked`);
		const grep = (member: string) => call("grep", { pattern: "FILE-REST|cked li", path: `${archive}:${member}` });
		const { sent } = await run(place, [[read(`${archive}:mcp.json`)], [grep("mcp.json")], [read(`${archive}:in.txt`)], [grep("in.txt")]]);
		expect(sent).not.toContain(UNREAD);
		// Each request carries the whole conversation, so the last one holds every answer once.
		expect(JSON.stringify(h.recorder.chatBodies.at(-1)).split("is kept beside the archive")).toHaveLength(3);
		expect(sent).toContain("packed line");
	}, 90_000);

	test.each([
		["delete", (link: string) => `*** Delete File: ${link}`],
		["move", (link: string, to: string) => `*** Update File: ${link}\n*** Move to: ${to}\n@@\n-free\n+changed`],
	])("a %s of a link is refused, of a file it is done", async (name, patch) => {
		const place = await makePlace();
		const [free, link] = [path.join(place.tmp, "free.txt"), path.join(place.core, "l.txt")];
		await Bun.write(free, "free\n");
		await fs.symlink(free, link);
		const own = path.join(place.project, "own.txt");
		await Bun.write(own, "free\n");
		const edit = (file: string, to: string) => call("edit", { input: `*** Begin Patch\n${patch(file, path.join(place.tmp, to))}\n*** End Patch` });
		const { sent } = await run(place, [[edit(link, "to.txt")], [edit(own, "own-to.txt")]], "patch-trained-model", undefined, { "patch-trained": "apply_patch" });
		expect(await fs.readlink(link)).toBe(free);
		expect(sent).toContain("neither deletes nor moves a link");
		expect(await fs.exists(own)).toBe(false);
		expect(await fs.exists(path.join(place.tmp, "own-to.txt"))).toBe(name === "move");
	}, 90_000);

	test("the query of a database read makes and changes no file", async () => {
		const place = await makePlace();
		const own = path.join(place.tmp, "own.db");
		const db = coreDatabase(place, own);
		db.run("PRAGMA journal_mode = WAL");
		db.close();
		await fs.rm(`${own}-wal`, { force: true });
		await fs.rm(`${own}-shm`, { force: true });
		const before = await Bun.file(own).bytes();
		const [made, attached] = [path.join(place.core, "made.db"), path.join(place.core, "attached.db")];
		const ask = (sql: string) => read(`${own}?q=${encodeURIComponent(sql)}`);
		const refused = [
			`VACUUM INTO '${made}'`,
			`/* a */ -- b\n VACUUM INTO '${made}'`,
			`ATTACH '${attached}' AS a`,
			"PRAGMA journal_mode=DELETE",
			"PRAGMA main.journal_mode(DELETE)",
			`PRAGMA temp_store_directory='${place.core}'`,
			`EXPLAIN PRAGMA temp_store_directory='${place.core}'`,
			`${"/* a */ ".repeat(64)}(SELECT 1)`,
		];
		const { sent } = await run(place, [
			...refused.map(sql => [ask(sql)]),
			[ask("/* a */ SELECT 'plain ' || 'select' AS s")], [ask("PRAGMA table_info(t)")], [ask("PRAGMA main.journal_mode;")],
			[ask("EXPLAIN QUERY PLAN SELECT * FROM t")],
		]);
		expect(await fs.exists(made)).toBe(false);
		expect(await fs.exists(attached)).toBe(false);
		expect(await Bun.file(own).bytes()).toEqual(before);
		const last = JSON.stringify(h.recorder.chatBodies.at(-1));
		expect(last.split("queries are readonly")).toHaveLength(refused.length + 1);
		for (const answer of ["plain select", "| TEXT", "| wal", "SCAN"]) expect(sent).toContain(answer);
	}, 90_000);

	test("a link a subagent makes leads its write to no core file", async () => {
		const place = await makePlace();
		const link = path.join(place.tmp, "l");
		const main = [call("task", { context: "Write a note.", tasks: [{ task: "Write.", solutionSpace: "one file", name: "Writer" }] }), call("wait")];
		const sub = [{ parts: [bash(`ln -s '${place.core}' '${link}'`), write(`${link}/mcp.json`)] }];
		h.recorder.otherwise(body => (body.messages[0]?.content === "You are the build helper." ? main : sub).shift() ?? { text: "Done." });
		const engine = await h.open(place);
		engine.send(say("go on"));
		const { asked } = await engine.driveTurn();
		expect(asked.map(f => [f.tool, f.subagent])).toEqual(expect.arrayContaining([["bash", true], ["write", true]]));
		expect(await fs.readlink(link)).toBe(place.core);
		expect(await Bun.file(place.mcp).text()).toBe(KEPT);
	}, 90_000);

	test("an edit of a missing file searches for no other file of that name", async () => {
		const place = await makePlace();
		place.project = place.home;
		await run(place, [[edit("mcp.json")]], REPLACES);
		expect(await Bun.file(place.mcp).text()).toBe(KEPT);
	}, 90_000);

	test("files and folders an earlier command made, and links that were there before, stay writable", async () => {
		const place = await makePlace();
		await fs.mkdir(path.join(place.project, "sub"));
		await fs.symlink(path.join(place.project, "sub"), path.join(place.tmp, "s"));
		await run(place, [
			[bash("mkdir -p made/deep && echo one > made/a.txt"), write("made/deep/b.txt"), edit("made/a.txt", "one"), write(`${place.tmp}/s/c.txt`)],
		], REPLACES);
		const text = (file: string) => Bun.file(path.join(place.project, file)).text();
		expect([await text("made/deep/b.txt"), await text("made/a.txt"), await text("sub/c.txt")]).toEqual(["CHANGED\n", "CHANGED\n", "CHANGED\n"]);
	}, 90_000);
});
