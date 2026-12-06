import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { scan } from "../checks/provider-login";

const CHECK = path.resolve(import.meta.dir, "../checks/provider-login.ts");

let root: string;

function put(rel: string, text: string): void {
	const abs = path.join(root, rel);
	fs.mkdirSync(path.dirname(abs), { recursive: true });
	fs.writeFileSync(abs, text);
}

function rulesByFile(): Map<string, string[]> {
	const files = new Map<string, string[]>();
	for (const f of scan(root)) files.set(f.file, [...(files.get(f.file) ?? []), f.rule]);
	return files;
}

beforeEach(() => {
	root = fs.mkdtempSync(path.join(os.tmpdir(), "provider-login-"));
});
afterEach(() => {
	fs.rmSync(root, { recursive: true, force: true });
});

describe("provider-login check", () => {
	test("the engine tree as committed has no finding", () => {
		expect(scan()).toEqual([]);
	});

	test("an invented provider login flow, and a merge that wires a login engine back, are reported", () => {
		put(
			"packages/ai/src/registry/oauth/acme.ts",
			'export async function loginAcme() {\n\treturn fetch("https://acme.example/oauth2/device/code");\n}\n',
		);
		put("packages/ai/src/registry/engine/refresh.ts", "export {};\n");
		put(
			"packages/ai/src/registry/build.ts",
			'import { createRefresh } from "./engine/refresh";\nconst refreshToken = createRefresh(policy);\n',
		);
		put(
			"packages/coding-agent/src/cli-commands.ts",
			'export const commands = [{ name: "login", load: () => import("./commands/login") }];\n',
		);

		const files = rulesByFile();
		expect(files.get("packages/ai/src/registry/oauth/acme.ts")).toEqual(["provider-oauth-flow"]);
		expect(files.get("packages/ai/src/registry/engine/refresh.ts")).toEqual(["login-engine"]);
		expect(files.get("packages/ai/src/registry/build.ts")).toEqual(["login-engine-wired"]);
		expect(files.get("packages/coding-agent/src/cli-commands.ts")).toEqual(["login-command-registered"]);
	});

	test("the OAuth files MCP OAuth and the request path still use are not findings", () => {
		put("packages/ai/src/registry/oauth/callback-server.ts", "export {};\n");
		put("packages/ai/src/registry/oauth/kimi.ts", "export {};\n");
		put("packages/ai/src/registry/engine/common.ts", "export function loadLoginHook() {}\n");
		put("packages/ai/src/registry/hooks/env.ts", "export {};\n");
		expect(scan(root)).toEqual([]);
	});

	test("the CLI prints `<path>: <rule id>: <fix>` per finding and exits 1; a clean tree exits 0", () => {
		put("packages/ai/src/registry/oauth/acme.ts", "export {};\n");
		const bad = Bun.spawnSync(["bun", CHECK, root]);
		expect(bad.exitCode).toBe(1);
		const lines = bad.stdout.toString().trimEnd().split("\n");
		expect(lines).toHaveLength(1);
		expect(lines[0]).toMatch(/^packages\/ai\/src\/registry\/oauth\/acme\.ts: provider-oauth-flow: \S.+$/);

		fs.rmSync(path.join(root, "packages"), { recursive: true });
		const good = Bun.spawnSync(["bun", CHECK, root]);
		expect(good.exitCode).toBe(0);
		expect(good.stdout.toString()).toBe("");
	});
});
