/** Local HTTP/CONNECT proxy that records outbound traffic and forwards model calls to `lina-mock-magpie`. */
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as path from "node:path";
import { readLines } from "@lina-agent-runtime/utils/stream";

export interface RecordedRequest { method: string; url: string; host: string | undefined; id?: string; by?: string }
interface ScriptedCall { name: string; arguments: Record<string, unknown> }
export type ScriptedReply =
	| { text: string; promptTokens?: number; usage?: Record<string, unknown>; named?: string }
	| { toolCall: ScriptedCall }
	| { parts: Array<{ text: string } | { toolCall: ScriptedCall }>; promptTokens?: number }
	| { neverEnds: string }
	| { cut: true }
	| { status: number; body: string; headers?: Record<string, string> };
export interface ChatMessage { role: string; content: unknown; [key: string]: unknown }
export interface ChatBody { model: string; messages: ChatMessage[]; tools?: Array<{ function: { name: string } }>; [key: string]: unknown }
export interface Recorder {
	readonly port: number; readonly origin: string; readonly requests: RecordedRequest[]; readonly chatBodies: ChatBody[];
	readonly connections: () => number;
	script(...replies: ScriptedReply[]): void;
	scriptOnlyFor(prompt: string): void;
	otherwise(choose: (body: ChatBody) => ScriptedReply | undefined): void;
	reset(): void;
	close(): Promise<void>;
}

const USAGE = { prompt_tokens: 11, completion_tokens: 3, total_tokens: 14 };
const MOCK = process.env.LINA_MOCK_MAGPIE ?? path.join(import.meta.dir, "..", "..", "..", "target", "debug", "lina-mock-magpie");

async function startModel(): Promise<{ child: Bun.Subprocess; origin: string }> {
	if (!(await Bun.file(MOCK).exists())) throw new Error(`no scripted model at ${MOCK}: run \`cargo build -p lina-mock-magpie\` or set LINA_MOCK_MAGPIE`);
	const child = Bun.spawn([MOCK, "--play"], { stdin: "pipe", stdout: "pipe", stderr: "inherit" });
	let said = "";
	for await (const line of readLines(child.stdout)) { said = new TextDecoder().decode(line); break; }
	const origin = /^lina-mock-magpie: listening on (http:\/\/[^/\s]+)\/v1$/.exec(said)?.[1];
	if (!origin) { child.kill(); throw new Error(`the scripted model did not start: ${JSON.stringify(said)}`); }
	return { child, origin };
}

function step(reply: ScriptedReply | undefined): unknown {
	if (reply === undefined) return step({ text: "pong" });
	if ("status" in reply) return { refuse: { status: reply.status, body: reply.body, headers: reply.headers ?? {} } };
	if ("cut" in reply) return "cut";
	if ("neverEnds" in reply) return { hold: [reply.neverEnds] };
	const counted = "promptTokens" in reply && reply.promptTokens !== undefined
		? { ...USAGE, prompt_tokens: reply.promptTokens, total_tokens: reply.promptTokens + USAGE.completion_tokens }
		: USAGE;
	const usage = "usage" in reply && reply.usage !== undefined ? reply.usage : counted;
	const parts = "parts" in reply ? reply.parts : [reply];
	const named = "named" in reply && reply.named !== undefined ? { model: reply.named } : {};
	return { parts: { usage, ...named, parts: parts.map(p => ("text" in p ? { text: p.text } : { call: p.toolCall })) } };
}

export async function startRecorder(): Promise<Recorder> {
	const model = await startModel();
	const requests: RecordedRequest[] = [], chatBodies: ChatBody[] = [], scripted: ScriptedReply[] = [];
	let scriptedPrompt: string | undefined;
	let unscripted: ((body: ChatBody) => ScriptedReply | undefined) | undefined;
	let connections = 0;

	const server = http.createServer((req, res) => {
		const url = req.url ?? "";
		const id = req.headers["x-lina-request"], by = req.headers["x-lina-request-by"];
		requests.push({ method: req.method ?? "", url, host: req.headers.host, ...(typeof id === "string" && { id }), ...(typeof by === "string" && { by }) });
		const modelPost = req.method === "POST" && (url.endsWith("/chat/completions") || url.endsWith("/v1/messages") || url.endsWith("/responses"));
		if (!modelPost) { req.resume(); res.writeHead(404).end(); return; }
		const body: Buffer[] = [];
		req.on("data", part => body.push(part));
		req.on("end", async () => {
			const parsed = JSON.parse(Buffer.concat(body).toString("utf8")) as ChatBody;
			chatBodies.push(parsed);
			const queued = scriptedPrompt === undefined || parsed.messages[0]?.content === scriptedPrompt ? scripted.shift() : undefined;
			const reply = queued ?? unscripted?.(parsed);
			const gone = new AbortController();
			res.on("close", () => gone.abort());
			try {
				const played = await fetch(`${model.origin}${new URL(url, model.origin).pathname}`, {
					method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(step(reply)), signal: gone.signal,
				});
				const headers: Record<string, string> = {};
				played.headers.forEach((v, k) => { if (k !== "connection" && k !== "content-length") headers[k] = v; });
				res.writeHead(played.status, headers);
				for await (const chunk of played.body ?? []) res.write(chunk);
				res.end();
			} catch { res.destroy(); }
		});
	});
	server.on("connection", () => { connections++; });
	server.on("connect", (req, socket) => { requests.push({ method: "CONNECT", url: req.url ?? "", host: req.headers.host }); socket.destroy(); });
	await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
	const port = (server.address() as AddressInfo).port;
	return {
		port, origin: `http://127.0.0.1:${port}`, requests, chatBodies, connections: () => connections,
		script: (...replies) => void scripted.push(...replies),
		scriptOnlyFor: prompt => { scriptedPrompt = prompt; },
		otherwise: choose => { unscripted = choose; },
		reset: () => { scriptedPrompt = undefined; unscripted = undefined; requests.length = 0; chatBodies.length = 0; scripted.length = 0; },
		close: () => new Promise<void>(resolve => { server.closeAllConnections(); model.child.kill(); server.close(() => resolve()); }),
	};
}

const BASE_URL_VARIABLES =
	"OLLAMA_HOST OLLAMA_BASE_URL LLAMA_CPP_BASE_URL LM_STUDIO_BASE_URL LITELLM_BASE_URL MODAL_BASE_URL TYPESAFE_BASE_URL SAKANA_BASE_URL OTARI_BASE_URL MOONSHOT_BASE_URL FUGU_BASE_URL BIFROST_BASE_URL AIAND_BASE_URL FIRECRAWL_BASE_URL FIRECRAWL_API_URL PI_GRAMMARS_URL ANTHROPIC_BASE_URL OPENAI_BASE_URL GOOGLE_GEMINI_BASE_URL OPENROUTER_BASE_URL npm_config_registry".split(" ");
export const SETTLE_MS = 10_000;

export function outboundAtRecorder(recorder: Recorder): Record<string, string> {
	const env: Record<string, string> = {
		HTTP_PROXY: recorder.origin, HTTPS_PROXY: recorder.origin, ALL_PROXY: recorder.origin,
		http_proxy: recorder.origin, https_proxy: recorder.origin, all_proxy: recorder.origin, NO_PROXY: "", no_proxy: "",
	};
	for (const name of BASE_URL_VARIABLES) env[name] = recorder.origin;
	return env;
}
