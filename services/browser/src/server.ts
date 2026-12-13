// The HTTP face of the host (`protocol.ts`). Every body is parsed here, at the boundary; inside, types are trusted.
import * as http from "node:http";
import { ToolError, parseStart } from "./protocol.ts";
import type { Runs } from "./run.ts";

const MAX_BODY_BYTES = 1_000_000;

class BadRequest extends Error {}

async function readJson(req: http.IncomingMessage): Promise<unknown> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    size += (chunk as Buffer).length;
    if (size > MAX_BODY_BYTES) throw new BadRequest("request body is too large");
    chunks.push(chunk as Buffer);
  }
  try {
    return JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}");
  } catch {
    throw new BadRequest("request body is not JSON");
  }
}

const send = (res: http.ServerResponse, status: number, body: unknown) => {
  res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));
};

export function createServer(runs: Runs): http.Server {
  return http.createServer((req, res) => {
    handle(runs, req, res).catch((error: unknown) => {
      if (error instanceof BadRequest) return send(res, 400, { error: error.message });
      console.error(error);
      send(res, 500, { error: "the host failed" });
    });
  });
}

async function handle(runs: Runs, req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
  const url = new URL(req.url ?? "/", "http://host");
  if (req.method !== "POST") return send(res, 405, { error: "POST only" });
  const body = await readJson(req);
  const route = /^\/v1\/runs\/([^/]+)\/(call|end)$/.exec(url.pathname);
  if (route) {
    const run = runs.get(decodeURIComponent(route[1]!));
    if (!run) return send(res, 404, { error: `no run ${route[1]}` });
    if (route[2] === "end") return send(res, 200, await run.end());
    try {
      return send(res, 200, await run.call(body));
    } catch (error) {
      if (error instanceof ToolError) return send(res, 422, { error: error.message });
      throw error;
    }
  }
  switch (url.pathname) {
    case "/v1/runs": {
      let parsed;
      try {
        parsed = parseStart(body);
      } catch (error) {
        throw new BadRequest((error as Error).message);
      }
      if (runs.get(parsed.id)) return send(res, 409, { error: `run ${parsed.id} exists` });
      await runs.create(parsed.id, parsed.start);
      return send(res, 201, { id: parsed.id });
    }
    case "/v1/release": {
      const id = (body as { id?: unknown }).id;
      if (typeof id !== "string") throw new BadRequest('release needs {"id"}');
      await runs.release(id);
      return send(res, 200, {});
    }
    case "/v1/tasks":
      return send(res, 501, { error: "no agent is configured" });
    default:
      return send(res, 404, { error: "not found" });
  }
}
