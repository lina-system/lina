// Behaviour of a run through its call surface, on a real Chromium.
import * as assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { after, before, describe, it } from "node:test";
import { type Gate, startGate } from "../../../tests/browser/src/gate.ts";
import { type GatedBrowser, launch } from "../src/egress.ts";
import { Run, Runs } from "../src/run.ts";

const PAGES: Record<string, string> = {
  "/list": `<ul id="l"></ul><button id="shuffle">Shuffle</button><script>
    const render = (ids) => { l.replaceChildren(); for (const id of ids) { const li = document.createElement("li"); const b = document.createElement("button"); b.textContent = "Archive " + id; b.onclick = () => document.title = "archived " + id; li.append(b); l.append(li); } };
    render(["INV-1", "INV-2"]); shuffle.onclick = () => render(["INV-2", "INV-1"]);</script>`,
  "/twin": `<button onclick="document.title='first'">Save</button><button onclick="document.title='second'">Save</button>`,
  "/swap": `<button onclick="document.title='wiped'">Wipe</button><button>Keep</button>`,
  "/rows": `<div id="a"><button onclick="document.title='first'">Archive</button></div><div><button onclick="document.title='second'">Archive</button></div><button onclick="a.remove()">Remove first</button>`,
  "/other": `<h1>Other</h1>`,
  "/expired": `<form method="post" action="/moved"><button>Send</button></form>`,
  "/silent": `<button onclick="fetch('/other'); fetch('/save', { method: 'POST', body: 'x' })">Save</button>`,
  "/confirm": `<button onclick="document.title = confirm('Delete everything?') ? 'deleted' : 'kept'">Delete</button>`,
};

