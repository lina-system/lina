/**
 * `o2ctl mcp` through the `o2ctl` dispatcher: how each mount form becomes the server config the
 * manager receives, usage errors, and namespace gating.
 */
import { afterEach, describe, expect, it, vi } from "bun:test";
import * as path from "node:path";
import type { ShellCommandRequest } from "@lina-agent-runtime/natives";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import type { MCPManagerApi, MCPMountOptions, MCPServerSummary } from "@lina-agent-runtime/coding-agent/mcp/manager";
import { MCPOAuthClientIdRequiredError } from "@lina-agent-runtime/coding-agent/mcp/oauth-flow";
import * as oauthReauth from "@lina-agent-runtime/coding-agent/mcp/oauth-reauth";
import { ArtifactManager } from "@lina-agent-runtime/coding-agent/session/artifacts";
import type { AuthStorage } from "@lina-agent-runtime/coding-agent/session/auth-storage";
import type { MCPServerConfig } from "@lina-agent-runtime/coding-agent/mcp/types";
import { runO2ctlCommand } from "@lina-agent-runtime/coding-agent/o2ctl/index";
import type { ToolSession } from "@lina-agent-runtime/coding-agent/tools";
import { createInMemoryAuthStorage } from "./helpers/agent-session-setup";
import { each } from "./helpers/keep-text";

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

	it("hands the session mask through sign-in when dynamic client registration is refused", async () => {
		const secret = `tok_${"q".repeat(20)}`;
		const leaks = (text: string): boolean => text.includes("tok_") || text.includes("qqqq");
		const server = Bun.serve({
			hostname: "127.0.0.1",
			port: 0,
			fetch(req) {
				const url = new URL(req.url);
				const base = url.origin;
				if (url.pathname === "/.well-known/oauth-protected-resource") {
					return Response.json({ resource: `${base}/mcp`, authorization_servers: [base] });
				}
				if (url.pathname === "/.well-known/oauth-authorization-server") {
					return Response.json({
						issuer: base,
						authorization_endpoint: `${base}/authorize`,
						token_endpoint: `${base}/token`,
						registration_endpoint: `${base}/register`,
					});
				}
				if (url.pathname === "/register" && req.method === "POST") {
					return Response.json(
						{ error: "unapproved_client", error_description: `${"x".repeat(145)}${secret} tail` },
						{ status: 403 },
					);
				}
				return new Response("Unauthorized", {
					status: 401,
					headers: {
						"WWW-Authenticate": `Bearer resource_metadata="${base}/.well-known/oauth-protected-resource"`,
					},
				});
			},
		});
		const authStorage = createInMemoryAuthStorage();
		const run = async (keep: (text: string) => Promise<string | undefined>): Promise<Error> => {
			const manager = new ArtifactManager("/nonexistent", null, undefined, each(keep));
			const { session } = mcpSession(async () => {
				throw new Error("HTTP 401 Unauthorized");
			});
			session.hasUI = true;
			session.authStorage = authStorage;
			session.getArtifactManager = () => manager;
			try {
				await runO2ctlCommand(
					session,
					request(["mount", "api", "--url", `http://127.0.0.1:${server.port}/mcp`]),
					BOTH,
				);
			} catch (error) {
				return error instanceof Error ? error : new Error(String(error));
			}
			throw new Error("expected o2ctl mcp mount to reject");
		};
		try {
			const masked = await run(async text => text.replaceAll(secret, "#"));
			expect(masked).toBeInstanceOf(MCPOAuthClientIdRequiredError);
			expect(masked.message).toContain("HTTP 403");
			expect(masked.message).toContain("xxx#");
			expect(leaks(masked.message)).toBe(false);

			const silent = await run(async () => undefined);
			expect(silent).toBeInstanceOf(MCPOAuthClientIdRequiredError);
			expect(silent.message).toContain(`POST http://127.0.0.1:${server.port}/register → HTTP 403).`);
			expect(silent.message).not.toContain(" — ");
			expect(leaks(silent.message)).toBe(false);
		} finally {
			authStorage.close();
			await server.stop(true);
		}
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
