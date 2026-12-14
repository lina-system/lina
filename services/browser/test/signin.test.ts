// Sign-in and profiles through a run's call surface, on a real Chromium: the vault password never reaches a later
// result, observation or error, a one-time-code item is refused, and a new profile carries no cookie of the default.
import * as assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { after, before, describe, it } from "node:test";
import { type Browser, chromium } from "playwright-core";
import { Run } from "../src/run.ts";

const PASSWORD = "correct-horse-battery";
const QUOTED = 'pa"ss\\word-123';
const VAULT: Record<string, object> = {
  shop: { id: "shop", username: "ada", password: PASSWORD },
  quoted: { id: "quoted", username: "ada", password: QUOTED },
  bank: { id: "bank", username: "ada", password: "never-typed", totp: "JBSWY3DPEHPK3PXP" },
};

// The signed-in page prints the password back, as a careless site would, so a leak would show in a snapshot.
const LOGIN = `<title>shop</title><form id="f"><label>Username <input name="u"></label><label>Password <input name="p" type="password"></label>
  <button>Sign in</button></form><script>
  f.onsubmit = (e) => { e.preventDefault(); document.cookie = "session=abc-session-9f2e; path=/"; document.title = f.p.value; document.body.innerHTML = "<h1>Welcome " + f.u.value + "</h1><p>password was " + f.p.value + "</p>"; };</script>`;

describe("sign_in and profile", () => {
  let browser: Browser;
  let server: http.Server;
  let base: string;
  let runDir: string;
  const sent: string[] = [];

  before(async () => {
    browser = await chromium.launch({ chromiumSandbox: true });
    server = http.createServer((req, res) => {
      const item = /^\/vault\/(.+)$/.exec(req.url!)?.[1];
      if (item !== undefined) {
        const value = VAULT[item];
        return res.writeHead(value ? 200 : 404, { "content-type": "application/json" }).end(JSON.stringify(value ?? { error: `no item ${item}` }));
      }
      if (req.url === "/me") sent.push(req.headers.cookie ?? "");
      if (req.url === "/me") return res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ cookie: req.headers.cookie ?? "" }));
      res.writeHead(200, { "content-type": "text/html" }).end(LOGIN);
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    runDir = await fs.mkdtemp(path.join(os.tmpdir(), "host-signin-"));
  });
  after(async () => {
    await browser.close();
    server.close();
    await fs.rm(runDir, { recursive: true, force: true });
  });

  const start = () => ({ url: base, origins: { a: base, b: base }, control: base, runDir });

  it("never shows the vault password in any later result, value, error or observation", async () => {
    const run = await Run.create("mask", start(), browser);
    await run.call({ action: "open", url: base });
    const signed = await run.call({ action: "sign_in", item: "shop" });
    assert.match(signed.text, /^signed in as ada, now at http:\/\/127\.0\.0\.1:\d+\/$/);

    const later = [
      await run.call({ action: "snapshot" }),
      await run.call({ action: "tabs" }),
      await run.call({ action: "request", url: `${base}/me` }),
    ];
    assert.match(later[0]!.text, /password was \[secret\]/);
    await assert.rejects(run.call({ action: "click", role: "button", name: PASSWORD }), (error: Error) => !error.message.includes(PASSWORD));
    await assert.rejects(run.call({ action: "click", role: "link", name: `x ${PASSWORD}` }), /\[secret\]/);

    const seen = JSON.stringify([signed, later, run.observations]);
    assert.ok(!seen.includes(PASSWORD), "the password reached a result or an observation");
    await run.release();
  });

  it("masks a password with quotes and backslashes where a result renders it as JSON", async () => {
    const run = await Run.create("quoted", start(), browser);
    await run.call({ action: "open", url: base });
    await run.call({ action: "sign_in", item: "quoted" });
    const tabs = await run.call({ action: "tabs" });
    const escaped = JSON.stringify(QUOTED).slice(1, -1);
    assert.ok(!tabs.text.includes(escaped), tabs.text);
    assert.match(tabs.text, /"title":"\[secret\]"/);
    await run.release();
  });

  it("refuses an item with a one-time code and registers nothing", async () => {
    const run = await Run.create("totp", start(), browser);
    await run.call({ action: "open", url: base });
    await assert.rejects(run.call({ action: "sign_in", item: "bank" }), /one-time codes are not served yet \(#169\)/);
    assert.match((await run.call({ action: "snapshot" })).text, /textbox "Password"/);
    await run.release();
  });

  it("opens a new profile with none of the default profile's cookies, and returns to the default", async () => {
    const run = await Run.create("profile", start(), browser);
    await run.call({ action: "open", url: base });
    await run.call({ action: "sign_in", item: "shop" });
    const me = await run.call({ action: "request", url: `${base}/me` });
    assert.equal(sent.at(-1), "session=abc-session-9f2e");
    assert.deepEqual(me.value, {
      status: 200, url: `${base}/me`, contentType: "application/json", body: JSON.stringify({ cookie: "session=[cookie]" }),
    });

    assert.equal((await run.call({ action: "profile", name: "guest" })).text, "profile guest");
    const guest = (await run.call({ action: "request", url: `${base}/me` })).value as { body: string };
    assert.equal(guest.body, JSON.stringify({ cookie: "" }));
    await run.call({ action: "open", url: base });
    const tabs = (await run.call({ action: "tabs" })).value as { profile: string }[];
    assert.deepEqual(tabs.map((t) => t.profile), ["default", "guest"]);

    await run.call({ action: "profile", name: "default" });
    await run.call({ action: "request", url: `${base}/me` });
    assert.equal(sent.at(-1), "session=abc-session-9f2e");
    await run.release();
  });
});
