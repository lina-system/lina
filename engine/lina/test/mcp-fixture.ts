/**
 * Stdio MCP servers for `mcp.test.ts`. `argv`: a mode and a record file.
 * - `stubborn` ignores the end of its input and has a background child that ignores SIGTERM; records both pids.
 * - `mute` never answers; records one pid per start.
 * - `resources` offers the resource `ags://x`; records each URI it is asked to read.
 */
import * as fs from "node:fs";
import * as readline from "node:readline";

const [mode, record] = process.argv.slice(2) as [string, string];

if (mode === "stubborn") {
	const child = Bun.spawn(["sh", "-c", "trap '' TERM; exec sleep 120"], { stdio: ["ignore", "ignore", "ignore"] });
	fs.writeFileSync(record, `${process.pid}\n${child.pid}\n`);
}
if (mode === "mute") fs.appendFileSync(record, `${process.pid}\n`);
// Past any test, so a failed one leaves nothing behind.
if (mode !== "resources") setTimeout(() => process.exit(0), 120_000);

const results: Record<string, (params: { uri?: string }) => unknown> = {
	initialize: () => ({
		protocolVersion: "2025-03-26",
		serverInfo: { name: mode, version: "1.0.0" },
		capabilities: mode === "resources" ? { resources: {} } : { tools: {} },
	}),
	"tools/list": () => ({ tools: [] }),
	"resources/list": () => ({ resources: [{ uri: "ags://x", name: "x" }] }),
	"resources/templates/list": () => ({ resourceTemplates: [] }),
	"resources/read": ({ uri }) => {
		fs.appendFileSync(record, `${uri}\n`);
		return { contents: [{ uri, text: "from the server" }] };
	},
};

readline.createInterface({ input: process.stdin }).on("line", line => {
	const request = JSON.parse(line) as { id?: number; method: string; params?: { uri?: string } };
	if (mode === "mute" || request.id === undefined) return;
	const result = results[request.method]?.(request.params ?? {});
	const answer = result ? { result } : { error: { code: -32601, message: "Method not found" } };
	process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id: request.id, ...answer })}\n`);
});
