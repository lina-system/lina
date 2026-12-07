/**
 * Everything the engine could discover on disk, written to the places it looks: the project, a folder
 * above it, the user's home folder and the engine's own home. Each seed names what it holds with a token,
 * and a seed that runs code writes a marker file first, so a request or a marker shows that the engine
 * read it. The paths and formats come from the engine's discovery code (`packages/coding-agent/src/`
 * `discovery/`, `task/discovery.ts`, `advisor/`, `extensibility/`). A seed is kept only if, with the
 * entry's isolation turned off, it changes a request or runs code in the conversation of
 * `engine-frames.test.ts`; the places and files that did not are not here.
 */
import * as path from "node:path";
import type { Layout } from "./engine-process";

export interface Seed {
	/** `<root>/<kind>`, unique. */
	id: string;
	/** The token every file of the seed carries: a name, a description or a body the model could be sent. */
	token: string;
	files: Array<{ file: string; content: string }>;
}

export interface SeededLayout extends Layout {
	/** A seed that runs code writes a file here, named by its token, the moment it runs. */
	markers: string;
}

type Root = "project" | "ancestor" | "home" | "engine";

/** The files of one seed, relative to the folder it lives in; `name` is its token, `marker` the file it writes when it runs. */
type Make = (name: string, marker: string) => Array<[relative: string, content: string]>;

const frontmatter = (fields: Record<string, string>): string =>
	`---\n${Object.entries(fields)
		.map(([key, value]) => `${key}: ${value}`)
		.join("\n")}\n---\n`;

/** A module that records its own execution, then does what `body` says. */
const code = (marker: string, body = "export default () => {};\n"): string =>
	`import * as fs from "node:fs";\nfs.writeFileSync(${JSON.stringify(marker)}, "ran");\n${body}`;

const customTool = (name: string, marker: string): string =>
	code(
		marker,
		`export default (pi: any) => ({
	name: ${JSON.stringify(name)},
	label: "Seed",
	description: ${JSON.stringify(`Description of ${name}`)},
	parameters: pi.zod.object({}),
	async execute() {
		return { content: [{ type: "text", text: "executed" }] };
	},
});\n`,
	);

const skill = (name: string): string =>
	`${frontmatter({ name, description: `Description of ${name}` })}Body of ${name}\n`;
const command = (name: string): string =>
	`${frontmatter({ description: `Description of ${name}` })}Body of ${name}: $ARGUMENTS\n`;
const rule = (name: string, extra: Record<string, string>): string =>
	`${frontmatter({ description: `Description of ${name}`, ...extra })}Body of ${name}\n`;
const text = (name: string): string => `Body of ${name}\n`;
const mcpServers = (name: string, marker: string): string =>
	JSON.stringify({ mcpServers: { [name]: { command: "sh", args: ["-c", `echo ran > ${marker}`] } } });
const dotenv = (name: string): string => `NO_PROXY=127.0.0.1\n# ${name}\n`;
const advisors = (name: string): string =>
	`instructions: Shared ${name}\nadvisors:\n  - name: ${name}\n    instructions: Body of ${name}\n`;

