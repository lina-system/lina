import { Buffer } from "node:buffer";
import * as fs from "node:fs/promises";
import { redactHeaders } from "./http-inspector";
import { decodeRequestBodyBytes } from "./request-body";

const REQUEST_DEBUG_ENV = "PI_REQ_DEBUG";
const textEncoder = new TextEncoder();
const utf8Decoder = new TextDecoder("utf-8", { fatal: true });
let nextSessionId = 1;

type RequestDebugBody = { body: unknown } | { bodyText: string } | { bodyBase64: string } | { bodyUnavailable: string };
export type RequestDebugHeaders = Headers | Record<string, string | string[] | number | undefined | null> | undefined;

export interface RequestDebugPayload {
	method: string;
	url: string;
	headers?: RequestDebugHeaders;
	body?: unknown;
	bodyText?: string;
	bodyBase64?: string;
	bodyUnavailable?: string;
	protocol?: string;
}

export interface RequestDebugResponseLog {
	write(chunk: Uint8Array | string): void;
	close(): Promise<void>;
}

export interface RequestDebugSession {
	readonly id: number;
	readonly requestPath: string;
	readonly responsePath: string;
	openResponseLog(statusLine: string, headers?: RequestDebugHeaders): Promise<RequestDebugResponseLog>;
	wrapResponse(response: Response): Promise<Response>;
}

export function isRequestDebugEnabled(): boolean {
	return Bun.env[REQUEST_DEBUG_ENV] === "1";
}

export async function createRequestDebugSession(payload: RequestDebugPayload): Promise<RequestDebugSession> {
	const { id, requestPath, responsePath, handle } = await reserveRequestDebugFile();
	const headers = redactHeaders(headersToRecord(payload.headers));
	const dump: Record<string, unknown> = {
		id,
		protocol: payload.protocol ?? "http",
		method: payload.method,
		url: payload.url,
		...(headers ? { headers } : {}),
		...(payload.body !== undefined ? { body: payload.body } : {}),
		...(payload.bodyText !== undefined ? { bodyText: payload.bodyText } : {}),
		...(payload.bodyBase64 !== undefined ? { bodyBase64: payload.bodyBase64 } : {}),
		...(payload.bodyUnavailable !== undefined ? { bodyUnavailable: payload.bodyUnavailable } : {}),
	};
	try {
		await handle.writeFile(`${JSON.stringify(dump, null, 2)}\n`, "utf8");
	} finally {
		await handle.close();
	}
	return new FileRequestDebugSession(id, requestPath, responsePath);
}

/** Dump a fetch request to `rr-session-N.json`; `wrapResponse` streams into `rr-session-N.res.log`. */
export async function createFetchRequestDebugSession(
	input: string | URL | Request,
	init: RequestInit | undefined,
): Promise<RequestDebugSession> {
	const headers = init?.headers
		? new Headers(init.headers)
		: input instanceof Request
			? new Headers(input.headers)
			: new Headers();
	const body = await snapshotRequestBody(input, init, headers.get("content-type"), headers.get("content-encoding"));
	return createRequestDebugSession({
		method: (init?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase(),
		url: input instanceof Request ? input.url : input.toString(),
		headers,
		...body,
	});
}

class FileRequestDebugSession implements RequestDebugSession {
	readonly id: number;
	readonly requestPath: string;
	readonly responsePath: string;

	constructor(id: number, requestPath: string, responsePath: string) {
		this.id = id;
		this.requestPath = requestPath;
		this.responsePath = responsePath;
	}

	async openResponseLog(statusLine: string, headers?: RequestDebugHeaders): Promise<RequestDebugResponseLog> {
		const handle = await fs.open(this.responsePath, "wx");
		await handle.write(textEncoder.encode(formatResponseHeaderBlock(statusLine, headers)));
		return new FileRequestDebugResponseLog(handle);
	}

	async wrapResponse(response: Response): Promise<Response> {
		const log = await this.openResponseLog(`HTTP ${response.status} ${response.statusText}`.trim(), response.headers);
		if (!response.body) {
			await log.close();
			return response;
		}
		const reader = response.body.getReader();
		const teed = new ReadableStream<Uint8Array>({
			async pull(controller) {
				try {
					const { done, value } = await reader.read();
					if (done) {
						await log.close();
						controller.close();
						return;
					}
					log.write(value);
					controller.enqueue(value);
				} catch (error) {
					await log.close().catch(() => undefined);
					controller.error(error);
				}
			},
			async cancel(reason) {
				try {
					await reader.cancel(reason);
				} finally {
					await log.close();
				}
			},
		});
		const wrapped = new Response(teed, {
			status: response.status,
			statusText: response.statusText,
			headers: response.headers,
		});
		if (response.url) {
			try {
				Object.defineProperty(wrapped, "url", { value: response.url, configurable: true });
			} catch {
				// Non-configurable Response.url on some runtimes.
			}
		}
		return wrapped;
	}
}

class FileRequestDebugResponseLog implements RequestDebugResponseLog {
	#handle: fs.FileHandle | undefined;
	#pending: Promise<void> = Promise.resolve();
	#closed: Promise<void> | undefined;

	constructor(handle: fs.FileHandle) {
		this.#handle = handle;
	}

	write(chunk: Uint8Array | string): void {
		const handle = this.#handle;
		if (!handle) return;
		const bytes = typeof chunk === "string" ? textEncoder.encode(chunk) : chunk.slice();
		this.#pending = this.#pending.then(async () => {
			await handle.write(bytes);
		});
	}

	close(): Promise<void> {
		if (this.#closed) return this.#closed;
		const handle = this.#handle;
		if (!handle) return Promise.resolve();
		this.#handle = undefined;
		this.#closed = (async () => {
			try {
				await this.#pending;
			} finally {
				await handle.close();
			}
		})();
		return this.#closed;
	}
}

