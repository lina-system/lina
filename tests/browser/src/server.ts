// A small loopback HTTP server for fixture pages. Each task gets its own servers on fresh ports, so no state,
// cookie origin or cache is shared between tasks.

import * as http from "node:http";
import type { AddressInfo, Socket } from "node:net";

export interface FixtureRequest {
  method: string;
  path: string;
  query: URLSearchParams;
  headers: http.IncomingHttpHeaders;
  cookies: Record<string, string>;
  body: Buffer;
  /** The body parsed as JSON. Throws on a body that is not JSON, which answers 500. */
  json<T>(): T;
}

export type Reply =
  | { kind: "body"; status: number; headers: Record<string, string>; body: string | Buffer }
  /** Close the connection without an answer, after the handler has done its work: a response lost on the way. */
  | { kind: "drop" };

export interface RouteContext<S> {
  state: S;
  origin: "a" | "b";
  origins: { a: string; b: string };
}

export type Handler<S> = (req: FixtureRequest, ctx: RouteContext<S>) => Reply | Promise<Reply>;

/** Handlers by exact path. A path matches every method; a handler that cares checks `req.method`. */
export type Routes<S> = Record<string, Handler<S>>;

export const reply = (status: number, body: string | Buffer, headers: Record<string, string> = {}): Reply => ({
  kind: "body",
  status,
  headers,
  body,
});
export const html = (body: string, headers: Record<string, string> = {}): Reply =>
  reply(200, body, { "content-type": "text/html; charset=utf-8", ...headers });
export const json = (value: unknown, status = 200, headers: Record<string, string> = {}): Reply =>
  reply(status, JSON.stringify(value), { "content-type": "application/json", ...headers });
export const text = (body: string, status = 200): Reply => reply(status, body, { "content-type": "text/plain" });
export const redirect = (location: string, status = 302): Reply => reply(status, "", { location });
export const drop = (): Reply => ({ kind: "drop" });
export const notFound = (): Reply => text("not found", 404);

/** Script every fixture page gets: `post(path, body)` sends JSON and returns the parsed answer, and
 * `liveTab(id)` reports the tab as open to the world for as long as the page lives. */
const PRELUDE = `
const post = async (path, body) => {
  const r = await fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body ?? {}) });
  const t = await r.text();
  return t ? JSON.parse(t) : null;
};
const liveTab = (id) => { new EventSource("/__live?tab=" + encodeURIComponent(id)); };
`;

/** A complete fixture page. `script` runs after the body and can use `post` and `liveTab`. */
export function page(title: string, body: string, script = ""): Reply {
  return html(
    `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>${escape(title)}</title>` +
      `<style>body{font:16px/1.4 sans-serif;margin:16px}</style></head><body>${body}` +
      `<script>${PRELUDE}${script}</script></body></html>`,
  );
}

export function escape(value: string): string {
  return value.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

function parseCookies(header: string | undefined): Record<string, string> {
  const out: Record<string, string> = {};
  for (const part of (header ?? "").split(";")) {
    const eq = part.indexOf("=");
    if (eq <= 0) continue;
    const value = part.slice(eq + 1).trim();
    try {
      out[part.slice(0, eq).trim()] = decodeURIComponent(value);
    } catch {
      // A malformed escape is kept as sent: it is a cookie value, not an error.
      out[part.slice(0, eq).trim()] = value;
    }
  }
  return out;
}

export interface Listener {
  /** Answers a request, or returns null to fall through to the routes. */
  intercept?(req: FixtureRequest, res: http.ServerResponse): boolean;
  handle(req: FixtureRequest): Promise<Reply>;
}

/** Starts a server on a free loopback port and returns its origin and a stop function. */
export async function listen(
  listener: Listener,
  host = "127.0.0.1",
): Promise<{ origin: string; stop(): Promise<void> }> {
  const sockets = new Set<Socket>();
  const server = http.createServer(async (raw, res) => {
    let answer: Reply;
    try {
      const chunks: Buffer[] = [];
      for await (const chunk of raw) chunks.push(chunk as Buffer);
      const url = new URL(raw.url ?? "/", "http://fixture");
      const body = Buffer.concat(chunks);
      const req: FixtureRequest = {
        method: raw.method ?? "GET",
        path: url.pathname,
        query: url.searchParams,
        headers: raw.headers,
        cookies: parseCookies(raw.headers.cookie),
        body,
        json: <T>() => JSON.parse(body.toString("utf8")) as T,
      };
      if (listener.intercept?.(req, res)) return;
      answer = await listener.handle(req);
    } catch (error) {
      // A request the client gave up on has no one to answer.
      if (raw.destroyed) return;
      answer = text(`fixture error: ${error instanceof Error ? error.message : String(error)}`, 500);
    }
    if (answer.kind === "drop") {
      raw.socket.destroy();
      return;
    }
    res.writeHead(answer.status, { "cache-control": "no-store", ...answer.headers });
    res.end(answer.body);
  });
  server.on("connection", (socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;
  return {
    origin: `http://${host}:${port}`,
    stop: async () => {
      for (const socket of sockets) socket.destroy();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}