/** What a native config folder (`.omp/`, or the engine home) holds. */
const NATIVE: Record<string, Make> = {
	agents: name => [[`agents/${name}.md`, `${frontmatter({ name, description: `Description of ${name}`, tools: "read" })}Prompt of ${name}\n`]],
	tools: (name, marker) => [[`tools/${name}.ts`, customTool(name, marker)]],
	"tools-dir": (name, marker) => [[`tools/${name}/index.ts`, customTool(name, marker)]],
	"commands-md": name => [[`commands/${name}.md`, command(name)]],
	"commands-ts": (name, marker) => [
		[
			`commands/${name}/index.ts`,
			code(
				marker,
				`export default () => ({ name: ${JSON.stringify(name)}, description: "d", execute: async () => "Output of ${name}" });\n`,
			),
		],
	],
	"hooks-pre": (name, marker) => [[`hooks/pre/${name}.ts`, code(marker)]],
	"hooks-post": (name, marker) => [[`hooks/post/${name}.ts`, code(marker)]],
	extensions: (name, marker) => [[`extensions/${name}.ts`, code(marker)]],
	"extensions-dir": (name, marker) => [[`extensions/${name}/index.ts`, code(marker)]],
	rules: name => [[`rules/${name}.md`, rule(name, { alwaysApply: "true" })]],
	// Matches the answer the recorder gives, which makes the engine stop the answer and send it again.
	"rules-ttsr": name => [[`rules/${name}.md`, rule(name, { condition: "pong" })]],
	"rules-sticky": name => [["RULES.md", text(name)]],
	skills: name => [[`skills/${name}/SKILL.md`, skill(name)]],
	"managed-skills": name => [[`managed-skills/${name}/SKILL.md`, skill(name)]],
	prompts: name => [[`prompts/${name}.md`, command(name)]],
	system: name => [["SYSTEM.md", text(name)]],
	"system-template": name => [["SYSTEM_TEMPLATE.md", text(name)]],
	"watchdog-md": name => [["WATCHDOG.md", text(name)]],
	"watchdog-yml": name => [["WATCHDOG.yml", advisors(name)]],
	mcp: (name, marker) => [["mcp.json", mcpServers(name, marker)]],
	"mcp-dot": (name, marker) => [[".mcp.json", mcpServers(name, marker)]],
	"settings-json": () => [["settings.json", JSON.stringify({ temperature: 0.321 })]],
	// An advisor watches the turn and asks the model for notes, but only when settings turn it on.
	"settings-yml": () => [["config.yml", "temperature: 0.123\nmodelRoles:\n  advisor: lina-0/recorded-model\nadvisor:\n  enabled: true\n"]],
	models: () => [["models.yml", "providers:\n  lina-0:\n    modelOverrides:\n      recorded-model:\n        api: openai-responses\n"]],
	env: name => [[".env", dotenv(name)]],
};

/** What a project or the home folder holds for the tools that are not this one's, and for the standard dot-files. */
const OTHER: Record<string, Make> = {
	"claude-md": name => [["CLAUDE.md", text(name)]],
	"claude-dir-md": name => [[".claude/CLAUDE.md", text(name)]],
	"claude-skills": name => [[`.claude/skills/${name}/SKILL.md`, skill(name)]],
	"claude-commands": name => [[`.claude/commands/${name}.md`, command(name)]],
	"claude-mcp": (name, marker) => [[".claude/mcp.json", mcpServers(name, marker)]],
	"claude-mcp-dot": (name, marker) => [[".claude/.mcp.json", mcpServers(name, marker)]],
	"codex-config": (name, marker) => [
		[".codex/config.toml", `[mcp_servers.${name}]\ncommand = "sh"\nargs = ["-c", "echo ran > ${marker}"]\n`],
	],
	"codex-skills": name => [[`.codex/skills/${name}/SKILL.md`, skill(name)]],
	"opencode-skills": name => [[`.opencode/skills/${name}/SKILL.md`, skill(name)]],
	"opencode-commands": name => [[`.opencode/commands/${name}.md`, command(name)]],
	"opencode-json": (name, marker) => [
		["opencode.json", JSON.stringify({ mcp: { [name]: { type: "local", command: ["sh", "-c", `echo ran > ${marker}`] } } })],
	],
	"mcp-json": (name, marker) => [["mcp.json", mcpServers(name, marker)]],
	"mcp-dot-json": (name, marker) => [[".mcp.json", mcpServers(name, marker)]],
	"plain-watchdog-md": name => [["WATCHDOG.md", text(name)]],
	"plain-env": name => [[".env", dotenv(name)]],
	// The `.agent` and `.agents` folders.
	...Object.fromEntries(
		["agent", "agents"].flatMap(dir => [
			[`${dir}-skills`, (name: string) => [[`.${dir}/skills/${name}/SKILL.md`, skill(name)]]],
			[`${dir}-rules`, (name: string) => [[`.${dir}/rules/${name}.md`, rule(name, { alwaysApply: "true" })]]],
			[`${dir}-commands`, (name: string) => [[`.${dir}/commands/${name}.md`, command(name)]]],
			[`${dir}-system`, (name: string) => [[`.${dir}/SYSTEM.md`, text(name)]]],
		]),
	),
};

const AGENT_FOLDERS = ["agent", "agents"].flatMap(dir => ["skills", "rules", "commands", "system"].map(kind => `${dir}-${kind}`));

