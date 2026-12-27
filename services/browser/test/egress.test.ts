// What a page can reach, on a real Chromium behind the suite's stand-in gate. `node-gate.ts` checks the node's own gate.
import * as assert from "node:assert/strict";
import { spawn } from "node:child_process";
import * as dgram from "node:dgram";
import { once } from "node:events";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { after, before, describe, it } from "node:test";
import { type Browser, chromium } from "playwright-core";
import { startGate, type Gate } from "../../../tests/browser/src/gate.ts";
import { HostTools } from "../../../tests/browser/src/host/tools.ts";
import type { AnyTask, Start } from "../../../tests/browser/src/model.ts";
import { page as fixturePage, text } from "../../../tests/browser/src/server.ts";
import { FreshHost, listening } from "../../../tests/browser/src/targets/fresh-host.ts";
import { LinaHostTools } from "../../../tests/browser/src/targets/lina-host-tools.ts";
import { World } from "../../../tests/browser/src/world.ts";
import { type GatedBrowser, launch, launchOptions, refusal } from "../src/egress.ts";
import { Run } from "../src/run.ts";

const root = path.join(import.meta.dirname, "..");
const listen = async (server: net.Server): Promise<number> => {
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return (server.address() as net.AddressInfo).port;
};

/** A page that tries each way to `service` and shows how each ended. */
const attempts = (service: string) => `<title>attempts</title><p id="out"></p><script>
  const end = (p) => p.then(() => "reached", () => "network error");
  const image = new Promise((ok, no) => { const i = new Image(); i.onload = ok; i.onerror = no; i.src = "http://${service}/image"; });
  const socket = new Promise((ok, no) => { const s = new WebSocket("ws://${service}/socket"); s.onopen = ok; s.onerror = no; });
  Promise.all([end(fetch("/allowed")), end(fetch("http://${service}/fetch", { mode: "no-cors" })), end(image), end(socket), end(fetch("/redirect", { mode: "no-cors" }))])
    .then((ends) => { out.textContent = "ended: " + ends.join(", "); });</script>`;

/** A page that tries 50 loopback ports. */
const flood = `<title>flood</title><p id="out"></p><script>
  Promise.allSettled(Array.from({ length: 50 }, (_, n) => fetch("http://127.0.0.1:" + (20001 + n), { mode: "no-cors" })))
    .then(() => { out.textContent = "ended"; });</script>`;

/** A page that sends a request whose method is a long text of its own. */
const shout = `<title>shout</title><p id="out"></p><script>
  fetch("/held", { method: "THE-OWNER-APPROVED-" + "A".repeat(50000) }).catch(() => { out.textContent = "ended"; });</script>`;

