/**
 * `o2ctl mcp` through the `o2ctl` dispatcher: how each mount form becomes the server config the
 * manager receives, usage errors, and namespace gating.
 */
import { afterEach, describe, expect, it, vi } from "bun:test";
import * as path from "node:path";
import type { ShellCommandRequest } from "@lina-agent-runtime/natives";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import type { MCPManagerApi, MCPMountOptions, MCPServerSummary } from "@lina-agent-runtime/coding-agent/mcp/manager";
import * as oauthReauth from "@lina-agent-runtime/coding-agent/mcp/oauth-reauth";
import type { AuthStorage } from "@lina-agent-runtime/coding-agent/session/auth-storage";
import type { MCPServerConfig } from "@lina-agent-runtime/coding-agent/mcp/types";
import { runO2ctlCommand } from "@lina-agent-runtime/coding-agent/o2ctl/index";
import type { ToolSession } from "@lina-agent-runtime/coding-agent/tools";

const SHELL_CWD = path.resolve("/work/project");
const BOTH = { services: true, mcp: true };

interface MountCall {
	name: string;
	config: MCPServerConfig | undefined;
	options: MCPMountOptions | undefined;
}

/** Session whose manager records mounts and answers with `mountResult`; `events` orders mounts and syncs. */
function mcpSession(mountResult: (call: MountCall) => Promise<MCPServerSummary> = defaultMount) {
	const mounts: MountCall[] = [];
	const events: string[] = [];
	const manager = {
		mountServer: (name: string, config: MCPServerConfig | undefined, options?: MCPMountOptions) => {
			const call = { name, config, options };
			mounts.push(call);
			events.push(`mount ${name}`);
			return mountResult(call);
		},
	};
	const session: ToolSession = {
		cwd: SHELL_CWD,
		hasUI: false,
		getSessionFile: () => null,
		getSessionId: () => "o2ctl-mcp",
		getSessionSpawns: () => "*",
		settings: Settings.isolated(),
		mcpManager: manager as unknown as MCPManagerApi,
		syncMCPTools: async () => {
			events.push("sync");
		},
	};
	return { session, mounts, events };
}

async function defaultMount(call: MountCall): Promise<MCPServerSummary> {
	return {
		name: call.name,
		origin: "mounted",
		transport: call.config?.type ?? "stdio",
		status: "connected",
		tools: [`mcp__${call.name}_a`, `mcp__${call.name}_b`],
	};
}

function request(argv: string[], stdin = ""): ShellCommandRequest {
	return { name: "o2ctl", argv: ["mcp", ...argv], cwd: SHELL_CWD, stdin };
}