describe("a run", () => {
  let browser: GatedBrowser;
  let gate: Gate;
  let server: http.Server;
  let base: string;
  let runDir: string;
  let run: Run;

  before(async () => {
    server = http.createServer((req, res) => {
      if (req.method === "POST" && req.url === "/moved") return res.writeHead(303, { location: "/other?token=abc" }).end();
      res.writeHead(200, { "content-type": "text/html" }).end(`<title>t</title>${PAGES[req.url!] ?? ""}`);
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    gate = await startGate([base]);
    browser = await launch(gate.url);
    runDir = await fs.mkdtemp(path.join(os.tmpdir(), "host-run-"));
  });
  after(async () => {
    await browser.close();
    await gate.stop();
    server.close();
    await fs.rm(runDir, { recursive: true, force: true });
  });

  const start = () => ({ url: base, origins: { a: base, b: base }, control: base, runDir });
  const refOf = (text: string, line: RegExp) => /\[ref=([a-z0-9]+)\]/.exec(text.split("\n").find((l) => line.test(l))!)![1]!;

  it("recovers a ref whose node was replaced only by its role and name, and says so", async () => {
    run = await Run.create("recover", start(), browser);
    await run.call({ action: "open", url: `${base}/list` });
    const first = await run.call({ action: "snapshot" });
    const ref = refOf(first.text, /Archive INV-1/);
    await run.call({ action: "click", role: "button", name: "Shuffle" });
    const result = await run.call({ action: "click", ref });
    assert.equal(result.text, `ref ${ref} was stale; clicked the only button "Archive INV-1"`);
    assert.match((await run.call({ action: "tabs" })).text, /archived INV-1/);
    await run.release();
  });

  it("never recovers a ref that a scoped snapshot printed, when its name repeats outside the scope", async () => {
    run = await Run.create("scoped-only", start(), browser);
    await run.call({ action: "open", url: `${base}/rows` });
    const ref = refOf((await run.call({ action: "snapshot", scope: "#a" })).text, /button "Archive"/);
    await run.call({ action: "click", role: "button", name: "Remove first" });
    await assert.rejects(run.call({ action: "click", ref }), /no longer resolves/);
    assert.doesNotMatch((await run.call({ action: "tabs" })).text, /"title":"second"/);
    await run.release();
  });

  it("keeps a ref not recoverable when a scoped snapshot prints it again after a full one saw its namesake", async () => {
    run = await Run.create("scoped-after-full", start(), browser);
    await run.call({ action: "open", url: `${base}/rows` });
    await run.call({ action: "snapshot" });
    const ref = refOf((await run.call({ action: "snapshot", scope: "#a" })).text, /button "Archive"/);
    await run.call({ action: "click", role: "button", name: "Remove first" });
    await assert.rejects(run.call({ action: "click", ref }), /no longer resolves/);
    assert.doesNotMatch((await run.call({ action: "tabs" })).text, /"title":"second"/);
    await run.release();
  });

  it("refuses a ref minted before a navigation, and a role and name that match twice", async () => {
    run = await Run.create("refuse", start(), browser);
    await run.call({ action: "open", url: `${base}/twin` });
    const snapshot = await run.call({ action: "snapshot" });
    await assert.rejects(run.call({ action: "click", role: "button", name: "Save" }), /2 elements match role button named "Save"; use a ref/);
    await run.call({ action: "goto", url: `${base}/twin` });
    await assert.rejects(run.call({ action: "click", ref: refOf(snapshot.text, /button "Save"/) }), /take a new snapshot/);
    const fresh = await run.call({ action: "snapshot" });
    await run.call({ action: "click", ref: refOf(fresh.text, /button "Save"/) });
    await run.release();
  });

  it("keeps a ref printed before a navigation refused after a fresh snapshot mints refs in the new document", async () => {
    run = await Run.create("generation", start(), browser);
    await run.call({ action: "open", url: `${base}/twin` });
    const old = refOf((await run.call({ action: "snapshot" })).text, /button "Save"/);
    await run.call({ action: "goto", url: `${base}/swap` });
    const fresh = refOf((await run.call({ action: "snapshot" })).text, /button "Wipe"/);
    assert.notEqual(fresh, old);
    await assert.rejects(run.call({ action: "click", ref: old }), /from before the page changed/);
    await run.release();
  });

  it("refuses a ref of one tab on another and names the tab it belongs to", async () => {
    run = await Run.create("tabs", start(), browser);
    const first = (await run.call({ action: "open", url: `${base}/twin` })).text;
    const ref = refOf((await run.call({ action: "snapshot" })).text, /button "Save"/);
    await run.call({ action: "open", url: `${base}/twin` });
    const other = refOf((await run.call({ action: "snapshot" })).text, /button "Save"/);
    assert.notEqual(other, ref);
    await assert.rejects(run.call({ action: "click", ref }), new RegExp(`belongs to tab ${first}`));
    await run.release();
  });

  it("does not recover a ref whose role and name were not unique when it was printed", async () => {
    run = await Run.create("twin-recover", start(), browser);
    await run.call({ action: "open", url: `${base}/rows` });
    const ref = refOf((await run.call({ action: "snapshot" })).text, /button "Archive"/);
    await run.call({ action: "click", role: "button", name: "Remove first" });
    await assert.rejects(run.call({ action: "click", ref }), /no longer resolves/);
    assert.match((await run.call({ action: "tabs" })).text, /"title":"t"/);
    await run.release();
  });

  it("dismisses a confirm and names it in the result of the call", async () => {
    run = await Run.create("dialog", start(), browser);
    await run.call({ action: "open", url: `${base}/confirm` });
    const result = await run.call({ action: "click", role: "button", name: "Delete" });
    assert.match(result.text, /dialog: confirm "Delete everything\?" was dismissed/);
    assert.match((await run.call({ action: "tabs" })).text, /kept/);
    await run.release();
  });

  it("names the request a click sent and its answer when the page shows nothing new, and no read", async () => {
    run = await Run.create("sent", start(), browser);
    await run.call({ action: "open", url: `${base}/silent` });
    const result = await run.call({ action: "click", role: "button", name: "Save" });
    assert.equal(result.text, `clicked button "Save"\nthe page sent POST ${base}/save: 200`);
    await run.release();
  });

  it("names where a form post's redirect leads, without its query", async () => {
    run = await Run.create("redirect", start(), browser);
    await run.call({ action: "open", url: `${base}/expired` });
    const result = await run.call({ action: "click", role: "button", name: "Send" });
    assert.equal(result.text, `clicked button "Send"\nthe page sent POST ${base}/moved: 303 to ${base}/other`);
    await run.release();
  });

  it("counts a malformed call as a step and an observation, and ends with only kept tabs open", async () => {
    run = await Run.create("end", start(), browser);
    const home = (await run.call({ action: "open", url: `${base}/other` })).text;
    await run.call({ action: "open", url: `${base}/other` });
    await run.call({ action: "keep", tab: home });
    await assert.rejects(run.call({ action: "click" }), /needs a "ref"/);
    await assert.rejects(run.call({ action: "click_at", x: 99999, y: 1 }), /outside the .* viewport/);
    const end = await run.end();
    assert.equal(end.steps, 5);
    assert.equal(end.observations.length, 5);
    assert.match(end.observations[3]!.text, /^error: click needs/);
    await assert.rejects(run.call({ action: "tabs" }), /the run has ended/);
    assert.deepEqual(browser.contexts().flatMap((c) => c.pages()).map((p) => p.url()), [`${base}/other`]);
    await run.release();
  });

  it("serves the calls it accepted before it ends, then refuses new ones without counting them", async () => {
    run = await Run.create("drain", start(), browser);
    const opened = run.call({ action: "open", url: `${base}/other` });
    const ended = run.end();
    await assert.rejects(run.call({ action: "tabs" }), /the run has ended/);
    assert.equal((await opened).text, "t1");
    const end = await ended;
    assert.equal(end.steps, 1);
    assert.deepEqual(browser.contexts().flatMap((c) => c.pages()), []);
    await run.release();
  });

  it("lets only one of two concurrent creates of an id succeed, and keeps a run registered until its release finishes", async () => {
    const runs = new Runs(browser);
    const created = await Promise.allSettled([runs.create("dup", start()), runs.create("dup", start())]);
    assert.deepEqual(created.map((r) => r.status).sort(), ["fulfilled", "rejected"]);
    const first = runs.release("dup");
    assert.ok(runs.get("dup"), "the run was dropped before its contexts closed");
    await Promise.all([first, runs.release("dup")]);
    assert.equal(runs.get("dup"), undefined);
    await runs.create("dup", start());
    await runs.releaseAll();
  });

  it("closes a run whose release arrives while it is still being created", async () => {
    const runs = new Runs(browser);
    const contexts = browser.contexts().length;
    const creating = runs.create("racing", start());
    await runs.release("racing");
    const run = await creating;
    assert.equal(runs.get("racing"), undefined);
    assert.equal(browser.contexts().length, contexts, "the released run left its context open");
    await assert.rejects(run.call({ action: "open", url: base }), /the run has ended/);
  });
});