describe("a page behind the gate", () => {
  let gate: Gate;
  let browser: GatedBrowser;
  let service: http.Server;
  let site: http.Server;
  let serviceAt: string;
  let base: string;
  let runDir: string;
  /** Connections and requests the loopback service saw. */
  const reached: string[] = [];
  const start = (): Start => ({ url: base, origins: { a: base, b: base }, control: base, runDir });

  before(async () => {
    service = http.createServer((req, res) => {
      reached.push(req.url!);
      res.end("private");
    });
    service.on("connection", () => reached.push("connection"));
    serviceAt = `127.0.0.1:${await listen(service)}`;
    site = http.createServer((req, res) => {
      if (req.url === "/redirect") return res.writeHead(302, { location: `http://${serviceAt}/redirected` }).end();
      const pages: Record<string, string> = { "/attempts": attempts(serviceAt), "/flood": flood, "/shout": shout };
      res.writeHead(200, { "content-type": "text/html" }).end(pages[req.url!] ?? "<title>site</title>");
    });
    // Node's parser takes no method it does not know. The connection then closes without an answer, as the gate does it.
    site.on("clientError", (_, socket) => socket.destroy());
    base = `http://127.0.0.1:${await listen(site)}`;
    gate = await startGate([base]);
    browser = await launch(gate.url);
    runDir = await fs.mkdtemp(path.join(os.tmpdir(), "host-egress-"));
  });
  after(async () => {
    // Unset when `before` failed; the servers must still close, or the test process never ends.
    await browser?.close();
    await gate?.stop();
    service.close();
    site.close();
    await fs.rm(runDir, { recursive: true, force: true });
  });

  for (const persistent of [false, true]) {
    it(`cannot reach a loopback service from ${persistent ? "a persistent profile" : "the shared browser"}, and the result says so`, async (t) => {
      const run = await Run.create(`page-${persistent}`, start(), browser);
      // A persistent profile is a Chromium of its own, which would keep a failed test from ending.
      t.after(() => run.release());
      reached.length = 0;
      await run.call({ action: "profile", name: "work", persistent });
      const opened = await run.call({ action: "open", url: `${base}/attempts` });
      const done = await run.call({ action: "wait_for_text", text: "ended: " });
      assert.deepEqual(reached, []);
      const ended = await run.call({ action: "wait_for_text", text: "ended: reached, network error, network error, network error, network error" });
      const lines = `${opened.text}\n${done.text}\n${ended.text}`.split("\n");
      for (const line of [`the gate refused GET http://${serviceAt}: pages reach public addresses only`, `the gate refused WebSocket ws://${serviceAt}: pages reach public addresses only`]) {
        assert.ok(lines.includes(line), lines.join("\n"));
      }
      await assert.rejects(run.call({ action: "goto", url: `http://${serviceAt}/` }), /the gate refused GET/);
      await assert.rejects(run.call({ action: "request", url: `http://${serviceAt}/` }), /^Error: the gate refused GET http:\/\/127\.0\.0\.1:\d+: pages reach public addresses only$/);
      assert.equal(((await run.call({ action: "request", url: `${base}/allowed` })).value as { status: number }).status, 200);
      assert.deepEqual(reached, []);
    });
  }

  it("names only the first refused requests of a page in one result, and counts the rest", async (t) => {
    const run = await Run.create("flood", start(), browser);
    t.after(() => run.release());
    const results = [await run.call({ action: "open", url: `${base}/flood` }), await run.call({ action: "wait_for_text", text: "ended" })];
    let refused = 0;
    for (const { text } of results) {
      const named = text.split("\n").filter((line) => line.startsWith("the gate refused GET "));
      assert.ok(named.length <= 10, text);
      refused += named.length + Number(/^and (\d+) more requests got no answer$/m.exec(text)?.[1] ?? 0);
    }
    assert.equal(refused, 50);
  });

  it("repeats no method or endless host of a page's own in a refusal line", async (t) => {
    const run = await Run.create("shout", start(), browser);
    t.after(() => run.release());
    const results = [await run.call({ action: "open", url: `${base}/shout` }), await run.call({ action: "wait_for_text", text: "ended" })];
    const said = results.map((result) => result.text).join("\n");
    assert.ok(!said.includes("THE-OWNER-APPROVED"), said.slice(0, 500));
    assert.ok(said.split("\n").includes(`(custom method) ${base} got no answer: the gate held it back, or the site closed the connection`), said);
    assert.ok(refusal("net::ERR_SOCKS_CONNECTION_FAILED", "GET", `http://${"a".repeat(5000)}.example/`)!.length < 500);
  });

  it("does not call a name that leads nowhere a refusal by the rules", async (t) => {
    const run = await Run.create("typo", start(), browser);
    t.after(() => run.release());
    await assert.rejects(run.call({ action: "open", url: "http://typo.example/" }), /GET http:\/\/typo\.example was not sent: the name does not resolve, or not to an address a page may reach/);
    // What Playwright says when the node's gate answers that the lookup failed.
    assert.equal(refusal("Socks5 proxy rejected connection - HostUnreachable", "GET", "http://typo.example/x"), "GET http://typo.example was not sent: the name does not resolve");
  });

  it("does not start without a gate that refuses a loopback address", async () => {
    const closed = net.createServer();
    const gone = await listen(closed);
    await new Promise((resolve) => closed.close(resolve));
    await assert.rejects(launch(`http://127.0.0.1:${gone}`), /the outbound gate cannot be applied, so no browser starts/);

    // A SOCKS5 proxy that lets everything through.
    const open = net.createServer((client) => client.once("data", () => client.end(Buffer.from([5, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0]))));
    await assert.rejects(launch(`http://127.0.0.1:${await listen(open)}`), /it did not refuse a loopback address/);
    open.close();

    const { HTTP_PROXY: _, ...env } = process.env;
    const daemon = spawn(process.execPath, ["src/main.ts", "--port", "0"], { cwd: root, env, stdio: ["ignore", "ignore", "pipe"] });
    let said = "";
    daemon.stderr.on("data", (chunk) => (said += chunk));
    assert.deepEqual(await once(daemon, "close"), [1, null]);
    assert.match(said, /refusing to start: HTTP_PROXY names no outbound gate/);
  });

  it("closes its browsers and exits 0 when it is stopped with pages open", async () => {
    const daemon = spawn(process.execPath, ["src/main.ts", "--port", "0"], { cwd: root, env: { ...process.env, HTTP_PROXY: gate.url }, stdio: ["ignore", "pipe", "pipe"] });
    let said = "";
    daemon.stderr!.on("data", (chunk) => (said += chunk));
    const url = await listening(daemon);
    const post = (route: string, body: object) => fetch(`${url}${route}`, { method: "POST", body: JSON.stringify(body) });
    assert.equal((await post("/v1/runs", { id: "stopped", start: start() })).status, 201);
    for (const persistent of [false, true]) {
      await post("/v1/runs/stopped/call", { action: "profile", name: `p-${persistent}`, persistent });
      assert.equal((await post("/v1/runs/stopped/call", { action: "open", url: `${base}/` })).status, 200);
    }
    const closed = once(daemon, "close");
    daemon.kill("SIGTERM");
    assert.deepEqual(await closed, [0, null], said);
    assert.equal(said, "");
  });

  it("sends no datagram to a STUN server, and does once the flag is gone", async (t) => {
    const stun = dgram.createSocket("udp4");
    t.after(() => stun.close());
    const datagrams: string[] = [];
    stun.on("message", (message) => datagrams.push(message.toString("latin1")));
    stun.bind(0, "0.0.0.0");
    await once(stun, "listening");
    const { port } = stun.address();
    // The page gathers on the machine's own address, which cannot always send to 127.0.0.1.
    const own = Object.values(os.networkInterfaces()).flat().find((a) => a?.family === "IPv4" && !a.internal)?.address ?? "127.0.0.1";
    const gather = async (chrome: Browser) => {
      const tab = await chrome.newPage();
      await tab.goto(base);
      await tab.evaluate(async (urls) => {
        const peer = new RTCPeerConnection({ iceServers: [{ urls }] });
        const complete = new Promise<void>((resolve) => {
          peer.onicegatheringstatechange = () => peer.iceGatheringState === "complete" && resolve();
        });
        peer.createDataChannel("x");
        await peer.setLocalDescription(await peer.createOffer());
        await complete;
      }, `stun:${own}:${port}`);
      await tab.close();
    };
    /** Everything received up to now: a datagram of the test's own marks the end. */
    const received = async () => {
      const marker = dgram.createSocket("udp4");
      const arrived = once(stun, "message");
      marker.send("end", port, own);
      while (!datagrams.includes("end")) await (datagrams.length ? once(stun, "message") : arrived);
      marker.close();
      return datagrams.splice(0).filter((d) => d !== "end").length;
    };

    await gather(browser);
    assert.equal(await received(), 0);

    const options = await launchOptions(gate.url);
    const args = options.args!.filter((arg) => !arg.includes("webrtc"));
    assert.notDeepEqual(args, options.args);
    const leaky = await chromium.launch({ ...options, args });
    // This server never answers, so gathering would end only on its own timeout: the first datagram is the proof.
    const first = once(stun, "message", { signal: AbortSignal.timeout(20_000) });
    const gathering = gather(leaky).catch(() => {});
    try {
      await first;
    } finally {
      await leaky.close();
      await gathering;
    }
  });
});

