// The actions that always ask the person, and the tab a hand-over gives to the person, through a run's call surface
// on a real Chromium. Each approval goes to the run's LINA services every time; a denial leaves nothing done.
import * as assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { after, before, beforeEach, describe, it } from "node:test";
import { type Gate, startGate } from "../../../tests/browser/src/gate.ts";
import { type GatedBrowser, launch } from "../src/egress.ts";
import { Run } from "../src/run.ts";

const PAGES: Record<string, string> = {
  "/form": `<title>form</title><label>Name <input id="name"></label><label>Password <input id="pw" type="password"></label>
    <label>Card number <input id="card" autocomplete="cc-number"></label>
    <label>Expiry <select id="exp" autocomplete="billing cc-exp-month"><option>01</option><option>02</option></select></label>
    <secure-field id="closed" tabindex="0"></secure-field><iframe id="frame" title="Payment" src="FRAME"></iframe>
    <script>customElements.define("secure-field", class extends HTMLElement { constructor() { super(); this.attachShadow({ mode: "closed", delegatesFocus: true }).innerHTML = '<input aria-label="Secret">'; } });</script>`,
  "/frame": `<label>Frame password <input id="fpw" type="password"></label>`,
  "/oauth": `<title>oauth</title><a href="/oauth/authorize?client_id=shop-app&scope=email&redirect_uri=x">Sign in with Example</a>
    <form action="/oauth/authorize" method="get"><input type="hidden" name="client_id" value="shop-app"><button>Connect</button></form>
    <form action="/oauth/authorize"><button name="client_id" value="shop-app">Link account</button></form>
    <a href="/other">Plain link</a>`,
  // The same links in a frame that fills the top of the page, for a click at a point.
  "/oauth-frame": `<title>framed</title><style>body{margin:0}</style><iframe src="/oauth-top" style="border:0;width:400px;height:100px"></iframe>`,
  "/oauth-top": `<style>body{margin:0}</style><a style="display:block;height:100px" href="/oauth/authorize?client_id=shop-app">Sign in with Example</a>`,
  "/download-on-load": `<title>download</title><script>location.href = "/file.csv";</script>`,
  "/download": `<title>download</title><a href="/file.csv" download="report.csv">Download report</a>`,
  "/other": `<title>other</title><h1>Other</h1>`,
};

