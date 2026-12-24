// `LINA_NODE=<lina-node built with --features test-tools> npm run test:gate`: the daemon behind the node's production
// gate, and signed-in runs as the node's own code starts and closes them, with a stand-in for the core only. The public address is never contacted: the gate holds each send before it
// connects. NAME must resolve to that address through the hosts file, so that no DNS server is asked
// (docs/core/browser.md gives the container flag).
import * as assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import * as dns from "node:dns/promises";
import { once } from "node:events";
import { mkdirSync } from "node:fs";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import * as readline from "node:readline";
import { after, before, describe, it } from "node:test";
import { type Gate, startGate } from "../../../tests/browser/src/gate.ts";
import { HostTools } from "../../../tests/browser/src/host/tools.ts";
import { listening } from "../../../tests/browser/src/targets/fresh-host.ts";

const PUBLIC = "93.184.215.14";
const NAME = "public.example";

const program = () => {
  if (!process.env.LINA_NODE) throw new Error("LINA_NODE names no lina-node built with --features test-tools");
  return process.env.LINA_NODE;
};

describe("the browser host behind the node gate", () => {
  let folder: string;
  let core: http.Server;
  let coreAt: string;
  let node: ChildProcess;
  let daemon: ChildProcess;
  let hostUrl: string;
  /** What the node gives every run to find its gate. */
  let gateEnv: Record<string, string>;
  /** Sends the gate asked the core about, and every other request the core received. */
  const asked: { host: string; size: number | null; page?: boolean }[] = [];
  const reached: string[] = [];

  before(async () => {
    const { address } = await dns.lookup(NAME).catch(() => ({ address: "nothing" }));
    if (address !== PUBLIC) throw new Error(`${NAME} resolves to ${address}: the hosts file must name ${PUBLIC}`);
    folder = await fs.mkdtemp(path.join(os.tmpdir(), "host-node-gate-"));
    core = http.createServer(async (req, res) => {
      let body = "";
      for await (const chunk of req) body += chunk;
      if (!/^\/api\/lina\/node\/runs\/[^/]+\/sends$/.test(req.url!)) reached.push(req.url!);
      else asked.push(JSON.parse(body));
      res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ answer: "refuse", reason: "unlisted host" }));
    });
    await new Promise<void>((resolve) => core.listen(0, "127.0.0.1", resolve));
    coreAt = `127.0.0.1:${(core.address() as AddressInfo).port}`;
    node = spawn(program(), ["outbound-gate", `http://${coreAt}`, folder], { stdio: ["pipe", "pipe", "inherit"] });
    const line = await Promise.race([
      once(readline.createInterface({ input: node.stdout! }), "line").then(([first]) => first as string),
      once(node, "exit").then(() => { throw new Error("lina-node ended before it served the gate: build it with --features test-tools"); }),
    ]);
    gateEnv = JSON.parse(line) as Record<string, string>;
    daemon = spawn(process.execPath, ["src/main.ts", "--port", "0"], {
      cwd: path.join(import.meta.dirname, ".."),
      env: { ...process.env, ...gateEnv },
      stdio: ["ignore", "pipe", "inherit"],
    });
    hostUrl = await listening(daemon);
  });
  after(async () => {
    for (const [child, stop] of [[daemon, () => daemon.kill("SIGTERM")], [node, () => node.stdin!.end()]] as const) {
      if (child === undefined || child.exitCode !== null) continue;
      const exited = once(child, "exit");
      stop();
      await exited;
    }
    core?.close();
    await fs.rm(folder, { recursive: true, force: true });
  });

  it("holds an undeclared send to a public host, and keeps loopback and the core from a page", async () => {
    const post = async (route: string, body: unknown) => {
      const response = await fetch(`${hostUrl}${route}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
      return { status: response.status, body: (await response.json()) as { text?: string; error?: string } };
    };
    const start = { url: "about:blank", origins: { a: "http://a.invalid", b: "http://b.invalid" }, control: `http://${coreAt}`, runDir: folder };
    assert.equal((await post("/v1/runs", { id: "gate", start })).status, 201);
    const page = `<p id="out"></p><script>
      const end = (p) => p.then(() => "reached", () => "network error");
      const send = (url) => end(fetch(url, { method: "POST", mode: "no-cors", body: "secret" }));
      const image = new Promise((ok, no) => { const i = new Image(); i.onload = ok; i.onerror = no; i.src = "http://${coreAt}/image"; });
      const socket = new Promise((ok, no) => { const s = new WebSocket("ws://${coreAt}/socket"); s.onopen = ok; s.onerror = no; });
      Promise.all([send("http://${PUBLIC}/plain"), send("https://${PUBLIC}/tls"), send("http://${coreAt}/fetch"), end(image), end(socket)])
        .then((ends) => { out.textContent = "ended: " + ends.join(", "); });</script>`;
    const opened = await post("/v1/runs/gate/call", { action: "open", url: `data:text/html,${encodeURIComponent(page)}` });
    const done = await post("/v1/runs/gate/call", { action: "wait_for_text", text: "ended: " });
    assert.equal(done.status, 200, done.body.error);

    // The core hears of the TLS send only when Chromium accepted the certificate of the gate.
    assert.deepEqual(
      asked.toSorted((x, y) => x.host.localeCompare(y.host)),
      [{ host: `http://${PUBLIC}:80`, size: 6, page: true }, { host: `https://${PUBLIC}:443`, size: 6, page: true }],
    );
    assert.deepEqual(reached, []);
    const ended = await post("/v1/runs/gate/call", { action: "wait_for_text", text: `ended: ${Array(5).fill("network error").join(", ")}` });
    assert.equal(ended.status, 200, ended.body.error);
    const lines = `${opened.body.text}\n${done.body.text}\n${ended.body.text}`;
    assert.match(lines, new RegExp(`POST http://${PUBLIC} got no answer: the gate held it back`));
    assert.match(lines, new RegExp(`POST https://${PUBLIC} got no answer: the gate held it back`));
    assert.match(lines, new RegExp(`the gate refused POST http://${coreAt}`));

    const tools = new HostTools(hostUrl, "gate");
    await assert.rejects(tools.request({ url: `http://${coreAt}/request` }), /the gate refused GET/);
    asked.length = 0;
    await assert.rejects(tools.request({ url: `https://${NAME}/request`, method: "POST", body: { a: 1 } }), /POST https:\/\/public\.example got no answer: the gate held it back/);
    assert.deepEqual(asked, [{ host: `https://${NAME}:443`, size: 7, page: true }]);
    assert.deepEqual(reached, []);
    const audit = (await fs.readFile(path.join(folder, "outbound.jsonl"), "utf8")).trim().split("\n").map((line) => JSON.parse(line) as { host: string; outcome: string });
    assert.ok(audit.every((line) => line.outcome === "refused"));
    const hosts = audit.map((line) => line.host);
    assert.deepEqual(hosts.filter((host) => host.includes("://")).toSorted(), [`http://${PUBLIC}:80`, `https://${PUBLIC}:443`, `https://${NAME}:443`]);
    assert.ok(hosts.includes(coreAt), "a refused connection leaves a line too");
  });

  it("holds a send of a signed-in run too, over https with the gate's certificate", async (t) => {
    const profiles = new Profiles(path.join(folder, "node"));
    t.after(() => profiles.stop());
    const site = `https://${NAME}`;
    const { url, run } = await profiles.open(randomUUID(), 1, [site], path.join(folder, "leased"), gateEnv);
    asked.length = 0;
    const tools = new HostTools(url!, run!);
    await assert.rejects(tools.request({ url: `${site}/order`, method: "POST", body: { a: 1 } }), /POST https:\/\/public\.example got no answer: the gate held it back/);
    assert.deepEqual(asked, [{ host: `${site}:443`, size: 7, page: true }]);
    asked.length = 0;
    const opened = await fetch(`${url}/v1/runs/${run}/call`, { method: "POST", body: JSON.stringify({ action: "open", url: `${site}/?q=1` }) });
    assert.equal(opened.status, 422);
    // The core hears of a page's https request only when Chromium accepted the certificate of the gate.
    assert.ok(asked.length > 0, "Chromium did not accept the gate's certificate");
    assert.ok(asked.every((ask) => ask.host === `${site}:443` && ask.page === true), JSON.stringify(asked));
    await assert.rejects(tools.request({ url: `http://${coreAt}/` }), /is not part of it/);
    assert.deepEqual(reached, []);
  });
});

