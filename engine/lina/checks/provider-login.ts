#!/usr/bin/env bun
/**
 * LINA reaches models only through its gateway (base URL + key), so the engine carries no
 * model-provider sign-in path and stores no provider token (#98). The removal is cut at seams:
 * files that exist only to sign in are deleted, and shared upstream files keep upstream's text
 * apart from one small cut each. This check fails when an upstream merge brings a deleted login
 * file back, adds a new one beside them, or wires a login engine or login command in again.
 * Dead branches left in shared files are not findings: lina/test/no-provider-login.test.ts runs
 * the real engine and proves none of them can be reached.
 *
 *   bun lina/checks/provider-login.ts [root]      (run from engine/; root defaults to engine/)
 *
 * stdout: one line per finding, `<path relative to root>: <rule id>: <what to do>`.
 * Exit 1 when there is any finding, 0 when none.
 */
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath } from "node:url";

export interface Rule {
	id: string;
	/** What to do about a hit. Printed on the finding line. */
	why: string;
	/** Matches a file path relative to the scan root, forward slashes. */
	paths?: RegExp;
	/** Matches file text. */
	content?: RegExp;
}

export interface Finding {
	file: string;
	rule: string;
	why: string;
}

const DROP = "delete the file; LINA reaches models only through the gateway (base URL + key)";

/**
 * Files that stay in folders otherwise made of login code. Each is imported by a kept file:
 * shared OAuth machinery MCP OAuth runs on, or a provider helper the request path reads.
 */
const KEPT_OAUTH = [
	"anthropic",
	"anthropic-constants",
	"callback-server",
	"cursor",
	"device-code",
	"dpop",
	"index",
	"kimi",
	"muse-code",
	"native-scheme-callback",
	"openai-codex",
	"pkce",
	"types",
	"xai-oauth",
	"xiaomi",
];

export const RULES: readonly Rule[] = [
	{
		id: "provider-oauth-flow",
		why: `${DROP}; a provider sign-in or token refresh flow`,
		paths: new RegExp(`^packages/ai/src/registry/oauth/(?!(${KEPT_OAUTH.join("|")})\\.ts$)[^/]+\\.ts$`),
	},
	{
		id: "login-engine",
		why: `${DROP}; the registry builds no login or refresh`,
		paths: /^packages\/ai\/src\/registry\/(engine\/(?!common\.ts$)[^/]+|hooks\/(?!(env|index|types)\.ts$)[^/]+|api-key-validation)\.ts$/,
	},
	{
		id: "login-command",
		why: `${DROP}; no login or auth-broker command`,
		paths: /^packages\/coding-agent\/src\/(cli\/(login-cli|auth-broker-cli)|commands\/(login|auth-broker))\.ts$/,
	},
	{
		id: "login-engine-wired",
		why: "remove the call; buildProviderDefinition attaches no login or refresh (packages/ai/src/registry/build.ts)",
		content: /\b(createApiKeyLogin|createOAuthCodeLogin|createDeviceCodeLogin|createRefresh)\(/,
	},
	{
		id: "login-hook-table",
		why: "remove the table; the hook registry keeps only the env hooks (packages/ai/src/registry/hooks/index.ts)",
		content: /\b(API_KEY|OAUTH_CODE|DEVICE_CODE|CUSTOM)_(LOGIN|REFRESH|SIGN_OUT|HEADERS|VALUE|AFTER_EXCHANGE)_HOOKS\b/,
	},
	{
		id: "login-command-registered",
		why: "remove the entry; the CLI registers no login or auth-broker command (packages/coding-agent/src/cli-commands.ts)",
		content: /import\(["']\.\/commands\/(login|auth-broker)["']\)/,
	},
];

const SCAN_DIRS = ["packages"];
const SKIP_DIRS = new Set(["node_modules", "target", "dist", ".git"]);
const SCAN_EXT = new Set([".ts", ".tsx"]);

function* walk(dir: string): Generator<string> {
	let entries: fs.Dirent[];
	try {
		entries = fs.readdirSync(dir, { withFileTypes: true });
	} catch {
		return;
	}
	for (const entry of entries) {
		if (SKIP_DIRS.has(entry.name)) continue;
		const abs = path.join(dir, entry.name);
		if (entry.isDirectory()) yield* walk(abs);
		else if (entry.isFile() && SCAN_EXT.has(path.extname(entry.name))) yield abs;
	}
}

const ENGINE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

/** Findings for `root` (an engine/ directory), one per file and rule, sorted. */
export function scan(root: string = ENGINE): Finding[] {
	const findings: Finding[] = [];
	for (const top of SCAN_DIRS) {
		for (const abs of walk(path.join(root, top))) {
			const rel = path.relative(root, abs).split(path.sep).join("/");
			let text: string | undefined;
			for (const rule of RULES) {
				let hit = rule.paths?.test(rel) ?? false;
				if (!hit && rule.content) {
					text ??= fs.readFileSync(abs, "utf8");
					hit = rule.content.test(text);
				}
				if (hit) findings.push({ file: rel, rule: rule.id, why: rule.why });
			}
		}
	}
	return findings.sort((a, b) => (a.file + a.rule < b.file + b.rule ? -1 : 1));
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
	const found = scan(process.argv[2] ? path.resolve(process.argv[2]) : undefined);
	for (const f of found) console.log(`${f.file}: ${f.rule}: ${f.why}`);
	process.exit(found.length > 0 ? 1 : 0);
}
