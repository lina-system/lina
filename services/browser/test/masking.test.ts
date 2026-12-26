// What a screenshot shows of sensitive fields, through a run's call surface on a real Chromium: the returned and the
// saved PNG are read back pixel by pixel, and an image that cannot be masked is never returned or saved.
import * as assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import { after, before, describe, it } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { type CDPSession, type Frame, type Page, chromium } from "playwright-core";
import { type Gate, startGate } from "../../../tests/browser/src/gate.ts";
import { collect, scan } from "../src/contain.ts";
import { Deadline } from "../src/deadline.ts";
import { type GatedBrowser, launch, launchOptions } from "../src/egress.ts";
import { isSensitive } from "../src/fields.ts";
import type { Call, Result } from "../src/protocol.ts";
import { Run } from "../src/run.ts";
import { Secrets, joinedParts } from "../src/secrets.ts";

const CARD = "4242424242424242";
const PASSWORD = "correct-horse-battery";

type Rgb = [number, number, number];
type Rect = [x: number, y: number, width: number, height: number];
const BLACK: Rgb = [0, 0, 0];
const FIELD: Rgb = [9, 9, 99];
const PLAIN: Rgb = [20, 200, 90];

const at = ([x, y, w, h]: Rect, extra = "") => `style="position:absolute;box-sizing:border-box;margin:0;border:0;padding:0;left:${x}px;top:${y}px;width:${w}px;height:${h}px;${extra}"`;
const field = (rect: Rect) => at(rect, `background:rgb(${FIELD});color:rgb(${FIELD})`);
const RED: Rgb = [200, 0, 0];
const red = (rect: Rect) => at(rect, `font:20px monospace;color:rgb(${RED})`);
const plain = (rect: Rect) => `<div ${at(rect, `background:rgb(${PLAIN})`)}></div>`;

const PW: Rect = [40, 40, 200, 30];
const CC: Rect = [40, 100, 200, 30];
const ACCOUNT: Rect = [40, 160, 200, 30];
const CODE: Rect = [40, 220, 200, 30];
const LOW: Rect = [40, 2000, 200, 30];
const ORDINARY: Rect = [300, 40, 200, 100];
const FRAME: Rect = [40, 300, 300, 120];

const STYLE = `<style>body{margin:0;background:#fff}</style>`;
/** An address of a red image that holds the text. */
const image = (text: string) => `data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E%3Crect width='100%' height='30' fill='rgb(${RED})'/%3E%3Ctext%3E${text}%3C/text%3E%3C/svg%3E`;

/** The same with a size of its own, for a marker, a border or a mask. */
const sized = (text: string) => image(text).replace("svg xmlns", "svg width='100' height='30' xmlns");

