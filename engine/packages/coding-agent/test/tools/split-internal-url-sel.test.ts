import { expect, it } from "bun:test";
import { InternalUrlRouter } from "@lina-agent-runtime/coding-agent/internal-urls/router";

const router = InternalUrlRouter.instance();
const local = "local://3.log";

it.each(["1-100", "50+150", "50-", "raw", "raw:1-100", "1-100:raw", "raw:-100", "-100"])(
	"peels :%s from a local URL",
	sel => expect(router.split(`${local}:${sel}`)).toEqual({ path: local, sel }),
);

it.each([
	["skill://plugin:name:1-5", "skill://plugin:name", "1-5"],
	["local:/notes.md:2-2", "local://notes.md", "2-2"],
])("peels a read selector from %s without losing URI identity", (input, path, sel) => {
	expect(router.split(input)).toEqual({ path, sel });
});

it.each([
	local,
	"skill://plugin:name",
	"agent://1-50",
	"mcp://server/resource:1-50",
	"mcp://server/resource:raw",
	"mcp://server/resource:L10",
	"mcp://server/resource:conflicts",
	"/abs/path:1-50",
	"http://example.com:1-50",
])("does not reinterpret %s as a selector", path => {
	expect(router.split(path)).toEqual({ path });
});

it.each([
	["vault://note:raw", "vault://note"],
	["local:/foo.txt:conflicts", "local://foo.txt"],
	["/tmp/local:1-20", "/tmp/local:1-20"],
])("resolves %s to the whole file for writes", (input, path) => {
	expect(router.peelWriteSelector(input, "write")).toBe(path);
});

it.each(["vault://note:1-20", "local:/foo.txt:5"])("rejects write to partial resource %s", input => {
	expect(() => router.peelWriteSelector(input, "write")).toThrow(/whole file/);
});
