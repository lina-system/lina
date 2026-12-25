/** What a session keeps on disk is masked from its first write, or not written: looked at while calls run, after a kill or a stop. */
import { Database } from "bun:sqlite";
import { describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { encodeArchive, readArchiveEntries } from "@lina-agent-runtime/utils/ar";
import { keepMasked } from "../host-tools";
import { call, coreLines, type EngineProcess, type Layout, makeLayout, modelSpec, say, textOf, useHarness } from "./engine-process";
import type { ChatBody } from "./recorder";

const h = useHarness();
const RAW = "RAW-VALUE", MASKED = "MASKED-VALUE";
const maskRaw = (engine: EngineProcess) => { engine.masks = texts => texts.map(t => t.replaceAll(RAW, MASKED)); };
const folderOf = (layout: Layout) => path.join(layout.engineHome, "sessions", "conversation-1");
const isSubagent = (body: ChatBody) => textOf(body.messages[0]?.content) !== "You are the build helper.";
const toolTexts = () => h.recorder.chatBodies.filter(b => !isSubagent(b)).at(-1)!.messages.filter(m => m.role === "tool").map(m => textOf(m.content));
const LONG = `echo ${RAW}; seq 1 100000; sleep 2; echo end`;

/** Every file under `root` with what it holds. */
async function files(root: string): Promise<Array<[string, Buffer]>> {
	const entries = await fs.readdir(root, { recursive: true, withFileTypes: true }).catch(() => []);
	const found: Array<[string, Buffer]> = [];
	for (const entry of entries) {
		if (!entry.isFile()) continue;
		const file = path.join(entry.parentPath, entry.name);
		try { found.push([path.relative(root, file), await fs.readFile(file)]); } catch {}
	}
	return found;
}
const holding = async (root: string, value: string | Buffer) => (await files(root))
	.filter(([, bytes]) => bytes.includes(value) || (Buffer.isBuffer(value) && bytes.includes(value.toString("base64"))))
	.map(([file]) => file);

/** Looks at every file under `root` until stopped, and answers each one that held `value` at any look. */
function watch(root: string, value: string | Buffer = RAW) {
	const seen = new Set<string>();
	let watching = true;
	const done = (async () => {
		while (watching) {
			for (const file of await holding(root, value)) seen.add(file);
			await Bun.sleep(20);
		}
	})();
	return async () => { watching = false; await done; for (const file of await holding(root, value)) seen.add(file); return [...seen]; };
}

describe("a long command output", () => {
	test("is in no file while the command runs, and is saved masked once when it ends", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		const seenRaw = watch(layout.engineHome);
		h.recorder.script(call("bash", { command: LONG }), { text: "Done." });
		engine.send(say("Count."));
		await engine.driveTurn();
		expect(await seenRaw()).toEqual([]);
		expect(toolTexts()[0]).toContain("local://0.log");
		expect((await fs.readFile(path.join(folderOf(layout), "local", "0.log"), "utf8")).startsWith(`${MASKED}\n1\n`)).toBe(true);
	}, 60_000);

	test("of a subagent goes the same way", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		const seenRaw = watch(layout.engineHome);
		h.recorder.scriptOnlyFor("You are the build helper.");
		h.recorder.script(call("task", { context: "Check the build.", tasks: [{ task: "Count.", solutionSpace: "one count", name: "Counter" }] }), { text: "Done." });
		h.recorder.otherwise(body => (isSubagent(body) && !body.messages.some(m => m.role === "tool") ? call("bash", { command: LONG }) : { text: "Counted." }));
		engine.send(say("Have a helper count."));
		await engine.driveTurn();
		expect(await seenRaw()).toEqual([]);
		expect(await holding(folderOf(layout), MASKED)).toEqual(["local/0.log"]);
	}, 60_000);
});