interface Answer {
  url?: string;
  run?: string;
  pid?: number;
  error?: string;
  closed?: boolean;
}

/** The node's own code that turns a lease into a profile folder and a host, driven by `lina-node browser-profiles`. */
class Profiles {
  readonly folder: string;
  readonly #node: ChildProcess;
  readonly #answers: AsyncIterator<string>;
  readonly #saved = new Map<string, () => void>();

  constructor(folder: string) {
    this.folder = folder;
    mkdirSync(folder);
    this.#node = spawn(program(), ["browser-profiles", folder, path.join(import.meta.dirname, "../src/main.ts")], { stdio: ["pipe", "pipe", "inherit"] });
    this.#answers = this.#lines();
  }

  async *#lines(): AsyncGenerator<string> {
    const answers: string[] = [];
    let wake = () => {};
    readline.createInterface({ input: this.#node.stdout! }).on("line", (line) => {
      const { saved } = JSON.parse(line) as { saved?: string };
      if (saved !== undefined) return this.#saved.get(saved)!();
      answers.push(line);
      wake();
    });
    for (;;) {
      while (answers.length > 0) yield answers.shift()!;
      await new Promise<void>((resolve) => (wake = resolve));
    }
  }

  async #ask(ask: object): Promise<Answer> {
    this.#node.stdin!.write(`${JSON.stringify(ask)}\n`);
    return JSON.parse((await this.#answers.next()).value as string) as Answer;
  }

  open(profile: string, generation: number, sites: string[], run_dir: string, gate: Record<string, string>): Promise<Answer> {
    const lease = { run: randomUUID(), claim_generation: 1, profile, profile_generation: generation, name: "work", sites, expires_at: Math.floor(Date.now() / 1000) + 3600, headed: false };
    return this.#ask({ open: { lease, run_dir, gate } });
  }

  /** The run is over: the node asks its host to end, and ends it after `secs`. `saved` settles when the host has ended. */
  async close(profile: string, secs = 60): Promise<{ saved: Promise<void> }> {
    const saved = new Promise<void>((resolve) => this.#saved.set(profile, resolve));
    await this.#ask({ close: { profile, limit: { secs, nanos: 0 } } });
    return { saved };
  }

  /** What the node answers when the core asks whether this generation is closed. */
  async closed(profile: string, profile_generation: number): Promise<boolean> {
    return (await this.#ask({ closed: { profile, profile_generation } })).closed!;
  }

  async stop(): Promise<void> {
    const exited = once(this.#node, "exit");
    this.#node.stdin!.end();
    await exited;
  }
}

/** The one Chromium that was started on this profile folder. Its own child processes, which name a type, do not count. */
async function browserOn(folder: string): Promise<number> {
  const pids: number[] = [];
  for (const entry of await fs.readdir("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    const args = (await fs.readFile(`/proc/${entry}/cmdline`, "utf8").catch(() => "")).split("\0");
    if (args.includes(`--user-data-dir=${folder}`) && !args.some((arg) => arg.startsWith("--type="))) pids.push(Number(entry));
  }
  assert.equal(pids.length, 1, `the browsers on the folder: ${pids}`);
  return pids[0]!;
}

describe("a browser profile the node keeps", () => {
  let site: http.Server;
  let origin: string;
  let gate: Gate;
  let folder: string;

  before(async () => {
    folder = await fs.mkdtemp(path.join(os.tmpdir(), "host-node-profiles-"));
    site = http.createServer((req, res) => {
      const login = /^\/login\/(\w+)$/.exec(req.url!)?.[1];
      const who = login ?? /who=(\w+)/.exec(req.headers.cookie ?? "")?.[1] ?? "stranger";
      res.writeHead(200, { "content-type": "text/html", ...(login ? { "set-cookie": `who=${login}; Max-Age=86400; Path=/` } : {}) }).end(`<h1>Hello ${who}</h1>`);
    });
    await new Promise<void>((resolve) => site.listen(0, "127.0.0.1", resolve));
    origin = `http://127.0.0.1:${(site.address() as AddressInfo).port}`;
    // The node's gate lets no page reach a local site, so the suite's stands in for it here.
    gate = await startGate([origin]);
  });
  after(async () => {
    site.closeAllConnections();
    site.close();
    await gate.stop();
    await fs.rm(folder, { recursive: true, force: true });
  });

  it("outlives each run's folder, and its next run waits for a late save and then sees the updated session", async (t) => {
    const node = path.join(folder, "node");
    const profiles = new Profiles(node);
    t.after(() => profiles.stop());
    const [work, home] = [randomUUID(), randomUUID()];
    const open = (profile: string, generation: number, run: string) => profiles.open(profile, generation, [origin], path.join(folder, run), { HTTP_PROXY: gate.url });
    const visit = async (host: Answer, route: string) => {
      const call = async (body: object) => {
        const response = await fetch(`${host.url}/v1/runs/${host.run}/call`, { method: "POST", body: JSON.stringify(body) });
        return (await response.json()) as { text?: string; error?: string };
      };
      const opened = await call({ action: "open", url: `${origin}${route}` });
      assert.equal(opened.error, undefined);
      return /Hello (\w+)/.exec((await call({ action: "snapshot" })).text!)![1];
    };

    const first = await open(work, 1, "run-1");
    assert.equal(first.error, undefined);
    assert.equal(await visit(first, "/login/ada"), "ada");
    assert.equal(await visit(first, "/login/grace"), "grace", "the session changes just before the run ends");
    // The host cannot save until it goes on.
    process.kill(first.pid!, "SIGSTOP");
    const { saved } = await profiles.close(work);
    assert.equal(await profiles.closed(work, 1), false);
    assert.match((await open(work, 2, "run-2")).error!, /still has the profile/);
    const other = await open(home, 1, "run-3");
    assert.equal(await visit(other, "/"), "stranger", "another account goes on meanwhile");

    process.kill(first.pid!, "SIGCONT");
    await saved;
    await fs.rm(path.join(folder, "run-1"), { recursive: true });
    assert.equal(await profiles.closed(work, 1), true);
    assert.match((await open(work, 1, "run-4")).error!, /the lease of the profile is over/);
    const second = await open(work, 2, "run-2");
    assert.equal(second.error, undefined);
    assert.equal(await visit(second, "/"), "grace");
    assert.equal((await fs.stat(path.join(node, "browser-profiles", work))).mode & 0o777, 0o700);
    for (const profile of [work, home]) await (await profiles.close(profile)).saved;
  });

  it("comes free when its host hangs, also when the browser hangs with it", async (t) => {
    const node = path.join(folder, "node-that-hangs");
    const profiles = new Profiles(node);
    t.after(() => profiles.stop());
    for (const what of ["the host alone", "the host and its browser"]) {
      const profile = randomUUID();
      const host = await profiles.open(profile, 1, [origin], path.join(folder, `run-${profile}`), { HTTP_PROXY: gate.url });
      assert.equal(host.error, undefined);
      const browser = await browserOn(path.join(node, "browser-profiles", profile));
      process.kill(host.pid!, "SIGSTOP");
      if (what !== "the host alone") process.kill(browser, "SIGSTOP");
      await (await profiles.close(profile, 1)).saved;
      assert.equal(await profiles.closed(profile, 1), true, `${what} hung`);
    }
  });

  it("gives no address when the gate is not there", async (t) => {
    const profiles = new Profiles(path.join(folder, "node-without-gate"));
    t.after(() => profiles.stop());
    assert.match((await profiles.open(randomUUID(), 1, [origin], path.join(folder, "run-5"), {})).error!, /ended before it was ready/);
  });
});
