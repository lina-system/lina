// Sign-in, its containment and profiles through a run's call surface, on a real Chromium: no vault value (password,
// one-time secret or code) reaches a result, observation or error; a page that shows one stays protected; a URL that
// carries one is never requested; and a persistent profile keeps its session across close_profile.
import * as assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { after, before, describe, it } from "node:test";
import { type Gate, startGate } from "../../../tests/browser/src/gate.ts";
import { type GatedBrowser, launch } from "../src/egress.ts";
import { Run } from "../src/run.ts";
import { totp } from "../src/totp.ts";

const PASSWORD = "correct-horse-battery";
const QUOTED = 'pa"ss\\word-123';
const TOTP_SECRET = "JBSWY3DPEHPK3PXP";
const VAULT: Record<string, object> = {
  shop: { id: "shop", username: "ada", password: PASSWORD },
  quoted: { id: "quoted", username: "ada", password: QUOTED },
  bank: { id: "bank", username: "ada", password: PASSWORD, totp: TOTP_SECRET },
  // The site knows another secret for this account, so every code from the vault is wrong.
  stale: { id: "stale", username: "ada", password: PASSWORD, totp: "KRSXG5CTMVRXEZLUKN2XAZLSKNSWG4TF" },
};

const FORM = `<form id="f"><label>Username <input name="u"></label><label>Password <input name="p" type="password"></label>
  <p id="codebox" hidden><label>One-time code <input name="c" autocomplete="one-time-code"></label></p><button>Sign in</button></form>`;

/** A sign-in page whose submit runs `then` with the form `f` in scope, after the server accepted the password. */
const login = (then: string) => `<title>shop</title>${FORM}<script>
  f.onsubmit = async (e) => {
    e.preventDefault();
    const r = await (await fetch("/api/login", { method: "POST", body: JSON.stringify({ u: f.u.value, p: f.p.value, c: codebox.hidden ? undefined : f.c.value }) })).json();
    if (r.need === "code") { codebox.hidden = false; return; }
    if (!r.ok) return;
    ${then}
  };</script>`;