test("many texts to mask go in several requests, each answered in its place, and one too large is not kept", async () => {
	const requests: number[] = [];
	const masks = { request: async (build: (id: string) => { texts: string[]; files?: string[] }) => {
		const { texts, files } = build("m1");
		expect(files).toEqual(["/work/data.sqlite"]);
		requests.push(texts.reduce((sum, text) => sum + text.length, 0));
		return { texts: texts.map(text => text.replaceAll(RAW, MASKED)) };
	} };
	const keep = keepMasked(masks as never, new Set());
	const texts = Array.from({ length: 50 }, (_, n) => `${n} ${RAW} ${"x".repeat(1 << 20)}`);
	expect(await keep(texts, ["/work/data.sqlite"])).toEqual(texts.map(text => text.replaceAll(RAW, MASKED)));
	expect(requests).toHaveLength(3);
	expect(Math.max(...requests)).toBeLessThanOrEqual(24 << 20);
	expect(await keep(["a", "x".repeat((24 << 20) + 1)], ["/work/data.sqlite"])).toBeUndefined();
	expect(requests).toHaveLength(3);
	// JSON writes a control character as six bytes.
	const control = Array.from({ length: 16 }, () => "\u0001".repeat(1 << 20));
	expect(await keep(control, ["/work/data.sqlite"])).toEqual(control);
	expect(Math.max(...requests.slice(3))).toBeLessThanOrEqual(4 << 20);
	expect(await keep(["\u0001".repeat(10 << 20)], ["/work/data.sqlite"])).toBeUndefined();
});

test("a short result of a background command reaches the model masked", async () => {
	const engine = await h.open(await makeLayout(), { async_jobs: true });
	maskRaw(engine);
	h.recorder.script(call("bash", { command: "printf 'token RAW-%s\\n' VALUE", async: true }), { text: "Done." }, { text: "Done." });
	engine.send(say("Run it."));
	await engine.driveTurn();
	const sent = JSON.stringify(h.recorder.chatBodies);
	expect(sent).toContain(`token ${MASKED}`);
	expect(sent).not.toContain(RAW);
}, 60_000);

describe("a long command output whose mask does not come in time", () => {
	test.each([
		["never comes", (engine: EngineProcess) => { engine.masks = texts => (texts.some(t => t.length > 100_000) ? undefined : texts.map(t => t.replaceAll(RAW, MASKED))); }],
		["comes late", (engine: EngineProcess) => { maskRaw(engine); engine.maskDelayMs = texts => (texts.some(t => t.length > 100_000) ? 21_000 : 0); }],
	])("is never on disk when its answer %s, and the model is told it was not kept", async (_name, core) => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		core(engine);
		const seenRaw = watch(layout.engineHome);
		h.recorder.script(call("bash", { command: `echo ${RAW}; seq 1 100000` }), { text: "Done." });
		engine.send(say("Count."));
		await engine.driveTurn();
		await Bun.sleep(1500);
		expect(await seenRaw()).toEqual([]);
		expect((await files(folderOf(layout))).map(([file]) => file)).toEqual([]);
		const [result] = toolTexts();
		expect(result).toContain("The full output was not kept");
		expect(result).not.toContain("local://");
	}, 90_000);
});

describe("a long command output cut short", () => {
	test("by a killed engine is in no file", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		const seenRaw = watch(layout.engineHome);
		h.recorder.script(call("bash", { command: `echo ${RAW}; seq 1 100000; sleep 30` }), { text: "Done." });
		engine.send(say("Count."));
		void engine.driveTurn().catch(() => undefined);
		await Bun.sleep(2000);
		process.kill(engine.pid, "SIGKILL");
		await engine.exited;
		await Bun.sleep(300);
		expect(await seenRaw()).toEqual([]);
	}, 60_000);

	test("by a stop of the turn is in no file", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		const seenRaw = watch(layout.engineHome);
		h.recorder.script(call("bash", { command: `echo ${RAW}; seq 1 100000; sleep 30` }), { text: "Done." });
		engine.send(say("Count."));
		const turn = engine.driveTurn();
		await Bun.sleep(2000);
		engine.send({ type: "stop" });
		expect((await turn).settled.outcome).toBe("stopped");
		await Bun.sleep(300);
		expect(await seenRaw()).toEqual([]);
	}, 60_000);
});