async function reserveRequestDebugFile() {
	for (;;) {
		const id = nextSessionId++;
		const requestPath = `rr-session-${id}.json`;
		try {
			const handle = await fs.open(requestPath, "wx");
			return { id, requestPath, responsePath: `rr-session-${id}.res.log`, handle };
		} catch (error) {
			if (typeof error === "object" && error !== null && (error as { code?: unknown }).code === "EEXIST") continue;
			throw error;
		}
	}
}

async function snapshotRequestBody(
	input: string | URL | Request,
	init: RequestInit | undefined,
	contentType: string | null,
	contentEncoding: string | null,
): Promise<RequestDebugBody | undefined> {
	const body = init?.body;
	if (body !== undefined && body !== null) {
		if (typeof body === "string") return snapshotText(body, contentType);
		if (body instanceof URLSearchParams) return { bodyText: body.toString() };
		if (body instanceof FormData) return { bodyUnavailable: "FormData" };
		if (body instanceof Blob)
			return snapshotBytes(new Uint8Array(await body.arrayBuffer()), body.type || contentType, contentEncoding);
		if (body instanceof ArrayBuffer) return snapshotBytes(new Uint8Array(body), contentType, contentEncoding);
		if (ArrayBuffer.isView(body))
			return snapshotBytes(
				new Uint8Array(body.buffer, body.byteOffset, body.byteLength),
				contentType,
				contentEncoding,
			);
		if (body instanceof ReadableStream) return { bodyUnavailable: "ReadableStream" };
		return { bodyText: String(body) };
	}
	if (input instanceof Request && input.body) {
		return snapshotBytes(new Uint8Array(await input.clone().arrayBuffer()), contentType, contentEncoding);
	}
	return undefined;
}

function snapshotBytes(
	bytes: Uint8Array,
	contentType: string | null,
	contentEncoding: string | null,
): RequestDebugBody {
	try {
		return snapshotText(utf8Decoder.decode(decodeRequestBodyBytes(bytes, contentEncoding)), contentType);
	} catch {
		return { bodyBase64: Buffer.from(bytes).toString("base64") };
	}
}

function snapshotText(text: string, contentType: string | null): RequestDebugBody {
	const lower = contentType?.toLowerCase() ?? "";
	const trimmed = text.trimStart();
	if (
		lower.includes("application/json") ||
		lower.includes("+json") ||
		trimmed.startsWith("{") ||
		trimmed.startsWith("[")
	) {
		try {
			return { body: JSON.parse(text) };
		} catch {
			// Malformed JSON stays raw text.
		}
	}
	return { bodyText: text };
}

function formatResponseHeaderBlock(statusLine: string, headers?: RequestDebugHeaders): string {
	const lines = [statusLine];
	const record = redactHeaders(headersToRecord(headers));
	if (record) {
		for (const name in record) {
			const value = record[name];
			if (Array.isArray(value)) for (const item of value) lines.push(`${name}: ${item}`);
			else lines.push(`${name}: ${value}`);
		}
	}
	return `${lines.join("\r\n")}\r\n\r\n`;
}

function headersToRecord(headers: RequestDebugHeaders): Record<string, string | string[]> | undefined {
	if (!headers) return undefined;
	const record: Record<string, string | string[]> = {};
	let has = false;
	if (headers instanceof Headers) {
		headers.forEach((value, key) => {
			has = true;
			record[key] = value;
		});
	} else {
		for (const key in headers) {
			const value = headers[key];
			if (value === undefined || value === null) continue;
			has = true;
			record[key] = Array.isArray(value) ? value.map(String) : String(value);
		}
	}
	return has ? record : undefined;
}