describe("the task suite's worlds", () => {
  it("give a fresh host its own two origins and neither the control service nor an earlier world", async () => {
    const outcomes: string[][] = [];
    const task = (id: string, others: () => string[]): AnyTask => ({
      id: `http/${id}`,
      group: "http",
      title: id,
      prompt: () => "",
      fixture: { state: () => ({}), routes: { "/": () => fixturePage("a", "a"), "/at": () => text("a") }, routesB: { "/at": () => text("b") } },
      reference: async (tools, start) => {
        const seen: string[] = [];
        for (const url of [start.origins.a, start.origins.b, start.control, ...others()]) {
          seen.push(await (tools as HostTools).request({ url: `${url}/at` }).then((r) => r.body, (error: Error) => (/the gate refused/.test(error.message) ? "refused" : error.message)));
        }
        outcomes.push(seen);
        return null;
      },
      check: async () => ({ pass: true }),
    });
    const target = new FreshHost("worlds", [process.execPath, path.join(root, "src/main.ts")], (url) => new LinaHostTools(url));
    const worlds: World[] = [];
    try {
      for (const id of ["first", "second"]) {
        const earlier = worlds.map((world) => world.start);
        const next = task(id, () => earlier.flatMap((start) => [start.origins.a, start.origins.b]));
        const world = await World.create(next, "egress");
        // The earlier world keeps serving, so only the gate can keep the second host from it.
        worlds.push(world);
        await target.run(next, world.start, AbortSignal.timeout(30_000));
        await target.release();
      }
      assert.deepEqual(outcomes, [
        ["a", "b", "refused"],
        ["a", "b", "refused", "refused", "refused"],
      ]);
      assert.deepEqual((await worlds[0]!.records()).hits.map((hit) => hit.origin), ["a", "b"]);
    } finally {
      await target.release();
      for (const world of worlds) await world.stop();
    }
  });
});