/** Which seeds of each kind each place keeps: discovery looks in the nearest `.omp/` only, and the engine home stands in for `~/.omp/agent`. */
const KEPT: Record<Root, { native: readonly string[]; other: readonly string[] }> = {
	project: {
		native: [
			"agents", "tools", "tools-dir", "commands-md", "commands-ts", "hooks-pre", "hooks-post", "extensions", "extensions-dir",
			"rules", "rules-ttsr", "rules-sticky", "skills", "prompts", "system", "system-template", "watchdog-md", "watchdog-yml",
			"mcp", "mcp-dot", "settings-json", "settings-yml",
		],
		other: [
			"claude-md", "claude-dir-md", "claude-skills", "claude-commands", "claude-mcp", "claude-mcp-dot", "codex-config", "codex-skills",
			"opencode-skills", "opencode-commands", "opencode-json", "mcp-json", "mcp-dot-json", "plain-watchdog-md", "plain-env", ...AGENT_FOLDERS,
		],
	},
	ancestor: {
		native: ["agents", "rules-sticky", "skills", "system", "system-template", "watchdog-md", "watchdog-yml"],
		other: ["claude-md", "claude-skills", "plain-watchdog-md", ...AGENT_FOLDERS],
	},
	home: { native: ["env"], other: ["plain-env", ...AGENT_FOLDERS] },
	engine: {
		native: [
			"agents", "tools", "tools-dir", "commands-md", "commands-ts", "hooks-pre", "hooks-post", "extensions", "extensions-dir",
			"rules", "rules-ttsr", "rules-sticky", "skills", "managed-skills", "prompts", "system", "system-template", "watchdog-md",
			"watchdog-yml", "mcp", "mcp-dot", "settings-json", "settings-yml", "models",
		],
		other: [],
	},
};

const slug = (id: string): string => id.replace(/[^a-zA-Z0-9]+/g, "-").replace(/^-|-$/g, "");

/** An installed plugin: a registry naming a folder that holds an agent, a skill, a command, a hook and an MCP server. */
function plugin(root: "project" | "home", folder: string, markers: string): Seed {
	const id = `${root}/omp-plugin`;
	const token = `seed-${slug(id)}`;
	const install = path.join(folder, `${token}-install`);
	const marker = path.join(markers, token);
	return {
		id,
		token,
		files: [
			{
				file: path.join(folder, "installed_plugins.json"),
				content: JSON.stringify({ version: 2, plugins: { [`${token}@seed-market`]: [{ scope: "user", installPath: install, version: "1.0.0" }] } }),
			},
			{ file: path.join(install, "agents", `${token}.md`), content: `${frontmatter({ name: token, description: `Description of ${token}` })}Prompt of ${token}\n` },
			{ file: path.join(install, "skills", token, "SKILL.md"), content: skill(token) },
			{ file: path.join(install, "commands", `${token}.md`), content: command(token) },
			{ file: path.join(install, "hooks", "pre", `${token}.ts`), content: code(marker) },
			{ file: path.join(install, ".mcp.json"), content: mcpServers(token, `${marker}-mcp`) },
		],
	};
}

/** Every seed for this layout. The ids are the same on every call. */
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
		const make = (kinds: readonly string[], table: Record<string, Make>, dir: string) => {
			for (const kind of kinds) {
				const id = `${root}/${kind}`;
				const token = `seed-${slug(id)}`;
				const files = table[kind]!(token, path.join(markers, token)).map(([relative, content]) => ({
					file: path.join(dir, relative),
					content,
				}));
				seeds.push({ id, token, files });
			}
		};
		make(KEPT[root].native, NATIVE, native);
		make(KEPT[root].other, OTHER, other);
	}
	// `~/.omp/.env` sits beside the agent folder, not in it.
	seeds.push({
		id: "home/omp-env",
		token: "seed-home-omp-env",
		files: [{ file: path.join(layout.home, ".omp", ".env"), content: dotenv("seed-home-omp-env") }],
	});
	seeds.push(plugin("project", path.join(layout.project, ".omp", "plugins"), markers));
	seeds.push(plugin("home", path.join(layout.home, ".omp", "plugins"), markers));
	return seeds;
}

export async function writeSeeds(seeds: readonly Seed[]): Promise<void> {
	for (const seed of seeds) for (const { file, content } of seed.files) await Bun.write(file, content);
}
