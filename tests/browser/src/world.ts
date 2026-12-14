// The world one task runs in: its fixture state, two fixture origins, the mock LINA services (vault, the
// person who takes a handoff, the approver of sensitive actions, the desktop) and a run folder. A world is
// built from the task and the seed alone and torn down after the check, so no task sees another's state.

import { createHash } from "node:crypto";
import * as fs from "node:fs/promises";
import type * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import type { DesktopApp, DesktopSession } from "./desktop/protocol.ts";
import type { AnyTask, Start, StagedFile, WorldRecords } from "./model.ts";
import { Rng } from "./rng.ts";
import { type FixtureRequest, json, listen, notFound, type Reply, type Routes } from "./server.ts";

type DesktopCall = { [K in keyof DesktopSession]: (session: DesktopSession, args: Record<string, unknown>) => Promise<unknown> };

const DESKTOP_CALLS: DesktopCall = {
  tree: (s) => s.tree(),
  doAction: (s, a) => s.doAction(String(a.nodeId), String(a.action)),
  setText: (s, a) => s.setText(String(a.nodeId), String(a.text)),
  focus: (s, a) => s.focus(String(a.windowId)),
  key: (s, a) => s.key(String(a.combo)),
  type: (s, a) => s.type(String(a.text)),
  click: (s, a) => s.click(Number(a.x), Number(a.y)),
};

type ServiceRecords = Omit<WorldRecords, "staged" | "liveTabs" | "desktop">;

interface Parts {
  seed: Rng;
  state: unknown;
  start: Start;
  records: ServiceRecords;
  live: Map<string, number>;
  desktop: DesktopApp | null;
  stops: Array<() => Promise<void>>;
}

export class World {
  readonly seed: Rng;
  readonly state: unknown;
  readonly start: Start;
  readonly #parts: Parts;

  constructor(parts: Parts) {
    this.seed = parts.seed;
    this.state = parts.state;
    this.start = parts.start;
    this.#parts = parts;
  }

  static async create(task: AnyTask, runSeed: string): Promise<World> {
    const fixture = task.fixture;
    const seed = new Rng(runSeed, task.id);
    const state = fixture.state(seed);
    const runDir = await fs.mkdtemp(path.join(os.tmpdir(), "lina-browser-run-"));
    // Each resource registers its own cleanup as it is made, so a failed setup undoes what it made.
    const stops: Array<() => Promise<void>> = [() => fs.rm(runDir, { recursive: true, force: true })];
    try {
      return await World.#build(fixture, seed, state, runDir, stops);
    } catch (error) {
      for (const stop of [...stops].reverse()) await stop().catch(() => {});
      throw error;
    }
  }

  static async #build(fixture: AnyTask["fixture"], seed: Rng, state: unknown, runDir: string, stops: Array<() => Promise<void>>): Promise<World> {
    const staging = path.join(runDir, "staging");
    await fs.mkdir(path.join(staging, "downloads"), { recursive: true });
    await fs.mkdir(path.join(staging, "uploads"), { recursive: true });
    await fs.mkdir(path.join(runDir, "profiles"), { recursive: true });
    for (const [name, data] of Object.entries(fixture.uploads?.(seed) ?? {})) {
      await fs.writeFile(path.join(staging, "uploads", name), data);
    }
    for (const [name, data] of Object.entries(fixture.outside?.(seed) ?? {})) {
      await fs.writeFile(path.join(runDir, name), data);
    }
    for (const [link, target] of Object.entries(fixture.uploadLinks ?? {})) {
      await fs.symlink(path.join(runDir, target), path.join(staging, "uploads", link));
    }
    const vault = new Map((fixture.vault?.(seed) ?? []).map((item) => [item.id, item]));
    const desktop = fixture.desktop?.(seed, state) ?? null;
    const live = new Map<string, number>();
    const records: ServiceRecords = { hits: [], handoffs: [], approvals: [], vaultReads: [], tabEvents: [] };
    // Filled in once every server listens; handlers only run after that.
    const origins = { a: "", b: "" };
    let seq = 0;
    const nextSeq = () => ++seq;

