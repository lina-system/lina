// Signed-in runs, through the daemon as the node starts it: `main.ts --leased` with the lease on stdin, the suite's
// stand-in gate in front of the local site, and a real Chromium on a profile folder that outlives each run.
// `node-gate.ts` checks the same host as the node's own code starts and closes it.
import * as assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { createInterface } from "node:readline";
import { after, before, describe, it } from "node:test";
import { type Gate, startGate } from "../../../tests/browser/src/gate.ts";
import { visits } from "../src/lease.ts";

const MAIN = path.join(import.meta.dirname, "../src/main.ts");
const HOUR = 3600;

interface Host {
  child: ChildProcess;
  url: string;
  run: string;
  lines: string[];
  exited: Promise<number | null>;
  stderr(): string;
}

const listen = (server: net.Server) =>
  new Promise<number>((resolve) => server.listen(0, "127.0.0.1", () => resolve((server.address() as AddressInfo).port)));

describe("a signed-in run", () => {
  let site: http.Server;
  let gate: Gate;
  let origin: string;
  let root: string;
  let denies = false;
  /** Called when the site gets a request it never answers. */
  let hung = () => {};
  const seen: string[] = [];
  const hosts = new Set<Host>();

  before(async () => {
    root = await fs.mkdtemp(path.join(os.tmpdir(), "host-lease-"));
    site = http.createServer((req, res) => {
      seen.push(`${req.method} ${req.url}`);
      const cookie = /who=(\w+)/.exec(req.headers.cookie ?? "")?.[1];
      if (req.url === "/hang") return hung();
      if (denies) return res.writeHead(403).end("denied");
      const login = /^\/login\/(\w+)$/.exec(req.url!)?.[1];
      const headers = { "content-type": "text/html", ...(login ? { "set-cookie": `who=${login}; Max-Age=86400; Path=/` } : {}) };
      if (req.url === "/agent") return res.writeHead(200, headers).end("<p>Agent: <script>document.write(navigator.userAgent)</script></p>");
      res.writeHead(200, headers).end(`<title>t</title><h1>Hello ${login ?? cookie ?? "stranger"}</h1><button onclick="fetch('/pressed')">Press</button>`);
    });
    origin = `http://127.0.0.1:${await listen(site)}`;
    gate = await startGate([origin]);
  });
  after(async () => {
    for (const host of hosts) host.child.kill("SIGKILL");
    site.closeAllConnections();
    site.close();
    await gate.stop();
    await fs.rm(root, { recursive: true, force: true });
  });

  const profile = async () => {
    const id = randomUUID();
    const folder = path.join(root, id);
    await fs.mkdir(folder, { mode: 0o700 });
    return { id, folder };
  };
  const leaseOf = (of: { id: string; folder: string }, generation: number, change: object = {}) => ({
    lease: {
      run: randomUUID(), claim_generation: 1, profile: of.id, profile_generation: generation, name: "work", sites: [origin],
      expires_at: Math.floor(Date.now() / 1000) + HOUR, headed: false, ...change,
    },
    folder: of.folder,
    run_dir: path.join(root, `run-${randomUUID()}`),
  });
  const spawnHost = (env: NodeJS.ProcessEnv) =>
    spawn(process.execPath, [MAIN, "--port", "0", "--leased"], { env: { PATH: process.env.PATH, HOME: process.env.HOME, PLAYWRIGHT_BROWSERS_PATH: process.env.PLAYWRIGHT_BROWSERS_PATH, ...env }, stdio: ["pipe", "pipe", "pipe"] });

  async function start(given: object, env: NodeJS.ProcessEnv = {}): Promise<Host> {
    const child = spawnHost({ HTTP_PROXY: gate.url, ...env });
    let stderr = "";
    child.stderr!.on("data", (chunk) => (stderr += chunk));
    child.stdin!.write(`${JSON.stringify(given)}\n`);
    const exited = new Promise<number | null>((resolve) => child.once("exit", resolve));
    const host: Host = { child, url: "", run: "", lines: [], exited, stderr: () => stderr };
    hosts.add(host);
    const ready = new Promise<void>((resolve) => {
      createInterface({ input: child.stdout! }).on("line", (line) => {
        host.lines.push(line);
        if (line.startsWith("listening on ")) host.url = line.slice("listening on ".length);
        if (line.startsWith("run ")) {
          host.run = line.slice("run ".length);
          resolve();
        }
      });
    });
    await Promise.race([ready, exited.then((code) => assert.fail(`the host exited with ${code}: ${stderr}`))]);
    return host;
  }
  async function stop(host: Host): Promise<void> {
    host.child.stdin!.end();
    assert.equal(await host.exited, 0);
    hosts.delete(host);
  }
  async function post(host: Host, route: string, body: object): Promise<{ status: number; body: { text?: string; error?: string } }> {
    const response = await fetch(`${host.url}${route}`, { method: "POST", body: JSON.stringify(body) });
    return { status: response.status, body: (await response.json()) as { text?: string; error?: string } };
  }
  const call = (host: Host, body: object, run = host.run) => post(host, `/v1/runs/${encodeURIComponent(run)}/call`, body);
  const greeting = async (host: Host) => {
    const opened = await call(host, { action: "open", url: `${origin}/` });
    assert.equal(opened.status, 200, opened.body.error);
    return /Hello (\w+)/.exec((await call(host, { action: "snapshot" })).body.text!)![1];
  };

  it("is still signed in on the next run, and two accounts of one site stay apart", async () => {
    const [work, home] = [await profile(), await profile()];
    const first = await start(leaseOf(work, 1));
    const other = await start(leaseOf(home, 1));
    await call(first, { action: "open", url: `${origin}/login/work` });
    assert.equal(await greeting(first), "work");
    assert.equal(await greeting(other), "stranger");
    await call(other, { action: "open", url: `${origin}/login/home` });
    await Promise.all([stop(first), stop(other)]);

    const second = await start(leaseOf(work, 2));
    const again = await start(leaseOf(home, 2));
    assert.equal(await greeting(second), "work");
    assert.equal(await greeting(again), "home");
    await Promise.all([stop(second), stop(again)]);
  });

  it("lets nothing of an earlier assignment reach the site", async () => {
    const work = await profile();
    const first = await start(leaseOf(work, 1));
    const tab = (await call(first, { action: "open", url: `${origin}/login/work` })).body.text!;
    const ref = /button "Press" \[ref=(\w+)\]/.exec((await call(first, { action: "snapshot" })).body.text!)![1]!;
    const old = first.run;
    await stop(first);

    const second = await start(leaseOf(work, 2));
    const current = (await call(second, { action: "open", url: `${origin}/` })).body.text!;
    await call(second, { action: "snapshot" });
    seen.length = 0;
    assert.notEqual(current, tab);
    assert.match((await call(second, { action: "use", tab })).body.error!, /no tab/);
    assert.match((await call(second, { action: "click", ref })).body.error!, /not one this run printed/);
    const request = { action: "request", url: `${origin}/orders` };
    assert.equal((await call(second, request, old)).status, 404);
    assert.deepEqual(seen, []);
    assert.equal((await call(second, request)).status, 200, "the current assignment sends it");
    assert.deepEqual(seen, ["GET /orders"]);
    await stop(second);
  });

  it("stops after repeated denials and keeps the one profile it has", async () => {
    const work = await profile();
    const given = leaseOf(work, 1);
    const host = await start(given);
    denies = true;
    seen.length = 0;
    try {
      for (let i = 0; i < 3; i++) assert.equal((await call(host, { action: "open", url: `${origin}/account` })).status, 200);
      for (const again of [{ action: "open", url: `${origin}/account` }, { action: "request", url: `${origin}/account` }]) {
        assert.match((await call(host, again)).body.error!, /denied access 3 times/);
      }
      assert.equal(seen.filter((s) => s === "GET /account").length, 3);
      assert.match((await call(host, { action: "profile", name: "fresh" })).body.error!, /opens no other/);
      assert.deepEqual(await fs.readdir(given.run_dir), ["staging"], "no profile of the run's own");
    } finally {
      denies = false;
    }
    await stop(host);
    const next = await start(leaseOf(work, 2));
    assert.equal(await greeting(next), "stranger");
    await stop(next);
  });

  it("keeps to the sites of its lease and to its time", async () => {
    const work = await profile();
    const host = await start(leaseOf(work, 1));
    seen.length = 0;
    const elsewhere = origin.replace("127.0.0.1", "localhost");
    for (const action of ["open", "request"]) assert.match((await call(host, { action, url: `${elsewhere}/` })).body.error!, /not part of it/);
    assert.deepEqual(seen, []);
    await stop(host);
    const late = await start(leaseOf(work, 2, { expires_at: 1 }));
    assert.match((await call(late, { action: "open", url: `${origin}/` })).body.error!, /time on this browser profile is over/);
    assert.deepEqual(seen, []);
    await stop(late);
  });

  it("names the pages it visits without their query, and gives the run no way to free the profile", async () => {
    const host = await start(leaseOf(await profile(), 1));
    await call(host, { action: "open", url: `${origin}/orders?token=abc` });
    assert.deepEqual(host.lines.filter((l) => l.startsWith("page ")), [`page ${origin}/orders`]);
    assert.equal((await post(host, "/v1/release", { id: host.run })).status, 403);
    const start_ = { url: origin, origins: { a: origin, b: origin }, control: origin, runDir: root };
    assert.equal((await post(host, "/v1/runs", { id: "mine", start: start_ })).status, 403);
    assert.equal(await greeting(host), "stranger");
    await stop(host);
  });

  it("closes the browser and exits 0 at once on a signal, also while a call still waits", { timeout: 25_000 }, async () => {
    const work = await profile();
    const host = await start(leaseOf(work, 1));
    await call(host, { action: "open", url: `${origin}/login/work` });
    // A page that never answers keeps the first call for 10 seconds, and the text that never shows keeps the second for
    // 60. Their answers may be cut off with the host.
    const asked = new Promise<void>((resolve) => (hung = resolve));
    const waiting = call(host, { action: "open", url: `${origin}/hang` }).catch(() => null);
    await asked;
    const queued = call(host, { action: "wait_for_text", text: "never", timeout_ms: 60_000 }).catch(() => null);
    assert.equal((await post(host, "/v1/release", { id: host.run })).status, 403);
    host.child.kill("SIGTERM");
    assert.equal(await host.exited, 0, host.stderr());
    assert.equal(host.stderr(), "");
    hosts.delete(host);
    await Promise.all([waiting, queued]);
    const next = await start(leaseOf(work, 2));
    assert.equal(await greeting(next), "work", "the profile was saved");
    await stop(next);
  });

  it("listens for a debugger on loopback only", async () => {
    const work = await profile();
    const host = await start(leaseOf(work, 1));
    const port = Number((await fs.readFile(path.join(work.folder, "DevToolsActivePort"), "utf8")).split("\n")[0]);
    const sockets = (await Promise.all(["tcp", "tcp6"].map((table) => fs.readFile(`/proc/net/${table}`, "utf8").catch(() => "")))).join("\n");
    const LISTEN = "0A";
    const at = sockets.split("\n").map((line) => line.trim().split(/\s+/)).filter(([, local, , state]) => state === LISTEN && parseInt(local!.split(":")[1]!, 16) === port);
    assert.deepEqual(at.map(([, local]) => local!.split(":")[0]), ["0100007F"]);
    await stop(host);
  });

  it("shows a window on a display of its own and never on the person's", async (t) => {
    // The person's display: whoever draws on it, asks it for the focus or only looks at it connects first.
    let connections = 0;
    const person = net.createServer((socket) => {
      connections++;
      socket.destroy();
    });
    await fs.mkdir("/tmp/.X11-unix", { recursive: true, mode: 0o1777 });
    await new Promise<void>((resolve, reject) => person.once("error", reject).listen("/tmp/.X11-unix/X77", resolve));
    t.after(() => person.close());
    // Calls are answered in order, so once this one is, every earlier one has been counted.
    const connected = async () => {
      const own = net.connect("/tmp/.X11-unix/X77").resume();
      await new Promise((resolve, reject) => own.once("error", reject).once("close", resolve));
      const others = connections - 1;
      connections = 0;
      return others;
    };
    const agentOf = async (host: Host) => {
      assert.equal((await call(host, { action: "open", url: `${origin}/agent` })).status, 200);
      return (await call(host, { action: "snapshot" })).body.text!;
    };
    const work = await profile();
    const headless = await start(leaseOf(work, 1), { DISPLAY: ":77" });
    assert.match(await agentOf(headless), /HeadlessChrome/, "no window unless the task asks for one");
    await stop(headless);
    assert.equal(await connected(), 0, "the headless browser looks at no display");

    const tmp = await fs.mkdtemp(path.join(os.tmpdir(), "host-window-"));
    t.after(() => fs.rm(tmp, { recursive: true, force: true }));
    const host = await start(leaseOf(work, 2, { headed: true }), { DISPLAY: ":77", TMPDIR: tmp });
    const agent = await agentOf(host);
    assert.match(agent, /Chrome\//);
    assert.doesNotMatch(agent, /Headless/);
    const displays = async () => (await fs.readdir(tmp)).filter((name) => name.startsWith("lina-desktop-"));
    assert.equal((await displays()).length, 1);
    await stop(host);
    assert.equal(await connected(), 0, "the window goes to no display but its own");
    assert.deepEqual(await displays(), [], "the display ends with the run");
  });

  it("names a bounded number of pages, each once in a row", () => {
    const lines: string[] = [];
    const visited = visits((line) => lines.push(line));
    for (const address of ["about:blank", `${origin}/a?x=1`, `${origin}/a#top`, "chrome-error://chromewebdata/"]) visited(address);
    assert.deepEqual(lines, [`page ${origin}/a`]);
    for (let i = 0; i < 2000; i++) visited(`${origin}/${i}/${"x".repeat(5000)}`);
    assert.equal(lines.length, 500);
    assert.ok(lines.every((line) => line.length < 2_100));
  });

  it("does not start without the node's gate, or on a folder others can read", async () => {
    const work = await profile();
    const refused = async (env: NodeJS.ProcessEnv) => {
      const child = spawnHost(env);
      let stderr = "";
      child.stderr!.on("data", (chunk) => (stderr += chunk));
      // A host that starts all the same ends with its stdin and exits 0.
      child.stdin!.end(`${JSON.stringify(leaseOf(work, 1))}\n`);
      assert.equal(await new Promise((resolve) => child.once("close", resolve)), 1);
      return stderr;
    };
    assert.match(await refused({}), /names no outbound gate/);
    await fs.chmod(work.folder, 0o755);
    assert.match(await refused({ HTTP_PROXY: gate.url }), /not a private folder/);
    assert.deepEqual(await fs.readdir(work.folder), [], "no browser touched the folder");
  });
});
