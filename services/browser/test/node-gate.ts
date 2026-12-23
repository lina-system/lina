// `LINA_NODE=<lina-node built with --features test-tools> npm run test:gate`: the daemon behind the node's production
// gate, with a stand-in for the core only. The public address is never contacted: the gate holds each send before it
// connects. NAME must resolve to that address through the hosts file, so that no DNS server is asked
// (docs/core/browser.md gives the container flag).
import * as assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import * as dns from "node:dns/promises";
import { once } from "node:events";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import * as readline from "node:readline";
import { after, before, describe, it } from "node:test";
import { HostTools } from "../../../tests/browser/src/host/tools.ts";
import { listening } from "../../../tests/browser/src/targets/fresh-host.ts";

const PUBLIC = "93.184.215.14";
const NAME = "public.example";

describe("the browser host behind the node gate", () => {
  let folder: string;
  let core: http.Server;
  let coreAt: string;
  let node: ChildProcess;
  let daemon: ChildProcess;
  let hostUrl: string;
  /** Sends the gate asked the core about, and every other request the core received. */
  const asked: { host: string; size: number | null; page?: boolean }[] = [];
  const reached: string[] = [];

  before(async () => {
    const program = process.env.LINA_NODE;
    if (!program) throw new Error("LINA_NODE names no lina-node built with --features test-tools");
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
    node = spawn(program, ["outbound-gate", `http://${coreAt}`, folder], { stdio: ["pipe", "pipe", "inherit"] });
    const line = await Promise.race([
      once(readline.createInterface({ input: node.stdout! }), "line").then(([first]) => first as string),
      once(node, "exit").then(() => { throw new Error("lina-node ended before it served the gate: build it with --features test-tools"); }),
    ]);
    daemon = spawn(process.execPath, ["src/main.ts", "--port", "0"], {
      cwd: path.join(import.meta.dirname, ".."),
      env: { ...process.env, ...(JSON.parse(line) as Record<string, string>) },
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
    assert.deepEqual(hosts.filter((host) => host.includes("://")).toSorted(), [`http://${PUBLIC}:80`, `https://${NAME}:443`, `https://${PUBLIC}:443`]);
    assert.ok(hosts.includes(coreAt), "a refused connection leaves a line too");
  });
});