const PAGES: Record<string, string> = {
  "/fields": `${STYLE}${Array.from({ length: 10 }, () => '<input type="password"><iframe src="/in"></iframe>').join("")}`,
  "/in-field": `${STYLE}<input type="password" ${field([20, 20, 100, 30])}>`,
  "/frame-beside": `${STYLE}<input type="password" ${field(PW)}><iframe src="CROSS/in" ${at(FRAME)}></iframe>`,
  "/frames": `${STYLE}<input type="password" ${field(PW)}>${["a", "b", "c", "d"].map((host, i) => `<iframe src="http://${host}.localhost:PORT/in-field" ${at([400 + 200 * i, 300, 150, 100])}></iframe>`).join("")}<iframe src="CROSS/in" ${at(FRAME)}></iframe>${plain(ORDINARY)}`,
  "/styled": `${STYLE}<style>.s::after{content:"${CARD}"}[data-n]{--n:attr(data-n)}.v::after{content:var(--n)}.b::after{content:"";width:200px;height:30px;background:url("${image(CARD)}")}
    .s::after,.v::after,.b::after{position:absolute;left:0;top:0;font:20px monospace;color:rgb(${RED})}li::marker{color:rgb(${RED})}</style>
    <input autocomplete="cc-number" value="${CARD}" ${field([40, 40, 200, 30])}>
    <div ${at([40, 200, 200, 30], `background-image:url(&quot;${image("4242%204242%204242%204242")}&quot;)`)}></div>
    <p class="s" ${at([40, 240, 10, 10])}></p><div data-n="${CARD}"><p class="v" ${at([40, 280, 10, 10])}></p></div><p class="b" ${at([40, 320, 10, 10])}></p>
    <ul ${at([400, 360, 200, 30], `font:20px monospace;list-style-type:'${CARD}'`)}><li>item</li></ul>${plain(ORDINARY)}`,
  // Each value stands only where the styles of one kind of box draw it, so each kind is needed. CSS writes the tab of the
  // password in another way than JSON, so none of the forms that are looked for equals what its box computes to.
  "/generated": `${STYLE}<style>p::after,b::after,li::marker,div::scroll-marker,div::scroll-button(right){font:20px monospace;color:rgb(${RED})}p::after,b::after{position:absolute;left:0;top:0}
    .q::after{content:"pa\\"\\9 s12"}.i{list-style-image:url("${sized(CARD)}")}.n::after{counter-reset:n 739164;content:counter(n)}.w{counter-reset:n var(--c)}.w b::after,.e::after{content:counter(n)}
    .o::after{content:"";width:200px;height:30px;border:15px solid transparent;border-image:url("${sized(CARD)}") 0 fill / 0 stretch}.k::after{content:"";width:200px;height:30px;background:rgb(${RED});mask-image:url("${sized(CARD)}")}
    .s{overflow:auto;scroll-marker-group:after}.s::scroll-marker-group{position:absolute;left:40px;top:480px;width:300px;height:40px}.s>div{height:100px}.s>div::scroll-marker{content:"${CARD}"}
    .r{overflow:auto}.r>div{width:900px;height:10px}.r::scroll-button(right){content:"${CARD}";position:absolute;left:700px;top:480px}</style>
    <input type="password" value="pa&quot;&#9;s12" ${field([40, 40, 200, 30])}><input autocomplete="cc-number" value="${CARD}" ${field([40, 80, 200, 30])}>
    <input autocomplete="cc-csc" value="739" ${field([40, 120, 200, 30])}><input autocomplete="one-time-code" value="739164" ${field([40, 160, 200, 30])}>
    <p class="q" ${at([40, 220, 10, 10])}></p><ul ${at([400, 220, 200, 30])}><li class="i">item</li></ul><ol ${at([700, 220, 200, 30])}><li value="739">item</li></ol>
    <p class="n" ${at([40, 280, 10, 10])}></p><div style="--c:739164"><div class="w"><b ${at([400, 280, 10, 10])}></b></div></div><p class="e" ${at([700, 280, 10, 10], "counter-reset:n 739164")}></p>
    <p class="o" ${at([40, 340, 10, 10])}></p><p class="k" ${at([400, 340, 10, 10])}></p>
    <div class="s" ${at([40, 400, 300, 60])}><div>a</div></div><div class="r" ${at([700, 400, 300, 60])}><div>a</div></div>${plain(ORDINARY)}`,
  "/replaced": `${STYLE}<style>.v::after{content:attr(data-c);position:absolute;left:0;top:0;font:20px monospace;color:rgb(${RED})}</style><input autocomplete="cc-number" value="${CARD}" ${field([40, 40, 200, 30])}>
    <p class="v" data-c="${CARD}" ${at([40, 200, 10, 10])}></p><div style="transform:scale(1.2);transform-origin:0 0"><iframe src="/in" ${at([50, 250, 300, 100])}></iframe></div>${plain(ORDINARY)}
    <script>window.getComputedStyle = () => new Proxy({}, { get: () => "none" });</script>`,
  "/encoded": `${STYLE}<input autocomplete="cc-number" value="4242 4242 4242 4242" ${field([40, 40, 200, 30])}>
    <a href="#" ${red([40, 200, 600, 30])}>shop.test/pay?card=4242+4242+4242+4242</a><a href="#" ${red([40, 240, 600, 30])}>shop.test/pay?card=4242%204242%204242%204242</a>
    <p ${red([40, 280, 600, 30])}>4242+4242<b>+4242+4242</b></p><p ${red([40, 320, 600, 30])}>4242%204242%2<b>04242%204242</b></p>${plain(ORDINARY)}`,
  "/short-encoded": `${STYLE}<input type="password" value="pa&quot;ss12" ${field([40, 40, 200, 30])}><input type="password" value="ab c12" ${field([40, 80, 200, 30])}><input autocomplete="cc-csc" value="739" ${field([40, 120, 200, 30])}>
    <a href="#" ${red([40, 200, 600, 30])}>shop.test/in?p=pa%22ss12</a><a href="#" ${red([40, 240, 600, 30])}>shop.test/in?p=ab+c12</a><a href="#" ${red([40, 280, 600, 30])}>shop.test/in?p=ab%20c12</a>
    <a href="#" ${red([40, 320, 600, 30])}>pa\\"ss12</a><a href="#" ${red([40, 360, 600, 30])}>%20739</a><p ${red([40, 400, 600, 30])}>pa%2<b>2ss12</b></p><p ${red([40, 440, 600, 30])}>pa\\<b>"ss12</b></p>
    <p ${red([40, 480, 600, 30])}>p<b>a%</b><i>22ss12</i></p>${plain(ORDINARY)}`,
  "/short-escaped": `${STYLE}<style>.v::after{content:var(--n);position:absolute;left:0;top:0;font:20px monospace;color:rgb(${RED})}li::marker{color:rgb(${RED})}</style><input autocomplete="cc-csc" value="739" ${field(PW)}>
    <div ${at([40, 200, 200, 30], `background-image:url(&quot;${image("7\\33 9")}&quot;)`)}></div><div ${at([300, 200, 200, 30], `background-image:url(&quot;${image("7\\\n39")}&quot;)`)}></div>
    <div style="--n:'7\\33 9'"><p class="v" ${at([40, 260, 10, 10])}></p></div><ul ${at([400, 260, 200, 30], "font:20px monospace;list-style-type:'7\\33 9'")}><li>item</li></ul>
    <p style="font-family:'\\ffffff','\\0'">text</p>${plain(ORDINARY)}`,
  "/form": `${STYLE}<input type="password" value="hunter22" aria-label="Password" ${field(PW)}>
    <input id="cc" autocomplete="billing cc-number" ${field(CC)}>
    <label for="acc" style="position:absolute;top:160px;left:300px">Account number</label><input id="acc" value="001234567890" ${field(ACCOUNT)}>
    <input value="987654" aria-label="Verification code" ${field(CODE)}>
    <input name="cardNumber" value="5555" ${field(LOW)}>
    ${plain(ORDINARY)}`,
  "/repeat": `${STYLE}<title>pay</title><input id="cc" autocomplete="cc-number" value="${CARD}" aria-label="Card" ${field([40, 40, 200, 30])}>
    <button aria-label="Pay with 4242 4242 4242 4242" ${field([40, 100, 200, 30])}></button>
    <p ${at([40, 160, 400, 30], "font:20px monospace;color:rgb(200,0,0)")}>4242-4242<b>-4242-4242</b></p>
    <button ${at([40, 220, 200, 30])}>Cancel order 42</button>${plain(ORDINARY)}`,
  "/parts": `${STYLE}${[0, 1, 2, 3].map((i) => `<input aria-label="Card number part ${i + 1}" value="4242" ${field([40 + 60 * i, 40, 50, 30])}>`).join("")}
    <input autocomplete="cc-exp" value="1230" ${field([300, 200, 50, 30])}>
    <select aria-label="Bank account" ${field([40, 100, 200, 30])}><option value="a1">DE89370400440532013000</option></select>
    <button aria-label="Pay with ${CARD}" ${field([40, 160, 200, 30])}></button>
    <p ${red([40, 200, 250, 30])}>${CARD}</p><p ${red([40, 260, 400, 30])}>DE89 3704 0044 0532 0130 00</p>${plain(ORDINARY)}`,
  "/many": `${STYLE}${Array.from({ length: 1000 }, (_, i) => `<input name="otp${i}" value="${4000 + i}">`).join("")}`,
  "/copies": `${STYLE}<style>[data-c]::after{content:attr(data-c);position:absolute;left:0;top:100px;font:20px monospace;color:rgb(${RED})}</style>
    <input autocomplete="cc-number" value="${CARD}" ${field([40, 40, 200, 30])}><input type="password" value="my  s3cret! pass" ${field([40, 80, 200, 30])}>
    <div data-c="${CARD}" ${at([40, 120, 10, 10])}></div><p ${red([40, 160, 400, 30])}>4242 4242 4242 424212/30</p>
    <style>#n${CARD}::after{content:attr(id)}.v::before{content:var(--n)}#n${CARD}::after,.v::before{position:absolute;left:600px;font:20px monospace;color:rgb(${RED})}</style>
    <div id="n${CARD}"></div><div style="--n:'${CARD}'"><p class="v"></p></div>
    <svg ${at([40, 260, 400, 200])}><text id="t" x="0" y="30" font-size="20" fill="rgb(${RED})">${CARD}</text><use href="#t" y="100"/></svg>
    <button aria-label="Pay with 4242\u20134242\u20134242\u20134242" ${field([300, 200, 50, 30])}></button>
    <button aria-label="Use my  s3cret! pass now" ${field([400, 200, 50, 30])}></button>${plain(ORDINARY)}`,
  "/steps": `${STYLE}<input type="password" value="hunter22" aria-label="Password" ${field(PW)}>
    <button ${at([40, 100, 200, 30])} onclick="done.textContent = 'Step 2'">Next</button><p id="done" ${at([40, 160, 200, 30])}>Step 1</p>${plain(ORDINARY)}`,
  "/short": `${STYLE}<input autocomplete="cc-csc" value="100" ${field(PW)}><div class="100" id="100" style="width:100%;height:300px;margin-top:100px"></div>`,
  "/short-drawn": `${STYLE}<input autocomplete="cc-csc" value="739" ${field(PW)}><div ${at([40, 200, 200, 30], `background-image:url(&quot;${image("739")}&quot;)`)}></div>${plain(ORDINARY)}`,
  "/short-overlay": `${STYLE}<style>.h::after{content:"";position:absolute;inset:0}</style><input autocomplete="cc-csc" value="100" ${field(PW)}><div style="width:100%"><section class="h" ${at([0, 100, 600, 300], `color:rgb(${PLAIN})`)}>text</section></div>`,
  "/short-variable": `${STYLE}<style>.h::after{content:"";position:absolute;inset:0}</style><input autocomplete="cc-csc" value="100" ${field(PW)}><div style="--w:100"><section class="h" ${at([0, 100, 600, 300], `color:rgb(${PLAIN})`)}>text</section></div>`,
  "/short-around": `${STYLE}<style>.h::after{content:"x";color:#fff;position:absolute;inset:0}</style><input autocomplete="cc-csc" value="100" ${field(PW)}><div class="100" style="width:100%"><section class="h" ${at([0, 100, 600, 300], `color:rgb(${PLAIN})`)}>text</section></div>`,
  "/short-table": `${STYLE}<input autocomplete="cc-csc" value="100" ${field(PW)}><table width="100%" style="margin-top:100px"><tr><td style="color:rgb(${PLAIN})">cell</table>`,
  "/short-drawing": `${STYLE}<input autocomplete="cc-csc" value="100" ${field(PW)}><svg viewBox="0 0 100 100" ${at([0, 100, 600, 300])}></svg>`,
  "/long-size": `${STYLE}<input autocomplete="cc-number" value="${CARD}" ${field(PW)}><div width="${CARD}" ${at([40, 100, 200, 30])}></div><div class="n${CARD}" ${at([40, 140, 200, 30])}></div>${plain(ORDINARY)}`,
  "/in-broken": `${STYLE}<script>Object.defineProperty(HTMLInputElement.prototype, "labels", { get() { throw new Error("no labels"); } });</script><input type="password" ${field([20, 20, 100, 30])}>`,
  "/frame-broken": `${STYLE}<iframe src="/in-broken" ${at(FRAME)}></iframe>${plain([40, 440, 300, 60])}`,
  "/element": `${STYLE}<div style="height:1500px"></div><section aria-label="Payment" style="position:relative;margin-left:70.5px;width:400px;height:200px;background:rgb(${PLAIN})">
    <input type="password" ${field([20, 50, 100, 30])}></section><div style="height:1500px"></div>`,
  "/zoom": `<style>html{zoom:1.5}body{margin:0}</style><input type="password" ${field([40, 40, 200, 30])}>`,
  "/turned": `${STYLE}<div ${at([100, 100, 200, 40], "transform:rotate(90deg)")}><input type="password" ${field([0, 0, 200, 40])}></div>`,
  "/shadow": `${STYLE}<pay-field id="host" label="Card number"></pay-field><script>
    host.attachShadow({ mode: "closed" }).innerHTML = '<input ${field([40, 40, 200, 30])}>';</script>`,
  "/in": `${STYLE}<button ${at([10, 5, 60, 10])}>Inner ${CARD}</button><input type="password" ${field([20, 20, 100, 30])}>${plain([150, 20, 50, 30])}<input type="password" ${field([20, 150, 100, 30])}>`,
  "/frame": `${STYLE}<iframe src="CROSS/in" ${at(FRAME, "border:4px solid rgb(200,0,0)")}></iframe>${plain([40, 440, 300, 60])}`,
  "/frame-nest": `${STYLE}<input type="password" value="hunter22" ${field(PW)}><iframe src="http://a.localhost:PORT/in-nest" ${at(FRAME)}></iframe>${plain(ORDINARY)}`,
  "/in-nest": `${STYLE}<input type="password" value="outer-secret" ${field([20, 10, 100, 20])}>${["b", "c"].map((host, i) => `<iframe src="http://${host}.localhost:PORT/in-filled" ${at([10 + 140 * i, 40, 120, 60])}></iframe>`).join("")}`,
  "/in-filled": `${STYLE}<input type="password" value="inner-secret" ${field([10, 10, 80, 20])}>`,
  "/frame-turned": `${STYLE}<div style="transform:scale(1.2);transform-origin:0 0"><iframe src="/in" ${at([50, 100, 300, 100])}></iframe></div>${plain(ORDINARY)}`,
  "/sign-in": `<form id="f"><label>Username <input name="u"></label><label>Password <input name="p" type="password"></label></form>
    <script>f.onsubmit = (e) => { e.preventDefault(); document.body.innerHTML = "<p>" + f.p.value + "</p>"; }; f.p.onkeydown = (e) => { if (e.key === "Enter") f.requestSubmit(); };</script>`,
  "/echo": `${STYLE}<p ${at([40, 40, 400, 30], "font:20px monospace;color:rgb(200,0,0)")}>${PASSWORD}</p>${plain(ORDINARY)}`,
};

