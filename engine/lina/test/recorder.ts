/**
 * A local stand-in for every outside address. It is an HTTP server that also accepts CONNECT, and it
 * writes down each request line and each TCP connection it sees. It answers a chat completion with a
 * short streamed reply so a prompt can finish, and everything else with 404.
 */
import * as http from "node:http";
import type { AddressInfo } from "node:net";

export interface RecordedRequest {
	method: string;
	url: string;
	host: string | undefined;
}

export interface Recorder {
	readonly port: number;
	/** `http://127.0.0.1:<port>` */
	readonly origin: string;
	readonly requests: RecordedRequest[];
	readonly connections: () => number;
	close(): Promise<void>;
}

function completionStream(): string {
	const chunk = (delta: object, finish: string | null) =>
		`data: ${JSON.stringify({
			id: "c1",
			object: "chat.completion.chunk",
			created: 0,
			model: "recorded-model",
			choices: [{ index: 0, delta, finish_reason: finish }],
		})}\n\n`;
	return `${chunk({ role: "assistant", content: "pong" }, null)}${chunk({}, "stop")}data: [DONE]\n\n`;
}

export async function startRecorder(): Promise<Recorder> {
	const requests: RecordedRequest[] = [];
	let connections = 0;
	const server = http.createServer((req, res) => {
		requests.push({ method: req.method ?? "", url: req.url ?? "", host: req.headers.host });
		req.resume();
		if (req.method === "POST" && (req.url ?? "").endsWith("/chat/completions")) {
			res.writeHead(200, { "content-type": "text/event-stream" });
			res.end(completionStream());
			return;
		}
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
		connections: () => connections,
		close: () =>
			new Promise<void>(resolve => {
				server.closeAllConnections();
				server.close(() => resolve());
			}),
	};
}
