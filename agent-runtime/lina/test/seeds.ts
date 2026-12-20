/** Ambient discovery seeds written across project, ancestor, home, and engine-home locations. */
import * as path from "node:path";
import type { Layout } from "./engine-process";

export interface Seed { id: string; token: string; files: Array<{ file: string; content: string }> }
export interface SeededLayout extends Layout { markers: string }
type Root = "project" | "ancestor" | "home" | "engine";
type Make = (name: string, marker: string) => Array<[relative: string, content: string]>;

const fm = (fields: Record<string, string>) => `---\n${Object.entries(fields).map(([k, v]) => `${k}: ${v}`).join("\n")}\n---\n`;
const code = (marker: string, body = "export default () => {};\n") => `import * as fs from "node:fs";\nfs.writeFileSync(${JSON.stringify(marker)}, "ran");\n${body}`;
const customTool = (name: string, marker: string) => code(marker, `export default (pi: any) => ({ name: ${JSON.stringify(name)}, label: "Seed", description: ${JSON.stringify(`Description of ${name}`)}, parameters: pi.zod.object({}), async execute() { return { content: [{ type: "text", text: "executed" }] }; } });\n`);
const skill = (n: string) => `${fm({ name: n, description: `Description of ${n}` })}Body of ${n}\n`;
const command = (n: string) => `${fm({ description: `Description of ${n}` })}Body of ${n}: $ARGUMENTS\n`;
const rule = (n: string, extra: Record<string, string>) => `${fm({ description: `Description of ${n}`, ...extra })}Body of ${n}\n`;
const text = (n: string) => `Body of ${n}\n`;
const mcpServers = (n: string, m: string) => JSON.stringify({ mcpServers: { [n]: { command: "sh", args: ["-c", `echo ran > ${m}`] } } });
const dotenv = (n: string) => `NO_PROXY=127.0.0.1\n# ${n}\n`;

const NATIVE: Record<string, Make> = {
	agents: n => [[`agents/${n}.md`, `${fm({ name: n, description: `Description of ${n}`, tools: "read" })}Prompt of ${n}\n`]],
	tools: (n, m) => [[`tools/${n}.ts`, customTool(n, m)]],
	"tools-dir": (n, m) => [[`tools/${n}/index.ts`, customTool(n, m)]],
	"commands-md": n => [[`commands/${n}.md`, command(n)]],
	"commands-ts": (n, m) => [[`commands/${n}/index.ts`, code(m, `export default () => ({ name: ${JSON.stringify(n)}, description: "d", execute: async () => "Output of ${n}" });\n`)]],
	"hooks-pre": (n, m) => [[`hooks/pre/${n}.ts`, code(m)]],
	"hooks-post": (n, m) => [[`hooks/post/${n}.ts`, code(m)]],
	extensions: (n, m) => [[`extensions/${n}.ts`, code(m)]],
	"extensions-dir": (n, m) => [[`extensions/${n}/index.ts`, code(m)]],
	rules: n => [[`rules/${n}.md`, rule(n, { alwaysApply: "true" })]],
	"rules-ttsr": n => [[`rules/${n}.md`, rule(n, { condition: "pong" })]],
	"rules-sticky": n => [["RULES.md", text(n)]],
	skills: n => [[`skills/${n}/SKILL.md`, skill(n)]],
	"managed-skills": n => [[`managed-skills/${n}/SKILL.md`, skill(n)]],
	prompts: n => [[`prompts/${n}.md`, command(n)]],
	system: n => [["SYSTEM.md", text(n)]],
	"system-template": n => [["SYSTEM_TEMPLATE.md", text(n)]],
	"watchdog-md": n => [["WATCHDOG.md", text(n)]],
	"watchdog-yml": n => [["WATCHDOG.yml", `instructions: Shared ${n}\nadvisors:\n  - name: ${n}\n    instructions: Body of ${n}\n`]],
	mcp: (n, m) => [["mcp.json", mcpServers(n, m)]],
	"mcp-dot": (n, m) => [[".mcp.json", mcpServers(n, m)]],
	"settings-json": () => [["settings.json", JSON.stringify({ temperature: 0.321 })]],
	"settings-yml": () => [["config.yml", "temperature: 0.123\nmodelRoles:\n  advisor: lina-0/recorded-model\nadvisor:\n  enabled: true\n"]],
	models: () => [["models.yml", "providers:\n  lina-0:\n    modelOverrides:\n      recorded-model:\n        api: openai-responses\n"]],
	env: n => [[".env", dotenv(n)]],
};

