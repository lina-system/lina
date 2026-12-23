// The HTTP face of the host (`protocol.ts`). Every body is parsed here, at the boundary; inside, types are trusted.
import * as http from "node:http";
import { type AgentConfig, runTask } from "./agent.ts";
import { ToolError, parseStart } from "./protocol.ts";
import { LeasedOnly, RunExists, type Runs } from "./run.ts";

/** The host's own agent for `POST /v1/tasks`, and the URL its engine reaches this host by. */
export interface TaskAgent {
  config: AgentConfig;
  url: string;
}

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

export function createServer(runs: Runs, agent?: TaskAgent): http.Server {
  return http.createServer((req, res) => {
    handle(runs, agent, req, res).catch((error: unknown) => {
      if (error instanceof BadRequest) return send(res, 400, { error: error.message });
      if (error instanceof LeasedOnly) return send(res, 403, { error: error.message });
      console.error(error);
      send(res, 500, { error: "the host failed" });
    });
  });
}

async function handle(runs: Runs, agent: TaskAgent | undefined, req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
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
      try {
        await runs.create(parsed.id, parsed.start);
      } catch (error) {
        if (error instanceof RunExists) return send(res, 409, { error: error.message });
        throw error;
      }
      return send(res, 201, { id: parsed.id });
    }
    case "/v1/release": {
      const id = (body as { id?: unknown }).id;
      if (typeof id !== "string") throw new BadRequest('release needs {"id"}');
      runs.mayRelease();
      await runs.release(id);
      return send(res, 200, {});
    }
    case "/v1/tasks": {
      if (!agent) return send(res, 501, { error: "no agent is configured" });
      let parsed;
      try {
        parsed = parseStart(body);
      } catch (error) {
        throw new BadRequest((error as Error).message);
      }
      const { prompt, group } = body as { prompt?: unknown; group?: unknown };
      if (typeof prompt !== "string" || typeof group !== "string") throw new BadRequest('a task needs {"id", "group", "prompt", "start"}');
      if (runs.get(parsed.id)) return send(res, 409, { error: `run ${parsed.id} exists` });
      // The suite stops waiting at the task's time limit; the agent's turn stops with it.
      const abort = new AbortController();
      res.on("close", () => abort.abort());
      const run = await runTask(
        agent.config,
        { url: agent.url, create: async (id, start) => (await runs.create(id, start)).openStart(), end: (id) => runs.get(id)!.end() },
        { id: parsed.id, group, prompt, start: parsed.start },
        abort.signal,
      );
      return send(res, 200, run);
    }
    default:
      return send(res, 404, { error: "not found" });
  }
}