const PAGES: Record<string, string> = {
  // The careless page of the first sign-in tests: it prints the password into the title and the body.
  "/": `<title>shop</title><form id="f"><label>Username <input name="u"></label><label>Password <input name="p" type="password"></label>
  <button>Sign in</button></form><script>
  f.onsubmit = (e) => { e.preventDefault(); document.cookie = "session=abc-session-9f2e; path=/"; document.title = f.p.value; document.body.innerHTML = "<h1>Welcome " + f.u.value + "</h1><p>password was " + f.p.value + "</p>"; };</script>`,
  // A clean single-page app: the form is hidden, not removed, and its password field keeps its value.
  "/spa": login(`f.hidden = true; document.body.insertAdjacentHTML("beforeend", "<h1>Dashboard</h1>");`),
  // Pages that keep the password where a snapshot might not look.
  "/echo-closed-shadow": login(`f.remove(); const host = document.createElement("div"); document.body.append(host);
    host.attachShadow({ mode: "closed" }).innerHTML = "<p>you typed " + window.typed + "</p>";`).replace("const r =", "window.typed = f.p.value; const r ="),
  "/echo-attribute": login(`const v = f.p.value; f.remove(); document.body.insertAdjacentHTML("beforeend", '<h1 data-pw="' + v + '">Dashboard</h1>');`),
  "/echo-split": login(`const v = f.p.value; f.remove(); document.body.insertAdjacentHTML("beforeend", "<p>you typed <b>" + v.slice(0, 6) + "</b>" + v.slice(6) + "</p>");`),
  // Clean when the sign-in ends, and prints the password a moment later.
  "/echo-late": login(`const v = f.p.value; f.remove(); document.body.insertAdjacentHTML("beforeend", "<h1>Dashboard</h1>");
    setTimeout(() => document.body.insertAdjacentHTML("beforeend", "<p>" + v + "</p>"), 1500);`),
  // Shows the one-time code in the way its address names: next to a digit of another block, split, or inside a longer number.
  "/spa-code": login(`const c = f.c.value; f.remove(); document.body.insertAdjacentHTML("beforeend", {
    after: "<p>Step 2</p> <p>" + c + "</p>", before: "<p>" + c + "</p><p>7 days</p>",
    split: "<p>Step 2</p><p>" + c.slice(0, 3) + "<b>" + c.slice(3) + "</b></p><p>7 days</p>", longer: "<p>Order 9" + c + "7</p>",
  }[location.search.slice(1)]);`),
  "/echo-open-shadow": login(`const v = f.p.value; f.remove(); const host = document.createElement("div"); document.body.append(host);
    host.attachShadow({ mode: "open" }).innerHTML = "<p>" + v + "</p>";`),
  // A careless site that sends the password in the URL of the next page, by script and by a redirect.
  "/echo-url": login(`location.href = "/account?welcome=" + encodeURIComponent(f.u.value) + "&pw=" + encodeURIComponent(f.p.value);`),
  "/echo-redirect": login(`location.href = "/go?u=" + encodeURIComponent(f.u.value);`),
  "/echo-popup": login(`sessionStorage.pw = f.p.value; f.remove(); document.body.insertAdjacentHTML("beforeend", '<a id="out" target="_blank">Open receipt</a>');
    out.href = "/account?pw=" + encodeURIComponent(sessionStorage.pw);`),
  // A sign-in in two pages: the password page goes on to a page that asks only for the code.
  "/twostep": `<title>twostep</title>${FORM.replace(/<p id="codebox"[^]*?<\/p>/, "")}<script>
    f.onsubmit = async (e) => { e.preventDefault(); const r = await (await fetch("/api/login", { method: "POST", body: JSON.stringify({ u: f.u.value, p: f.p.value }) })).json(); if (r.ok) location.href = "/otp"; };</script>`,
  "/otp": `<title>otp</title><form id="o"><label>One-time code <input name="c" autocomplete="one-time-code"></label><button>Verify</button></form><p id="msg"></p><script>
    o.onsubmit = async (e) => { e.preventDefault(); const r = await (await fetch("/api/otp", { method: "POST", body: JSON.stringify({ c: o.c.value }) })).json(); if (r.ok) location.href = "/account"; else msg.textContent = "That code is not valid"; };</script>`,
  "/account": `<title>account</title><h1>Account of ada</h1>`,
  "/other": `<title>other</title><h1>Other</h1>`,
  "/post-form": `<title>post</title><form method="post" action="/saved"><button>Save</button></form>`,
};