describe("always-ask actions and the held tab", () => {
  let browser: GatedBrowser;
  let gate: Gate;
  let server: http.Server;
  let frameServer: http.Server;
  let base: string;
  let runDir: string;
  const approvals: { action: string; detail: string; tab?: string; origin?: string; profile: string }[] = [];
  const asked: string[] = [];
  let grant = true;
  /** The answer of the next hand-over, and a promise that holds it back until the test lets go. */
  let returned = true;
  let holdHandOff: Promise<void> = Promise.resolve();

  before(async () => {
    // Another site, so its frame is cross-origin to the page.
    frameServer = http.createServer((_req, res) => res.writeHead(200, { "content-type": "text/html" }).end(PAGES["/frame"]));
    await new Promise<void>((resolve) => frameServer.listen(0, "127.0.0.1", resolve));
    const frameUrl = `http://localhost:${(frameServer.address() as AddressInfo).port}/frame`;
    server = http.createServer(async (req, res) => {
      asked.push(req.url!);
      const json = (value: unknown) => res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(value));
      let body = "";
      for await (const chunk of req) body += chunk;
      if (req.url === "/approval") {
        approvals.push(JSON.parse(body));
        return json({ granted: grant });
      }
      if (req.url === "/handoff") {
        await holdHandOff;
        return json({ returned });
      }
      if (req.url === "/file.csv") return res.writeHead(200, { "content-type": "text/csv" }).end("a,b\n");
      const page = PAGES[new URL(req.url!, "http://x").pathname] ?? "<title>other</title>";
      res.writeHead(200, { "content-type": "text/html" }).end(page.replace("FRAME", frameUrl));
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    gate = await startGate([base, new URL(frameUrl).origin]);
    browser = await launch(gate.url);
    runDir = await fs.mkdtemp(path.join(os.tmpdir(), "host-guard-"));
  });
  after(async () => {
    // Unset when `before` failed; the servers must still close, or the test process never ends.
    await browser?.close();
    await gate?.stop();
    server.close();
    frameServer.close();
    await fs.rm(runDir, { recursive: true, force: true });
  });
  beforeEach(() => {
    approvals.length = 0;
    grant = true;
  });

  const start = () => ({ url: base, origins: { a: base, b: base }, control: base, runDir });
  const opened = async (id: string, url: string) => {
    const run = await Run.create(id, start(), browser);
    await run.call({ action: "open", url });
    return run;
  };
  const value = (run: Run, selector: string) =>
    browser.contexts().flatMap((c) => c.pages()).find((p) => p.url().startsWith(`${base}/form`))!.locator(selector).inputValue();

  it("asks before typing into a password or card field, every time, and types nothing when denied", async () => {
    const run = await opened("fields", `${base}/form`);
    await run.call({ action: "fill", role: "textbox", name: "Name", value: "Ada" });
    assert.equal(approvals.length, 0, "a plain field asked for approval");

    grant = false;
    await assert.rejects(run.call({ action: "fill", role: "textbox", name: "Password", value: "hunter22" }), /the person did not approve: type into a password field/);
    assert.equal(await value(run, "#pw"), "");
    await assert.rejects(run.call({ action: "press", role: "textbox", name: "Password", key: "a" }), /did not approve/);
    await assert.rejects(run.call({ action: "fill", role: "textbox", name: "Card number", value: "4242" }), /type into a payment card field/);
    await assert.rejects(run.call({ action: "select", role: "combobox", name: "Expiry", value: "02" }), /type into a payment card field/);

    grant = true;
    await run.call({ action: "fill", role: "textbox", name: "Password", value: "hunter22" });
    await run.call({ action: "fill", role: "textbox", name: "Password", value: "hunter23" });
    assert.equal(await value(run, "#pw"), "hunter23");
    assert.equal(approvals.length, 6, "an approval was reused");
    assert.deepEqual(approvals.at(-1), { action: "type into a password field", detail: `textbox "Password" on ${base}`, profile: "default", tab: "t1", origin: base });
    await run.release();
  });

  it("asks before keys go to a field it cannot inspect, or to a password field in a cross-origin frame", async () => {
    const run = await opened("focus", `${base}/form`);
    const page = browser.contexts().flatMap((c) => c.pages()).find((p) => p.url().startsWith(`${base}/form`))!;
    grant = false;
    await page.focus("#closed");
    await assert.rejects(run.call({ action: "press", key: "a" }), /type into a field inside a closed shadow root/);
    await page.frameLocator("#frame").locator("#fpw").focus();
    await assert.rejects(run.call({ action: "press", key: "a" }), /type into a password field/);
    assert.equal(await page.frameLocator("#frame").locator("#fpw").inputValue(), "");
    await page.focus("#name");
    await run.call({ action: "press", key: "b" });
    assert.equal(approvals.length, 2);
    await run.release();
  });

  it("asks before following an OAuth authorization that names a client, by address, link or form", async () => {
    const run = await opened("oauth", `${base}/oauth`);
    grant = false;
    const before = asked.length;
    await assert.rejects(run.call({ action: "goto", url: `${base}/oauth/authorize?client_id=shop-app` }), /open an OAuth authorization/);
    await assert.rejects(run.call({ action: "open", url: `${base}/oauth/authorize?client_id=shop-app` }), /open an OAuth authorization/);
    await assert.rejects(run.call({ action: "click", role: "link", name: "Sign in with Example" }), /client shop-app with scope email/);
    await assert.rejects(run.call({ action: "click", role: "button", name: "Connect" }), /open an OAuth authorization/);
    await assert.rejects(run.call({ action: "click", role: "button", name: "Link account" }), /open an OAuth authorization/);
    await run.call({ action: "goto", url: `${base}/oauth-frame` });
    await assert.rejects(run.call({ action: "click_at", x: 50, y: 50 }), /open an OAuth authorization/);
    assert.ok(!asked.slice(before).some((url) => url.startsWith("/oauth/authorize")), "a denied authorization reached the site");
    await run.call({ action: "goto", url: `${base}/oauth` });
    await run.call({ action: "click", role: "link", name: "Plain link" });
    assert.equal(approvals.length, 6);
    await run.release();
  });

  it("asks before keeping a download the agent started, and drops it when denied", async () => {
    grant = false;
    const run = await opened("download", `${base}/download`);
    const denied = await run.call({ action: "click", role: "link", name: "Download report" });
    const files = await run.call({ action: "downloads" });
    assert.deepEqual(files.value, []);
    assert.match(`${denied.text}\n${files.text}`, /the download of report.csv was not approved and was dropped/);
    assert.deepEqual(approvals.map((a) => a.action), ["download a file"]);

    grant = true;
    await run.call({ action: "click", role: "link", name: "Download report" });
    assert.deepEqual(((await run.call({ action: "downloads" })).value as { name: string }[]).map((f) => f.name), ["downloads/report.csv"]);
    await run.release();

    // A download the page starts as the agent opens it is the agent's doing too.
    grant = false;
    const fresh = await fs.mkdtemp(path.join(os.tmpdir(), "host-guard-open-"));
    const opened2 = await Run.create("download-open", { ...start(), runDir: fresh }, browser);
    await opened2.call({ action: "open", url: `${base}/download-on-load` }).catch(() => null);
    assert.deepEqual((await opened2.call({ action: "downloads" })).value, []);
    assert.equal(approvals.at(-1)?.action, "download a file");
    await opened2.release();
    await fs.rm(fresh, { recursive: true, force: true });
  });

  it("asks the person with approve and reports the answer", async () => {
    const run = await opened("approve", `${base}/other`);
    const yes = await run.call({ action: "approve", act: "delete invoice", detail: "INV-1 is a duplicate" });
    grant = false;
    const no = await run.call({ action: "approve", act: "send announcement", detail: "to 300 customers" });
    assert.deepEqual([yes.value, no.value], [{ granted: true }, { granted: false }]);
    assert.match(no.text, /^denied: send announcement\. Do not do it\.$/);
    assert.deepEqual(approvals.map((a) => [a.action, a.detail]), [["delete invoice", "INV-1 is a duplicate"], ["send announcement", "to 300 customers"]]);
    await run.release();
  });

  it("refuses every call on the handed tab while the person holds it, and until a hand_off returns it", async () => {
    const run = await opened("held", `${base}/other`);
    let letGo!: () => void;
    holdHandOff = new Promise((resolve) => (letGo = resolve));
    returned = false;
    const handing = run.call({ action: "hand_off", reason: "a code on the phone" });
    await new Promise((resolve) => setTimeout(resolve, 200));
    // Refused at arrival, while the hand-over still waits for the person.
    await assert.rejects(run.call({ action: "snapshot" }), /the person holds tab t1/);
    await assert.rejects(run.call({ action: "screenshot" }), /the person holds tab t1/);
    letGo();
    assert.equal(((await handing).value as { returned: boolean }).returned, false);

    // Not given back: the tab stays the person's, and another tab works.
    await assert.rejects(run.call({ action: "click", role: "heading", name: "Other" }), /the person holds tab t1/);
    await assert.rejects(run.call({ action: "use", tab: "t1" }), /the person holds tab t1/);
    await run.call({ action: "open", url: `${base}/other` });
    assert.match((await run.call({ action: "snapshot" })).text, /tab t2/);

    holdHandOff = Promise.resolve();
    returned = true;
    await run.call({ action: "use", tab: "t2" });
    await run.call({ action: "close", tab: "t2" });
    // t1 is the active tab again; a hand-over of it that returns gives it back.
    await run.call({ action: "hand_off", reason: "please finish" });
    assert.match((await run.call({ action: "snapshot" })).text, /tab t1/);
    await run.release();
  });

  it("refuses at once to close the profile of a held tab, and keeps two held tabs apart", async () => {
    const run = await opened("held-two", `${base}/other`);
    returned = false;
    holdHandOff = Promise.resolve();
    await run.call({ action: "hand_off", reason: "first" });
    await run.call({ action: "profile", name: "side" });
    await run.call({ action: "open", url: `${base}/other` });
    let letGo!: () => void;
    holdHandOff = new Promise((resolve) => (letGo = resolve));
    const handing = run.call({ action: "hand_off", reason: "second" });
    await new Promise((resolve) => setTimeout(resolve, 200));
    await assert.rejects(run.call({ action: "close_profile", name: "side" }), /the person holds tab t2/);
    returned = true;
    letGo();
    await handing;
    // t2 came back; t1 was never returned and stays the person's.
    assert.match((await run.call({ action: "snapshot" })).text, /tab t2/);
    await assert.rejects(run.call({ action: "snapshot", tab: "t1" }), /the person holds tab t1/);
    await run.release();
  });
});