describe("a file a tool writes in the session's folder", () => {
	test("written to local:// holds the masked text from its first write, however slow the core is", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		engine.maskDelayMs = 800;
		const seenRaw = watch(layout.engineHome);
		h.recorder.script(call("write", { path: "local://note.md", content: `token ${RAW}` }), call("bash", { command: "sleep 1" }), { text: "Done." });
		engine.send(say("Write a note."));
		await engine.driveTurn();
		expect(await seenRaw()).toEqual([]);
		expect(await fs.readFile(path.join(folderOf(layout), "local", "note.md"), "utf8")).toBe(`token ${MASKED}`);
	}, 60_000);

	test("a masked archive member survives a second write and both members remain readable", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		const file = path.join(folderOf(layout), "local", "bundle.tar.gz");
		const seen = watch(layout.root);
		h.recorder.script(
			call("write", { path: "local://bundle.tar.gz:note.txt", content: `first ${RAW}` }),
			{ parts: [call("write", { path: `${file}:other.txt`, content: `second ${RAW}` }), call("bash", { command: "sleep 1" })] },
			call("read", { path: `${file}:note.txt` }),
			{ text: "Done." },
		);
		try {
			engine.send(say("Write two notes and read the first."));
			await engine.driveTurn();
		} finally {
			expect(await seen()).toEqual([]);
		}
		const entries = await readArchiveEntries(file);
		expect(new TextDecoder().decode(entries.get("note.txt"))).toBe(`first ${MASKED}`);
		expect(new TextDecoder().decode(entries.get("other.txt"))).toBe(`second ${MASKED}`);
		expect(toolTexts().at(-1)).toContain(`first ${MASKED}`);
	}, 60_000);

	test("a masked archive member survives when the engine home is reached through a link", async () => {
		const layout = await makeLayout();
		const linked = { ...layout, engineHome: path.join(layout.root, "engine-link") };
		await fs.symlink(layout.engineHome, linked.engineHome);
		const engine = await h.open(linked);
		maskRaw(engine);
		const directFile = path.join(folderOf(layout), "local", "direct.md");
		h.recorder.script(
			call("write", { path: "local://bundle.tar.gz:note.txt", content: `first ${RAW}` }),
			call("bash", { command: "echo lock" }),
			call("write", { path: directFile, content: `direct ${RAW}` }),
			{ text: "Done." },
		);
		engine.send(say("Write a note, run a command, and write directly."));
		await engine.driveTurn();
		const entries = await readArchiveEntries(path.join(folderOf(layout), "local", "bundle.tar.gz"));
		expect(new TextDecoder().decode(entries.get("note.txt"))).toBe(`first ${MASKED}`);
		expect(await Bun.file(directFile).text()).toBe(`direct ${MASKED}`);
	}, 60_000);

	test("a masked SQLite row remains readable in the original database", async () => {
		const layout = await makeLayout();
		const file = path.join(folderOf(layout), "local", "notes.sqlite");
		await fs.mkdir(path.dirname(file), { recursive: true });
		const seed = new Database(file, { create: true });
		seed.run("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)");
		seed.run("INSERT INTO notes VALUES (1, 'earlier')");
		seed.close();
		const engine = await h.open(layout);
		maskRaw(engine);
		const seen = watch(layout.root);
		h.recorder.script(
			call("write", { path: "local://notes.sqlite:notes", content: JSON.stringify({ body: RAW }) }),
			call("read", { path: `${file}:notes` }),
			{ text: "Done." },
		);
		try {
			engine.send(say("Insert a note and check the table."));
			await engine.driveTurn();
		} finally {
			expect(await seen()).toEqual([]);
		}
		using db = new Database(file, { readonly: true });
		expect(db.query("SELECT body FROM notes ORDER BY id").all()).toEqual([{ body: "earlier" }, { body: MASKED }]);
		expect(toolTexts().at(-1)).toContain(MASKED);
	}, 60_000);

	test("a command in the same batch cannot smuggle an unchecked archive into the session folder", async () => {
		const layout = await makeLayout();
		const file = path.join(folderOf(layout), "local", "from-command.tar.gz");
		await Bun.write(path.join(layout.project, "seed.tar.gz"), await encodeArchive("tar.gz", [["earlier.txt", "unchecked"]]));
		const engine = await h.open(layout);
		maskRaw(engine);
		h.recorder.script({ parts: [
			call("bash", { command: `cp seed.tar.gz '${file}'; sleep 0.3` }),
			call("write", { path: "local://from-command.tar.gz:note.txt", content: RAW }),
		] }, { text: "Done." });
		engine.send(say("Copy the archive and add a note."));
		await engine.driveTurn();
		expect(toolTexts().some(text => text.includes("Successfully wrote"))).toBe(true);
		const entries = await readArchiveEntries(file);
		expect([...entries.keys()]).toEqual(["note.txt"]);
		expect(new TextDecoder().decode(entries.get("note.txt"))).toBe(MASKED);
	}, 60_000);

	test("a long MCP answer saved for later reading holds the masked text from its first write", async () => {
		const layout = await makeLayout();
		const fixture = { name: "media", load_mode: "essential", command: process.execPath, args: [path.join(import.meta.dir, "mcp-fixture.ts"), "media", path.join(layout.tmp, "record")] };
		const engine = await h.open(layout, { mcp_servers: [fixture] });
		maskRaw(engine);
		engine.maskDelayMs = 300;
		const seenRaw = watch(layout.engineHome);
		h.recorder.script(call("mcp__media_long_doc"), { text: "Done." });
		engine.send(say("Fetch the long document."));
		await engine.driveTurn();
		expect(await seenRaw()).toEqual([]);
		expect((await holding(folderOf(layout), `${MASKED} opens a long document.`)).length).toBe(1);
	}, 90_000);

	test("from an MCP tool is masked text from its first write, and media that is not text is not written", async () => {
		const layout = await makeLayout();
		const fixture = { name: "media", load_mode: "essential", command: process.execPath, args: [path.join(import.meta.dir, "mcp-fixture.ts"), "media", path.join(layout.tmp, "record")] };
		const engine = await h.open(layout, { mcp_servers: [fixture] });
		maskRaw(engine);
		engine.maskDelayMs = 300;
		const seenRaw = watch(layout.engineHome);
		h.recorder.script(call("mcp__media_fetch_doc"), { text: "Done." });
		engine.send(say("Fetch the document."));
		await engine.driveTurn();
		expect(await seenRaw()).toEqual([]);
		const kept = await files(folderOf(layout));
		expect(kept.map(([file, bytes]) => [file.endsWith(".txt"), bytes.toString()])).toEqual([[true, `a document that holds ${MASKED}`]]);
		expect(toolTexts()[0]).toContain("application/octet-stream, 5 bytes");
		expect(toolTexts()[0]).toContain("attachment://media/");
	}, 90_000);
});