describe("sign_in and profile", () => {
  let browser: GatedBrowser;
  let gate: Gate;
  let server: http.Server;
  let base: string;
  let runDir: string;
  const sent: string[] = [];
  /** Every URL the site was asked for. */
  const asked: string[] = [];
  const codes: string[] = [];
  /** The page the person goes to during a hand-over, or null to give nothing back. */
  let personGoesTo: string | null = null;

  before(async () => {
    server = http.createServer(async (req, res) => {
      asked.push(req.url!);
      const item = /^\/vault\/(.+)$/.exec(req.url!)?.[1];
      const json = (status: number, value: unknown, headers: Record<string, string> = {}) =>
        res.writeHead(status, { "content-type": "application/json", ...headers }).end(JSON.stringify(value));
      if (item !== undefined) {
        const value = VAULT[item];
        return json(value ? 200 : 404, value ?? { error: `no item ${item}` });
      }
      if (req.url === "/handoff") {
        const page = browser.contexts().flatMap((c) => c.pages()).find((p) => p.url().startsWith(base));
        if (personGoesTo && page) await page.goto(`${base}${personGoesTo}`);
        return json(200, { returned: personGoesTo !== null });
      }
      if (req.url === "/api/login") {
        let body = "";
        for await (const chunk of req) body += chunk;
        const { p, c } = JSON.parse(body) as { p: string; c?: string };
        if (p !== PASSWORD) return json(401, { error: "wrong" });
        if (/bank/.test(req.headers.referer ?? "") && c === undefined) return json(200, { need: "code" });
        if (c !== undefined) codes.push(c);
        if (c !== undefined && c !== totp(TOTP_SECRET)) return json(401, { error: "bad code" });
        return json(200, { ok: true }, { "set-cookie": "sid=s3ss10n-token; Path=/; Max-Age=3600" });
      }
      if (req.url === "/api/otp") {
        let body = "";
        for await (const chunk of req) body += chunk;
        const { c } = JSON.parse(body) as { c: string };
        codes.push(c);
        return json(200, { ok: c === totp(TOTP_SECRET) });
      }
      if (req.url === "/me") sent.push(req.headers.cookie ?? "");
      if (req.url === "/me") return json(200, { cookie: req.headers.cookie ?? "" });
      // A redirect chain whose second hop carries the password, and whose first sets a cookie.
      if (req.method === "POST" && req.url === "/saved") return res.writeHead(303, { location: "/account" }).end();
      if (req.url?.startsWith("/go")) return res.writeHead(302, { location: "/hop", "set-cookie": "hop=1; Path=/" }).end();
      if (req.url === "/hop") return res.writeHead(302, { location: `/account?token=${encodeURIComponent(PASSWORD)}&ok=1` }).end();
      res.writeHead(200, { "content-type": "text/html" }).end(PAGES[new URL(req.url!, base).pathname.replace(/^\/bank/, "/spa")] ?? "");
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    gate = await startGate([base]);
    browser = await launch(gate.url);
    runDir = await fs.mkdtemp(path.join(os.tmpdir(), "host-signin-"));
  });
  after(async () => {
    // Unset when `before` failed; the servers must still close, or the test process never ends.
    await browser?.close();
    await gate?.stop();
    server.close();
    await fs.rm(runDir, { recursive: true, force: true });
  });

  const start = () => ({ url: base, origins: { a: base, b: base }, control: base, runDir });
  const noLeak = (run: Run, ...more: unknown[]) => {
    const seen = JSON.stringify([run.observations, ...more]);
    for (const value of [PASSWORD, encodeURIComponent(PASSWORD), TOTP_SECRET, ...codes]) assert.ok(!seen.includes(value), `${value} reached the model`);
  };

  it("keeps a page that prints the password protected: no snapshot, screenshot or text of it, and no secret in any result", async () => {
    const run = await Run.create("mask", start(), browser);
    await run.call({ action: "open", url: base });
    const signed = await run.call({ action: "sign_in", item: "shop" });
    assert.match(signed.text, /^signed in as ada, but the page shows a vault value: tab t1 stays protected/);
    for (const call of [{ action: "snapshot" }, { action: "screenshot" }, { action: "wait_for_text", text: "Welcome", timeout_ms: 100 }]) {
      await assert.rejects(run.call(call), /tab t1 shows a vault value since sign_in/);
    }
    const tabs = await run.call({ action: "tabs" });
    assert.deepEqual((tabs.value as { url: string; title: string }[]).map((t) => [t.url, t.title]), [["[protected]", "[protected]"]]);
    await run.call({ action: "request", url: `${base}/me` });
    await assert.rejects(run.call({ action: "click", role: "button", name: PASSWORD }), (error: Error) => !error.message.includes(PASSWORD));
    await assert.rejects(run.call({ action: "click", role: "link", name: `x ${PASSWORD}` }), /\[secret\]/);
    noLeak(run, signed, tabs);

    // A new page that shows no secret is readable again.
    await run.call({ action: "goto", url: `${base}/other` });
    assert.match((await run.call({ action: "snapshot" })).text, /heading "Other"/);
    await run.release();
  });

  it("says that the gate refused a navigation after a sign-in, without the address, which may hold a vault value", async () => {
    const run = await Run.create("refused", start(), browser);
    await run.call({ action: "open", url: base });
    await run.call({ action: "sign_in", item: "shop" });
    await run.call({ action: "goto", url: `${base}/other` });
    await assert.rejects(run.call({ action: "goto", url: "http://127.0.0.1:1/private" }), /\nthe gate refused GET: pages reach public addresses only$/);
    await run.release();
  });

  it("masks a password with quotes and backslashes where a result renders it as JSON", async () => {
    const run = await Run.create("quoted", start(), browser);
    await run.call({ action: "open", url: base });
    await run.call({ action: "sign_in", item: "quoted" });
    const tabs = await run.call({ action: "tabs" });
    const escaped = JSON.stringify(QUOTED).slice(1, -1);
    assert.ok(!tabs.text.includes(escaped), tabs.text);
    assert.ok(!JSON.stringify(run.observations).includes(escaped));
    await run.release();
  });

  it("releases a single-page app that keeps the filled form hidden, after emptying its password field", async () => {
    const run = await Run.create("spa", start(), browser);
    await run.call({ action: "open", url: `${base}/spa` });
    const signed = await run.call({ action: "sign_in", item: "shop" });
    assert.match(signed.text, /^signed in as ada, now at http:\/\/127\.0\.0\.1:\d+\/spa$/);
    assert.match((await run.call({ action: "snapshot" })).text, /heading "Dashboard"/);
    const page = browser.contexts().flatMap((c) => c.pages()).find((p) => p.url().endsWith("/spa"))!;
    assert.equal(await page.locator('input[name="p"]').inputValue(), "");
    noLeak(run, signed);
    await run.release();
  });

  for (const echo of ["/echo-closed-shadow", "/echo-attribute", "/echo-open-shadow", "/echo-split"]) {
    it(`keeps ${echo} protected until the person takes the tab to a clean page`, async () => {
      const run = await Run.create(`echo${echo}`, start(), browser);
      await run.call({ action: "open", url: `${base}${echo}` });
      assert.match((await run.call({ action: "sign_in", item: "shop" })).text, /stays protected/);
      await assert.rejects(run.call({ action: "snapshot" }), /shows a vault value/);
      personGoesTo = "/other";
      const back = await run.call({ action: "hand_off", reason: "the page shows a password" });
      personGoesTo = null;
      assert.equal((back.value as { returned: boolean }).returned, true);
      assert.match((await run.call({ action: "snapshot" })).text, /heading "Other"/);
      noLeak(run);
      await run.release();
    });
  }

  it("never requests a URL that carries the password, from a page's script, a redirect or a popup, and goes on to the rest of it", async () => {
    for (const [page, landing] of [["/echo-url", /\/account\?welcome=ada\n/], ["/echo-redirect", /\/account\?ok=1\n/]] as const) {
      const run = await Run.create(`url${page}`, start(), browser);
      await run.call({ action: "open", url: `${base}${page}` });
      const signed = await run.call({ action: "sign_in", item: "shop" });
      assert.match(signed.text, landing);
      assert.match(signed.text, /blocked a navigation whose address carried a vault value/);
      assert.match((await run.call({ action: "snapshot" })).text, /Account of ada/);
      if (page === "/echo-redirect") {
        await run.call({ action: "request", url: `${base}/me` });
        assert.match(sent.at(-1)!, /hop=1/, "the cookie of a redirect the host stopped was lost");
      }
      noLeak(run, signed);
      await run.release();
    }
    const run = await Run.create("url-popup", start(), browser);
    await run.call({ action: "open", url: `${base}/echo-popup` });
    await run.call({ action: "sign_in", item: "shop" });
    const clicked = await run.call({ action: "click", role: "link", name: "Open receipt" });
    noLeak(run, clicked);
    await run.release();
    assert.ok(!asked.some((url) => url.includes(encodeURIComponent(PASSWORD)) || url.includes(PASSWORD)), "the site received the password in a URL");
  });

  it("names the status of a form post whose redirect the host followed after a sign-in", async () => {
    const run = await Run.create("post-redirect", start(), browser);
    await run.call({ action: "open", url: `${base}/spa` });
    await run.call({ action: "sign_in", item: "shop" });
    await run.call({ action: "goto", url: `${base}/post-form` });
    const saved = await run.call({ action: "click", role: "button", name: "Save" });
    assert.equal(saved.text, `clicked button "Save"\nthe page sent POST ${base}/saved: 303 to ${base}/account`);
    await run.release();
  });

  it("protects a page again when it prints the password after the sign-in ended clean", async () => {
    const run = await Run.create("late", start(), browser);
    await run.call({ action: "open", url: `${base}/echo-late` });
    assert.match((await run.call({ action: "sign_in", item: "shop" })).text, /^signed in as ada, now at /);
    await new Promise((resolve) => setTimeout(resolve, 2000));
    await assert.rejects(run.call({ action: "snapshot" }), /shows a vault value/);
    await assert.rejects(run.call({ action: "screenshot" }), /shows a vault value/);
    noLeak(run);
    await run.release();
  });

  it("signs in with the item's one-time code, never showing the secret or the code", async () => {
    const run = await Run.create("totp", start(), browser);
    await run.call({ action: "open", url: `${base}/bank` });
    const signed = await run.call({ action: "sign_in", item: "bank" });
    assert.match(signed.text, /^signed in as ada, now at /);
    assert.equal(codes.length, 1);
    assert.match(codes[0]!, /^\d{6}$/);
    const snapshot = await run.call({ action: "snapshot" });
    noLeak(run, signed, snapshot);
    await run.release();
  });

  it("keeps a page that shows the one-time code protected, also next to a digit of another block, but not for a longer number", async () => {
    const kept: Record<string, boolean> = {};
    for (const way of ["after", "before", "split", "longer"]) {
      const run = await Run.create(`code-${way}`, start(), browser);
      await run.call({ action: "open", url: `${base}/bank-code?${way}` });
      const signed = await run.call({ action: "sign_in", item: "bank" });
      noLeak(run, signed);
      kept[way] = /stays protected/.test(signed.text) && (await run.call({ action: "screenshot" }).then(() => false, (error: Error) => /shows a vault value since sign_in/.test(error.message)));
      await run.release();
    }
    assert.deepEqual(kept, { after: true, before: true, split: true, longer: false });
  });

  it("finishes a sign-in whose code is asked on a page of its own, and fails when the site refuses the code", async () => {
    const run = await Run.create("twostep", start(), browser);
    await run.call({ action: "open", url: `${base}/twostep` });
    assert.match((await run.call({ action: "sign_in", item: "bank" })).text, /^signed in as ada, now at http:\/\/127\.0\.0\.1:\d+\/account$/);
    await run.call({ action: "goto", url: `${base}/twostep` });
    await assert.rejects(run.call({ action: "sign_in", item: "stale" }), /the one-time code field is still shown: the code was not accepted/);
    noLeak(run);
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

  it("keeps a persistent profile's session across close_profile, in a private folder, apart from every other profile", async () => {
    const run = await Run.create("persistent", start(), browser);
    await run.call({ action: "profile", name: "work", persistent: true });
    await run.call({ action: "open", url: `${base}/spa` });
    await run.call({ action: "sign_in", item: "shop" });
    assert.match((await run.call({ action: "close_profile", name: "work" })).text, /closed profile work; its saved state stays/);
    assert.deepEqual((await run.call({ action: "tabs" })).value, []);
    assert.equal(((await fs.stat(path.join(runDir, "profiles", "work"))).mode & 0o777).toString(8), "700");

    await run.call({ action: "profile", name: "home", persistent: true });
    await run.call({ action: "request", url: `${base}/me` });
    assert.equal(sent.at(-1), "", "a second persistent profile saw the first one's session");
    await run.call({ action: "profile", name: "work", persistent: true });
    await run.call({ action: "request", url: `${base}/me` });
    assert.equal(sent.at(-1), "sid=s3ss10n-token");
    await assert.rejects(run.call({ action: "profile", name: "work" }), /is open as a persistent profile/);
    await run.release();
  });

  it("refuses a persistent profile name that is not a plain word, and a profile folder that is a link", async () => {
    const run = await Run.create("names", start(), browser);
    for (const name of ["../escape", "a/b", ".hidden", "", "x".repeat(65)]) {
      await assert.rejects(run.call({ action: "profile", name, persistent: true }), /refused: a persistent profile name|needs "name"/);
    }
    const outside = await fs.mkdtemp(path.join(os.tmpdir(), "host-outside-"));
    await fs.mkdir(path.join(runDir, "profiles"), { recursive: true });
    await fs.symlink(outside, path.join(runDir, "profiles", "linked"));
    await assert.rejects(run.call({ action: "profile", name: "linked", persistent: true }), /is not a plain folder of the run/);
    assert.deepEqual(await fs.readdir(outside), []);
    await assert.rejects(run.call({ action: "close_profile", name: "default" }), /stays open/);
    await run.release();
    await fs.rm(outside, { recursive: true });
  });
});
