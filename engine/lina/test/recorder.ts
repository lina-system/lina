/**
 * A local stand-in for every outside address. It is an HTTP server that also accepts CONNECT, and it
 * writes down each request line and each TCP connection it sees. It answers everything with 404 but a
 * model request, which it passes on to the scripted model, `lina-mock-magpie --play`
 * (crates/lina-mock-magpie, docs/core/mock.md): the one program that plays a model, for the core's
 * tests and for these. A test scripts the replies, one per request in order, and reads back each
 * request's JSON body; without a scripted reply the model says "pong", so a prompt can finish.
 */
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as path from "node:path";
import { readLines } from "@oh-my-pi/pi-utils/stream";

export interface RecordedRequest {
	method: string;
	url: string;
	host: string | undefined;
}

interface ScriptedCall {
	name: string;
	arguments: Record<string, unknown>;
}

/** What the model answers to one chat completion. */
export type ScriptedReply =
	/** `promptTokens` is the usage the reply reports, to make a session look full. */
	| { text: string; promptTokens?: number }
	| { toolCall: ScriptedCall }
	/** One message streamed part by part, each part in a chunk of its own. */
	| { parts: Array<{ text: string } | { toolCall: ScriptedCall }> }
	/** Streams the start of an answer and then nothing, until the client gives up. */
	| { neverEnds: string }
	/** HTTP 200 and a started SSE stream that ends with no terminal event. */
	| { cut: true }
	| { status: number; body: string; headers?: Record<string, string> };

export interface Recorder {
	readonly port: number;
	/** `http://127.0.0.1:<port>` */
	readonly origin: string;
	readonly requests: RecordedRequest[];
	/** The JSON body of each chat completion request, in the order they arrived. */
	readonly chatBodies: ChatBody[];
	readonly connections: () => number;
	/** Queues replies for the next chat completions; once they run out the default reply is "pong". */
	script(...replies: ScriptedReply[]): void;
	/**
	 * Hands queued replies only to requests whose system prompt is `prompt`; any other request, such as a
	 * subagent's, gets the default reply, so the order in which sessions ask cannot change who is told what.
	 */
	scriptOnlyFor(prompt: string): void;
	/** Chooses the reply for a request that got no queued one; `undefined` leaves it the default reply. */
	otherwise(choose: (body: ChatBody) => ScriptedReply | undefined): void;
	/** Forgets recorded requests and queued replies. */
	reset(): void;
	close(): Promise<void>;
}

export interface ChatMessage {
	role: string;
	content: unknown;
	[key: string]: unknown;
}

export interface ChatBody {
	model: string;
	messages: ChatMessage[];
	tools?: Array<{ function: { name: string } }>;
	[key: string]: unknown;
}

const USAGE = { prompt_tokens: 11, completion_tokens: 3, total_tokens: 14 };

/** The scripted model's program: `LINA_MOCK_MAGPIE`, or where `cargo build -p lina-mock-magpie` puts it. */
const MOCK =
	process.env.LINA_MOCK_MAGPIE ??
	path.join(import.meta.dir, "..", "..", "..", "target", "debug", "lina-mock-magpie");

/** Starts the scripted model and returns its process and its origin, `http://127.0.0.1:<port>`. */
async function startModel(): Promise<{ child: Bun.Subprocess; origin: string }> {
	if (!(await Bun.file(MOCK).exists())) {
		throw new Error(`no scripted model at ${MOCK}: run \`cargo build -p lina-mock-magpie\` or set LINA_MOCK_MAGPIE`);
	}
	// The mock exits when its input ends, so it cannot outlive this process, however this process ends.
	const child = Bun.spawn([MOCK, "--play"], { stdin: "pipe", stdout: "pipe", stderr: "inherit" });
	// Its first line says where it listens.
	let said = "";
	for await (const line of readLines(child.stdout)) {
		said = new TextDecoder().decode(line);
		break;
	}
	const origin = /^lina-mock-magpie: listening on (http:\/\/[^/\s]+)\/v1$/.exec(said)?.[1];
	if (!origin) {
		child.kill();
		throw new Error(`the scripted model did not start: ${JSON.stringify(said)}`);
	}
	return { child, origin };
}