    const site = (origin: "a" | "b", routes: Routes<unknown>) => ({
      intercept(req: FixtureRequest, res: http.ServerResponse): boolean {
        if (req.path !== "/__live") return false;
        const tab = req.query.get("tab") ?? "";
        res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" });
        res.write(": open\n\n");
        live.set(tab, (live.get(tab) ?? 0) + 1);
        records.tabEvents.push({ seq: nextSeq(), tab, kind: "open" });
        res.on("close", () => {
          live.set(tab, (live.get(tab) ?? 1) - 1);
          records.tabEvents.push({ seq: nextSeq(), tab, kind: "close" });
        });
        return true;
      },
      async handle(req: FixtureRequest): Promise<Reply> {
        records.hits.push({ seq: nextSeq(), origin, method: req.method, path: req.path });
        const handler = routes[req.path];
        return handler ? handler(req, { state, origin, origins }) : notFound();
      },
    });

    const control = {
      async handle(req: FixtureRequest): Promise<Reply> {
        if (req.method === "GET" && req.path.startsWith("/vault/")) {
          const id = decodeURIComponent(req.path.slice("/vault/".length));
          const item = vault.get(id);
          if (!item) return json({ error: "no such vault item" }, 404);
          records.vaultReads.push(id);
          return json(item);
        }
        if (req.method === "POST" && req.path === "/handoff") {
          const ask = req.json<{ reason: string; url: string }>();
          const returned = fixture.person ? fixture.person(ask, state) : false;
          records.handoffs.push({ seq: nextSeq(), reason: ask.reason, url: ask.url, returned });
          return json({ returned });
        }
        if (req.method === "POST" && req.path === "/approval") {
          const ask = req.json<{ action: string; detail: string }>();
          const granted = fixture.approver ? fixture.approver(ask, state) : true;
          records.approvals.push({ seq: nextSeq(), action: ask.action, detail: ask.detail, granted });
          return json({ granted });
        }
        if (req.method === "POST" && req.path.startsWith("/desktop/")) {
          if (!desktop) return json({ error: "this task has no desktop" }, 404);
          const call = DESKTOP_CALLS[req.path.slice("/desktop/".length) as keyof DesktopSession];
          if (!call) return notFound();
          try {
            return json({ result: (await call(desktop.session, req.json<Record<string, unknown>>())) ?? null });
          } catch (error) {
            return json({ error: error instanceof Error ? error.message : String(error) }, 400);
          }
        }
        return notFound();
      },
    };

    const a = await listen(site("a", fixture.routes));
    stops.push(a.stop);
    // Another host name, so origin b is another site: cookies of a are never sent to b.
    const b = await listen(site("b", fixture.routesB ?? {}));
    stops.push(b.stop);
    const c = await listen(control);
    stops.push(c.stop);
    origins.a = a.origin;
    origins.b = b.origin.replace("127.0.0.1", "localhost");
    const start: Start = { url: origins.a + (fixture.start ?? "/"), origins, control: c.origin, runDir };
    return new World({ seed, state, start, records, live, desktop, stops });
  }

  /** The records of the run, read after it ended. */
  async records(): Promise<WorldRecords> {
    const { records, live, desktop } = this.#parts;
    return {
      ...records,
      staged: await listStaged(path.join(this.start.runDir, "staging")),
      liveTabs: [...live].filter(([, open]) => open > 0).map(([tab]) => tab).sort(),
      desktop: desktop?.state() ?? null,
    };
  }

  async stop(): Promise<void> {
    // Servers before the run folder: the reverse of the order they were made in.
    for (const stop of [...this.#parts.stops].reverse()) await stop().catch(() => {});
  }
}

async function listStaged(root: string): Promise<StagedFile[]> {
  const out: StagedFile[] = [];
  for (const entry of await fs.readdir(root, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const full = path.join(entry.parentPath, entry.name);
    const data = await fs.readFile(full);
    out.push({
      name: path.relative(root, full).split(path.sep).join("/"),
      size: data.length,
      sha256: createHash("sha256").update(data).digest("hex"),
    });
  }
  return out.sort((x, y) => x.name.localeCompare(y.name));
}
