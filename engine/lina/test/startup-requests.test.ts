/**
 * LINA's engine sends nothing to the outside until a model call. Every outbound address (proxy
 * variables, provider base URL variables, the gateway provider) points at a local recorder; a headless
 * engine that opens a session must leave the recorder with no request and no connection.
 *
 * The wait before asserting is 10 s. The startup work these tests guard against (catalogue fetch,
 * provider list reads, connection prewarm, marketplace and update checks) is scheduled within the first
 * second or two of a session; 10 s is several times that on a loaded CI host and still short.
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { RpcClient } from "../../packages/coding-agent/src/modes/rpc/rpc-client";
import { type Recorder, startRecorder } from "./recorder";

const CLI = path.join(import.meta.dir, "..", "..", "packages", "coding-agent", "src", "cli.ts");
const SETTLE_MS = 10_000;

/** Provider base URL variables the engine reads. Unknown ones are covered by the proxy variables. */
const BASE_URL_VARIABLES = [
	"OLLAMA_HOST",
	"OLLAMA_BASE_URL",
	"LLAMA_CPP_BASE_URL",
	"LM_STUDIO_BASE_URL",
	"LITELLM_BASE_URL",
	"MODAL_BASE_URL",
	"TYPESAFE_BASE_URL",
	"SAKANA_BASE_URL",
	"OTARI_BASE_URL",
	"MOONSHOT_BASE_URL",
	"FUGU_BASE_URL",
	"BIFROST_BASE_URL",
	"AIAND_BASE_URL",
	"FIRECRAWL_BASE_URL",
	"FIRECRAWL_API_URL",
	"PI_GRAMMARS_URL",
	"ANTHROPIC_BASE_URL",
	"OPENAI_BASE_URL",
	"GOOGLE_GEMINI_BASE_URL",
	"OPENROUTER_BASE_URL",
	"npm_config_registry",
];

let recorder: Recorder;
let root: string;

beforeAll(async () => {
	recorder = await startRecorder();
});

afterAll(async () => {
	await recorder.close();
});

/** A fresh home and agent directory whose only provider is a gateway at the recorder. */
async function freshEnvironment(): Promise<{ env: Record<string, string>; project: string; agentDir: string }> {
	root = await fs.mkdtemp(path.join(os.tmpdir(), "lina-startup-"));
	const agentDir = path.join(root, "agent");
	const project = path.join(root, "project");
	await fs.mkdir(agentDir, { recursive: true });
	await fs.mkdir(project, { recursive: true });
	await Bun.write(
		path.join(agentDir, "models.yml"),
		[
			"providers:",
			"  recorded:",
			`    baseUrl: ${recorder.origin}/v1`,
			"    auth: none",
			"    api: openai-completions",
			"    models:",
			"      - id: recorded-model",
			"        name: Recorded Model",
			"        reasoning: false",
			"",
		].join("\n"),
	);
	const env: Record<string, string> = {
		PATH: process.env.PATH ?? "",
		HOME: root,
		XDG_CONFIG_HOME: path.join(root, "xdg-config"),
		XDG_DATA_HOME: path.join(root, "xdg-data"),
		XDG_CACHE_HOME: path.join(root, "xdg-cache"),
		PI_CODING_AGENT_DIR: agentDir,
		HTTP_PROXY: recorder.origin,
		HTTPS_PROXY: recorder.origin,
		ALL_PROXY: recorder.origin,
		http_proxy: recorder.origin,
		https_proxy: recorder.origin,
		all_proxy: recorder.origin,
		NO_PROXY: "",
		no_proxy: "",
	};
	for (const name of BASE_URL_VARIABLES) env[name] = recorder.origin;
	return { env, project, agentDir };
}

function describeSeen(): string {
	return JSON.stringify({ requests: recorder.requests, connections: recorder.connections() }, null, 2);
}

describe("engine startup is silent", () => {
	test("rpc: a session open sends no request and opens no connection", async () => {
		const { env, project } = await freshEnvironment();
		recorder.requests.length = 0;
		const connectionsBefore = recorder.connections();
		const client = new RpcClient({
			cwd: project,
			provider: "recorded",
			model: "recorded-model",
			spawn: args => {
				const child = Bun.spawn(["bun", CLI, ...args], {
					cwd: project,
					env,
					stdin: "pipe",
					stdout: "pipe",
					stderr: "pipe",
				});
				let stderr = "";
				void (async () => {
					for await (const chunk of child.stderr) stderr += new TextDecoder().decode(chunk);
				})();
				return {
					stdin: { write: data => child.stdin.write(data) },
					stdout: child.stdout,
					peekStderr: () => stderr,
					kill: () => child.kill(),
					exited: child.exited,
				};
			},
		});
		try {
			await client.start();
			expect((await client.getState()).model).toMatchObject({ id: "recorded-model" });
			await client.newSession();
			await Bun.sleep(SETTLE_MS);
		} finally {
			await client.stop();
		}
		expect(recorder.requests, describeSeen()).toEqual([]);
		expect(recorder.connections() - connectionsBefore, describeSeen()).toBe(0);
	}, 60_000);

	test("rpc: the recorder does see the model call (the wiring is live)", async () => {
		const { env, project } = await freshEnvironment();
		recorder.requests.length = 0;
		const client = new RpcClient({
			cwd: project,
			provider: "recorded",
			model: "recorded-model",
			env,
			command: ["bun", CLI],
		});
		try {
			await client.start();
			await client.promptAndWait("ping", undefined, 30_000);
		} finally {
			await client.stop();
		}
		expect(recorder.requests.some(r => r.method === "POST" && r.url.endsWith("/chat/completions"))).toBe(true);
	}, 90_000);

	test("print: the model call is the only request", async () => {
		const { env, project } = await freshEnvironment();
		recorder.requests.length = 0;
		const child = Bun.spawn(["bun", CLI, "-p", "ping", "--model", "recorded/recorded-model"], {
			cwd: project,
			env,
			stdin: "ignore",
			stdout: "pipe",
			stderr: "pipe",
		});
		const [stdout, stderr, code] = await Promise.all([
			new Response(child.stdout).text(),
			new Response(child.stderr).text(),
			child.exited,
		]);
		expect(code, `${stdout}\n${stderr}`).toBe(0);
		expect(recorder.requests.length, describeSeen()).toBeGreaterThan(0);
		for (const request of recorder.requests) {
			expect(`${request.method} ${request.url}`, describeSeen()).toMatch(/^POST .*\/chat\/completions$/);
		}
	}, 90_000);
});