function bitmap(): Buffer {
	const bytes = Buffer.alloc(54 + 32 * 32 * 3);
	bytes.write("BM");
	bytes.writeUInt32LE(bytes.length, 2);
	bytes.writeUInt32LE(54, 10);
	bytes.writeUInt32LE(40, 14);
	bytes.writeUInt32LE(32, 18);
	bytes.writeUInt32LE(32, 22);
	bytes.writeUInt16LE(1, 26);
	bytes.writeUInt16LE(24, 28);
	// Keep the PNG large enough for the session to try storing it separately.
	for (let i = 54; i < bytes.length; i++) bytes[i] = Bun.hash.crc32(String(i)) & 255;
	return bytes;
}

test("an attached image reaches the model, read and cat without a file", async () => {
	const layout = await makeLayout();
	const engine = await h.open(layout, { models: [modelSpec(h.recorder, { images: true })] });
	const png = Buffer.from(await new Bun.Image(bitmap()).resize(224, 224).png().bytes());
	const url = `data:image/png;base64,${png.toString("base64")}`;
	const digest = new Bun.CryptoHasher("sha256").update(png).digest("hex");
	h.recorder.script(
		call("read", { path: "attachment://1" }),
		call("bash", { command: "cat attachment://1 | sha256sum; sleep 1" }),
		{ text: "Done." },
	);
	const copies = watch(layout.root, png);
	try {
		engine.send({ ...say("Check this picture."), images: [url] });
		await engine.driveTurn();
	} finally {
		expect(await copies()).toEqual([]);
	}
	const [sent, read] = h.recorder.chatBodies;
	expect(JSON.stringify(sent!.messages)).toContain(url);
	expect(JSON.stringify(read!.messages.at(-1))).toContain(url);
	expect(toolTexts()[1]).toContain(digest);
}, 60_000);

function letter(lines: number) {
	const paragraph = `<w:p><w:r><w:t>Letter contains ${RAW}.</w:t></w:r></w:p>`;
	return encodeArchive("zip", [["word/document.xml", `<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>${paragraph.repeat(lines)}</w:body></w:document>`]]);
}

