import { describe, expect, it } from "bun:test";
import * as path from "node:path";
import { MCPTransportError } from "@lina-agent-runtime/coding-agent/mcp/errors";
import { mcpUpstreams } from "@lina-agent-runtime/coding-agent/mcp/host/peers";
import { StdioUpstream } from "@lina-agent-runtime/coding-agent/mcp/host/stdio-upstream";
import { MCP_LEGACY_TTL_MS } from "@lina-agent-runtime/coding-agent/mcp/host/store";
import { MCP_PROTOCOL_VERSION, MCPMeta } from "@lina-agent-runtime/coding-agent/mcp/protocol";
import { DUAL_ERA_INSTRUCTIONS } from "../fixtures/dual-era-mcp";
import { SERVER_INSTRUCTIONS } from "../fixtures/instructions-mcp";
import { INSTRUCTIONS, PROTOCOL_VERSION } from "../fixtures/modern-mcp";
import { FIXTURES, isAlive, realDeps, stdioSpec } from "./upstream-support";

describe("era probe of a subprocess server", () => {
	it("classifies a server that answers server/discover as modern and leaves no process behind", async () => {
		const deps = realDeps();
		const result = await mcpUpstreams.probe(stdioSpec(path.join(FIXTURES, "modern-mcp.ts")), deps);

		expect(result.era).toBe("modern");
		expect(result.discover?.supportedVersions).toEqual([PROTOCOL_VERSION]);
		expect(result.discover?.instructions).toBe(INSTRUCTIONS);
		expect(result.discover?.cacheScope).toBe("public");
		expect(deps.pids).toHaveLength(1);
		expect(isAlive(deps.pids[0])).toBe(false);
	});

	it("classifies a handshake-era server as legacy and builds its discover result from initialize", async () => {
		const deps = realDeps();
		const result = await mcpUpstreams.probe(stdioSpec(path.join(FIXTURES, "instructions-mcp.ts")), deps);

		expect(result.era).toBe("legacy");
		expect(result.discover).toEqual({
			resultType: "complete",
			supportedVersions: [MCP_PROTOCOL_VERSION],
			capabilities: { tools: {} },
			instructions: SERVER_INSTRUCTIONS,
			ttlMs: MCP_LEGACY_TTL_MS,
			cacheScope: "private",
			_meta: { [MCPMeta.serverInfo]: { name: "instr-fixture", version: "1.0.0" } },
		});
		expect(isAlive(deps.pids[0])).toBe(false);
	});

	it("connects to a server that exits unless initialize arrives first, and lists its tool", async () => {
		const deps = realDeps();
		const result = await mcpUpstreams.probe(stdioSpec(path.join(FIXTURES, "strict-mcp.ts")), deps);

		expect(result.era).toBe("legacy");
		expect(result.discover?._meta?.[MCPMeta.serverInfo]).toEqual({ name: "strict-fixture", version: "1.0.0" });
		expect(deps.pids.some(isAlive)).toBe(false);
	});

	it("classifies a server that pins its era to the first request as modern, from a discover-first process", async () => {
		const deps = realDeps();
		const result = await mcpUpstreams.probe(stdioSpec(path.join(FIXTURES, "dual-era-mcp.ts")), deps);

		expect(result.era).toBe("modern");
		expect(result.discover?.supportedVersions).toEqual([PROTOCOL_VERSION]);
		expect(result.discover?.instructions).toBe(DUAL_ERA_INSTRUCTIONS);
		expect(deps.pids).toHaveLength(2);
		expect(deps.pids.some(isAlive)).toBe(false);
	});

	it("treats an ordinary method-not-found answer to server/discover as legacy", async () => {
		const deps = realDeps();
		const log = path.join(import.meta.dir, `.probe-frames-${process.pid}.log`);
		try {
			const result = await mcpUpstreams.probe(stdioSpec(path.join(FIXTURES, "cancellable-mcp.ts"), [log]), deps);
			expect(result.era).toBe("legacy");
			expect(result.discover?._meta?.[MCPMeta.serverInfo]).toEqual({
				name: "cancellable-fixture",
				version: "1.0.0",
			});
		} finally {
			await Bun.file(log)
				.delete()
				.catch(() => {});
		}
	});

	it("masks the server's own values in its last output before that is cut", async () => {
		const secret = "Qz7vKx2WmR9tLp4Yc8Hd";
		// The kept end of the output begins within the first secret; the second one comes in two pieces.
		const script = `const key = process.env.FARM_KEY;
			process.stderr.write(key + "x".repeat(4060));
			process.stderr.write(" " + key.slice(0, 9));
			setTimeout(() => process.stderr.write(key.slice(9) + " end", () => process.exit(7)), 200);`;
		const upstream = new StdioUpstream(stdioSpec("-e", [script], { FARM_KEY: secret }));
		await upstream.connect(realDeps().spawn);
		const said = (await upstream.exited).stderr;
		expect(said).toContain("x [masked] end");
		for (let at = 0; at + 4 <= secret.length; at++) expect(said).not.toContain(secret.slice(at, at + 4));
	});

	it("fails with the exit code and stderr when the server exits instead of answering", async () => {
		const deps = realDeps();
		const spec = stdioSpec("-e", ["process.stderr.write('fixture exploded'); process.exit(7)"]);

		const failure = await mcpUpstreams.probe(spec, deps).catch((error: unknown) => error);

		expect(failure).toBeInstanceOf(MCPTransportError);
		if (!(failure instanceof MCPTransportError)) return;
		expect(failure.transport).toBe("stdio");
		expect(failure.code).toBe(7);
		expect(failure.message).toContain("fixture exploded");
		expect(isAlive(deps.pids[0])).toBe(false);
	});

	it("gives up on a silent server once the spec's bound passes, and kills it", async () => {
		const deps = realDeps();
		const spec = stdioSpec("-e", ["setInterval(() => {}, 60_000)"]);
		spec.timeoutMs = 300;

		const failure = await mcpUpstreams.probe(spec, deps).catch((error: unknown) => error);

		expect(failure).toBeInstanceOf(MCPTransportError);
		if (!(failure instanceof MCPTransportError)) return;
		expect(failure.failure).toBe("timeout");
		expect(isAlive(deps.pids[0])).toBe(false);
	});
});