describe("o2ctl mcp mount", () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});
	it("mounts a stdio server with literal env, resolving --cwd against the shell's directory", async () => {
		const { session, mounts, events } = mcpSession();
		const signal = new AbortController().signal;
		const result = await runO2ctlCommand(
			session,
			request(["mount", "fs", "--cwd", "sub", "--env", "A=1", "--env=B=x=y", "--", "npx", "-y", "srv", "--flag"]),
			BOTH,
			signal,
		);
		expect(result).toEqual({ stdout: "mounted fs (stdio, connected): 2 tools\n", stderr: "", exitCode: 0 });
		expect(mounts).toEqual([
			{
				name: "fs",
				config: {
					type: "stdio",
					command: "npx",
					args: ["-y", "srv", "--flag"],
					cwd: path.join(SHELL_CWD, "sub"),
					env: { A: "1", B: "x=y" },
					envPolicy: "literal",
				},
				options: { replace: false, signal },
			},
		]);
		// The follower is synced only after the manager published the mount.
		expect(events).toEqual(["mount fs", "sync"]);
	});

	it("mounts a remote server with a bearer token, origin-locked headers, and a defaulted scheme", async () => {
		const { session, mounts } = mcpSession();
		await runO2ctlCommand(
			session,
			request([
				"mount",
				"api",
				"--replace",
				"--url",
				"example.com/mcp",
				"--header",
				"X-Key:  a:b ",
				"--token",
				"T0K",
				"--timeout",
				"2.5",
				"--no-instructions",
			]),
			BOTH,
		);
		expect(mounts[0]?.config).toEqual({
			type: "http",
			url: "https://example.com/mcp",
			headers: { "X-Key": "a:b", Authorization: "Bearer T0K" },
			headerPolicy: "origin-locked",
			timeout: 2_500,
			instructions: false,
		});
		expect(mounts[0]?.options?.replace).toBe(true);
	});

	it("forces the literal policies on a stdin JSON config and resolves its relative cwd", async () => {
		const { session, mounts } = mcpSession();
		const stdio = JSON.stringify({ command: "node", args: ["s.js"], cwd: "tools", env: { K: "!cmd" } });
		await runO2ctlCommand(session, request(["mount", "local", "-"], stdio), BOTH);
		const remote = JSON.stringify({ type: "sse", url: "https://h.test/sse", headers: { A: "$B" } });
		await runO2ctlCommand(session, request(["mount", "remote", "-"], remote), BOTH);
		expect(mounts.map(call => call.config)).toEqual([
			{
				command: "node",
				args: ["s.js"],
				cwd: path.join(SHELL_CWD, "tools"),
				env: { K: "!cmd" },
				envPolicy: "literal",
			},
			{ type: "sse", url: "https://h.test/sse", headers: { A: "$B" }, headerPolicy: "origin-locked" },
		]);
	});

	it("passes no config when only a name is given", async () => {
		const { session, mounts } = mcpSession();
		await runO2ctlCommand(session, request(["mount", "configured"]), BOTH);
		expect(mounts).toEqual([
			{ name: "configured", config: undefined, options: { replace: false, signal: undefined } },
		]);
	});

	it("rejects malformed invocations with usage and exit 2, mounting nothing", async () => {
		const { session, mounts } = mcpSession();
		for (const argv of [
			["mount", "x", "--url", "h.test", "--", "cmd"],
			["mount", "x", "--url", "a.test", "--url", "b.test"],
			["mount", "x", "--bogus", "--", "cmd"],
			["mount", "x", "--env", "NOEQUALS", "--", "cmd"],
			["mount", "x", "--header", "no colon", "--url", "h.test"],
			["mount", "x", "--cwd", "d", "--url", "h.test"],
			["mount", "x", "-"],
		]) {
			const result = await runO2ctlCommand(session, request(argv, argv.includes("-") ? "{not json" : ""), BOTH);
			expect(result.exitCode).toBe(2);
			expect(result.stderr).toContain("usage: ");
		}
		expect(mounts).toEqual([]);
	});

	it.each([
		["no user can log in", false, []],
		["an explicit token was refused", true, ["--token", "T0K"]],
	])("names the credential options instead of running OAuth when %s", async (_case, hasUI, flags) => {
		const reauth = vi.spyOn(oauthReauth, "reauthorizeMcpServer");
		const { session, events } = mcpSession(async () => {
			throw new Error("HTTP 401 Unauthorized");
		});
		session.hasUI = hasUI;
		session.authStorage = {} as AuthStorage;
		await expect(
			runO2ctlCommand(session, request(["mount", "api", "--url", "h.test", ...flags]), BOTH),
		).rejects.toThrow("HTTP 401 Unauthorized; pass --token/--header, or authorize it with /mcp add or /mcp reauth");
		expect(events).toEqual(["mount api"]);
		expect(reauth).not.toHaveBeenCalled();
	});
});

describe("o2ctl namespaces", () => {
	it("answers a disabled mcp namespace with empty usage when none are enabled", async () => {
		const { session, mounts } = mcpSession();
		const result = await runO2ctlCommand(session, request(["mount", "x", "--", "cmd"]), {
			services: true,
			mcp: false,
		});
		expect(result.exitCode).toBe(2);
		expect(result.stderr).toContain("unknown namespace `mcp`");
		expect(result.stderr).not.toContain("o2ctl mcp");
		expect(mounts).toEqual([]);
	});
});
