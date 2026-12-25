import { describe, expect, it } from "bun:test";
import * as os from "node:os";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { kReadOriginals, type WithReadOriginals } from "@lina-agent-runtime/coding-agent/tools/details/read-originals";
import { type ParsedReadUrlTarget, parseReadUrlTarget } from "@lina-agent-runtime/coding-agent/tools/fetch";
import { ReadTool } from "@lina-agent-runtime/coding-agent/tools/read";
import { ToolAbortError } from "@lina-agent-runtime/coding-agent/tools/tool-errors";
import { resultText, toolSession } from "../helpers/ucodingagen7";

const url = "https://example.com/foo";
const portUrl = "https://example.com:8080/foo";
const root = "https://example.com/";
const none = { kind: "none" } as const;
const raw = { kind: "raw" } as const;

type LinePair = [start: number, end: number];
function lines([first, ...remaining]: [LinePair, ...LinePair[]], raw = false): ParsedReadUrlTarget["sel"] {
	const range = ([startLine, endLine]: LinePair) => ({ startLine, endLine });
	return { kind: "lines", ranges: [range(first), ...remaining.map(range)], raw };
}

it.each<[string, string, ParsedReadUrlTarget["sel"]]>([
	[url, url, none],
	[`${url}:raw`, url, raw],
	[`${url}:50-100`, url, lines([[50, 100]])],
	[`${url}:50+10`, url, lines([[50, 59]])],
	[`${url}:50`, url, lines([[50, 50]])],
	[`${url}:-60`, url, { kind: "tail", raw: false, count: 60 }],
	[`${url}:raw:-60`, url, { kind: "tail", raw: true, count: 60 }],
	[
		`${url}:5-10,20-30`,
		url,
		lines([
			[5, 10],
			[20, 30],
		]),
	], // #6234
	[`${url}:raw:1-120`, url, lines([[1, 120]], true)], // #6230
	[`${url}:1-120:raw`, url, lines([[1, 120]], true)],
	[`${url}:raw:17`, url, lines([[17, 17]], true)],
	[`${url}:17:raw`, url, lines([[17, 17]], true)],
	[portUrl, portUrl, none],
	[`${portUrl}:raw`, portUrl, raw],
	[`${url}:abc`, `${url}:abc`, none],
	[`${root}:80`, root, lines([[80, 80]])],
	["http:/example.com/foo", "http://example.com/foo", none],
	["https:/example.com/foo:50-100", url, lines([[50, 100]])],
])("parses read URL %s", (input, path, sel) => {
	expect(parseReadUrlTarget(input)).toEqual({ path, sel });
});

it("leaves filesystem paths to the local reader", () => {
	expect(parseReadUrlTarget("/etc/hosts")).toBeNull();
});

it.each(["5-10:20-30", "5-10:-30"])("rejects two range groups (%s)", selector => {
	expect(() => parseReadUrlTarget(`${url}:${selector}`)).toThrow(/range groups/);
});

describe("an address whose end is a line range or part of a name", () => {
	/** Reads `target` from a server that answers with an archive or a page, and stops the read at request `stopAt`. */
	async function read(target: string, stopAt?: number) {
		const tar = await new Bun.Archive({ "a.txt": "Harbor news.", "notes:1": "Harbor notes." }).bytes();
		const stop = new AbortController();
		let requests = 0;
		using server = Bun.serve({
			port: 0,
			fetch: request => {
				if (++requests === stopAt) stop.abort();
				const { pathname } = new URL(request.url);
				if (pathname === "/pack.tar")
					return new Response(tar, { headers: { "content-type": "application/x-tar" } });
				return new Response("Harbor page.", { status: pathname === "/page.txt" ? 200 : 404 });
			},
		});
		const at = `http://127.0.0.1:${server.port}/`;
		const settings = Settings.isolated({ "fetch.enabled": true });
		const session = toolSession(os.tmpdir(), { getArtifactsDir: () => null, settings });
		const result = await new ReadTool(session).execute("call", { path: at + target }, stop.signal);
		const originals = (result.details as WithReadOriginals | undefined)?.[kReadOriginals] ?? [];
		return {
			text: resultText(result),
			addresses: originals.map(({ source, text, failure }) => [source.replace(at, ""), text, failure?.code]),
		};
	}

	it.each<[string, string, [string, string, string | undefined]]>([
		["pack.tar:notes:1", "Harbor notes.", ["pack.tar:notes:1", "Harbor notes.", undefined]],
		["pack.tar:a.txt:1", "Harbor news.", ["pack.tar:a.txt", "Harbor news.", undefined]],
		["pack.tar:a.txt:40-50", "Line 40 is beyond end", ["pack.tar:a.txt", "Harbor news.", undefined]],
		["pack.tar:none.txt:40-50", 'has no member "none.txt"', ["pack.tar:none.txt", "", "not_found"]],
		["pack.tar:none.txt:-5", 'has no member "none.txt"', ["pack.tar:none.txt", "", "not_found"]],
		["page.txt:40-50", "HTTP 404", ["page.txt:40-50", "", "not_found"]],
	])("reads %s", async (target, shown, address) => {
		const { text, addresses } = await read(target);
		expect(text).toContain(shown);
		expect(addresses).toEqual([address]);
	});

	it.each<[string, number]>([
		["pack.tar:a.txt:40-50", 1],
		["pack.tar:a.txt:40-50", 2],
		["pack.tar:none.txt:40-50", 2],
		["page.txt:40-50", 1],
		["page.txt:40-50", 2],
	])("ends the read of %s when it is stopped at request %d", async (target, stopAt) => {
		await expect(read(target, stopAt)).rejects.toBeInstanceOf(ToolAbortError);
	});
});
