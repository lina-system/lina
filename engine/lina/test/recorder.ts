/**
 * A local stand-in for every outside address. It is an HTTP server that also accepts CONNECT, and it
 * writes down each request line and each TCP connection it sees. It answers a chat completion with a
 * short streamed reply so a prompt can finish, and everything else with 404. A test can script the
 * answers to chat completions, one per request in order, and read back each request's JSON body.
 */
import * as http from "node:http";
import type { AddressInfo } from "node:net";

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

function chunk(delta: object, finish: string | null, usage?: object): string {
	return `data: ${JSON.stringify({
		id: "c1",
		object: "chat.completion.chunk",
		created: 0,
		model: "recorded-model",
		choices: [{ index: 0, delta, finish_reason: finish }],
		...(usage ? { usage } : {}),
	})}\n\n`;
}

/** A finished HTTP body: the stream has begun, and no terminal event is in it. */
function cutStream(url: string): string {
	if (url.endsWith("/responses")) {
		return `data: ${JSON.stringify({
			type: "response.created",
			response: { id: "resp_cut", status: "in_progress" },
		})}\n\n`;
	}
	if (url.endsWith("/v1/messages")) {
		return `event: message_start\ndata: ${JSON.stringify({
			type: "message_start",
			message: { id: "msg_cut", usage: { input_tokens: 1, output_tokens: 0 } },
		})}\n\n`;
	}
	return `data: ${JSON.stringify({
		choices: [{ index: 0, delta: { content: "x" }, finish_reason: null }],
	})}\n\n`;
}

/** The stream for a reply that ends; `neverEnds` and `status` replies are written by the server. */
function completionStream(reply: ScriptedReply | undefined): string {
	const usage =
		reply && "promptTokens" in reply && reply.promptTokens !== undefined
			? { ...USAGE, prompt_tokens: reply.promptTokens, total_tokens: reply.promptTokens + USAGE.completion_tokens }
			: USAGE;
	const parts = reply && "parts" in reply ? reply.parts : reply && "toolCall" in reply ? [reply] : undefined;
	if (parts) {
		let calls = 0;
		const chunks = parts.map(part => {
			if ("text" in part) return chunk({ role: "assistant", content: part.text }, null);
			const index = calls++;
			const call = {
				index,
				id: `call_${index + 1}`,
				type: "function",
				function: { name: part.toolCall.name, arguments: JSON.stringify(part.toolCall.arguments) },
			};
			return chunk({ role: "assistant", tool_calls: [call] }, null);
		});
		return `${chunks.join("")}${chunk({}, calls > 0 ? "tool_calls" : "stop", usage)}data: [DONE]\n\n`;
	}
	const text = reply && "text" in reply ? reply.text : "pong";
	return `${chunk({ role: "assistant", content: text }, null)}${chunk({}, "stop", usage)}data: [DONE]\n\n`;
}

export async function startRecorder(): Promise<Recorder> {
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
			req.on("end", () => {
				const parsed = JSON.parse(Buffer.concat(body).toString("utf8")) as ChatBody;
				chatBodies.push(parsed);
				const queued =
					scriptedPrompt === undefined || parsed.messages[0]?.content === scriptedPrompt ? scripted.shift() : undefined;
				const reply = queued ?? unscripted?.(parsed);
				if (reply && "status" in reply) {
					res.writeHead(reply.status, { "content-type": "application/json", ...reply.headers });
					res.end(reply.body);
					return;
				}
				res.writeHead(200, { "content-type": "text/event-stream" });
				if (reply && "cut" in reply) {
					res.end(cutStream(url));
					return;
				}
				if (reply && "neverEnds" in reply) {
					res.write(chunk({ role: "assistant", content: reply.neverEnds }, null));
					return;
				}
				res.end(completionStream(reply));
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