/** The reply as a step of the scripted model (docs/core/mock.md); no reply is the default, "pong". */
function step(reply: ScriptedReply | undefined): unknown {
	if (reply === undefined) return step({ text: "pong" });
	if ("status" in reply) return { refuse: { status: reply.status, body: reply.body, headers: reply.headers ?? {} } };
	if ("cut" in reply) return "cut";
	if ("neverEnds" in reply) return { hold: [reply.neverEnds] };
	const usage =
		"promptTokens" in reply && reply.promptTokens !== undefined
			? { ...USAGE, prompt_tokens: reply.promptTokens, total_tokens: reply.promptTokens + USAGE.completion_tokens }
			: USAGE;
	const parts = "parts" in reply ? reply.parts : [reply];
	return { parts: { usage, parts: parts.map(part => ("text" in part ? { text: part.text } : { call: part.toolCall })) } };
}

export async function startRecorder(): Promise<Recorder> {
	const model = await startModel();
	const requests: RecordedRequest[] = [];
	const chatBodies: ChatBody[] = [];
	const scripted: ScriptedReply[] = [];
	let scriptedPrompt: string | undefined;
	let unscripted: ((body: ChatBody) => ScriptedReply | undefined) | undefined;
	let connections = 0;
	const server = http.createServer((req, res) => {
		requests.push({ method: req.method ?? "", url: req.url ?? "", host: req.headers.host });
		const url = req.url ?? "";
		const modelPost =
			req.method === "POST" &&
			(url.endsWith("/chat/completions") || url.endsWith("/v1/messages") || url.endsWith("/responses"));
		if (modelPost) {
			const body: Buffer[] = [];
			req.on("data", part => body.push(part));
			req.on("end", async () => {
				const parsed = JSON.parse(Buffer.concat(body).toString("utf8")) as ChatBody;
				chatBodies.push(parsed);
				const queued =
					scriptedPrompt === undefined || parsed.messages[0]?.content === scriptedPrompt ? scripted.shift() : undefined;
				const reply = queued ?? unscripted?.(parsed);
				// A client that gives up on a reply that never ends lets go of the model's reply too.
				const gone = new AbortController();
				res.on("close", () => gone.abort());
				try {
					// A request through the proxy names its whole address; the model is asked at the path alone.
					const played = await fetch(`${model.origin}${new URL(url, model.origin).pathname}`, {
						method: "POST",
						headers: { "content-type": "application/json" },
						body: JSON.stringify(step(reply)),
						signal: gone.signal,
					});
					const headers: Record<string, string> = {};
					played.headers.forEach((value, name) => {
						if (name !== "connection" && name !== "content-length") headers[name] = value;
					});
					res.writeHead(played.status, headers);
					for await (const chunk of played.body ?? []) res.write(chunk);
					res.end();
				} catch {
					res.destroy();
				}
			});
			return;
		}
		req.resume();
		res.writeHead(404).end();
	});
	server.on("connection", () => {
		connections++;
	});
	server.on("connect", (req, socket) => {
		requests.push({ method: "CONNECT", url: req.url ?? "", host: req.headers.host });
		socket.destroy();
	});
	await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
	const port = (server.address() as AddressInfo).port;
	return {
		port,
		origin: `http://127.0.0.1:${port}`,
		requests,
		chatBodies,
		connections: () => connections,
		script: (...replies) => {
			scripted.push(...replies);
		},
		scriptOnlyFor: prompt => {
			scriptedPrompt = prompt;
		},
		otherwise: choose => {
			unscripted = choose;
		},
		reset: () => {
			scriptedPrompt = undefined;
			unscripted = undefined;
			requests.length = 0;
			chatBodies.length = 0;
			scripted.length = 0;
		},
		close: () =>
			new Promise<void>(resolve => {
				server.closeAllConnections();
				model.child.kill();
				server.close(() => resolve());
			}),
	};
}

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

/** How long a start is watched for outbound requests; the startup work is scheduled within a second or two. */
export const SETTLE_MS = 10_000;

/** Environment that sends every outbound address (proxies, provider base URLs) to the recorder. */
export function outboundAtRecorder(recorder: Recorder): Record<string, string> {
	const env: Record<string, string> = {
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
	return env;
}