async function mediaTurn(tool: string, data?: Uint8Array) {
	const layout = await makeLayout();
	const record = path.join(layout.tmp, "record");
	if (data) await Bun.write(record, data);
	const fixture = { name: "media", load_mode: "essential", command: process.execPath, args: [path.join(import.meta.dir, "mcp-fixture.ts"), "media", record] };
	const engine = await h.open(layout, { mcp_servers: [fixture], models: [modelSpec(h.recorder, { images: true })] });
	maskRaw(engine);
	const seenRaw = watch(layout.engineHome);
	h.recorder.script(call(`mcp__media_${tool}`), { text: "Done." });
	engine.send(say("Fetch it."));
	await engine.driveTurn();
	expect(await seenRaw()).toEqual([]);
	const kept = await files(layout.engineHome);
	if (data) expect(kept.filter(([, bytes]) => bytes.includes(data) || bytes.includes(Buffer.from(data).toString("base64")))).toEqual([]);
	return layout;
}

describe("media in the result of an MCP call", () => {
	test("a bitmap reaches the model as a PNG without a file", async () => {
		const layout = await mediaTurn("picture", bitmap());
		const request = JSON.stringify(h.recorder.chatBodies.at(-1)!.messages);
		expect(request).toContain("data:image/png;base64,iVBOR");
		expect(await files(path.join(layout.engineHome, "blobs"))).toEqual([]);
		expect(await files(folderOf(layout))).toEqual([]);
	}, 90_000);

	test("a document reaches the model as masked text without a file", async () => {
		const layout = await mediaTurn("document", await letter(1));
		expect(toolTexts()[0]).toContain(`Letter contains ${MASKED}.`);
		expect(toolTexts()[0]).not.toContain(RAW);
		expect(await files(folderOf(layout))).toEqual([]);
	}, 90_000);

	test("a long document leaves only a masked copy of the text", async () => {
		const layout = await mediaTurn("document", await letter(8000));
		expect(toolTexts()[0]).toContain("local://0.log");
		expect(await holding(layout.engineHome, `Letter contains ${MASKED}.`)).toEqual(["sessions/conversation-1/local/0.log"]);
	}, 90_000);

	const recording = { name: "media", load_mode: "essential", command: process.execPath, args: [path.join(import.meta.dir, "mcp-fixture.ts"), "media"] };
	const addresses = (body: ChatBody) => [...new Set(textOf(body.messages.find(m => m.role === "tool")?.content).match(/attachment:\/\/media\/[a-z0-9-]+/g))];
	const checksum = (bytes: Buffer) => new Bun.CryptoHasher("sha256").update(bytes).digest("hex");

	test("a command reads audio, video and HEIC bytes without a file even when the bytes are valid text", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout, { mcp_servers: [recording] });
		const originals = ["sound", "movie", "photo"].map(kind => Buffer.from(`made-up-${kind}-736`));
		const copies = originals.map(bytes => watch(layout.root, bytes));
		h.recorder.script(call("mcp__media_recording"));
		h.recorder.otherwise(body => {
			const urls = addresses(body);
			const count = body.messages.filter(m => m.role === "tool").length;
			if (urls.length !== 3) return { text: "Missing media." };
			if (count <= 3) return call("read", { path: urls[count - 1] });
			if (count === 4) return call("bash", { command: `${urls.map(url => `cat ${url} | sha256sum`).join("; ")}; sleep 1` });
			return { text: "Done." };
		});
		try {
			engine.send(say("Check the recordings and photo."));
			await engine.driveTurn();
		} finally {
			expect((await Promise.all(copies.map(stop => stop()))).flat()).toEqual([]);
		}
		const urls = addresses(h.recorder.chatBodies.at(-1)!);
		expect(urls).toHaveLength(3);
		const results = toolTexts();
		for (const [i, mime] of ["audio/wav", "video/mp4", "image/heic"].entries()) {
			expect(results[0]).toContain(`${mime}, ${originals[i]!.length} bytes`);
			expect(results[i + 1]).toContain(`cat ${urls[i]}`);
			expect(results[4]).toContain(checksum(originals[i]!));
			expect(JSON.stringify(engine.framesOf("line"))).not.toContain(originals[i]!.toString("base64"));
		}
	}, 90_000);

	test("a subagent reads the recording held by its parent", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout, { mcp_servers: [recording] });
		h.recorder.script(call("mcp__media_recording"));
		h.recorder.otherwise(body => {
			if (isSubagent(body)) {
				const address = JSON.stringify(body.messages).match(/attachment:\/\/media\/[a-z0-9-]+/)?.[0];
				if (address && !body.messages.some(m => m.role === "tool")) return call("bash", { command: `cat ${address} | sha256sum` });
			} else if (body.messages.filter(m => m.role === "tool").length === 1) {
				return call("task", { context: `Check ${addresses(body)[0]}`, tasks: [{ task: "Check the recording.", solutionSpace: "one checksum", name: "Checker" }] });
			}
			return { text: "Done." };
		});
		engine.send(say("Have a helper check the recording."));
		await engine.driveTurn();
		const replies = h.recorder.chatBodies.filter(isSubagent).flatMap(body => body.messages.filter(m => m.role === "tool"));
		expect(JSON.stringify(replies)).toContain(checksum(Buffer.from("made-up-sound-736")));
	}, 90_000);

	test("a recording over 16 MiB gets no address and no file", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout, { mcp_servers: [recording] });
		const seen = watch(layout.root, Buffer.from("oversized-movie-736".repeat(3)));
		h.recorder.script(call("mcp__media_large_recording"), { text: "Done." });
		try {
			engine.send(say("Check the long video."));
			await engine.driveTurn();
		} finally {
			expect(await seen()).toEqual([]);
		}
		expect(toolTexts()[0]).toContain("video/mp4, 16777217 bytes) cannot be used in this session");
		expect(toolTexts()[0]).not.toContain("attachment://");
		expect(JSON.stringify(engine.framesOf("line"))).not.toContain(Buffer.from("oversized-movie-736".repeat(3)).toString("base64"));
	}, 90_000);

	test("a missing media address says the item is no longer held", async () => {
		const engine = await h.open(await makeLayout());
		h.recorder.script(call("read", { path: "attachment://media/missing" }), { text: "Done." });
		engine.send(say("Check the previous recording."));
		await engine.driveTurn();
		expect(toolTexts()[0]).toContain("no longer held");
	}, 60_000);
});

