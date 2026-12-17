/** Stdio MCP server fixture for `mcp.test.ts`: stubborn | mute | resources | media. */
import * as fs from "node:fs";
import * as readline from "node:readline";

const [mode, record] = process.argv.slice(2) as [string, string];
if (mode === "stubborn") {
	const child = Bun.spawn(["sh", "-c", "trap '' TERM; exec sleep 120"], { stdio: ["ignore", "ignore", "ignore"] });
	fs.writeFileSync(record, `${process.pid}\n${child.pid}\n`);
}
if (mode === "mute") fs.appendFileSync(record, `${process.pid}\n`);
if (mode !== "resources") setTimeout(() => process.exit(0), 120_000);

const MEDIA_TEXT = "a document that holds RAW-VALUE";
const MEDIA_BYTES = Buffer.from([0xff, 0xfe, 0x00, 0x01, 0x80]);
const blob = (uri: string, mimeType: string, data: Buffer) => ({ type: "resource", resource: { uri, mimeType, blob: data.toString("base64") } });

const calls: Record<string, () => unknown> = {
	fruit: () => ({ content: [{ type: "text", text: "Picked a plum." }] }),
	picture: () => ({ content: [blob("ags://picture.bmp", "image/bmp", fs.readFileSync(record))] }),
	document: () => ({ content: [blob("ags://letter.docx", "application/octet-stream", fs.readFileSync(record))] }),
	recording: () => ({ content: [
		{ type: "audio", mimeType: "audio/wav", data: Buffer.from("made-up-sound-736").toString("base64") },
		blob("ags://movie.mp4", "video/mp4", Buffer.from("made-up-movie-736")),
		blob("ags://photo.heic", "image/heic", Buffer.from("made-up-photo-736")),
	] }),
	large_recording: () => ({ content: [blob("ags://long.mp4", "video/mp4", Buffer.alloc((16 << 20) + 1, "oversized-movie-736"))] }),
	fetch_doc: () => ({ content: [blob("ags://doc.txt", "text/plain", Buffer.from(MEDIA_TEXT)), blob("ags://clip.bin", "application/octet-stream", MEDIA_BYTES)] }),
	long_doc: () => ({ content: [{ type: "text", text: `RAW-VALUE opens a long document.\n${"One more line of the document.\n".repeat(8000)}` }] }),
	broken_doc: () => ({ isError: true, content: [{ type: "text", text: "the document store failed: MCP-ERROR-VALUE" }] }),
};

const results: Record<string, (params: { uri?: string; name?: string }) => unknown> = {
	initialize: () => ({ protocolVersion: "2025-03-26", serverInfo: { name: mode, version: "1.0.0" }, capabilities: mode === "resources" ? { resources: {} } : { tools: {} } }),
	"tools/list": () => ({
		tools: mode === "catalog" ? JSON.parse(fs.readFileSync(record, "utf8")) : mode === "media"
			? [
				{ name: "fetch_doc", description: "Fetches a document and a picture.", inputSchema: { type: "object", properties: {} } },
				{ name: "long_doc", description: "Fetches a long document.", inputSchema: { type: "object", properties: {} } },
				{ name: "picture", description: "Returns a bitmap.", inputSchema: { type: "object", properties: {} } },
				{ name: "document", description: "Returns a letter.", inputSchema: { type: "object", properties: {} } },
				{ name: "recording", description: "Returns audio, video and a photo.", inputSchema: { type: "object", properties: {} } },
				{ name: "large_recording", description: "Returns a long video.", inputSchema: { type: "object", properties: {} } },
				{ name: "broken_doc", description: "Fails.", inputSchema: { type: "object", properties: {} } },
			]
			: [],
	}),
	"tools/call": ({ name }) => calls[name ?? ""]?.(),
	"resources/list": () => ({ resources: [{ uri: "ags://x", name: "x" }] }),
	"resources/templates/list": () => ({ resourceTemplates: [] }),
	"resources/read": ({ uri }) => { fs.appendFileSync(record, `${uri}\n`); return { contents: [{ uri, text: "from the server" }] }; },
};

readline.createInterface({ input: process.stdin }).on("line", line => {
	const req = JSON.parse(line) as { id?: number; method: string; params?: { uri?: string; name?: string } };
	if (mode === "mute" || req.id === undefined) return;
	const result = results[req.method]?.(req.params ?? {});
	process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id: req.id, ...(result ? { result } : { error: { code: -32601, message: "Method not found" } }) })}\n`);
});