describe("a screenshot of a page with sensitive fields", () => {
  let browser: GatedBrowser;
  let gate: Gate;
  let server: http.Server;
  let base: string;
  let runDir: string;

  before(async () => {
    server = http.createServer((req, res) => {
      const json = (value: unknown) => res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(value));
      if (req.url === "/vault/shop") return json({ username: "ada", password: PASSWORD });
      if (req.url === "/handoff") return json({ returned: false });
      const { port } = server.address() as AddressInfo;
      res.writeHead(200, { "content-type": "text/html; charset=utf-8" }).end((PAGES[req.url!] ?? "").replace("CROSS", `http://localhost:${port}`).replaceAll("PORT", String(port)));
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const { port } = server.address() as AddressInfo;
    base = `http://127.0.0.1:${port}`;
    gate = await startGate([base, ...["", "a.", "b.", "c.", "d."].map((sub) => `http://${sub}localhost:${port}`)]);
    browser = await launch(gate.url);
    runDir = await fs.mkdtemp(path.join(os.tmpdir(), "host-masking-"));
  });
  after(async () => {
    // Unset when `before` failed; the servers must still close, or the test process never ends.
    await browser?.close();
    await gate?.stop();
    server.close();
    await fs.rm(runDir, { recursive: true, force: true });
  });

  /** The host's own Chromium, started with more flags. */
  const launchWith = async (...args: string[]): Promise<GatedBrowser> => {
    const options = await launchOptions(gate.url);
    return Object.assign(await chromium.launch({ ...options, args: [...options.args!, ...args] }), { openProfile: browser.openProfile });
  };

  /** Runs `body` on a run whose active tab shows `url`, with that tab's page as the test's own handle. */
  const withRun = async (url: string, body: (run: Run, page: Page) => Promise<void>, on = browser) => {
    const run = await Run.create(`mask${url}`, { url: base, origins: { a: base, b: base }, control: base, runDir }, on);
    try {
      await run.call({ action: "open", url: `${base}${url}` });
      await body(run, on.contexts().flatMap((c) => c.pages()).find((p) => p.url() === `${base}${url}`)!);
    } finally {
      await run.release();
    }
  };

  const savedFile = (name: string) => path.join(runDir, "staging", name);
  const exists = (name: string) => fs.stat(savedFile(name)).then(() => true, () => false);

  /** Takes and saves a screenshot, checks that the saved file is the returned image, and returns a reader of it. */
  const shoot = async (run: Run, call: Omit<Extract<Call, { action: "screenshot" }>, "action" | "save"> = {}) => {
    const result = await run.call({ action: "screenshot", save: "shot.png", ...call });
    const returned = Buffer.from(result.image!.data, "base64");
    assert.deepEqual(await fs.readFile(savedFile("shot.png")), returned, "the saved file is not the returned image");
    return { result, ...(await pixels(returned)) };
  };

  const pixels = async (png: Buffer) => {
    const reader = await browser.newPage();
    const { width, height, data } = await reader.evaluate(async (src) => {
      const image = new Image();
      image.src = src;
      await image.decode();
      const context = new OffscreenCanvas(image.width, image.height).getContext("2d")!;
      context.drawImage(image, 0, 0);
      const bytes = context.getImageData(0, 0, image.width, image.height).data;
      const parts: string[] = [];
      for (let i = 0; i < bytes.length; i += 0x8000) parts.push(String.fromCharCode(...bytes.subarray(i, i + 0x8000)));
      return { width: image.width, height: image.height, data: btoa(parts.join("")) };
    }, `data:image/png;base64,${png.toString("base64")}`);
    await reader.close();
    const rgba = Buffer.from(data, "base64");
    const count = (color: Rgb, [x, y, w, h]: Rect = [0, 0, width, height]) => {
      let n = 0;
      for (let row = y; row < y + h; row++) {
        for (let col = x; col < x + w; col++) {
          const i = (row * width + col) * 4;
          if (rgba[i] === color[0] && rgba[i + 1] === color[1] && rgba[i + 2] === color[2]) n++;
        }
      }
      return n;
    };
    const filled = (rect: Rect, color: Rgb, what: string) => assert.equal(count(color, rect), rect[2] * rect[3], `${what} is not all rgb(${color})`);
    return { width, height, count, filled };
  };

  const noCard = (run: Run, result: Result) => {
    const { image: _image, ...rest } = result;
    for (const text of [JSON.stringify(rest), JSON.stringify(run.observations)]) assert.doesNotMatch(text, /4242[\s-]*4242/);
  };

  it("paints password, card, account and code fields in viewport, full-page and annotated shots, and nothing ordinary", async () => {
    await withRun("/form", async (run, page) => {
      await page.fill("#cc", CARD);
      for (const call of [{}, { full_page: true }]) {
        const shot = await shoot(run, call);
        for (const rect of [PW, CC, ACCOUNT, CODE]) shot.filled(rect, BLACK, `the field at ${rect}`);
        shot.filled(ORDINARY, PLAIN, "the ordinary region");
        assert.equal(shot.count(FIELD), 0, "a field shows");
        if (call.full_page) shot.filled(LOW, BLACK, "the field below the viewport");
        assert.match(shot.result.text, call.full_page ? /painted black: 5$/ : /painted black: 4$/);
      }
      const annotated = await shoot(run, { annotate: true });
      assert.equal(annotated.count(FIELD), 0);
      // Clear of the refs drawn at the top left of each element.
      for (const [x, y, w, h] of [PW, CC, ACCOUNT, CODE]) annotated.filled([x + 60, y + 2, w - 62, h - 4], BLACK, "the field");
      annotated.filled(ORDINARY, PLAIN, "the ordinary region");
      const legend = annotated.result.value as { legend: { ref: string; name: string }[] };
      assert.ok(legend.legend.some((l) => l.name === "Password"));
      // Font smoothing can leave no pure white pixel in the text, but the field under it is all black.
      assert.ok(annotated.count(BLACK, [PW[0], PW[1], 40, 14]) < 40 * 14, "the ref is not drawn over the painted field");
    });
  });

  it("paints by the page's own coordinates when it is scrolled, zoomed or turned, and in a closed shadow root", async () => {
    await withRun("/form", async (run, page) => {
      await page.evaluate(() => {
        document.body.style.height = "3000px";
        scrollTo(0, 60);
      });
      const scrolled = await shoot(run);
      scrolled.filled([CC[0], CC[1] - 60, CC[2], CC[3]], BLACK, "the scrolled field");
      assert.equal(scrolled.count(FIELD), 0);
      const full = await shoot(run, { full_page: true });
      full.filled(CC, BLACK, "the field of the full page");
      assert.equal(full.count(FIELD), 0);
    });
    await withRun("/zoom", async (run) => {
      const shot = await shoot(run);
      shot.filled([60, 60, 300, 45], BLACK, "the zoomed field");
      assert.equal(shot.count(BLACK), 300 * 45);
    });
    await withRun("/turned", async (run) => {
      const shot = await shoot(run);
      shot.filled([180, 20, 40, 200], BLACK, "the turned field");
      assert.equal(shot.count(BLACK), 40 * 200);
    });
    await withRun("/shadow", async (run) => (await shoot(run)).filled([40, 40, 200, 30], BLACK, "the field in the shadow root"));
  });

  it("paints an element shot from the element's own corner, also one larger than the viewport", async () => {
    await withRun("/element", async (run, page) => {
      const snapshot = await run.call({ action: "snapshot" });
      const ref = /region "Payment" \[ref=([a-z0-9]+)\]/.exec(snapshot.text)![1]!;
      for (const height of [200, 1000]) {
        await page.locator("section").evaluate((el, h) => (el.style.height = `${h}px`), height);
        const shot = await shoot(run, { ref });
        assert.equal(shot.height, height);
        assert.equal(shot.count(FIELD), 0);
        shot.filled([21, 50, 99, 30], BLACK, "the field");
        assert.ok(shot.count(BLACK) <= 102 * 30, "more than the field is painted");
        shot.filled([130, 50, 200, 100], PLAIN, "the ordinary region");
      }
    });
  });

  it("shows a typed card number nowhere: not where the page repeats it, in the legend, the value or the saved file", async () => {
    await withRun("/repeat", async (run) => {
      const shot = await shoot(run, { annotate: true });
      noCard(run, shot.result);
      const { legend } = shot.result.value as { legend: { name: string }[] };
      assert.ok(legend.some((l) => l.name === "Pay with [secret]"), JSON.stringify(legend));
      assert.ok(legend.some((l) => l.name === "Cancel order 42"), "an ordinary name was masked");
      assert.equal(shot.count([200, 0, 0]), 0, "the printed card number shows");
      assert.equal(shot.count(FIELD), 0);
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("finds a card number typed over four fields, and what a select shows, where the page repeats them", async () => {
    await withRun("/parts", async (run) => {
      const shot = await shoot(run, { annotate: true });
      noCard(run, shot.result);
      const { legend } = shot.result.value as { legend: { name: string }[] };
      assert.ok(legend.some((l) => l.name === "Pay with [secret]"), JSON.stringify(legend));
      assert.equal(shot.count(RED), 0, "a repeated value shows");
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("finds a value that styles or an SVG draw elsewhere, or that is written with other spaces or dashes", async () => {
    await withRun("/copies", async (run) => {
      const shot = await shoot(run, { annotate: true });
      assert.equal(shot.count(RED), 0, "a copy of the card number shows");
      const { legend } = shot.result.value as { legend: { role: string; name: string }[] };
      assert.deepEqual(legend.filter((l) => l.role === "button").map((l) => l.name), ["Pay with [secret]", "Use [secret] now"]);
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("finds a value that a style, a stylesheet, an attribute through a variable or a list marker draws", async () => {
    await withRun("/styled", async (run) => {
      const shot = await shoot(run);
      assert.equal(shot.count(RED), 0, "a drawn copy of the card number shows");
      shot.filled([40, 200, 200, 30], BLACK, "the element whose style holds the number");
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("finds a value in every box that styles generate, however they get it", async () => {
    await withRun("/generated", async (run) => {
      const shot = await shoot(run);
      assert.equal(shot.count(RED), 0, "a drawn copy of a value shows");
      assert.equal(shot.count(FIELD), 0);
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("reads the styles as they are when page script has replaced getComputedStyle", async () => {
    await withRun("/replaced", async (run) => {
      const shot = await shoot(run);
      assert.equal(shot.count(RED), 0, "the drawn copy shows");
      shot.filled([60, 300, 360, 120], BLACK, "the scaled frame");
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("finds a value typed with spaces where the page repeats it encoded for a URL", async () => {
    await withRun("/encoded", async (run) => {
      const shot = await shoot(run, { annotate: true });
      assert.equal(shot.count(RED), 0, "an encoded copy shows");
      const { legend } = shot.result.value as { legend: { role: string; name: string }[] };
      assert.deepEqual(legend.filter((l) => l.role === "link").map((l) => l.name), ["shop.test/pay?card=[secret]", "shop.test/pay?card=[secret]"]);
      assert.doesNotMatch(shot.result.text, /4242/);
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("finds a short value where the page repeats it encoded for a URL or JSON, also in a name and a dialog", async () => {
    await withRun("/short-encoded", async (run, page) => {
      await page.evaluate(() => alert('pa%22ss12, pa\\"ss12, ab+c12, ab%20c12 and %20739'));
      const shot = await shoot(run, { annotate: true });
      const copies = { "pa%22ss12": 200, "ab+c12": 240, "ab%20c12": 280, 'pa\\"ss12': 320, "%20739": 360, "pa%2|2ss12 split over nodes": 400, 'pa\\|"ss12 split over nodes': 440, "p|a%|22ss12 split over nodes": 480 };
      assert.deepEqual(Object.entries(copies).filter(([, y]) => shot.count(RED, [40, y, 600, 30]) > 0).map(([copy]) => copy), [], "these copies show");
      assert.equal(shot.count(RED), 0, "an encoded copy shows");
      const { legend } = shot.result.value as { legend: { role: string; name: string }[] };
      assert.deepEqual(legend.filter((l) => l.role === "link").map((l) => l.name), [...Array.from({ length: 3 }, () => "shop.test/in?p=[secret]"), "[secret]", "%20[secret]"]);
      assert.match(shot.result.text, /dialog: alert "\[secret\], \[secret\], \[secret\], \[secret\] and %20\[secret\]" was dismissed$/);
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("finds a short value that a style attribute writes with escapes, and reads on past one that is no character", async () => {
    await withRun("/short-escaped", async (run) => {
      const shot = await shoot(run);
      assert.equal(shot.count(RED), 0, "an escaped copy shows");
      shot.filled([40, 200, 200, 30], BLACK, "the element whose style escapes a digit");
      shot.filled([300, 200, 200, 30], BLACK, "the element whose style escapes a line end");
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  for (const [what, url] of [["a class, id or style", "/short"], ["an empty generated box", "/short-overlay"], ["a variable around an empty generated box", "/short-variable"], ["a class and a width around a generated box", "/short-around"], ["a table width", "/short-table"], ["a viewBox", "/short-drawing"]] as const) {
    it(`paints nothing for a short value that ${what} happens to hold`, async () => {
      await withRun(url, async (run) => assert.equal((await shoot(run)).count(BLACK), PW[2] * PW[3]));
    });
  }

  it("finds a short value that the style of an element draws", async () => {
    await withRun("/short-drawn", async (run) => {
      const shot = await shoot(run);
      shot.filled([40, 200, 200, 30], BLACK, "the element whose style draws the code");
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("still finds a long value in a size or a class", async () => {
    await withRun("/long-size", async (run) => {
      const shot = await shoot(run);
      shot.filled([40, 100, 200, 30], BLACK, "the element with the number as its width");
      shot.filled([40, 140, 200, 30], BLACK, "the element with the number in its class");
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  it("knows a sensitive field by a numbered, joined or shortened name", () => {
    const named = (name: string) => isSensitive({ type: "text", autocomplete: "", hints: [name], value: "", shown: "" });
    const sensitive = ["otp1", "otp_1", "totpCode", "pin1", "PINCode", "mfaCode", "2fa", "smsCode", "cvv2", "cvvcode", "cardNo1", "cardNumber2", "acctNo", "account1", "IBANNumber", "userpwd", "card1", "cardPart1", "pincode", "otpfield", "OTPinput"];
    assert.deepEqual(sensitive.filter((name) => !named(name)), []);
    const ordinary = ["address1", "line2", "shipping1", "accountHolder", "discountCode", "company", "phone2", "discard", "discard1", "postcard 1", "postcode", "spincode", "card", "cc1", "Card 1 title"];
    assert.deepEqual(ordinary.filter(named), []);
  });

  it("finds a long number in groups next to other digits, and a short one only on its own", () => {
    const mask = (typed: string, text: string) => new Secrets().withTyped([typed]).mask(text);
    assert.equal(mask("4242 4242 4242 4242", `Pay ${CARD}12/30`), "Pay [secret]12/30");
    assert.equal(mask(CARD, "Pay 4242 4242 4242 424212/30"), "Pay [secret]12/30");
    assert.equal(mask("100", "1100 100 1000"), "1100 [secret] 1000");
    assert.equal(mask("1234567", "91234567"), "91234567");
    assert.equal(mask("hunter2", "a\\nhunter2 %20hunter2 200hunter2 nhunter2"), "a\\n[secret] %20[secret] 200hunter2 nhunter2");
    // The end of a text ends a word too, but a value is still no part of a longer one inside a text.
    const within = (typed: string, texts: string[]) => [...new Secrets().withTyped([typed]).within(texts, "")];
    assert.deepEqual(within("hunter2", ["739", "hun", "ter2", "pay"]), [1, 2]);
    assert.deepEqual(within("100", ["1", "10", "01", "1100"]), []);
    const code = new Secrets();
    code.add("111111", "code");
    assert.deepEqual([...code.within(["Step 1", "111111", "1 day"], "")], [1]);
    assert.deepEqual([...code.within(["Step 1", "11", "1111", "1 day"], "")], [1, 2]);
    assert.deepEqual([...code.within(["Step 1", "91111117", "1 day"], "")], []);
  });

  it("finds a value typed in groups in the forms a URL or JSON gives it, also split over nodes", () => {
    const parts = ["12 34", "56 78", "90 12"];
    const values = ["4242 4242 4242 4242", "DE89 3704 0044 0532 0130 00", "correct horse battery", "4242\u20134242\u20134242\u20134242", "4242\u00a04242\u00a04242\u00a04242", "correct\thorse\tbattery"];
    for (const [value, typed] of [...values.map((v) => [v, [v]] as const), [parts.join(""), joinedParts(parts)] as const]) {
      for (const form of [new URLSearchParams({ value }).toString().slice(6), encodeURIComponent(value), JSON.stringify(value).slice(1, -1)]) {
        const secrets = new Secrets().withTyped(typed);
        assert.equal(secrets.mask(`/pay?q=${form}&n=42`), "/pay?q=[secret]&n=42");
        const half = form.length / 2;
        assert.deepEqual([...secrets.within([form.slice(0, half), form.slice(half), "&n=42"], "")], [0, 1], form);
      }
    }
  });

  it("starts no timer for a negative time when the outer deadline is over", async () => {
    const warnings: string[] = [];
    const warned = (warning: Error) => warnings.push(warning.name);
    process.on("warning", warned);
    try {
      new Deadline(1_000, new Deadline(-1_000));
      await new Promise((resolve) => setImmediate(resolve));
      assert.deepEqual(warnings, []);
    } finally {
      process.off("warning", warned);
    }
  });

  it("withholds the image of a page with more values or text than it can search, and drops such a text whole", async () => {
    await withRun("/many", async (run) => {
      await assert.rejects(run.call({ action: "screenshot", save: "many.png" }), /^Error: screenshot withheld, unreadable: /);
      assert.equal(await exists("many.png"), false);
      await run.call({ action: "open", url: `${base}/short` });
      assert.equal((await shoot(run)).count(FIELD), 0);
    });
    assert.throws(() => new Secrets().withTyped(["x".repeat(20_001)]), /too many values/);
    const long = " ".repeat(4e7);
    const typed = () => new Secrets().withTyped([CARD]);
    assert.throws(() => typed().within([long, CARD], ""), /too much text/);
    // Compared as a boolean: a failure would print the text.
    assert.ok(typed().mask(long + CARD) === "[secret]");
    // Many small searches use up the same allowance as a large one.
    const used = typed();
    for (let i = 0; i < 40; i++) used.mask(long.slice(0, 1e6));
    assert.equal(used.mask("Cancel order 42"), "[secret]");
  });

  // Playwright's own capture waits for every frame, so a busy frame fails the call there.
  for (const [what, url, index, reason] of [
    ["page", "/form", 0, /^Error: screenshot withheld, unreadable: /],
    ["frame in a process of its own", "/frame", 1, /Timeout 10000ms exceeded/],
  ] as const) {
    it(`gives up on a ${what} that does not answer, and serves the next call and the release`, { timeout: 60_000 }, async () => {
      const own = await launchWith("--site-per-process");
      try {
        await withRun(url, async (run, page) => {
          page.frames()[index]!.evaluate(() => {
            for (;;);
          }).catch(() => {});
          await assert.rejects(run.call({ action: "screenshot", save: "busy.png" }), reason);
          assert.equal(await exists("busy.png"), false);
          await run.call({ action: "open", url: `${base}/short` });
          assert.equal((await shoot(run)).count(FIELD), 0);
          await run.release();
          assert.equal(own.contexts().length, 0, "the run left a context open");
        }, own);
      } finally {
        await own.close();
      }
    });
  }

  /** Holds back what the page, or only the targets of `which`, answers to each call of the host. A real slow page would be
   * quicker on a quick machine; this one takes the same time on any. */
  const holdBack = (page: Page, ms: number, which: (target: Page | Frame) => boolean = () => true) => {
    const context = page.context();
    const newSession = context.newCDPSession.bind(context);
    let free!: () => void;
    const freed = new Promise<void>((resolve) => (free = resolve));
    let sent = 0;
    context.newCDPSession = async (target) => {
      const session = await newSession(target);
      const send = session.send.bind(session) as (method: string, params?: object) => Promise<unknown>;
      session.send = (async (method: string, params?: object) => {
        sent++;
        try {
          return await send(method, params);
        } finally {
          // The browser answers for the target itself, however busy the page is.
          if (which(target) && method !== "Target.getTargetInfo") await Promise.race([sleep(ms, undefined, { ref: false }), freed]);
        }
      }) as CDPSession["send"];
      return session;
    };
    const end = () => {
      context.newCDPSession = newSession;
      free();
    };
    return { sent: () => sent, end };
  };
  /** Each answer comes within the time of a whole reading, but a reading needs at least eight of them, one after another. */
  const SLOW_MS = 8_000;
  const NEVER_MS = 600_000;

  /** Fails when the work has not ended in its limit and a wide margin for a loaded machine. */
  const inTime = async (limit: number, work: Promise<unknown>) => {
    const ended = await Promise.race([work.then(() => true), sleep(limit + 20_000, false, { ref: false })]);
    assert.ok(ended, `not ended ${limit + 20_000} ms after it began`);
  };

  it("ends the screenshot of a page that is only slow in time, reads nothing after it, and serves the next call", { timeout: 120_000 }, async () => {
    await withRun("/fields", async (run, page) => {
      const held = holdBack(page, SLOW_MS);
      try {
        await inTime(20_000, assert.rejects(run.call({ action: "screenshot", save: "slow.png" }), /^Error: screenshot withheld, unreadable: /));
        assert.equal(await exists("slow.png"), false);
        const before = held.sent();
        assert.ok(before > 0);
        held.end();
        await run.call({ action: "open", url: `${base}/short` });
        assert.equal((await shoot(run)).count(FIELD), 0);
        assert.equal(held.sent(), before, "the failed call went on reading");
      } finally {
        held.end();
      }
    });
  });

  it("withholds the image when the time is used up before the second reading", { timeout: 120_000 }, async () => {
    await withRun("/form", async (run, page) => {
      const real = page.screenshot.bind(page);
      const held = holdBack(page, 0);
      let before = 0;
      page.screenshot = async (options) => {
        const png = await real(options);
        await sleep(20_500);
        before = held.sent();
        return png;
      };
      await assert.rejects(run.call({ action: "screenshot", save: "late.png" }), /^Error: screenshot withheld, unreadable: /);
      assert.equal(await exists("late.png"), false);
      assert.ok(before > 0);
      assert.equal(held.sent(), before, "the page was read after the time was over");
    });
  });

  it("asks the page nothing more when the time ends while a frame is read", { timeout: 120_000 }, async () => {
    const own = await launchWith("--site-per-process");
    try {
      await withRun("/frame-beside", async (_run, page) => {
        const context = page.context();
        const newSession = context.newCDPSession.bind(context);
        const time = new Deadline(60_000);
        let over = false;
        const late: string[] = [];
        context.newCDPSession = async (target) => {
          const session = await newSession(target);
          const send = session.send.bind(session) as (method: string, params?: object) => Promise<unknown>;
          session.send = ((method: string, params?: object) => {
            if (over) late.push(method);
            if (target === page || method !== "DOM.getDocument") return send(method, params);
            over = true;
            time.stop();
            return new Promise(() => {});
          }) as CDPSession["send"];
          return session;
        };
        await assert.rejects(collect(page, new Secrets(), time), /did not answer in time/);
        assert.ok(over, "the frame was not read");
        assert.deepEqual(late, []);
      }, own);
    } finally {
      await own.close();
    }
  });

  it("paints frames that are too slow whole, and still reads the others", { timeout: 120_000 }, async () => {
    const own = await launchWith("--site-per-process");
    try {
      await withRun("/frames", async (run, page) => {
        const held = holdBack(page, NEVER_MS, (target) => target.url().endsWith("/in-field"));
        try {
          // Without a share of their own the frames use up the page's time, and the image is withheld.
          const shooting = shoot(run);
          await inTime(20_000, shooting);
          const shot = await shooting;
          for (const i of [0, 1, 2, 3]) shot.filled([400 + 200 * i, 300, 150, 100], BLACK, "the slow frame");
          shot.filled(PW, BLACK, "the field of the page");
          shot.filled([60, 320, 100, 30], BLACK, "the field in the quick frame");
          shot.filled([190, 320, 50, 30], PLAIN, "the quick frame's ordinary region");
          shot.filled(ORDINARY, PLAIN, "the ordinary region");
        } finally {
          held.end();
        }
      }, own);
    } finally {
      await own.close();
    }
  });

  it("counts a slow page as showing a vault value when the scan cannot finish in time", { timeout: 120_000 }, async () => {
    await withRun("/fields", async (_run, page) => {
      const secrets = new Secrets();
      secrets.add(PASSWORD);
      const held = holdBack(page, SLOW_MS);
      try {
        await inTime(10_000, scan(page, secrets, true).then((found) => assert.equal(found, "shows")));
      } finally {
        held.end();
      }
    });
  });

  it("repeats no typed value from a dialog that shows around the capture, returned or withheld", async () => {
    await withRun("/form", async (run, page) => {
      await page.fill("#cc", CARD);
      const real = page.screenshot.bind(page);
      const say = () => page.evaluate(() => alert("Card 4242 4242 4242 4242 was declined"));
      page.screenshot = async (options) => {
        await say();
        return real(options);
      };
      const { result } = await shoot(run);
      assert.match(result.text, /dialog: alert "Card \[secret\] was declined" was dismissed$/);
      noCard(run, result);

      page.screenshot = async (options) => {
        await say();
        await page.locator("#cc").evaluate((el) => el.remove());
        return real(options);
      };
      await assert.rejects(run.call({ action: "screenshot" }), /withheld, page_changed: .*\ndialog: alert was dismissed$/);
      noCard(run, result);

      // The screenshot of one tab does not read the fields of another.
      await run.call({ action: "open", url: `${base}/in` });
      await say();
      const other = await shoot(run);
      assert.match(other.result.text, /\ndialog: alert was dismissed$/);
      noCard(run, other.result);
    });
  });

  it("paints text with a vault value on a tab no sign-in reached", async () => {
    await withRun("/sign-in", async (run) => {
      await run.call({ action: "sign_in", item: "shop" });
      await run.call({ action: "open", url: `${base}/echo` });
      const shot = await shoot(run);
      assert.equal(shot.count([200, 0, 0]), 0, "the vault value shows");
      shot.filled(ORDINARY, PLAIN, "the ordinary region");
    });
  });

  for (const [where, args] of [["in the page's process", []], ["in a process of its own", ["--site-per-process"]]] as const) {
    it(`paints a field of a frame ${where}, clipped to the frame`, async () => {
      const own = await launchWith(...args);
      try {
        await withRun("/frame", async (run, page) => {
          const separate = await page.context().newCDPSession(page.frames()[1]!).then(() => true, () => false);
          assert.equal(separate, args.length > 0);
          const shot = await shoot(run);
          shot.filled([64, 324, 100, 30], BLACK, "the field in the frame");
          assert.equal(shot.count(FIELD), 0);
          shot.filled([194, 324, 50, 30], PLAIN, "the frame's ordinary region");
          shot.filled([40, 440, 300, 60], PLAIN, "the page below the frame");
        }, own);
      } finally {
        await own.close();
      }
    });
  }

  it("paints a transformed frame whole, and one that cannot be read, whose names it drops", async () => {
    await withRun("/frame-turned", async (run) => {
      const shot = await shoot(run);
      shot.filled([60, 120, 360, 120], BLACK, "the scaled frame");
      shot.filled([430, 40, 70, 100], PLAIN, "the ordinary region");
    });
    await withRun("/frame-broken", async (run) => {
      const shot = await shoot(run);
      shot.filled(FRAME, BLACK, "the frame in the page's process");
      shot.filled([40, 440, 300, 60], PLAIN, "the page below the frame");
    });
    const own = await launchWith("--site-per-process");
    try {
      await withRun("/frame", async (run, page) => {
        const context = page.context();
        const newSession = context.newCDPSession.bind(context);
        context.newCDPSession = (target) => (target === page ? newSession(target) : Promise.reject(new Error("the frame does not answer")));
        const shot = await shoot(run);
        shot.filled(FRAME, BLACK, "the frame");
        shot.filled([40, 440, 300, 60], PLAIN, "the page below the frame");
        await page.evaluate((card) => alert(`Card ${card} was declined`), CARD);
        const annotated = await shoot(run, { annotate: true });
        assert.match(annotated.result.text, /\ndialog: alert was dismissed$/);
        noCard(run, annotated.result);
        const { legend } = annotated.result.value as { legend: { role: string; name: string }[] };
        assert.deepEqual(legend.filter((l) => l.role === "button").map((l) => l.name), [""]);
        // One that only one of the two readings has is painted whole too, and does not count as a change.
        for (const failing of [1, 2]) {
          let opened = 0;
          context.newCDPSession = (target) => (target !== page && ++opened === failing ? Promise.reject(new Error("the frame does not answer")) : newSession(target));
          const late = await shoot(run, { annotate: true });
          assert.equal(opened, 2);
          assert.equal(late.count(FIELD), 0);
          late.filled([FRAME[0] + 80, FRAME[1] + 60, 200, 50], BLACK, `the frame that failed in reading ${failing}`);
          assert.deepEqual((late.result.value as { legend: { role: string; name: string }[] }).legend.filter((l) => l.role === "button").map((l) => l.name), [""]);
        }
      }, own);
    } finally {
      await own.close();
    }
  });

  it("goes on without a frame that closes after its session opened, and paints one whole whose target is gone", { timeout: 60_000 }, async () => {
    const own = await launchWith("--site-per-process");
    try {
      await withRun("/frame-beside", async (run, page) => {
        const context = page.context();
        const newSession = context.newCDPSession.bind(context);
        context.newCDPSession = async (target) => {
          const session = await newSession(target);
          if (target !== page) {
            const send = session.send.bind(session) as (method: string, params?: object) => Promise<unknown>;
            session.send = ((method: string, params?: object) => (method === "Target.getTargetInfo" ? Promise.reject(new Error("the target is gone")) : send(method, params))) as CDPSession["send"];
          }
          return session;
        };
        const kept = await shoot(run);
        kept.filled(FRAME, BLACK, "the frame without a target");
        kept.filled(PW, BLACK, "the field of the page");

        let closed = 0;
        context.newCDPSession = async (target) => {
          const session = await newSession(target);
          if (target === page) return session;
          const gone = new Promise<void>((resolve) => session.once("close", () => resolve()));
          await page.evaluate(() => document.querySelector("iframe")!.remove());
          await gone;
          closed++;
          return session;
        };
        const shot = await shoot(run);
        assert.equal(closed, 1);
        assert.equal(shot.count(BLACK), PW[2] * PW[3], "more or less than the field of the page is painted");
      }, own);
    } finally {
      await own.close();
    }
  });

  it("paints a frame whole that fails in the second reading after one inside it did", { timeout: 60_000 }, async () => {
    const own = await launchWith("--site-per-process");
    try {
      await withRun("/frame-nest", async (run, page) => {
        const context = page.context();
        const newSession = context.newCDPSession.bind(context);
        let readings = 0;
        let failed = 0;
        let innerFailed!: () => void;
        const inner = new Promise<void>((resolve) => (innerFailed = resolve));
        context.newCDPSession = async (target) => {
          if (target === page) readings++;
          const session = await newSession(target);
          if (target === page || readings < 2) return session;
          const send = session.send.bind(session) as (method: string, params?: object) => Promise<unknown>;
          let areas = 0;
          session.send = (async (method: string, params?: object) => {
            if (target.url().startsWith("http://b.") && method === "DOM.getDocument") {
              failed++;
              innerFailed();
              throw new Error("the inner frame does not answer");
            }
            // The second frame inside is looked for while the first is read.
            if (target.url().endsWith("/in-nest") && method === "DOM.getContentQuads" && ++areas === 2) {
              await inner;
              await new Promise((resolve) => setImmediate(resolve));
              failed++;
              throw new Error("the outer frame does not answer");
            }
            return send(method, params);
          }) as CDPSession["send"];
          return session;
        };
        const shot = await shoot(run);
        assert.equal(failed, 2);
        shot.filled(FRAME, BLACK, "the outer frame");
        shot.filled(PW, BLACK, "the field of the page");
        shot.filled(ORDINARY, PLAIN, "the ordinary region");
      }, own);
    } finally {
      await own.close();
    }
  });

  it("withholds the image when a field moves, appears or changes, or the page scrolls, between the capture and the second reading", async () => {
    const changes: ((page: Page) => Promise<unknown>)[] = [
      (page) => page.locator("#cc").evaluate((el) => (el.style.top = "500px")),
      (page) => page.evaluate(() => document.body.insertAdjacentHTML("beforeend", '<input type="password">')),
      (page) => page.locator("#cc").evaluate((el) => ((el as HTMLInputElement).value = "5555")),
      (page) => page.evaluate(() => scrollTo(0, 30)),
    ];
    for (const change of changes) {
      await withRun("/form", async (run, page) => {
        const real = page.screenshot.bind(page);
        page.screenshot = async (options) => {
          const png = await real(options);
          await change(page);
          return png;
        };
        await assert.rejects(run.call({ action: "screenshot", save: "moved.png" }), /^Error: screenshot withheld, page_changed: /);
        assert.equal(await exists("moved.png"), false);
        page.screenshot = real;
        // A new call passes the same checks again.
        assert.equal((await shoot(run)).count(FIELD), 0);
      });
    }
  });

  it("leaves out only the image when painting fails or the page cannot be read, says so, and goes on with the run", { timeout: 30_000 }, async () => {
    await withRun("/steps", async (run, page) => {
      const newContext = browser.newContext.bind(browser);
      browser.newContext = () => Promise.reject(new Error("no scratch page"));
      try {
        const said = "screenshot withheld, mask_failed: its sensitive fields could not be painted over; no image was returned or saved";
        await assert.rejects(run.call({ action: "screenshot", save: "failed.png" }), { message: said });
        assert.deepEqual(run.observations.at(-1), { kind: "result", text: `error: ${said}` });
        assert.equal(await exists("failed.png"), false);
      } finally {
        browser.newContext = newContext;
      }
      assert.match((await run.call({ action: "snapshot" })).text, /Step 1/);
      await run.call({ action: "click", role: "button", name: "Next" });
      assert.match((await run.call({ action: "snapshot" })).text, /Step 2/);
      const later = await shoot(run);
      later.filled(PW, BLACK, "the field");
      later.filled(ORDINARY, PLAIN, "the ordinary region");

      const context = page.context();
      context.newCDPSession = () => Promise.reject(new Error("no session"));
      await assert.rejects(run.call({ action: "screenshot", save: "failed.png" }), /^Error: screenshot withheld, unreadable: /);
      assert.equal(await exists("failed.png"), false);
    });
  });

  it("refuses a protected tab and a tab under hand-over before it captures anything", async () => {
    const refused = async (run: Run, page: Page, reason: RegExp) => {
      let captures = 0;
      page.screenshot = async () => {
        captures++;
        return Buffer.alloc(0);
      };
      for (const call of [{}, { full_page: true }, { annotate: true }]) {
        await assert.rejects(run.call({ action: "screenshot", save: "refused.png", ...call }), reason);
      }
      assert.equal(captures, 0, "a refused tab was captured");
      assert.equal(await exists("refused.png"), false);
      assert.ok(!JSON.stringify(run.observations).includes(PASSWORD));
    };
    await withRun("/sign-in", async (run, page) => {
      assert.match((await run.call({ action: "sign_in", item: "shop" })).text, /stays protected/);
      await refused(run, page, /shows a vault value since sign_in/);
    });
    await withRun("/form", async (run, page) => {
      await run.call({ action: "hand_off", reason: "a code on the phone" });
      await page.evaluate((typed) => alert(typed), PASSWORD);
      await refused(run, page, /the person holds tab t1/);
    });
  });
});