test("reading a document leaves no conversion in the engine home", async () => {
	const layout = await makeLayout();
	await Bun.write(path.join(layout.project, "letter.docx"), await letter(1));
	const engine = await h.open(layout);
	maskRaw(engine);
	const seenRaw = watch(layout.engineHome);
	h.recorder.script(call("read", { path: "letter.docx" }), { text: "Done." });
	engine.send(say("Read the letter."));
	await engine.driveTurn();
	expect(await seenRaw()).toEqual([]);
	expect(toolTexts()[0]).toContain(`Letter contains ${MASKED}.`);
	expect(await holding(layout.engineHome, "Letter contains")).toEqual([]);
}, 60_000);

test("a saved file keeps the first mask when the core declines a second one", async () => {
	const layout = await makeLayout();
	const engine = await h.open(layout);
	engine.masks = texts => texts.includes(MASKED) ? [] : texts.map(t => t.replaceAll(RAW, MASKED));
	h.recorder.script(call("write", { path: "local://note.md", content: RAW }), { text: "Done." });
	engine.send(say("Write the note."));
	await engine.driveTurn();
	expect(await Bun.file(path.join(folderOf(layout), "local", "note.md")).text()).toBe(MASKED);
}, 60_000);

describe("an external command attempting to write directly in the session folder", () => {
	test("normal completion: direct shell, local://, and background writes are denied while user files stay writable", async () => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		maskRaw(engine);
		const local = path.join(folderOf(layout), "local");
		const userOut = path.join(layout.project, "user-out.txt");
		h.recorder.script(
			call("write", { path: "local://earlier.md", content: `earlier ${RAW}` }),
			call("bash", {
				command: [
					`(printf '${RAW}\\n' > '${local}/direct.txt') 2>/dev/null || true`,
					`(printf '${RAW} \\377\\n' > '${local}/bytes.txt') 2>/dev/null || true`,
					`(sleep 0.2; echo ${RAW} > '${local}/late.md') >/dev/null 2>&1 &`,
				].join("; "),
			}),
			call("bash", { command: `printf '${RAW}\\n' > local://via-url.txt` }),
			call("bash", { command: `printf 'user-ok\\n' > '${userOut}'` }),
			{ text: "Done." },
		);
		engine.send(say("Run the command."));
		await engine.driveTurn();
		await Bun.sleep(400);
		expect((await files(folderOf(layout))).map(([file]) => file)).toEqual(["local/earlier.md"]);
		expect(await fs.readFile(path.join(local, "earlier.md"), "utf8")).toBe(`earlier ${MASKED}`);
		expect(await fs.readFile(userOut, "utf8")).toBe("user-ok\n");
	}, 60_000);

	test("interruption: a killed engine mid-command leaves no unmasked file, and a later turn still opens earlier masked files", async () => {
		const layout = await makeLayout();
		const first = await h.open(layout);
		maskRaw(first);
		const local = path.join(folderOf(layout), "local");
		h.recorder.script(
			call("write", { path: "local://earlier.md", content: `earlier ${RAW}` }),
			{ text: "Saved." },
		);
		first.send(say("Save first."));
		await first.driveTurn();
		const lines = coreLines(first.seen);

		const seenRaw = watch(layout.engineHome);
		h.recorder.script(
			call("bash", {
				command: `while true; do printf '${RAW}\\n' > '${local}/interrupted.txt' 2>/dev/null; sleep 0.05; done`,
			}),
			{ text: "Unreached." },
		);
		first.send(say("Write repeatedly."));
		await Bun.sleep(300);
		first.kill();
		await first.exited;
		expect(await seenRaw()).toEqual([]);
		expect((await files(folderOf(layout))).map(([file]) => file)).toEqual(["local/earlier.md"]);

		h.recorder.reset();
		const second = await h.open(layout, {}, lines);
		maskRaw(second);
		h.recorder.script(call("read", { path: "local://earlier.md" }), { text: "Read it." });
		second.send(say("Open the earlier file."));
		await second.driveTurn();
		expect(toolTexts().at(-1)).toContain(`earlier ${MASKED}`);
	}, 60_000);
});