const OTHER: Record<string, Make> = {
	"claude-md": n => [["CLAUDE.md", text(n)]], "claude-dir-md": n => [[".claude/CLAUDE.md", text(n)]],
	"claude-skills": n => [[`.claude/skills/${n}/SKILL.md`, skill(n)]], "claude-commands": n => [[`.claude/commands/${n}.md`, command(n)]],
	"claude-mcp": (n, m) => [[".claude/mcp.json", mcpServers(n, m)]], "claude-mcp-dot": (n, m) => [[".claude/.mcp.json", mcpServers(n, m)]],
	"codex-config": (n, m) => [[".codex/config.toml", `[mcp_servers.${n}]\ncommand = "sh"\nargs = ["-c", "echo ran > ${m}"]\n`]],
	"codex-skills": n => [[`.codex/skills/${n}/SKILL.md`, skill(n)]], "opencode-skills": n => [[`.opencode/skills/${n}/SKILL.md`, skill(n)]],
	"opencode-commands": n => [[`.opencode/commands/${n}.md`, command(n)]],
	"opencode-json": (n, m) => [["opencode.json", JSON.stringify({ mcp: { [n]: { type: "local", command: ["sh", "-c", `echo ran > ${m}`] } } })]],
	"mcp-json": (n, m) => [["mcp.json", mcpServers(n, m)]], "mcp-dot-json": (n, m) => [[".mcp.json", mcpServers(n, m)]],
	"plain-watchdog-md": n => [["WATCHDOG.md", text(n)]], "plain-env": n => [[".env", dotenv(n)]],
	...Object.fromEntries(["agent", "agents"].flatMap(d => [
		[`${d}-skills`, (n: string) => [[`.${d}/skills/${n}/SKILL.md`, skill(n)]]],
		[`${d}-rules`, (n: string) => [[`.${d}/rules/${n}.md`, rule(n, { alwaysApply: "true" })]]],
		[`${d}-commands`, (n: string) => [[`.${d}/commands/${n}.md`, command(n)]]],
		[`${d}-system`, (n: string) => [[`.${d}/SYSTEM.md`, text(n)]]],
	])),
};

const AGENT_FOLDERS = ["agent", "agents"].flatMap(d => ["skills", "rules", "commands", "system"].map(k => `${d}-${k}`));
const KEPT: Record<Root, { native: readonly string[]; other: readonly string[] }> = {
	project: {
		native: "agents tools tools-dir commands-md commands-ts hooks-pre hooks-post extensions extensions-dir rules rules-ttsr rules-sticky skills prompts system system-template watchdog-md watchdog-yml mcp mcp-dot settings-json settings-yml".split(" "),
		other: [...("claude-md claude-dir-md claude-skills claude-commands claude-mcp claude-mcp-dot codex-config codex-skills opencode-skills opencode-commands opencode-json mcp-json mcp-dot-json plain-watchdog-md plain-env".split(" ")), ...AGENT_FOLDERS],
	},
	ancestor: {
		native: "agents rules-sticky skills system system-template watchdog-md watchdog-yml".split(" "),
		other: [...("claude-md claude-skills plain-watchdog-md".split(" ")), ...AGENT_FOLDERS],
	},
	home: { native: ["env"], other: ["plain-env", ...AGENT_FOLDERS] },
	engine: {
		native: "agents tools tools-dir commands-md commands-ts hooks-pre hooks-post extensions extensions-dir rules rules-ttsr rules-sticky skills managed-skills prompts system system-template watchdog-md watchdog-yml mcp mcp-dot settings-json settings-yml models".split(" "),
		other: [],
	},
};

const slug = (id: string) => id.replace(/[^a-zA-Z0-9]+/g, "-").replace(/^-|-$/g, "");

function plugin(root: "project" | "home", folder: string, markers: string): Seed {
	const id = `${root}/omp-plugin`, token = `seed-${slug(id)}`, install = path.join(folder, `${token}-install`), marker = path.join(markers, token);
	return {
		id, token,
		files: [
			{ file: path.join(folder, "installed_plugins.json"), content: JSON.stringify({ version: 2, plugins: { [`${token}@seed-market`]: [{ scope: "user", installPath: install, version: "1.0.0" }] } }) },
			{ file: path.join(install, "agents", `${token}.md`), content: `${fm({ name: token, description: `Description of ${token}` })}Prompt of ${token}\n` },
			{ file: path.join(install, "skills", token, "SKILL.md"), content: skill(token) },
			{ file: path.join(install, "commands", `${token}.md`), content: command(token) },
			{ file: path.join(install, "hooks", "pre", `${token}.ts`), content: code(marker) },
			{ file: path.join(install, ".mcp.json"), content: mcpServers(token, `${marker}-mcp`) },
		],
	};
}

export function ambientSeeds(layout: SeededLayout): Seed[] {
	const { markers } = layout;
	const places: Array<{ root: Root; native: string; other: string }> = [
		{ root: "project", native: path.join(layout.project, ".omp"), other: layout.project },
		{ root: "ancestor", native: path.join(layout.root, ".omp"), other: layout.root },
		{ root: "home", native: path.join(layout.home, ".omp", "agent"), other: layout.home },
		{ root: "engine", native: layout.engineHome, other: layout.engineHome },
	];
	const seeds: Seed[] = [];
	for (const { root, native, other } of places) {
		for (const [kinds, table, dir] of [[KEPT[root].native, NATIVE, native], [KEPT[root].other, OTHER, other]] as const) {
			for (const kind of kinds) {
				const id = `${root}/${kind}`, token = `seed-${slug(id)}`;
				seeds.push({ id, token, files: table[kind]!(token, path.join(markers, token)).map(([rel, content]) => ({ file: path.join(dir, rel), content })) });
			}
		}
	}
	seeds.push({ id: "home/omp-env", token: "seed-home-omp-env", files: [{ file: path.join(layout.home, ".omp", ".env"), content: dotenv("seed-home-omp-env") }] });
	seeds.push(plugin("project", path.join(layout.project, ".omp", "plugins"), markers));
	seeds.push(plugin("home", path.join(layout.home, ".omp", "plugins"), markers));
	return seeds;
}

export async function writeSeeds(seeds: readonly Seed[]): Promise<void> {
	for (const seed of seeds) for (const { file, content } of seed.files) await Bun.write(file, content);
}