describe("the engine's databases and logs", () => {
	test.each([400, 413])("a gateway %i keeps no request text even when the error repeats it", async status => {
		const layout = await makeLayout();
		const engine = await h.open(layout);
		const message = `Refused the value ${RAW}`;
		h.recorder.script({ status, body: JSON.stringify({ error: { message, type: "invalid_request_error" } }) });
		const seenRaw = watch(layout.engineHome);
		try {
			engine.send(say(`Check ${RAW}.`));
			const settled = await engine.untilSettled();
			expect(settled).toMatchObject({ outcome: "failed", error: { status, message: expect.stringContaining(message) } });
			expect(JSON.stringify(settled.error)).not.toContain("raw-http-request");
			expect(engine.framesOf("mask")).toEqual([]);
			engine.endInput();
			await engine.exited;
		} finally {
			expect(await seenRaw()).toEqual([]);
		}
	}, 90_000);

	test("hold no value of a turn's conversation, tools or errors", async () => {
		const layout = await makeLayout();
		const fixture = { name: "media", load_mode: "essential", command: process.execPath, args: [path.join(import.meta.dir, "mcp-fixture.ts"), "media", path.join(layout.tmp, "record")] };
		const engine = await h.open(layout, { mcp_servers: [fixture] });
		h.recorder.script(
			call("bash", { command: "echo ARGUMENT-VALUE > /dev/null; echo OUTPUT-VALUE" }),
			call("read", { path: "missing-READ-FAILURE.txt" }),
			call("mcp__media_broken_doc"),
			{ text: "Done." },
		);
		engine.send(say("Look at MESSAGE-VALUE."));
		await engine.driveTurn();
		engine.endInput();
		await engine.exited;
		expect(engine.framesOf("mask").map(f => f.quote)).toContainEqual({ source: "media", count: 1 });
		const values = ["MESSAGE-VALUE", "ARGUMENT-VALUE", "OUTPUT-VALUE", "READ-FAILURE", "MCP-ERROR-VALUE"];
		// The fixture's own source and the runtime's caches of it are not the engine's writes.
		const found = (await Promise.all([layout.engineHome, layout.home, layout.tmp].map(files))).flat()
			.filter(([file]) => !file.startsWith("bun-") && file !== "record");
		expect(values.flatMap(value => found.filter(([, bytes]) => bytes.includes(value)).map(([file]) => `${value} in ${file}`))).toEqual([]);
	}, 90_000);
});
