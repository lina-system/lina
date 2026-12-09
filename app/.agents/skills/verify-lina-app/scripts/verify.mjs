#!/usr/bin/env node
// Launch, check, drive and tear down a disposable LINA web app for verification.
//
//   verify.mjs launch [--no-build]
//   verify.mjs doctor
//   verify.mjs drive <feature-id>... | --all
//   verify.mjs map
//   verify.mjs cleanup
//
// Every command works on one run directory, verify-runs/<VERIFY_RUN_ID> (default
// "local"), under the repository root. Evidence lands in <run>/evidence/ and survives
// cleanup. See ../SKILL.md for the full recipe.

import { spawn, spawnSync } from "node:child_process";
import { createServer } from "node:net";
import { appendFileSync, existsSync, mkdirSync, openSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { failingPairs, readTextLayers } from "./contrast.mjs";
import { previewReady } from "./preview-log.mjs";
import { readBuildVersion } from "../../../../scripts/version.ts";
import { watchWorker } from "./worker-notes.mjs";

const skillDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const repo = path.resolve(skillDir, "..", "..", "..");
const featuresDir = path.join(skillDir, "features");
const runId = process.env.VERIFY_RUN_ID || "local";
if (!/^[\w.-]+$/.test(runId)) fail(`VERIFY_RUN_ID must be letters, digits, '.', '_' or '-', got ${runId}`);
const runDir = path.join(repo, "verify-runs", runId);
const statePath = path.join(runDir, "state.json");
const evidenceRoot = path.join(runDir, "evidence");
const viteBin = path.join(repo, "node_modules", "vite", "bin", "vite.js");

// The synthetic scene's first screen (src/fixtures/synthetic.ts): the first agent's chat, with 할 일 6 and
// the three agents in core order. Doctor compares that screen, so a page showing anything else is not this
// run's instance. The board sidebar's counts are gone (lina-app#302).
const APP_PATH = "/app/?source=synthetic";
const FIXTURE = { todos: "6", agents: "Pesk, Mirel, Quenna" };
// `drive --all` skips these. `drive <id>` still runs one. The value is the reason the log prints: what a drive of this head showed.
const SKIPPED = {
  bell: "the bell is named 알림 and lists no notices",
  freshness: "a failed quota source on the 할 일 view draws no read-failed line",
  live: "the bell reads 알림 with no count, which the drop and token steps count",
  "notifications-push": "the scene has no board, which the bell's rows and read marks read",
  phone: "the 할 일 view's check boxes measure 26x26 and its agent buttons 20 tall at 390, and the bell has no notices",
  settings: "a model picker leaves the settings copy on anthropic/model-a",
};
const WIDTHS = [1280, 390];
// A device that already keeps a token (the key tests/kept-token.json holds), for a page that loads /app/ without ?source=synthetic.
const keptTokenAt = (page) => ({ cookies: [], origins: [{ origin: new URL(page.url()).origin, localStorage: [{ name: "lina-app:token", value: "token-a" }] }] });
const H2S = [
  "Platforms",
  "Intended behavior",
  "Sub-features",
  "How to get to it (user POV)",
  "Driving it with verify.mjs",
  "Gotchas",
  "Not goals",
];

function fail(message) {
  console.error(`verify: ${message}`);
  process.exit(1);
}

function log(message) {
  console.log(message);
}

function packageVersion() {
  return JSON.parse(readFileSync(path.join(repo, "package.json"), "utf8")).version;
}

function gitHead() {
  const result = spawnSync("git", ["rev-parse", "HEAD"], { cwd: repo, encoding: "utf8" });
  return result.status === 0 ? result.stdout.trim() : "unknown";
}

function readState() {
  if (!existsSync(statePath)) fail(`no instance for run ${runId}; run launch first (${statePath} is missing)`);
  return JSON.parse(readFileSync(statePath, "utf8"));
}

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

function freePort() {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.unref();
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

function portFree(port) {
  return new Promise((resolve) => {
    const server = createServer();
    server.once("error", () => resolve(false));
    server.listen(port, "127.0.0.1", () => server.close(() => resolve(true)));
  });
}

async function loadChromium() {
  const { chromium } = await import(path.join(repo, "node_modules", "@playwright", "test", "index.mjs"));
  return chromium;
}

function waitForLogLine(logPath, ready, pid, timeoutMs) {
  return new Promise((resolve, reject) => {
    const deadline = Date.now() + timeoutMs;
    const check = () => {
      const text = existsSync(logPath) ? readFileSync(logPath, "utf8") : "";
      if (ready(text)) return resolve();
      if (!alive(pid)) return reject(new Error(`preview exited before it was ready:\n${text}`));
      if (Date.now() > deadline) return reject(new Error(`preview not ready after ${timeoutMs} ms:\n${text}`));
      setTimeout(check, 200);
    };
    check();
  });
}

async function launch(args) {
  if (existsSync(statePath)) {
    const state = JSON.parse(readFileSync(statePath, "utf8"));
    if (alive(state.pid)) fail(`run ${runId} already has an instance at ${state.url} (pid ${state.pid}); run cleanup or pick another VERIFY_RUN_ID`);
  }
  mkdirSync(runDir, { recursive: true });
  const distDir = path.join(runDir, "dist");
  if (!args.includes("--no-build")) {
    log("build: generating the client and building into the run directory");
    for (const [cmd, cmdArgs] of [
      ["npm", ["run", "generate"]],
      [process.execPath, [viteBin, "build", "--outDir", distDir, "--emptyOutDir"]],
    ]) {
      const result = spawnSync(cmd, cmdArgs, { cwd: repo, stdio: "inherit" });
      if (result.status !== 0) fail(`build step failed: ${cmd} ${cmdArgs.join(" ")}`);
    }
  }
  if (!existsSync(path.join(distDir, "index.html"))) fail(`no build at ${distDir}; run launch without --no-build`);

  const port = await freePort();
  const url = `http://127.0.0.1:${port}`;
  const logPath = path.join(runDir, "preview.log");
  const out = openSync(logPath, "w");
  const child = spawn(
    process.execPath,
    [viteBin, "preview", "--outDir", distDir, "--host", "127.0.0.1", "--port", String(port), "--strictPort"],
    { cwd: repo, detached: true, stdio: ["ignore", out, out] },
  );
  child.unref();
  const state = { runId, pid: child.pid, port, url, version: readBuildVersion(), revision: gitHead(), startedAt: new Date().toISOString() };
  writeFileSync(statePath, `${JSON.stringify(state, null, 2)}\n`);

  try {
    await waitForLogLine(logPath, (text) => previewReady(text, port), child.pid, 30_000);
    const problems = await checkInstance(state);
    if (problems.length) throw new Error(problems.join("\n"));
  } catch (error) {
    stopInstance(state);
    rmSync(statePath, { force: true });
    fail(`launch failed: ${error.message}`);
  }
  log(`ready: ${url} (pid ${child.pid}, run ${runId}, version ${state.version})`);
}

async function checkInstance(state) {
  const problems = [];
  if (!alive(state.pid)) problems.push(`process ${state.pid} is not running`);
  let response;
  try {
    response = await fetch(state.url + "/app/");
  } catch (error) {
    problems.push(`GET ${state.url} failed: ${error.message}`);
    return problems;
  }
  if (response.status !== 200) problems.push(`GET ${state.url}/app/ returned ${response.status}`);
  const chromium = await loadChromium();
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
    // The app opens on the first agent's chat.
    await page.goto(state.url + APP_PATH);
    await page.getByTestId("agent-talk").waitFor({ timeout: 10_000 });
    // The build string is no screen text (lina-app#207): the sidebar carries it as data-version.
    const version = await page.getByTestId("sidebar").first().getAttribute("data-version");
    if (version !== state.version) problems.push(`page shows version ${version}, the build of this run has ${state.version}`);
    const todos = (await page.getByTestId("nav-todos").getByTestId("nav-count").textContent())?.trim();
    const labels = [];
    for (const index of [0, 1, 2]) {
      const label = await page.getByTestId(`nav-talk-${index}`).locator(".nav-label").innerText();
      labels.push(label.trim());
    }
    const shown = { todos, agents: labels.join(", ") };
    if (JSON.stringify(shown) !== JSON.stringify(FIXTURE)) {
      problems.push(`page reads ${JSON.stringify(shown)}, not the fixture's ${JSON.stringify(FIXTURE)}; this is not the disposable fixture instance`);
    }
  } finally {
    await browser.close();
  }
  return problems;
}

async function doctor() {
  const state = readState();
  const problems = await checkInstance(state);
  const head = gitHead();
  const notes = head === state.revision ? [] : [`built at ${state.revision}, checkout is now ${head}; relaunch to drive the current code`];
  log(JSON.stringify({ run: runId, url: state.url, pid: state.pid, version: state.version, revision: state.revision, healthy: problems.length === 0, problems, notes }, null, 2));
  if (problems.length) process.exit(1);
}

function stopInstance(state) {
  if (!alive(state.pid)) return;
  try {
    process.kill(-state.pid, "SIGTERM");
  } catch {
    process.kill(state.pid, "SIGTERM");
  }
}

async function cleanup() {
  const state = readState();
  stopInstance(state);
  const deadline = Date.now() + 10_000;
  while (alive(state.pid) && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 100));
  if (alive(state.pid)) fail(`process ${state.pid} did not stop; it is still ours to stop (kill -TERM -${state.pid})`);
  if (!(await portFree(state.port))) fail(`port ${state.port} is still in use after pid ${state.pid} stopped`);
  rmSync(path.join(runDir, "dist"), { recursive: true, force: true });
  rmSync(statePath, { force: true });
  log(`stopped pid ${state.pid}, port ${state.port} is free; evidence kept in ${evidenceRoot}`);
}

// Feature drivers. Each one drives the page the way a person does and records every
// action with the state it produced. A failed check is a defect against the feature
// file's Intended behavior.

class Defect extends Error {}

function check(condition, message) {
  if (!condition) throw new Defect(message);
}

async function text(locator) {
  await locator.waitFor({ state: "visible", timeout: 10_000 });
  return (await locator.innerText()).trim();
}

// The app lives under /app/ on the core's origin; the drive always draws the synthetic scene.
// Always a fresh load: going to the address the page already shows only moves the hash and keeps the scene.
// Ready means the data is drawn and the change stream is open: the head's line is then empty (lina-app#187); a page
// whose stream cannot open (&live=down) is ready at 연결 중, since nothing is late before the stream was ever open
// (lina-app#172).
async function openApp(page, hash, query = "", line = "") {
  if (page.url() !== "about:blank") await page.goto("about:blank");
  await page.goto(APP_PATH + query + hash);
  await freshnessReads(page, line);
}

// An empty line draws nothing, so it is waited for attached, not visible.
async function freshnessReads(page, line) {
  await page.getByTestId("freshness-line").filter({ hasText: new RegExp("^" + line + "$") }).waitFor({ state: "attached", timeout: 10_000 });
}

async function freshnessLine(page) {
  return (await page.getByTestId("freshness-line").innerText()).trim();
}

// Records every word the freshness line shows from now on (window.__linaWords), so a drive can tell that a word never
// showed, however briefly (lina-app#150).
async function recordFreshness(page) {
  await page.evaluate(() => {
    const line = () => document.querySelector("[data-testid=freshness-line]")?.textContent ?? "";
    window.__linaWords = [line()];
    new MutationObserver(() => {
      if (window.__linaWords.at(-1) !== line()) window.__linaWords.push(line());
    }).observe(document.querySelector("[data-testid=freshness]"), { subtree: true, childList: true, characterData: true });
  });
}

// The synthetic stream's connections and the page's snapshot reads (window.__linaStream).
async function stream(page) {
  return page.evaluate(() => window.__linaStream);
}

// A mark on the window that a page load would wipe: still there means nothing reloaded the page.
async function markPage(page) {
  await page.evaluate(() => (window.__notReloaded = true));
}

async function notReloaded(page) {
  return page.evaluate(() => window.__notReloaded === true);
}

// On a phone a tap pushes the next screen with a slide; it is in the document once the root drops data-nav.
async function settled(page) {
  await page.waitForFunction(() => !document.documentElement.dataset.nav);
}

// The synthetic turn's last frame (`done`) follows the reply's last piece by one frame (400 ms) and only then is its lane
// free: a message sent in between is steered into the turn that is ending and gets no reply of its own.
async function turnOver(page) {
  await page.waitForTimeout(1_000);
}

async function title(page) {
  return text(page.locator("[data-testid=screen-title]").first());
}

const ACCENT = "rgb(0, 122, 255)";

// Text under 4.5:1 that only a palette change clears (lina-app#213): white on the accent fill (a selected row, the
// current sidebar row in light), the accent as a text button's colour in light, and the state red and orange as words.
// The contrast sweep lets these exact pairs through and fails on any other. In dark the current sidebar row and the
// sidebar's red counts reach 4.5:1 (lina-app#232), so their pairs are not open.
const OPEN_CONTRAST = new Set([
  "#ffffff on #007aff",
  "#007aff on #ffffff",
  "#007aff on #f2f2f7",
  "#ff3b30 on #ffffff",
  "#ff3b30 on #f2f2f7",
  "#ff3b30 on #efeff4",
  "#ff9500 on #ffffff",
  "#ff9500 on #f2f2f7",
]);

// A text button reads as a button: accent text when enabled, secondary grey only when disabled, 44 px tall on a phone.
async function buttonLook(page, locator) {
  const look = await locator.evaluate((button) => ({ text: button.textContent.trim(), colour: getComputedStyle(button).color, disabled: button.disabled, height: button.getBoundingClientRect().height }));
  if (look.disabled) check(look.colour !== ACCENT, look.text + " is disabled but drawn in the accent colour");
  else check(look.colour === ACCENT, look.text + " is enabled but drawn " + look.colour);
  if (page.viewportSize().width < 900) check(look.height >= 44, look.text + " is " + look.height + " px tall on a phone");
  return look.text + "=" + look.colour + (look.disabled ? " (disabled)" : "") + ", " + Math.round(look.height) + " px";
}

// Phone rules (features/phone.md), measured on the page. Tappable: every a, button, input, textarea, summary and
// every element with a role of button, link, checkbox or textbox, drawn and not hidden. Text: every visible text node.
const HIT = 44;
const MIN_TEXT = 13;

async function phoneAudit(page) {
  return page.evaluate(({ hit, minText }) => {
    const drawn = (element) => {
      const box = element.getBoundingClientRect();
      if (box.width === 0 || box.height === 0) return null;
      const style = getComputedStyle(element);
      return style.visibility === "hidden" || style.display === "none" ? null : box;
    };
    const roleOf = (element) => element.getAttribute("role") || { A: "link", BUTTON: "button", INPUT: "textbox", TEXTAREA: "textbox", SUMMARY: "disclosure" }[element.tagName] || element.tagName.toLowerCase();
    const nameOf = (element) => (element.getAttribute("aria-label") || element.getAttribute("placeholder") || element.textContent || "").trim().replace(/\s+/g, " ").slice(0, 60);
    const small = [];
    let tappable = 0;
    for (const element of document.querySelectorAll("a, button, input, textarea, summary, [role=button], [role=link], [role=checkbox], [role=textbox]")) {
      const box = drawn(element);
      if (!box) continue;
      tappable += 1;
      if (box.width < hit - 0.5 || box.height < hit - 0.5) small.push(roleOf(element) + ' "' + nameOf(element) + '" ' + Math.round(box.width) + "x" + Math.round(box.height));
    }
    const tiny = [];
    let texts = 0;
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const words = node.textContent.trim();
      if (!words || !node.parentElement || !drawn(node.parentElement)) continue;
      texts += 1;
      const size = parseFloat(getComputedStyle(node.parentElement).fontSize);
      if (size < minText) tiny.push('"' + words.slice(0, 30) + '" ' + size + "px");
    }
    return { tappable, small, texts, tiny };
  }, { hit: HIT, minText: MIN_TEXT });
}

async function phoneRules(page, where) {
  const audit = await phoneAudit(page);
  check(audit.small.length === 0, where + ": " + audit.small.length + " hit area(s) under " + HIT + "x" + HIT + ": " + audit.small.join("; "));
  check(audit.tiny.length === 0, where + ": " + audit.tiny.length + " text(s) under " + MIN_TEXT + "px: " + audit.tiny.join("; "));
  return where + ": " + audit.tappable + " tappable >= " + HIT + "x" + HIT + ", " + audit.texts + " texts >= " + MIN_TEXT + "px";
}

// Rows show a title and the card's own name, both never cut (they wrap and the row grows, lina-app#156), and one
// status line (a stopped row's, with its ask, wraps at a word beside its button). A line drawn to wrap (a goal's title
// and done condition, a decision's question, lina-app#167) may take as many lines as it needs (lina-app#172). A work
// row's title or second line, or a line drawn to wrap, that is clipped or ends in an ellipsis is reported too.
export async function rowLines(page) {
  return page.locator("[data-testid=row]:not(.is-open) .lines").evaluateAll((all) =>
    all.flatMap((lines) => {
      const children = [...lines.children].filter((child) => child.getBoundingClientRect().height > 0);
      const lineHeight = (child) => parseFloat(getComputedStyle(child).lineHeight) || parseFloat(getComputedStyle(child).fontSize) * 1.35;
      const stoppedState = (child) => child.classList.contains("sub") && !child.matches(".row-sub, .stop-ask") && Boolean(child.closest(".is-stopped"));
      const workLine = (child) => Boolean(child.closest(".card-row")) && (child.classList.contains("title") || child.classList.contains("row-sub"));
      const wraps = (child) => workLine(child) || child.classList.contains("wrap-line");
      const allowed = (child) => (wraps(child) || stoppedState(child) ? Infinity : child.classList.contains("title") ? 2.5 : 1.5);
      const cut = children.filter((child) => wraps(child) && (child.scrollHeight > child.clientHeight + 1 || (getComputedStyle(child).textOverflow === "ellipsis" && child.scrollWidth > child.clientWidth + 1)));
      if (cut.length) return [lines.textContent.trim().slice(0, 40) + " (cut)"];
      const tall = children.filter((child) => child.getBoundingClientRect().height > lineHeight(child) * allowed(child) + 1);
      const asks = children.filter((child) => child.getAttribute("data-testid") === "stop-ask").length;
      // A row whose own card's name differs from its title adds it as its second line (lina-app#148, #152); a goal's done
      // condition is that line of a goal row, under its state line (lina-app#231).
      const subs = children.filter((child) => child.getAttribute("data-testid") === "row-sub" || (child.matches(".sub.wrap-line") && Boolean(child.closest(".goal-row")))).length;
      // A stopped or waiting row says its now line under its state line (lina-app#269), one line like the rest.
      const nows = children.filter((child) => child.getAttribute("data-testid") === "row-now").length;
      return children.length > 2 + Math.min(asks, 1) + Math.min(subs, 1) + Math.min(nows, 1) || tall.length ? [lines.textContent.trim().slice(0, 40) + " (" + children.length + " lines)"] : [];
    }),
  );
}

// The core's client API answering with the synthetic scene and the first agent's long conversation (tests/long-talk.ts),
// for a page that loads /app/ without ?source=synthetic. The routes are read in Node through Vite, from the same modules
// the specs import, so the drive and tests/layout-qa15.spec.ts serve one shape (lina-app#206).
// `sourceOptions` picks the scene and `edit` changes the source before it is read; the finished rows and every item's detail
// are served too, so a page keeps its copy and opens details.
async function serveScene(page, sourceOptions = {}, edit = () => {}) {
  const { createServer } = await import("vite");
  const server = await createServer({ root: repo, configFile: false, logLevel: "error", appType: "custom", server: { middlewareMode: true, hmr: false, ws: false }, optimizeDeps: { noDiscovery: true } });
  const bodies = new Map();
  let talk;
  let api;
  let scene;
  try {
    api = await server.ssrLoadModule("/src/api/client.ts");
    const { SyntheticSource } = await server.ssrLoadModule("/src/data/synthetic-source.ts");
    const { longTalk, LONG_TALK_TURNS } = await server.ssrLoadModule("/tests/long-talk.ts");
    const source = new SyntheticSource(sourceOptions);
    edit(source);
    for (const [name, id] of [["items"], ["items", api.finalItems()], ["agents"], ["settingsModels"]]) {
      const result = await source.read(name, id);
      if (result.kind === "data") bodies.set(api.routePath(name, id), result.data);
    }
    for (const row of source.scene.rows) {
      const result = await source.read("item", row.id);
      if (result.kind === "data") bodies.set(api.routePath("item", row.id), result.data);
    }
    talk = { history: longTalk("ag-1", Math.floor(Date.now() / 1000)), turns: LONG_TALK_TURNS };
    scene = source.scene;
  } finally {
    await server.close();
  }
  await page.route("**/api/**", (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === api.EVENTS_TICKET_PATH) return route.fulfill({ json: { ticket: "one-use", expires_in: 30 } });
    if (url.pathname === api.agentTalkPath("ag-1")) return route.fulfill({ json: talk.history });
    if (url.pathname.startsWith("/api/lina/agents/") && url.pathname.endsWith("/talk")) return route.fulfill({ json: { agent: "", session_id: null, messages: [] } });
    const body = bodies.get(url.pathname + url.search) ?? bodies.get(url.pathname);
    return body === undefined ? route.fulfill({ status: 404, json: { detail: "not found" } }) : route.fulfill({ json: body });
  });
  // `tail(cursor)` sends the stream's next message with no events, as the hub does between changes: the page writes its
  // kept copy at that cursor.
  let stream = null;
  await page.routeWebSocket(
    (url) => url.pathname === api.EVENTS_PATH,
    (socket) => {
      stream = socket;
      socket.send(JSON.stringify({ cursor: "c1", events: [] }));
    },
  );
  return { turns: talk.turns, scene, tail: (cursor) => stream?.send(JSON.stringify({ cursor, events: [] })) };
}

// A context like the drive's, with touch, to send the touches a finger would.
async function touchContext(page, options = {}) {
  const { width, height } = page.viewportSize();
  const context = await page.context().browser().newContext({ baseURL: new URL(page.url()).origin, viewport: { width, height }, deviceScaleFactor: 1, hasTouch: true, ...options });
  return context;
}

async function swipe(page, from, to) {
  await page.evaluate(
    ({ from, to }) => {
      const touch = (point) => new Touch({ identifier: 1, target: document.elementFromPoint(point.x, point.y) || document.body, clientX: point.x, clientY: point.y });
      const send = (type, point, active) => document.elementFromPoint(from.x, from.y).dispatchEvent(new TouchEvent(type, { bubbles: true, cancelable: true, touches: active ? [touch(point)] : [], changedTouches: [touch(point)] }));
      send("touchstart", from, true);
      for (let step = 1; step <= 6; step += 1) send("touchmove", { x: from.x + ((to.x - from.x) * step) / 6, y: from.y + ((to.y - from.y) * step) / 6 }, true);
      send("touchend", to, false);
    },
    { from, to },
  );
}

// Every horizontal line drawn on the page, whatever draws it: an element's top or bottom border, a line-like
// box-shadow, or a ::before/::after with a border. getBoundingClientRect cannot see a pseudo-element, so an absolutely
// placed one is located from its computed top and left against its containing block; a pseudo line that cannot be
// placed is reported, never skipped. A line inside a list (between its first row's top and its last row's bottom) is a
// divider: it must lie on a row's top edge and start at that row's text (the first text not hidden from assistive
// technology, so after its icon, mark or check box).
async function dividerOffsets(page) {
  return page.evaluate(() => {
    const px = (value) => parseFloat(value) || 0;
    const drawn = (element) => {
      const box = element.getBoundingClientRect();
      const style = getComputedStyle(element);
      return box.width > 0 && box.height > 0 && style.visibility !== "hidden" && style.display !== "none" ? box : null;
    };
    const lines = [];
    const unplaced = [];
    const shadowLines = (shadow, box) => {
      if (!shadow || shadow === "none") return [];
      return shadow.split(/,(?![^(]*\))/).flatMap((one) => {
        const inset = /\binset\b/.test(one);
        const lengths = (one.replace(/rgba?\([^)]*\)|#[0-9a-f]+|\binset\b/gi, "").match(/-?[\d.]+px/g) || []).map(px);
        const [x = 0, y = 0, blur = 0, spread = 0] = lengths;
        if (blur !== 0 || y === 0) return [];
        const top = inset ? (y > 0 ? box.top : box.bottom) : y > 0 ? box.bottom : box.top;
        const left = box.left + (inset ? Math.max(0, x) - Math.min(0, spread) : x - spread);
        return [{ y: top, x: left, by: "box-shadow" }];
      });
    };
    const bordersOf = (style, box, by) => {
      const found = [];
      const side = (name) => px(style["border" + name + "Width"]) > 0 && style["border" + name + "Style"] !== "none";
      if (side("Left") || side("Right")) return found;
      if (side("Top")) found.push({ y: box.top, x: box.left, by: by + " border-top" });
      if (side("Bottom")) found.push({ y: box.bottom - px(style.borderBottomWidth), x: box.left, by: by + " border-bottom" });
      return found;
    };
    for (const element of document.body.querySelectorAll("*")) {
      const box = drawn(element);
      if (!box) continue;
      const style = getComputedStyle(element);
      for (const line of [...bordersOf(style, box, "element"), ...shadowLines(style.boxShadow, box)]) lines.push({ ...line, owner: element });
      for (const pseudo of ["::before", "::after"]) {
        const look = getComputedStyle(element, pseudo);
        if (look.content === "none" || look.display === "none") continue;
        const hasBorder = ["Top", "Bottom"].some((side) => px(look["border" + side + "Width"]) > 0 && look["border" + side + "Style"] !== "none");
        const hasShadow = look.boxShadow && look.boxShadow !== "none";
        if (!hasBorder && !hasShadow) continue;
        if (look.position !== "absolute" && look.position !== "fixed") {
          unplaced.push(element.className + pseudo);
          continue;
        }
        let block = element;
        while (block && getComputedStyle(block).position === "static") block = block.parentElement;
        const frame = block ? block.getBoundingClientRect() : { top: 0, left: 0 };
        const top = frame.top + (block ? block.clientTop : 0) + px(look.top);
        const left = frame.left + (block ? block.clientLeft : 0) + px(look.left);
        const pseudoBox = { top, left, bottom: top + px(look.height) + px(look.borderTopWidth) + px(look.borderBottomWidth), right: left + px(look.width) };
        for (const line of [...bordersOf(look, pseudoBox, pseudo), ...shadowLines(look.boxShadow, pseudoBox)]) lines.push({ ...line, owner: element });
      }
    }
    const nameOf = (row) => {
      const control = [":scope > a", ":scope > button.row-button", ":scope > .row-body", ":scope > details > summary", "a", "button"].map((selector) => row.querySelector(selector)).find(Boolean) || row;
      const role = control.getAttribute("role") || { A: "link", BUTTON: "button", SUMMARY: "disclosure" }[control.tagName] || "row";
      return role + ' "' + (control.getAttribute("aria-label") || control.textContent || "").trim().replace(/\s+/g, " ").slice(0, 40) + '"';
    };
    const textLeft = (row) => {
      const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        if (!node.textContent.trim() || node.parentElement.closest("[aria-hidden=true], svg")) continue;
        const range = document.createRange();
        range.selectNodeContents(node);
        const rect = [...range.getClientRects()].find((one) => one.width > 0);
        if (rect) return rect.left;
      }
      return null;
    };
    const lists = [...document.querySelectorAll("ul, ol, [role=list]")].map((list) => ({ list, rows: [...list.children].filter((row) => row.tagName === "LI" && drawn(row)) })).filter(({ rows }) => rows.length > 1);
    let measured = 0;
    const off = [];
    for (const line of lines) {
      const home = lists.find(({ rows }) => line.y > rows[0].getBoundingClientRect().top + 1 && line.y < rows.at(-1).getBoundingClientRect().bottom - 1 && rows.some((row) => row.contains(line.owner) || line.owner.contains(row)));
      if (!home) continue;
      measured += 1;
      const row = home.rows.find((candidate) => Math.abs(candidate.getBoundingClientRect().top - line.y) <= 1);
      if (!row) {
        const inside = home.rows.find((candidate) => line.y > candidate.getBoundingClientRect().top && line.y < candidate.getBoundingClientRect().bottom);
        off.push((inside ? nameOf(inside) + ": divider (" + line.by + ") " + Math.round((line.y - inside.getBoundingClientRect().top) * 10) / 10 + " px below the row's top" : "a divider (" + line.by + ") at y " + Math.round(line.y) + " on no row's edge"));
        continue;
      }
      const text = textLeft(row);
      if (text !== null && Math.abs(line.x - text) > 1) off.push(nameOf(row) + ": divider (" + line.by + ") starts at x " + Math.round(line.x) + ", the row's text at x " + Math.round(text));
    }
    for (const name of unplaced) off.push("a line drawn by " + name + " that the driver cannot place");
    return { measured, off };
  });
}

// The page itself never scrolls on a phone: its height is the window's, and focusing a field (by tap, click or Tab)
// leaves window.scrollY at 0 and the nav bar where it was.
async function pageHeight(page, where) {
  const { height, window: tall } = await page.evaluate(() => ({ height: document.documentElement.scrollHeight, window: innerHeight }));
  check(height === tall, where + ": the page is " + height + " px tall in a " + tall + " px window");
  return where + " " + height + "/" + tall;
}

async function focusStill(page, where) {
  const frames = () => page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const place = () => page.evaluate(() => ({ y: scrollY, bar: document.querySelector(".navbar").getBoundingClientRect().top }));
  const before = await place();
  const fields = page.locator("input:visible, textarea:visible, [role=textbox]:visible");
  const count = await fields.count();
  const seen = [];
  for (let index = 0; index < count; index += 1) {
    const field = fields.nth(index);
    const name = (await field.getAttribute("aria-label")) || (await field.getAttribute("placeholder")) || "field " + index;
    for (const how of ["focus", "click", "Tab"]) {
      await page.evaluate(() => document.activeElement && document.activeElement.blur());
      if (how === "focus") await field.focus();
      if (how === "click") await field.click();
      if (how === "Tab") {
        await field.evaluate((element) => {
          const all = [...document.querySelectorAll("a[href], button:not([disabled]), input, textarea, summary, [tabindex]")].filter((candidate) => candidate.getClientRects().length);
          const before = all[all.indexOf(element) - 1];
          if (before) before.focus({ preventScroll: true });
        });
        await page.keyboard.press("Tab");
        const reached = await field.evaluate((element) => document.activeElement === element);
        check(reached, where + ": Tab did not reach " + name);
      }
      await frames();
      const now = await place();
      check(now.y === 0 && now.bar === before.bar, where + ": " + how + " on " + name + " moved the page to scrollY " + now.y + ", nav bar " + before.bar + " -> " + now.bar);
      await pageHeight(page, where + " (" + name + " " + how + ")");
    }
    seen.push(name);
  }
  return where + ": " + (seen.length ? seen.join(", ") + " focused by focus, click and Tab; page still" : "no text field; page still");
}

const PHONE_SCREENS = ["#/", "#/todos", "#/talk/ag-2", "#/goals/G2", "#/goals/G3", "#/items/T2", "#/items/T4", "#/settings"];

async function focusSteps(page, step) {
  for (const height of [480, 844]) {
    await page.setViewportSize({ width: 390, height });
    await step("at 390x" + height + ", every phone screen is exactly as tall as the window", async () => {
      const read = [];
      for (const hash of PHONE_SCREENS) {
        await openApp(page, hash);
        await page.locator("[data-testid=screen-title], .detail-head").first().waitFor();
        read.push(await pageHeight(page, hash));
      }
      return read.join(", ");
    });
    // A goal's or a to-do's detail has no talk field (lina-app#386, #430); the agent's chat has.
    for (const [where, hash] of [["chat", "#/talk/ag-1"]]) {
      await step("at 390x" + height + ", " + where + ": focusing each text field leaves the page and the nav bar still", async () => {
        await openApp(page, hash);
        await page.getByTestId("agent-talk").waitFor();
        return await focusStill(page, where + " @390x" + height);
      });
    }
    await step("at 390x" + height + ", the bell sheet: the page and the nav bar stay still", async () => {
      await openApp(page, "#/todos");
      await page.getByRole("button", { name: "알림 5" }).click();
      const sheet = page.getByRole("dialog", { name: "알림" });
      await sheet.waitFor();
      await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      return (await focusStill(page, "bell @390x" + height)) + "; " + (await pageHeight(page, "bell"));
    });
  }
  await page.setViewportSize({ width: 390, height: 844 });
}

async function dividers(page, where) {
  const { measured, off } = await dividerOffsets(page);
  check(measured > 0, where + ": no divider to measure");
  check(off.length === 0, where + ": " + off.length + " divider(s) off the row's top edge: " + off.join("; "));
  return where + ": " + measured + " dividers on their row's top edge";
}

const DIVIDER_SCREENS = [
  ["할 일", "#/todos"],
  ["goal detail", "#/goals/G2"],
];

async function dividerSteps(page, step, width) {
  for (const [where, hash] of DIVIDER_SCREENS) {
    await step("at " + width + ", " + where + ": every divider lies on its row's top edge, from the row's text", async () => {
      await openApp(page, hash);
      await page.locator("[data-testid=screen-title], .detail-head").first().waitFor();
      await page.locator("[data-testid=row], [data-testid=todo-row], .nav-row").first().waitFor();
      return await dividers(page, where + " @" + width);
    });
  }
  await step("at " + width + ", the bell's notices: every divider lies on its row's top edge", async () => {
    await openApp(page, "#/todos");
    await page.getByRole("button", { name: "알림 5" }).click();
    const notices = page.getByRole("dialog", { name: "알림" });
    await notices.waitFor();
    await notices.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
    return await dividers(page, "bell @" + width);
  });
}

/** lina-app#286: stop, steer, and 이 다음에, each on a fresh load. `liveReplies` is the reply count while the first turn still streams. */
async function turnControls(page, step, where) {
  const box = page.getByTestId(where.testid);
  const field = () => box.getByRole("textbox", { name: "메시지" });
  const send = () => box.getByRole("button", { name: "보내기", exact: true });
  const bubbles = async () => (await box.getByTestId("talk-mine").locator(".talk-bubble").allInnerTexts()).map((line) => line.trim());
  await step("a message sent while a reply streams is shown and steers the turn (lina-app#286)", async () => {
    await openApp(page, where.hash);
    await field().fill("먼저");
    await field().press("Enter");
    await box.getByTestId("talk-live").waitFor({ timeout: 5_000 });
    check(await send().isDisabled(), "보내기 is enabled while the reply streams on an empty field");
    const doing = box.locator(".agent-talk-form > button[data-testid=doing-line]");
    check((await doing.innerText()).trim() === "답하는 중", "the line above the field reads " + (await doing.innerText()));
    check(await box.getByTestId("talk-stop").isVisible(), "중단 does not show while the reply streams");
    check((await page.getByTestId("pinned-bar").count()) === 0, "a to-do strip shows during a turn");
    check((await box.getByTestId("after-this").count()) === 0, "이 다음에 shows on an empty field");
    await field().fill("이어서");
    check(!(await send().isDisabled()), "보내기 stays disabled once the field has text");
    check((await box.getByTestId("after-this").getAttribute("aria-pressed")) === "false", "이 다음에 starts pressed");
    await send().click();
    const lines = [...where.earlier, "먼저", "이어서"];
    await box.getByTestId("talk-mine").nth(lines.length - 1).waitFor({ timeout: 3_000 });
    const shown = await bubbles();
    check(JSON.stringify(shown) === JSON.stringify(lines), "the messages read " + JSON.stringify(shown));
    check((await box.getByTestId("write-error").count()) === 0, "a steer shows an error");
    check((await box.getByTestId("talk-live").count()) === 1, "the running reply stopped");
    check((await box.getByTestId("talk-reply").count()) === where.liveReplies, "the steered message opened its own reply");
    return shown.join(" / ");
  });
  await step("이 다음에 queues the message until the running turn ends (lina-app#286)", async () => {
    await openApp(page, where.hash);
    await field().fill("먼저");
    await field().press("Enter");
    await box.getByTestId("talk-live").waitFor({ timeout: 5_000 });
    await field().fill("나중");
    await box.getByTestId("after-this").click();
    check((await box.getByTestId("after-this").getAttribute("aria-pressed")) === "true", "이 다음에 did not press");
    await send().click();
    const lines = [...where.earlier, "먼저", "나중"];
    await box.getByTestId("talk-mine").nth(lines.length - 1).waitFor({ timeout: 3_000 });
    check(JSON.stringify(await bubbles()) === JSON.stringify(lines), "the messages read " + JSON.stringify(await bubbles()));
    check((await box.getByTestId("write-error").count()) === 0, "a queued message shows an error");
    check((await box.getByTestId("talk-reply").count()) === where.liveReplies, "the queued message answered before the running turn ended");
    await box.getByTestId("talk-reply").nth(where.liveReplies).waitFor({ timeout: 15_000 });
    return (await box.getByTestId("talk-reply").count()) + " replies";
  });
  await step("중단 ends the running turn, and the next message starts a new one (lina-app#286)", async () => {
    await openApp(page, where.hash);
    await field().fill("멈춰 주세요");
    await field().press("Enter");
    await box.getByTestId("talk-live").waitFor({ timeout: 5_000 });
    await box.getByRole("button", { name: "중단" }).click();
    const stopped = box.getByTestId("talk-stopped-turn");
    await stopped.waitFor({ timeout: 5_000 }).catch(() => check(false, "the turn did not read 중단됨"));
    check((await stopped.innerText()).trim() === "중단됨", "the stopped line reads " + (await stopped.innerText()));
    check((await box.getByTestId("write-error").count()) === 0, "a stopped turn reads 답을 받지 못함");
    check((await box.getByTestId("talk-live").count()) === 0, "the typing dots stayed");
    await field().fill("다시");
    await field().press("Enter");
    await box.getByTestId("talk-live").waitFor({ timeout: 5_000 }).catch(() => check(false, "the next message did not start a turn"));
    return "중단됨, then a new turn";
  });
}

// A notification opens the chat of the agent that keeps its item (the owner of a to-do, the doer of a card).
function chatOf(page, id) {
  return page.evaluate((id) => {
    const row = window.__linaScene.rows.find((each) => each.id === id);
    return "#/talk/" + (row.kind === "todo" ? row.agent : (row.doer ?? row.agent));
  }, id);
}

const drivers = {
  async "item-detail"(page, step) {
    const history = async () => {
      const rows = page.getByTestId("item-history").getByTestId("history-row");
      await rows.first().waitFor();
      return (await rows.allInnerTexts()).map((line) => line.trim());
    };
    const clock = /^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · /;
    await step("a running task: why, then three runs", async () => {
      await openApp(page, "#/items/k-101");
      await page.getByTestId("screen-item").waitFor();
      const why = (await page.getByTestId("item-why").innerText()).replace(/\s+/g, " ");
      check(why.includes("릴리스 노트에 바뀐 점을 빠짐없이 실으려고") && !why.includes("병합된 변경이 빠짐없이 목록에 있음"), "왜 reads " + why);
      const lines = await history();
      check(lines.length === 3 && !lines.includes("등록"), "기록 reads " + JSON.stringify(lines));
      check(lines.every((line) => clock.test(line) && !/글결|솔방울|징검돌|모래톱|물레방아/.test(line)), "a run is not its time, state word and line: " + JSON.stringify(lines));
      check(lines[0].includes("검증 통과") && !lines[0].includes("완료"), "the first run reads " + lines[0]);
      check(lines[1].includes("검증 실패") && lines[1].includes("변경마다 한 줄 요약이 빠짐"), "the second run reads " + lines[1]);
      check(lines[2].includes("진행 중"), "the last run reads " + lines[2]);
      return lines.join(" | ");
    });
    await step("the status line is the core's reading: a queued task reads 대기열, its waiting goal 대기열 (lina-app#411), a checking task 검증 중, a goal waiting on the person 결정 필요, never 진행 중 (lina-app#337)", async () => {
      const state = async (id) => {
        await openApp(page, "#/items/" + id);
        const shown = page.locator("[data-testid=screen-item], [data-testid=screen-goal]").getByTestId("state").first();
        await shown.waitFor();
        return (await shown.innerText()).trim();
      };
      const read = { "k-107": await state("k-107"), G10: await state("G10"), "k-108": await state("k-108"), G3: await state("G3") };
      check(read["k-107"] === "대기열", "the queued task reads " + read["k-107"]);
      check(read.G10 === "대기열", "its goal reads " + read.G10);
      check(read["k-108"] === "검증 중", "the checking task reads " + read["k-108"]);
      check(read.G3 === "결정 필요", "the goal waiting on the person reads " + read.G3);
      return JSON.stringify(read);
    });
    await step("a goal shows its own line and one way to its agent's chat, no talk box, the same after a reload (lina-app#337, #430)", async () => {
      await openApp(page, "#/items/G1");
      const goal = page.getByTestId("screen-goal");
      const read = async () => {
        await goal.getByTestId("goal-line").waitFor();
        await goal.getByTestId("item-chat").waitFor();
        const line = (await goal.getByTestId("goal-line").innerText()).trim();
        const talk = await goal.locator("[data-testid=talk], [data-testid=talk-mine], [data-testid=talk-reply], textarea").count();
        return { line, way: (await goal.getByTestId("item-chat").innerText()).trim(), talk };
      };
      const before = await read();
      check(before.line.length > 0, "the goal line is empty");
      check(before.way.endsWith("대화 ›"), "the way to the chat reads " + before.way);
      check(before.talk === 0, "the goal's detail draws " + before.talk + " talk nodes");
      await page.reload();
      const after = await read();
      check(JSON.stringify(after) === JSON.stringify(before), "after a reload it reads " + JSON.stringify(after));
      return before.line + " | " + before.way;
    });
    await step("an unverified run reads 검증 중, never 완료", async () => {
      await openApp(page, "#/items/k-104");
      await history();
      const run = (await page.getByTestId("item-history").locator("[data-kind=run]").first().innerText()).trim();
      check(Boolean(run && run.includes("검증 중") && !run.includes("완료")), "the item run reads " + run);
      return run ?? "";
    });
    await step("a stopped task: head 중단됨 · 52분 전, and its last run with no line reads 중단됨 alone (lina-app#411)", async () => {
      await openApp(page, "#/items/k-103");
      const head = (await page.locator(".detail-head .sub").first().innerText()).trim();
      check(head === "중단됨 · 52분 전", "the head reads " + head);
      const lines = await history();
      check(new RegExp(clock.source + "중단됨$").test(lines.at(-1)), "the last 기록 line reads " + lines.at(-1));
      return head + "; " + lines.at(-1);
    });
    await step("a closed task: the 할 일 it raised, a close, and nothing that reopens it", async () => {
      await openApp(page, "#/items/k-105");
      const box = page.getByTestId("item-check");
      await box.waitFor();
      const link = box.getByRole("link");
      const title = (await link.innerText()).trim();
      const prepared = (await box.locator(".sub").innerText()).trim();
      check(title === "복구 연습에 쓸 두 시간 확인 필요", "할 일 reads " + title);
      check(/^.+ · 이번 주 후보 시간 두 개를 골라 둠$/.test(prepared), "the line under it reads " + prepared);
      check((await link.getAttribute("href")) === "#/items/G3-ask", "the link opens " + (await link.getAttribute("href")));
      await link.click();
      await page.waitForFunction(() => location.hash === "#/items/G3-ask", null, { timeout: 3_000 }).catch(() => check(false, "the link opened " + page.url()));
      await openApp(page, "#/items/k-105");
      const lines = await history();
      check(clock.test(lines.at(-1)) && lines.at(-1).includes(" · 완료 · 지난 한 달 백업이 모두 끝까지 돌았음"), "기록 ends " + lines.at(-1));
      const reopen = await page.getByTestId("screen-item").getByRole("button").evaluateAll((buttons) => buttons.map((button) => (button.getAttribute("aria-label") || button.textContent || "").trim()).filter((name) => /다시 열|되돌리|재개/.test(name)));
      check(reopen.length === 0, "a closed item can be reopened: " + reopen.join(" | "));
      return title + "; " + lines.at(-1);
    });
    await step("a follow-up links the task it follows, and draws no 기록", async () => {
      await openApp(page, "#/items/k-106");
      const box = page.getByTestId("item-follows");
      await box.waitFor();
      const link = box.getByRole("link");
      const title = (await link.innerText()).trim();
      check(title === "백업: 지난 기록 살펴보기", "이어서 reads " + title);
      check((await link.getAttribute("href")) === "#/items/k-105", "the link opens " + (await link.getAttribute("href")));
      check((await page.getByTestId("item-history").count()) === 0, "기록 is drawn");
      await link.click();
      await page.waitForFunction(() => location.hash === "#/items/k-105", null, { timeout: 3_000 }).catch(() => check(false, "the link opened " + page.url()));
      return title + " → " + new URL(page.url()).hash;
    });
    const article = page.getByTestId("screen-item");
    // lina-app#386: who keeps the to-do, and no place to type or answer on its detail.
    const keptOnly = async (id) => {
      await article.getByTestId("item-keeper").waitFor();
      const keeper = (await article.getByTestId("item-keeper").innerText()).trim();
      check(/^\S+ 챙김$/.test(keeper), id + " keeper reads " + keeper);
      check((await article.getByRole("textbox").count()) === 0, id + " has a text field");
      for (const testid of ["talk", "item-talk-history", "decision", "decision-answer"]) check((await article.getByTestId(testid).count()) === 0, id + " draws " + testid);
      return keeper;
    };
    await step("an agent's to-do with choices, an agent's question with none and the person's own to-do: the keeper and the way to its chat, no text box, no answer (lina-app#386)", async () => {
      const read = [];
      for (const id of ["T2", "T12", "T3"]) {
        await openApp(page, "#/items/" + id);
        const keeper = await keptOnly(id);
        const way = (await article.getByTestId("item-chat").innerText()).trim();
        check(/^\S+[와과] 대화 ›$/.test(way), id + " way to the chat reads " + way);
        read.push(id + ": " + keeper + ", " + way);
      }
      check((await article.getByTestId("item-due").count()) === 1 && !(await article.innerText()).includes("결정 필요"), "the person's own to-do reads " + (await article.innerText()));
      await openApp(page, "#/items/T2");
      await keptOnly("T2");
      check((await article.getByRole("button", { name: /금요일 오후|월요일 오전/ }).count()) === 0, "T2 offers its choices on the detail");
      const why = (await page.getByTestId("item-why").innerText()).replace(/\s+/g, " ");
      check(why.includes("금요일 오후가 사용량이 가장 적어요."), "왜 reads " + why);
      return read.join(" | ");
    });
    await step("the way to the chat opens the keeper's chat at the card: its window, and in the 할 일 view its panel; the one text box is 메시지", async () => {
      const read = [];
      for (const [from, to] of [["#/items/T2", "#/talk/ag-1?card=T2"], ["#/todos?detail=T3", "#/todos?chat=ag-1&card=T3"]]) {
        await openApp(page, from);
        await page.getByTestId("item-chat").click();
        await page.waitForFunction((hash) => location.hash === hash, to, { timeout: 3_000 }).catch(() => check(false, from + " opened " + new URL(page.url()).hash));
        await page.getByRole("textbox", { name: "메시지" }).waitFor();
        // The 할 일 view's add form (할 일, 마감일) is no box for talking.
        if (to.startsWith("#/talk/")) check((await page.getByRole("textbox").count()) === 1, to + " has " + (await page.getByRole("textbox").count()) + " text boxes");
        read.push(from + " → " + to);
      }
      return read.join(" | ");
    });
    await step("from the chat: in the agent's sidebar the detail draws no way to the chat; the card's tile answers, and 기록 holds the question with the answer", async () => {
      const question = "가족 앨범을 누구까지 볼 수 있게 할까요?";
      await openApp(page, "#/talk/ag-1", "&cards=demo");
      const chat = page.getByTestId("agent-talk");
      await chat.getByRole("button", { name: question }).click();
      await keptOnly("c-ask-1");
      // The chat stays drawn beside or under the sidebar: its one text box is the only one, at both widths (lina-app#514).
      const ways = await article.getByTestId("item-chat").count();
      check(ways === 0, "ways to the chat: " + ways);
      check((await page.getByRole("textbox").count()) === 1, "text boxes on screen: " + (await page.getByRole("textbox").count()));
      await chat.getByRole("button", { name: "친구까지", exact: true }).click();
      await page.waitForFunction(() => window.__linaScene.rows.find((row) => row.id === "c-ask-1").todo.answer === "친구까지", null, { timeout: 5_000 }).catch(() => check(false, "the tile did not answer the to-do"));
      await chat.getByRole("button", { name: new RegExp("가족 앨범") }).first().click();
      const row = page.getByTestId("item-history").getByTestId("history-row").filter({ hasText: question + " · 친구까지" });
      await row.waitFor({ timeout: 15_000 }).catch(() => check(false, "기록 has no question with the answer"));
      return (await row.innerText()).trim();
    });
  },

  // lina-app#514: the agent's sidebar, a stack of what the chat opened, beside the chat or as a sheet over it, and the
  // chat list's order and dot. The first agent's chat holds goal cards and a report card (`&cards=demo&reports=demo`).
  async sidebar(page, step) {
    const wide = page.viewportSize().width >= 900;
    const QUERY = "&chats=demo&cards=demo&reports=demo";
    const side = () => page.getByTestId("side-panel");
    const panel = () => page.getByTestId("talk-panel");
    const card = () => page.locator('[data-testid=item-card][data-item="G7"]').getByRole("button", { name: "가족 사진첩 정리" });
    const hash = () => new URL(page.url()).hash;
    const openChat = async () => {
      await openApp(page, "#/talk/ag-1", QUERY);
      await page.getByTestId("agent-talk").waitFor();
    };
    // The top of the conversation's scroller: the message that reaches below its top edge and where it starts under it.
    const edge = () =>
      page.evaluate((phone) => {
        const scroller = document.querySelector(phone ? ".phone-main" : ".agent-talk-turns");
        const top = scroller.getBoundingClientRect().top;
        const items = [...document.querySelectorAll("ol.talk > li")];
        const index = items.findIndex((item) => item.getBoundingClientRect().bottom > top + 1);
        return { index, offset: Math.round(items[index].getBoundingClientRect().top - top), scroll: Math.round(scroller.scrollTop) };
      }, !wide);
    const waitFor = (fn, arg) => page.waitForFunction(fn, arg, { timeout: 5_000 });
    await step("the panel button opens the agent's page with one close and no back; a card's item has back and close; back returns; closing clears the stack", async () => {
      await openChat();
      await panel().click();
      await side().getByTestId("side-agent").waitFor();
      check((await side().getByTestId("side-back").count()) === 0 && (await side().getByTestId("side-close").count()) === 1, "the agent's page has a back control or not one close");
      check(hash() === "#/talk/ag-1/me", "the address is " + hash());
      await side().getByTestId("side-close").click();
      await side().waitFor({ state: "detached" });
      await card().click();
      await waitFor(() => location.hash === "#/talk/ag-1/items/G7");
      check((await text(side().getByTestId("side-title"))) === "목표", "the head reads " + (await text(side().getByTestId("side-title"))));
      check((await side().getByTestId("side-back").count()) === 1 && (await side().getByTestId("side-close").count()) === 1, "the item has no back and close");
      await side().getByTestId("side-back").click();
      await side().getByTestId("side-agent").waitFor();
      await card().click();
      await side().getByTestId("side-back").waitFor();
      await side().getByTestId("side-close").click();
      await side().waitFor({ state: "detached" });
      await panel().click();
      await side().getByTestId("side-agent").waitFor();
      check((await side().getByTestId("side-back").count()) === 0, "the panel button reopened on the item");
      return "me -> items/G7 -> back -> close -> panel: the agent's page";
    });
    await step("the status line opens the activity; a goal stacks on top and back returns to the activity", async () => {
      await openChat();
      await page.getByTestId("doing-line").click();
      await side().getByTestId("side-activity").waitFor();
      check((await text(side().getByTestId("side-title"))) === "활동", "the head reads " + (await text(side().getByTestId("side-title"))));
      const goals = await side().getByTestId("side-goal").count();
      check(goals >= 2, "the activity lists " + goals + " goals");
      await side().getByTestId("side-goal").first().getByRole("button").click();
      check((await text(side().getByTestId("side-title"))) === "목표" && (await side().getByTestId("side-back").count()) === 1, "the goal is not on top with a back control");
      await side().getByTestId("side-back").click();
      await side().getByTestId("side-activity").waitFor();
      return goals + " goals; " + hash();
    });
    await step("the browser's back returns to the plain conversation in one step, from the agent's page, an item and a goal in the activity", async () => {
      const opens = [
        ["the agent's page", () => panel().click()],
        ["a card's item", () => card().click()],
        [
          "a goal in the activity",
          async () => {
            await page.getByTestId("doing-line").click();
            await side().getByTestId("side-goal").first().getByRole("button").click();
            await side().getByTestId("side-back").waitFor();
          },
        ],
      ];
      const read = [];
      for (const [name, open] of opens) {
        await openChat();
        await open();
        await side().waitFor();
        await page.goBack();
        await side().waitFor({ state: "detached", timeout: 5_000 });
        check(hash() === "#/talk/ag-1", "from " + name + " back went to " + hash());
        read.push(name);
      }
      return read.join(", ");
    });
    await step(wide ? "another agent has its own state, and the first agent's open sidebar is still there on return" : "another agent opens plain, from the list", async () => {
      await openChat();
      await card().click();
      await side().getByTestId("side-back").waitFor();
      if (!wide) await page.getByTestId("chat-back").click();
      await page.getByTestId("nav-talk-2").getByRole("link").click();
      await page.getByTestId("agent-talk").waitFor();
      check((await side().count()) === 0, "another agent's chat opened with a sidebar");
      if (!wide) return "the third agent opens plain";
      await page.getByTestId("nav-talk-0").getByRole("link").click();
      await waitFor(() => location.hash === "#/talk/ag-1/items/G7");
      check((await side().getByTestId("side-back").count()) === 1, "the first agent's item is not open on return");
      return hash();
    });
    await step("the chat never moves: the top message and its offset hold while the sidebar opens, switches and closes", async () => {
      await openChat();
      await page.getByTestId("agent-talk").getByTestId("report-card").first().waitFor();
      const scroller = page.locator(wide ? ".agent-talk-turns" : ".phone-main");
      await scroller.evaluate((element) => (element.scrollTop = element.scrollHeight - element.clientHeight - 700));
      await page.waitForTimeout(300);
      const start = await edge();
      check(start.scroll > 0, "the chat is not scrolled up");
      const moves = [
        ["opened", () => panel().click()],
        ["switched to the activity", async () => {
          await side().getByTestId("side-close").click();
          await side().waitFor({ state: "detached" });
          await page.getByTestId("doing-line").click();
          await side().getByTestId("side-activity").waitFor();
        }],
        ["switched to a goal", () => side().getByTestId("side-goal").first().getByRole("button").click()],
        ["went back", () => side().getByTestId("side-back").click()],
      ];
      const seen = [];
      for (const [name, move] of moves) {
        await move();
        await page.waitForTimeout(400);
        const now = await edge();
        check(now.index === start.index && now.offset === start.offset, name + ": the top message is " + now.index + " at " + now.offset + ", it was " + start.index + " at " + start.offset);
        seen.push(name);
      }
      await side().getByTestId("side-close").click();
      await side().waitFor({ state: "detached" });
      await page.waitForTimeout(400);
      const closed = await edge();
      check(closed.index === start.index && closed.offset === start.offset && closed.scroll === start.scroll, "after the close the chat reads " + JSON.stringify(closed) + ", it was " + JSON.stringify(start));
      // At its end the last message stays above the status line, closed and with the sidebar open.
      await scroller.evaluate((element) => (element.scrollTop = element.scrollHeight));
      const clear = () =>
        page.evaluate(() => {
          const last = [...document.querySelectorAll("ol.talk > li")].at(-1).getBoundingClientRect();
          return Math.round(document.querySelector("[data-testid=doing-line]").getBoundingClientRect().top - last.bottom);
        });
      check((await clear()) >= 0, "closed, the last message is under the status line");
      await panel().click();
      await side().waitFor();
      await page.waitForTimeout(400);
      check((await clear()) >= 0, "open, the last message is under the status line");
      return seen.join(", ") + "; start " + JSON.stringify(start);
    });
    await step(wide ? "beside the chat at 1280, a sheet at 900 wide" : "a sheet at half height, dragged to full, back to half, then closed", async () => {
      await openChat();
      await panel().click();
      await side().waitFor();
      if (wide) {
        check((await side().getAttribute("data-form")) === "aside", "the form is " + (await side().getAttribute("data-form")));
        const size = page.viewportSize();
        await page.setViewportSize({ width: 900, height: size.height });
        await waitFor(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-form") === "sheet");
        await page.setViewportSize(size);
        await waitFor(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-form") === "aside");
        return "aside, sheet at 900, aside again";
      }
      check((await side().getAttribute("data-form")) === "sheet" && (await side().getAttribute("data-height")) === "half", "the sheet is not at half height");
      await side().evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      const height = page.viewportSize().height;
      const box = await side().boundingBox();
      check(box.height / height > 0.4 && box.height / height < 0.7, "the sheet is " + Math.round((100 * box.height) / height) + " % tall");
      const head = await page.getByTestId("agent-talk-name").boundingBox();
      check(head.y + head.height < box.y, "the chat's head is under the sheet");
      const drag = async (by) => {
        const grab = await page.getByTestId("side-grab").boundingBox();
        const x = grab.x + grab.width / 2;
        const y = grab.y + grab.height / 2;
        await page.mouse.move(x, y);
        await page.mouse.down();
        await page.mouse.move(x, y + by, { steps: 8 });
        await page.mouse.up();
      };
      await drag(-300);
      await waitFor(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-height") === "full");
      await drag(200);
      await waitFor(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-height") === "half");
      await drag(300);
      await side().waitFor({ state: "detached", timeout: 5_000 });
      return "half, full, half, closed";
    });
    await step("the list: the agents by newest message, a dot on a chat not shown, gone after opening it and after a reload", async () => {
      const dotted = () => page.locator("[data-testid^=nav-talk-]").evaluateAll((rows) => rows.filter((row) => row.querySelector("[data-testid=talk-unseen]")).map((row) => row.dataset.testid));
      // A device that has shown no chat yet: the earlier steps opened chats and this page keeps what it showed.
      await page.evaluate(() => localStorage.removeItem("lina-app:seen"));
      await openApp(page, wide ? "" : "#/talk", "&chats=demo");
      await page.getByTestId("nav-talk-0").waitFor();
      const order = await page.locator("[data-testid^=nav-talk-]").evaluateAll((rows) => rows.map((row) => row.dataset.testid));
      check(JSON.stringify(order) === JSON.stringify(["nav-talk-0", "nav-talk-2", "nav-talk-1"]), "the rows read " + JSON.stringify(order));
      const first = await dotted();
      check(JSON.stringify(first) === JSON.stringify(wide ? ["nav-talk-2"] : ["nav-talk-0", "nav-talk-2"]), "the dots read " + JSON.stringify(first));
      await page.getByTestId("nav-talk-2").getByRole("link").click();
      await page.getByTestId("agent-talk").waitFor();
      if (!wide) await page.getByTestId("chat-back").click();
      await waitFor(() => !document.querySelector("[data-testid=nav-talk-2] [data-testid=talk-unseen]"));
      await page.reload();
      await page.getByTestId("freshness-line").filter({ hasText: /^$/ }).waitFor({ state: "attached" });
      if (!wide && (await page.getByTestId("chat-back").count())) await page.getByTestId("chat-back").click();
      await page.getByTestId("nav-talk-0").waitFor();
      const after = await dotted();
      check(!after.includes("nav-talk-2"), "the dot came back after a reload: " + JSON.stringify(after));
      return "order " + order.join(" ") + "; dots " + first.join(" ") + " -> " + after.join(" ");
    });
  },

  async talk(page, step) {
    await step("open a goal: its keeper and one way to the agent's chat, no talk box, field or history (lina-app#430)", async () => {
      await openApp(page, "#/items/G2");
      const goal = page.getByTestId("screen-goal");
      await goal.waitFor();
      const keeper = (await goal.getByTestId("item-keeper").innerText()).trim();
      check(/^\S+ 챙김$/.test(keeper), "the keeper reads " + keeper);
      const way = (await goal.getByTestId("item-chat").innerText()).trim();
      check(/^\S+와 대화 ›$/.test(way), "the way to the chat reads " + way);
      for (const testid of ["talk", "item-talk-history"]) check((await goal.getByTestId(testid).count()) === 0, "the goal draws " + testid);
      check((await goal.getByRole("textbox").count()) === 0, "the goal has a text field");
      const heads = (await page.locator(".detail .box-head").allInnerTexts()).map((head) => head.trim());
      check(!heads.includes("대화"), "the goal has a 대화 box: " + heads.join(", "));
      return keeper + "; " + way;
    });
    await step("the way opens the agent's chat at the goal's card", async () => {
      await page.getByTestId("screen-goal").getByTestId("item-chat").click();
      await page.getByTestId("agent-talk").waitFor();
      return new URL(page.url()).hash;
    });
  },

  // The work settings: every write control (switch, picker, stepper, rule edit, rollback), a stale write (412), a
  // refused one (422) and a device that may only read. Writes land in the page's copy of the scene.
  async settings(page, step) {
    const wide = page.viewportSize().width >= 900;
    const ORANGE = "rgb(255, 149, 0)";
    const RED = "rgb(255, 59, 48)";
    // The revision is never drawn (lina-app#125); the screen keeps it as data-revision.
    const rev = async () => (await page.getByTestId("screen-settings").getAttribute("data-revision")) ?? "";
    const latest = () => page.evaluate(() => window.__linaScene.settings.revisions.at(-1));
    const writes = () => page.evaluate(() => window.__linaSettingsWrites);
    const toggle = (name) => page.getByTestId("screen-settings").getByRole("switch", { name, exact: true });
    const rows = (testid) => page.getByTestId(testid).locator("[data-testid=row]").evaluateAll((items) => items.map((item) => [item.querySelector(".title")?.textContent, item.querySelector(".sub")?.textContent].filter(Boolean).join(" / ")));
    const rules = () => page.getByTestId("settings-rules").locator("[data-testid=rule] .title, [data-testid=rule-other] .title").allInnerTexts();
    const firstHistory = async () => (await page.getByTestId("history-row").first().locator(".title").innerText()).trim();
    // Who drew each revision over which: the proof that a write went against the revision it was drawn over.
    const lineage = () => page.evaluate(() => window.__linaScene.settings.history.map((line) => line.rev + "<" + line.base + " " + line.by.device));
    const elsewhere = (patch) => page.evaluate((body) => window.__linaSettingsElsewhere.write(body), patch);
    const warningLines = async () => ((await page.getByTestId("settings-warnings").count()) ? await page.getByTestId("settings-warning").allInnerTexts() : []).map((line) => line.trim());
    const until = async (read, wanted, what) => {
      const end = Date.now() + 10_000;
      let seen = await read();
      while (!wanted(seen) && Date.now() < end) {
        await page.waitForTimeout(100);
        seen = await read();
      }
      check(wanted(seen), what + ": " + JSON.stringify(seen));
      return seen;
    };
    // Back to the settings the way a person goes: the sidebar line on a wide window, the back control on a phone.
    const toSettings = async () => {
      if (wide) await page.getByTestId("nav-settings").getByRole("link").click();
      else
        while (!(await page.getByTestId("screen-settings").isVisible())) {
          await page.getByTestId("back").click();
          await settled(page);
        }
      await page.getByTestId("screen-settings").waitFor();
    };

    await step("open 설정 from the chat list's foot", async () => {
      await openApp(page, "#/");
      await page.getByTestId("nav-settings").getByRole("link").click();
      await settled(page);
      await page.getByTestId("screen-settings").waitFor();
      check((await title(page)) === "설정", "the screen is titled " + (await title(page)));
      return "nav-settings; " + (await title(page));
    });
    await step("read the groups: warnings, 기본값, 실행기, 배정 규칙, 기기, 모델, 기록, and no revision drawn", async () => {
      const groups = await page.getByTestId("screen-settings").evaluate((element) => [...element.children].map((child) => child.dataset.testid).filter(Boolean));
      check(JSON.stringify(groups) === JSON.stringify(["settings-warnings", "settings-defaults", "settings-runners", "settings-agents", "settings-rules", "settings-devices", "settings-models", "settings-history"]), "groups " + groups.join(", "));
      const warnings = await page.getByTestId("settings-warning").evaluateAll((items) => items.map((item) => [item.textContent, getComputedStyle(item).color]));
      check(warnings.length === 2 && warnings[0][0].startsWith("model-c 모델의 쿼터가 다 찼습니다") && warnings[1][0].startsWith("model-d 모델이 꺼져 있습니다") && warnings.every(([, colour]) => colour === ORANGE), "warnings " + JSON.stringify(warnings));
      // One way to write a model: the warnings name the fallback as the 기본값 row and the picker do.
      const fallback = (await page.getByTestId("settings-defaults").locator("[data-testid=row]").nth(1).locator(".settings-value").innerText()).trim();
      check(fallback === "model-b", "the 기본값 row's fallback reads " + fallback);
      check(warnings.every(([line]) => line.endsWith(" · 다음 실행은 " + fallback + "로 갑니다")), "the warnings name the fallback another way: " + JSON.stringify(warnings));
      const runners = await rows("settings-runners");
      check(JSON.stringify(runners) === JSON.stringify(["model-a / 높음", "model-c / 보통", "model-d"]), "runners " + JSON.stringify(runners));
      const order = await rules();
      check(JSON.stringify(order) === JSON.stringify(["문서 → model-c", "급함 · S → model-d", "그 외 → model-a"]), "rules " + JSON.stringify(order));
      const work = await rows("devices-work");
      const files = await rows("devices-files");
      const mine = await rows("devices-mine");
      check(JSON.stringify(work) === JSON.stringify(["모래톱 / 연결됨", "솔방울 / 연결됨", "물레방아 / 연결 끊김"]) && JSON.stringify(files) === JSON.stringify(["징검돌 / 연결됨"]), "machines " + JSON.stringify([work, files]));
      check(JSON.stringify(mine) === JSON.stringify(["나침반 / 상태만 봅니다"]), "my devices " + JSON.stringify(mine));
      check((await page.getByTestId("devices-mine").locator("a, button, [role=switch]").count()) === 0, "a person's device has a control");
      const models = (await page.getByTestId("settings-models").innerText()).replace(/\s+/g, " ");
      check(models.includes("켜진 모델 3개") && !models.includes("앱에서는 모델을 켜고 끌 수 없음"), "models " + models);
      const history = await page.getByTestId("history-row").locator(".title").allInnerTexts();
      check(history.length === 3 && / · 바깥 편집 · 모래톱 동시 작업 2 외 1개$/.test(history[0]) && / · 앱 · model-c 모델 model-c$/.test(history[1]) && / · CLI · 모래톱 추가 외 9개$/.test(history[2]) && history.every((line) => /^\d\d-\d\d \d\d:\d\d · /.test(line)), "history " + JSON.stringify(history));
      check(!history.some((line) => / · (기기|실행기|배정 규칙|모델)( 외 \d+개)?$/.test(line)), "a history line names a bare section: " + JSON.stringify(history));
      const rollback = await page.getByTestId("rollback").evaluate((button) => getComputedStyle(button).color);
      check(rollback === RED, "한 단계 되돌리기 is drawn " + rollback);
      check((await rev()) === "r3", "the revision is " + (await rev()));
      check(!/설정 r\d/.test(await page.getByTestId("screen-settings").innerText()), "the screen draws the revision");
      return [warnings.length + " warnings, fallback " + fallback, runners.join(", "), order.join(", "), work.concat(files, mine).join(", "), history.length + " changes", await rev()].join("; ");
    });
    await step("a switch saves at once: 솔방울 off, a new revision written against the one read", async () => {
      await toggle("솔방울 켜기").click();
      check((await toggle("솔방울 켜기").getAttribute("aria-checked")) === "false", "솔방울 did not turn off at once");
      await until(rev, (line) => line === "r4", "the revision after the switch");
      const line = await until(firstHistory, (text) => / · 앱 · 솔방울 끔$/.test(text), "the first history row");
      const device = (await latest()).devices.workers["솔방울"];
      check(device.off === true, "the settings copy has 솔방울 " + JSON.stringify(device));
      const sent = (await writes()).at(-1);
      check(sent.ifMatch === "r3" && sent.status === 200, "the write went " + JSON.stringify(sent));
      return line + "; If-Match " + sent.ifMatch;
    });
    await step("a picker pushes a list of the models OCX serves and saves the choice", async () => {
      await page.getByRole("link", { name: "model-c · 보통" }).click();
      await settled(page);
      await page.getByRole("link", { name: "모델 · model-c" }).click();
      await settled(page);
      const picker = page.getByTestId("setting-page");
      await picker.getByRole("radio").first().waitFor();
      const services = await picker.locator("[data-testid=model-group] h2").allInnerTexts();
      check(JSON.stringify(services) === JSON.stringify(["Claude", "ChatGPT"]), "services " + JSON.stringify(services));
      const names = await picker.getByRole("radio").evaluateAll((items) => items.map((item) => item.getAttribute("aria-label")));
      check(JSON.stringify(names) === JSON.stringify(["model-a · 남은 양 72% · 3시간 후", "model-b · 남은 양 40% · 2일 후", "model-c · 다 씀"]), "models " + JSON.stringify(names));
      check(!(await picker.innerText()).includes("model-d"), "the picker offers model-d, which OCX has off");
      const used = await picker.getByRole("radio", { name: "model-c · 다 씀" }).locator(".is-red").evaluate((item) => getComputedStyle(item).color);
      check(used === RED, "다 씀 is drawn " + used);
      await picker.getByRole("radio", { name: names[1] }).click();
      check((await picker.getByRole("radio", { name: names[1] }).getAttribute("aria-checked")) === "true", "model-b is not checked");
      await until(async () => (await latest()).worker.runners.codex.model, (model) => model === "anthropic/model-b", "codex's model in the settings copy");
      await toSettings();
      const runners = await until(() => rows("settings-runners"), (list) => list[1] === "model-b", "codex's row");
      return services.join(", ") + ": " + names.join(" | ") + "; chose model-b, codex reads " + runners[1];
    });
    await step("a stepper and a machine's switches save each change", async () => {
      await page.getByRole("link", { name: "모래톱 · 연결됨" }).click();
      await settled(page);
      const machine = page.getByTestId("setting-page");
      await machine.getByRole("button", { name: "동시 작업 늘리기" }).click();
      check((await machine.getByTestId("stepper-value").first().innerText()).trim() === "3", "the cap does not read 3");
      await until(async () => (await latest()).devices.workers["모래톱"].cap, (cap) => cap === 3, "모래톱's cap in the settings copy");
      await machine.getByRole("switch", { name: "빠른 머신" }).click();
      await until(async () => (await latest()).devices.workers["모래톱"].fast, (fast) => fast === undefined, "모래톱's 빠른 머신 in the settings copy");
      check((await machine.getByRole("switch", { name: "빠른 머신" }).getAttribute("aria-checked")) === "false", "빠른 머신 is still on");
      await toSettings();
      const work = await until(() => rows("devices-work"), (list) => list[0] === "모래톱 / 연결됨", "모래톱's row");
      return "cap 3, 빠른 머신 off; " + work[0];
    });
    await step("편집 moves and deletes a rule, 규칙 추가 adds one last; edit mode lasts until 완료", async () => {
      const edit = page.getByTestId("screen-settings").getByTestId("rules-edit");
      const editState = async () => [(await edit.innerText()).trim(), await edit.getAttribute("aria-pressed")].join(" ");
      check((await editState()) === "편집 false", "the rules' button reads " + (await editState()));
      await edit.click();
      check((await editState()) === "완료 true", "편집 did not turn into 완료: " + (await editState()));
      await page.getByRole("button", { name: "문서 → model-b 아래로" }).click();
      await until(rules, (list) => list[0] === "급함 · S → model-d" && list[1] === "문서 → model-b", "the rules after moving docs down");
      await page.getByRole("button", { name: "급함 · S → model-d 삭제" }).click();
      await until(rules, (list) => JSON.stringify(list) === JSON.stringify(["문서 → model-b", "그 외 → model-a"]), "the rules after deleting quick");
      await page.getByRole("link", { name: "규칙 추가" }).click();
      await settled(page);
      const form = page.getByTestId("setting-page");
      await form.getByRole("textbox", { name: "라벨" }).fill("검토");
      await form.getByRole("button", { name: "M", exact: true }).click();
      await form.getByRole("radio", { name: "model-d", exact: true }).click();
      await form.getByTestId("rule-save").click();
      await settled(page);
      await page.getByTestId("screen-settings").waitFor();
      const list = await until(rules, (items) => items.at(-2) === "검토 · M → model-d", "the rules after adding review");
      const routing = (await latest()).worker.routing;
      check(JSON.stringify(routing.at(-1)) === JSON.stringify({ name: "rule-2", when: { labels_any: ["검토"], size: ["M"] }, runner: "dsh" }), "the new rule is " + JSON.stringify(routing.at(-1)));
      const kept = await editState();
      check(kept === "완료 true" && (await page.getByRole("button", { name: "검토 · M → model-d 삭제" }).count()) === 1, "edit mode ended on the way back from 규칙 추가: " + kept);
      await edit.click();
      check((await editState()) === "편집 false" && (await page.getByRole("button", { name: "검토 · M → model-d 삭제" }).count()) === 0, "완료 did not end edit mode: " + (await editState()));
      return list.join(", ") + "; still " + kept.split(" ")[0] + " after 규칙 추가, 편집 after 완료";
    });
    await step("a refused write (422) puts the switch back and shows the core's reason under its row", async () => {
      await toggle("model-a 켜기").click();
      const row = page.getByTestId("settings-runners").locator("li", { has: page.getByRole("switch", { name: "model-a 켜기", exact: true }) });
      const reason = (await text(row.getByTestId("write-error"))).trim();
      check(reason === "worker.default_runner: runner 'omo' is off", "the reason reads " + reason);
      check((await toggle("model-a 켜기").getAttribute("aria-checked")) === "true", "omo stayed off");
      check((await writes()).at(-1).status === 422, "the write was not refused: " + JSON.stringify((await writes()).at(-1)));
      return reason;
    });
    await step("a refused change drops the change queued behind it: it is not sent, one reason shows", async () => {
      const before = (await writes()).length;
      // Two taps in one go, so the second change waits behind the first write, which the core refuses (422).
      await page.evaluate(() => {
        const toggle = (name) => document.querySelector(`[data-testid=screen-settings] [role=switch][aria-label="${name}"]`);
        toggle("model-a 켜기").click();
        toggle("징검돌 켜기").click();
      });
      const row = page.getByTestId("settings-runners").locator("li", { has: page.getByRole("switch", { name: "model-a 켜기", exact: true }) });
      const reason = (await text(row.getByTestId("write-error"))).trim();
      check(reason === "worker.default_runner: runner 'omo' is off", "the reason reads " + reason);
      await until(async () => toggle("징검돌 켜기").getAttribute("aria-checked"), (checked) => checked === "true", "징검돌's switch back on");
      await page.waitForTimeout(300);
      const sent = (await writes()).slice(before);
      check(sent.length === 1 && sent[0].status === 422, "the writes after the taps: " + JSON.stringify(sent));
      check((await latest()).devices.workers["징검돌"].off === undefined, "징검돌 was turned off in the settings copy");
      const reasons = await page.getByTestId("screen-settings").getByTestId("write-error").count();
      check(reasons === 1, reasons + " reasons show");
      return reason + "; 징검돌 stays on; " + sent.length + " write sent";
    });
    await step("한 단계 되돌리기 asks once; 취소 writes nothing, 이전 설정으로 되돌리기 writes a new revision", async () => {
      const before = Number((await rev()).replace("r", ""));
      const sent = (await writes()).length;
      await page.getByTestId("rollback").click();
      const sheet = page.getByRole("dialog", { name: "한 단계 되돌리기" });
      await sheet.waitFor();
      await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      const words = (await sheet.innerText()).replace(/\s+/g, " ").trim();
      check(words === "이전 설정으로 되돌립니다. 되돌리기도 기록에 남습니다. 이전 설정으로 되돌리기 취소", "the sheet reads " + words);
      check((await sheet.getByRole("button", { name: "되돌리기", exact: true }).count()) === 0, "the sheet has a button named 되돌리기, the owner-record undo's name");
      let phone = "";
      if (!wide) {
        const box = await sheet.evaluate((element) => {
          const rect = element.getBoundingClientRect();
          return { left: rect.left, right: rect.right, bottom: rect.bottom, width: innerWidth, height: innerHeight };
        });
        check(box.left === 0 && box.right === box.width && Math.abs(box.bottom - box.height) < 1, "the sheet is not at the bottom: " + JSON.stringify(box));
        phone = "; " + (await phoneRules(page, "rollback sheet @390"));
      }
      await sheet.getByRole("button", { name: "취소" }).click();
      await sheet.waitFor({ state: "detached" });
      check((await writes()).length === sent, "취소 sent a write");
      await page.getByTestId("rollback").click();
      await sheet.getByRole("button", { name: "이전 설정으로 되돌리기", exact: true }).click();
      await until(rev, (line) => line === "r" + (before + 1), "the revision after the rollback");
      const line = await until(firstHistory, (row) => / · 되돌리기 · /.test(row), "the first history row");
      check((await writes()).at(-1).status === 200, "the rollback was refused: " + JSON.stringify((await writes()).at(-1)));
      return "r" + before + " -> r" + (before + 1) + "; " + line + phone;
    });
    await step("a stale write (412): another device wrote first, the page reloads the settings and says so", async () => {
      await openApp(page, "#/settings", "&settings=stale");
      await page.getByTestId("screen-settings").waitFor();
      // One raw press: the reload puts 모래톱 back on, and Playwright's click() would see the switch move back,
      // press again and write a second time, against the new revision.
      await page.evaluate(() => document.querySelector('[data-testid=screen-settings] [role=switch][aria-label="모래톱 켜기"]').click());
      const toast = page.getByTestId("toast");
      const said = (await text(toast)).trim();
      check(said === "다른 곳에서 먼저 바뀌었습니다 · 새로 읽었습니다", "the toast reads " + said);
      check((await toast.getByRole("button").count()) === 0, "the toast offers 되돌리기");
      await until(rev, (line) => line === "r4", "the revision after the stale write");
      check((await toggle("모래톱 켜기").getAttribute("aria-checked")) === "true", "모래톱 stayed off");
      const work = await until(() => rows("devices-work"), (list) => list[1] === "솔방울 / 연결됨", "솔방울's row after the other device's write");
      const all = await writes();
      const sent = all.at(-1);
      check(all.length === 1 && sent.status === 412 && sent.ifMatch === "r3", "the writes went " + JSON.stringify(all));
      const drawn = await lineage();
      check(JSON.stringify(drawn.slice(3)) === JSON.stringify(["r4<r3 먹물"]), "the revisions after r3 are " + JSON.stringify(drawn));
      return said + "; " + work.join(", ") + "; " + (await rev()) + "; " + drawn.slice(3).join(", ");
    });
    await step("changes queued behind a write go only against the revision they were drawn over", async () => {
      await openApp(page, "#/settings", "&settings=race");
      await page.getByTestId("screen-settings").waitFor();
      await page.getByTestId("rules-edit").click();
      // Two taps in one go, so the second change waits behind the first write; another device writes as it lands.
      await page.evaluate(() => {
        const button = (name) => document.querySelector(`[data-testid=settings-rules] button[aria-label="${name}"]`);
        button("문서 → model-c 아래로").click();
        button("급함 · S → model-d 삭제").click();
      });
      const said = (await text(page.getByTestId("toast"))).trim();
      check(said === "다른 곳에서 먼저 바뀌었습니다 · 새로 읽었습니다", "the toast reads " + said);
      await until(rev, (line) => line === "r5", "the revision after the other device's write");
      const sent = await writes();
      check(sent.length === 1 && sent[0].ifMatch === "r3" && sent[0].status === 200, "the queued change was sent: " + JSON.stringify(sent));
      const list = await until(rules, (items) => JSON.stringify(items) === JSON.stringify(["급함 · S → model-d", "문서 → model-c", "그 외 → model-a"]), "the rules after the first change");
      const work = await until(() => rows("devices-work"), (items) => items[1] === "솔방울 / 연결됨", "솔방울's row after the other device's write");
      const drawn = await lineage();
      check(JSON.stringify(drawn.slice(3)) === JSON.stringify(["r4<r3 나침반", "r5<r4 먹물"]), "the revisions after r3 are " + JSON.stringify(drawn));
      return said + "; sent " + sent.map((write) => write.ifMatch + " " + write.status).join(", ") + "; " + list.join(", ") + "; " + work[1] + "; " + drawn.slice(3).join(", ");
    });
    await step("OCX not read: one grey line with the list's time, every model 확인 못 함, warnings say how old", async () => {
      await openApp(page, "#/settings", "&settings=ocx-down");
      await page.getByTestId("screen-settings").waitFor();
      const time = await page.evaluate(() => {
        const date = new Date(window.__linaScene.settings.ocxReadAt * 1000);
        return String(date.getHours()).padStart(2, "0") + ":" + String(date.getMinutes()).padStart(2, "0");
      });
      const line = page.getByTestId("models-stale");
      const said = [(await text(line)).trim(), await line.evaluate((item) => getComputedStyle(item).color)];
      check(said[0] === "모델 상태 읽기 실패 · " + time + " 기준", "the line reads " + said[0]);
      check((await page.locator(".settings-foot").count()) === 0, "the models foot shows");
      check(said[1] !== ORANGE && said[1] !== RED, "the stale line is drawn " + said[1]);
      const first = await page.getByTestId("screen-settings").evaluate((element) => element.firstElementChild?.dataset.testid);
      check(first === "models-stale", "the first line of the screen is " + first);
      const warnings = await page.getByTestId("settings-warning").allInnerTexts();
      check(warnings.length === 2 && warnings.every((each) => each.endsWith(" · " + time + " 기준")), "warnings " + JSON.stringify(warnings));
      await page.getByRole("link", { name: /^model-c · / }).click();
      await settled(page);
      await page.getByRole("link", { name: /^모델 · / }).click();
      await settled(page);
      const picker = page.getByTestId("setting-page");
      await picker.getByRole("radio").first().waitFor();
      check((await picker.getByTestId("models-stale").count()) === 1, "the model picker has no grey line");
      const names = await picker.getByRole("radio").evaluateAll((items) => items.map((item) => item.getAttribute("aria-label")));
      check(JSON.stringify(names) === JSON.stringify(["model-a · 확인 못 함", "model-b · 확인 못 함", "model-c · 확인 못 함"]), "models " + JSON.stringify(names));
      return said[0] + "; " + warnings.length + " warnings as of " + time + "; picker " + names.join(" | ");
    });
    await step("four models warned about: the first three lines, then 외 1개", async () => {
      await openApp(page, "#/settings", "&settings=many-warnings");
      await page.getByTestId("screen-settings").waitFor();
      const lines = await warningLines();
      const more = (await text(page.getByTestId("settings-warning-more"))).trim();
      check(lines.length === 3 && more === "외 1개", "warnings " + JSON.stringify(lines) + " then " + more);
      return lines.join(" | ") + " | " + more;
    });
    await step("another device's write and a model's new state refresh the model warnings without a reload", async () => {
      await openApp(page, "#/settings");
      await page.getByTestId("screen-settings").waitFor();
      await page.evaluate(() => (window.__sameLoad = true));
      const before = await warningLines();
      check(before.some((line) => line.startsWith("model-d ")) && before.some((line) => line.startsWith("model-c ")), "warnings before " + JSON.stringify(before));
      const written = await elsewhere({ worker: { runners: { dsh: { model: "anthropic/model-a" } } } });
      check(written.ok, "the other device's write was refused: " + JSON.stringify(written));
      const after = await until(warningLines, (lines) => lines.length === 1 && lines[0].startsWith("model-c "), "the warnings after dsh's model changed elsewhere");
      await page.evaluate(() => window.__linaSettingsElsewhere.model("model-c", { state: "ok", left: 55, resetAt: null }));
      await until(warningLines, (lines) => lines.length === 0, "the warnings after model-c came back");
      check(await page.evaluate(() => window.__sameLoad === true), "the page reloaded");
      return before.length + " warnings -> " + after.join("") + " -> none; " + (await rev()) + ", same load";
    });
    await step("history names a rule changed in place, a device and a runner added and removed", async () => {
      await openApp(page, "#/settings");
      await page.getByTestId("screen-settings").waitFor();
      const routing = (await latest()).worker.routing.map((rule) => (rule.name === "docs" ? { ...rule, runner: "dsh" } : rule));
      const lines = [];
      for (const [patch, wanted] of [
        [{ worker: { routing } }, "문서 → model-d"],
        [{ devices: { workers: { "build-a": { host: "build-a", role: "work", cap: 1 } } } }, "build-a 추가"],
        [{ devices: { workers: { "솔방울": null } } }, "솔방울 삭제"],
        [{ worker: { runners: { gem: { type: "command", argv: ["gem", "-"], model: "anthropic/model-b" } } } }, "model-b 추가"],
        [{ worker: { runners: { gem: null } } }, "작업 모델 삭제"],
      ]) {
        const written = await elsewhere(patch);
        check(written.ok, "the other device's write was refused: " + JSON.stringify(written));
        lines.push(await until(firstHistory, (row) => row.endsWith(" · 앱 · " + wanted), "the first history row after " + wanted));
      }
      const list = await rules();
      check(list[0] === "문서 → model-d", "the rules read " + JSON.stringify(list));
      return lines.map((line) => line.replace(/^.* · 앱 · /, "")).join(", ") + "; rules " + list.join(", ") + "; " + (await rev());
    });
    await step("a device that may only read: every control disabled, states as text, nothing sent", async () => {
      await openApp(page, "#/settings", "&settings=readonly");
      await page.getByTestId("screen-settings").waitFor();
      check((await page.getByTestId("read-only").count()) === 0, "the read-only sentence shows");
      const controls = await page.getByTestId("screen-settings").locator("button").evaluateAll((buttons) => buttons.map((button) => button.disabled));
      check(controls.length > 0 && controls.every(Boolean), (controls.length - controls.filter(Boolean).length) + " of " + controls.length + " buttons are enabled");
      check((await page.getByTestId("rollback").count()) === 0, "한 단계 되돌리기 shows on a device that may only read");
      const pickers = await page.getByTestId("settings-defaults").locator("[data-testid=row]").evaluateAll((items) => items.map((item) => item.querySelectorAll("a, .disclosure").length));
      check(pickers.every((count) => count === 0), "기본값 rows still open a picker: " + JSON.stringify(pickers));
      // A state the person cannot change is data: no switch at all, the row reads 켜짐 or 꺼짐.
      check((await page.getByTestId("screen-settings").getByRole("switch").count()) === 0, "a switch shows on a device that may only read");
      const look = await page.getByTestId("devices-work").locator("li", { hasText: "모래톱" }).locator(".settings-value").innerText();
      check(look.trim() === "켜짐", "모래톱 reads " + JSON.stringify(look));
      check((await writes()).length === 0, "a write was sent: " + JSON.stringify(await writes()));
      // Opened by its address, a sub-page has no enabled control either: each disabled on its own, drawn grey.
      await openApp(page, "#/settings/rule-new", "&settings=readonly");
      const form = page.getByTestId("setting-page");
      await form.locator(".rows").first().waitFor();
      const open = await form.locator("button, input").evaluateAll((items) => items.filter((item) => !item.disabled).map((item) => item.getAttribute("aria-label") ?? item.textContent));
      check(open.length === 0, "새 규칙 has enabled controls: " + JSON.stringify(open));
      const label = await form.getByRole("textbox").evaluate((input) => [input.disabled, getComputedStyle(input).opacity]);
      check(label[0] === true && label[1] === "0.5", "라벨 is " + JSON.stringify(label));
      return controls.length + " buttons disabled, no switch, 모래톱 " + look.trim() + "; no read-only sentence, no rollback, 기본값 rows open nothing; 새 규칙 by address all disabled";
    });
    await step("the scene as it starts is writable: no read-only line, every switch and 한 단계 되돌리기 enabled", async () => {
      await openApp(page, "#/settings");
      await page.getByTestId("screen-settings").waitFor();
      check((await page.getByTestId("read-only").count()) === 0, "the default scene says it is read-only");
      const enabled = await page.getByTestId("screen-settings").getByRole("switch").evaluateAll((items) => items.every((item) => !item.disabled));
      check(enabled, "a switch is disabled in the default scene");
      check(await page.getByTestId("rollback").isEnabled(), "한 단계 되돌리기 is disabled in the default scene");
      const pickers = await page.getByTestId("settings-defaults").locator("[data-testid=row] a").count();
      check(pickers === 2, "기본값 has " + pickers + " pickers");
      return "writable; " + (await rev());
    });
    if (!wide) {
      for (const [where, hash] of [
        ["설정", "#/settings"],
        ["a machine", "#/settings/device/모래톱"],
        ["a runner", "#/settings/runner/codex"],
        ["a model picker", "#/settings/runner/codex/model"],
        ["a new rule", "#/settings/rule-new"],
      ]) {
        await step("at 390, " + where + ": every hit area is 44x44 and every text 13px or larger", async () => {
          await openApp(page, hash);
          await page.locator("[data-testid=screen-settings], [data-testid=setting-page] .rows").first().waitFor();
          const lines = await rowLines(page);
          check(lines.length === 0, "rows with more than two lines: " + lines.join("; "));
          return phoneRules(page, where + " @390");
        });
      }
    }
  },

  // Every write control on the synthetic instance: what it changes on screen and in the page's copy of the record.
  async actions(page, step) {
    await step("an added to-do is a row, with no toast, and the record holds it", async () => {
      await openApp(page, "#/todos");
      const form = page.getByTestId("todo-quick-add");
      const field = form.getByRole("textbox", { name: "할 일", exact: true });
      const save = form.getByRole("button", { name: "저장", exact: true });
      check(await save.isDisabled(), "저장 is enabled with no text");
      await field.fill("영수증 정리");
      check(await save.isEnabled(), "저장 is disabled with a text");
      await save.click();
      await page.getByRole("button", { name: "영수증 정리 완료로 표시" }).waitFor({ timeout: 3_000 }).catch(() => check(false, "the new row is not drawn"));
      check((await field.inputValue()) === "", "the field kept its text");
      check((await page.getByTestId("toast").count()) === 0, "the add showed a toast");
      const rows = await page.evaluate(() => window.__linaScene.rows.filter((row) => row.title === "영수증 정리").map((row) => row.kind + " " + row.state));
      check(rows.length === 1 && rows[0] === "todo waiting", "the record holds " + JSON.stringify(rows));
      return "row 영수증 정리, record " + rows[0];
    });
  },

  async bell(page, step) {
    const bell = () => page.getByRole("button", { name: /^알림/ });
    const dialog = () => page.getByRole("dialog", { name: "알림" });
    await step("the badge is the unread count; the dialog dims read notices", async () => {
      await openApp(page, "#/todos");
      const name = await bell().getAttribute("aria-label");
      check(name === "알림 5", "bell is named " + name);
      await bell().click();
      const rows = await dialog().getByRole("list", { name: "알림" }).locator(":scope > li").evaluateAll((items) => items.map((item) => ({ read: item.classList.contains("is-read"), colour: getComputedStyle(item.querySelector(".title")).color })));
      check(rows.length === 7, "the bell lists " + rows.length + " notices");
      check(rows.filter((row) => row.read).length === 2, "read notices " + rows.filter((row) => row.read).length);
      const unread = rows.find((row) => !row.read).colour;
      check(rows.filter((row) => row.read).every((row) => row.colour !== unread), "read notices are not dimmed");
      check(await dialog().getByRole("button", { name: "모두 읽음" }).isEnabled(), "모두 읽음 is disabled");
      const header = (await dialog().getByTestId("unread-count").innerText()).trim();
      const unreadLines = rows.filter((row) => !row.read).length;
      check(header === "안 읽음 " + unreadLines && name === "알림 " + unreadLines, "badge " + name + ", header " + header + ", unread lines " + unreadLines);
      await buttonLook(page, dialog().getByRole("button", { name: "모두 읽음" }));
      await buttonLook(page, dialog().getByRole("button", { name: "닫기" }));
      await dialog().getByRole("button", { name: "닫기" }).click();
      check((await page.getByTestId("notices").count()) === 0, "닫기 did not close the dialog");
      await bell().click();
      await page.keyboard.press("Escape");
      await page.getByTestId("notices").waitFor({ state: "hidden", timeout: 2_000 }).catch(() => check(false, "Escape did not close the notices"));
      return name + ", 7 lines, 2 dimmed";
    });
    // lina-app#232: the badge covered the middle of the bell at 1280 (about 17x11 px of its 18x18). It sits off the icon's
    // top right corner at every width: what it covers of the icon lies right of and above the icon's centre, on screen.
    await step("the badge sits off the bell's top right corner, clear of the icon's centre", async () => {
      const look = await bell().evaluate((button) => {
        const box = (element) => {
          const rect = element.getBoundingClientRect();
          return { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom };
        };
        return { icon: box(button.querySelector("svg")), badge: box(button.querySelector("[data-testid=bell-count]")), width: window.innerWidth };
      });
      const { icon, badge } = look;
      const centre = { x: (icon.left + icon.right) / 2, y: (icon.top + icon.bottom) / 2 };
      const covered = [Math.max(0, Math.min(icon.right, badge.right) - Math.max(icon.left, badge.left)), Math.max(0, Math.min(icon.bottom, badge.bottom) - Math.max(icon.top, badge.top))].map((side) => Math.round(side * 10) / 10);
      check(badge.left > centre.x && badge.bottom < centre.y, "the badge " + JSON.stringify(badge) + " reaches the icon's centre " + JSON.stringify(centre) + ", covering " + covered.join("x") + " px");
      check(badge.right <= look.width && badge.top >= 0, "the badge leaves the window: " + JSON.stringify(badge));
      return "icon " + Math.round(icon.right - icon.left) + "x" + Math.round(icon.bottom - icon.top) + ", badge covers " + covered.join("x") + " px of its top right corner";
    });
    // lina-app#238: on the hub the head's tools (the install chip and the bell) drew 92 px in an 87 px box at 390: the
    // badge stood past the bell's right edge. The box holds the chip, the bell and its badge, with one digit or two.
    await step("the head's tools hold the install chip, the bell and its badge on every tab, also with the hub's 61 (&hub=round23)", async () => {
      const context = await touchContext(page);
      try {
        const own = await context.newPage();
        await own.addInitScript(() => {
          window.__LINA_APP_LABEL__ = { text: "실제", kind: "real" };
        });
        const seen = [];
        for (const query of ["", "&hub=round23"]) {
          await openApp(own, "#/", query);
          for (const hash of ["#/todos", "#/talk", "#/settings"]) {
            await own.evaluate((to) => (location.hash = to), hash);
            await own.getByTestId("install-label").first().waitFor();
            const look = await own.evaluate(() =>
              [...document.querySelectorAll(".toolbar-tools")]
                .filter((box) => box.getClientRects().length)
                .map((box) => {
                  const badge = box.querySelector("[data-testid=bell-count]")?.getBoundingClientRect();
                  const icon = box.querySelector("[data-testid=bell] svg")?.getBoundingClientRect();
                  return { box: box.clientWidth, content: box.scrollWidth, badge: box.querySelector("[data-testid=bell-count]")?.textContent ?? "", past: badge ? Math.round((badge.right - box.getBoundingClientRect().right) * 10) / 10 : null, clear: badge && icon ? badge.left >= icon.right - 0.5 || badge.bottom <= icon.top + 0.5 : null, overlap: badge && icon ? [Math.max(0, Math.min(badge.right, icon.right) - Math.max(badge.left, icon.left)), Math.max(0, Math.min(badge.bottom, icon.bottom) - Math.max(badge.top, icon.top))].map((px) => Math.round(px * 10) / 10) : null };
                }),
            );
            check(look.length > 0, hash + query + ": no head tools drawn");
            for (const tools of look) {
              check(tools.content <= tools.box && (tools.past === null || tools.past <= 0), hash + query + ": the tools draw " + tools.content + " px in a " + tools.box + " px box, the badge " + tools.badge + " ends " + tools.past + " px past it");
              // lina-app#242: on the hub the badge covered 4 x 7 px of the icon's box at 390; it sits clear of it.
              check(tools.clear !== false, hash + query + ": the badge " + tools.badge + " covers " + JSON.stringify(tools.overlap) + " px of the icon");
            }
            seen.push((query ? "round23 " : "") + hash + " " + look.map((tools) => tools.badge + " " + tools.content + "/" + tools.box + " px, over the icon " + JSON.stringify(tools.overlap)).join(", "));
          }
        }
        return seen.join("; ");
      } finally {
        await context.close();
      }
    });
    await step("choosing a notice opens its item and marks it read on the core", async () => {
      await bell().click();
      const first = dialog().locator("li:not(.is-read) a").first();
      const target = await first.getAttribute("href");
      await first.click();
      await page.waitForFunction((hash) => location.hash === hash, target, { timeout: 3_000 }).catch(() => check(false, "the notice did not open " + target));
      const name = await bell().getAttribute("aria-label");
      check(name === "알림 4", "after reading one the bell is named " + name);
      await bell().click();
      const header = (await dialog().getByTestId("unread-count").innerText()).trim();
      const unreadLines = await dialog().locator("li:not(.is-read)").count();
      check(header === "안 읽음 4" && unreadLines === 4, "after reading one: header " + header + ", unread lines " + unreadLines);
      await dialog().getByRole("button", { name: "닫기" }).click();
      await page.waitForFunction(() => window.__linaScene.board.counts.unread === 4, null, { timeout: 3_000 }).catch(() => check(false, "the record's unread count is not 4"));
      return target + "; " + name;
    });
    await step("모두 읽음 marks every notice read", async () => {
      await bell().click();
      await dialog().getByRole("button", { name: "모두 읽음" }).click();
      const name = await bell().getAttribute("aria-label");
      check(name === "알림", "after 모두 읽음 the bell is named " + name);
      check((await page.getByTestId("bell-count").count()) === 0, "the badge is still drawn");
      await page.waitForFunction(() => window.__linaScene.board.notices.every((notice) => notice.read) && window.__linaScene.board.counts.unread === 0, null, { timeout: 3_000 }).catch(() => check(false, "the record still has unread notices"));
      const dim = await dialog().locator("li.is-read").count();
      check(dim === 7, "dimmed lines " + dim);
      const header = (await dialog().getByTestId("unread-count").innerText()).trim();
      check(header === "안 읽음 0", "the header reads " + header);
      const stored = await page.evaluate(() => Object.keys(localStorage).length + Object.keys(sessionStorage).length);
      check(stored === 0, "the page keeps " + stored + " keys in web storage");
      return name + ", 7 dimmed, nothing in web storage";
    });
  },

  async freshness(page, step) {
    await step("read the freshness line", async () => {
      await openApp(page, "#/todos");
      const line = await freshnessLine(page);
      check(line === "", "with the stream open the head reads " + JSON.stringify(line) + ", not nothing");
      const width = await page.getByTestId("freshness-line").evaluate((element) => element.getBoundingClientRect().width);
      check(width === 0, "the empty head word takes " + width + " px");
      return "no word, 0 px";
    });
    await step("a failed source reads 읽기 실패 and the rest still draws", async () => {
      await openApp(page, "#/todos", "&error=quota");
      const failed = (await page.getByTestId("read-failed").innerText()).trim();
      check(failed === "읽기 실패: 쿼터", "failure reads " + failed);
      await page.getByTestId("screen-todos").waitFor({ timeout: 3_000 }).catch(() => check(false, "the 할 일 view is not drawn"));
      return failed;
    });
  },

  async phone(page, step) {
    if (page.viewportSize().width >= 900) {
      await step("a wide window draws the split view, where the phone rules do not apply", async () => {
        await openApp(page, "#/todos");
        check((await page.locator("[data-layout=wide]").count()) === 1, "no split view at " + page.viewportSize().width);
        check((await page.locator("[data-layout=phone]").count()) === 0, "the phone stack is drawn at " + page.viewportSize().width);
        return "split view";
      });
      await dividerSteps(page, step, page.viewportSize().width);
      return;
    }
    const screens = [
      ["할 일 view", "#/todos"],
      ["goal detail", "#/goals/G2"],
      ["to-do detail", "#/items/T4"],
    ];
    for (const width of [390, 430]) {
      await page.setViewportSize({ width, height: 844 });
      for (const [where, hash, query] of screens) {
        await step("at " + width + ", " + where + ": every hit area is 44x44 and every text 13px or larger", async () => {
          await openApp(page, hash, query);
          await page.locator("[data-testid=screen-title], .detail-head").first().waitFor();
          const lines = await rowLines(page);
          check(lines.length === 0, "rows with more than two lines: " + lines.join("; "));
          return await phoneRules(page, where + " @" + width);
        });
      }
      await step("at " + width + ", the bell opens a bottom sheet that keeps the same rules", async () => {
        await openApp(page, "#/todos");
        await page.getByRole("button", { name: "알림 5" }).click();
        const sheet = page.getByRole("dialog", { name: "알림" });
        await sheet.waitFor();
        await sheet.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
        const box = await sheet.evaluate((element) => {
          const rect = element.getBoundingClientRect();
          return { left: rect.left, right: rect.right, bottom: rect.bottom, top: rect.top, width: innerWidth, height: innerHeight };
        });
        check(box.left === 0 && box.right === box.width, "the sheet spans " + box.left + "-" + box.right + " of " + box.width);
        check(Math.abs(box.bottom - box.height) < 1, "the sheet ends at " + box.bottom + " of " + box.height);
        return (await phoneRules(page, "bell sheet @" + width)) + ", sheet " + Math.round(box.top) + "-" + Math.round(box.bottom);
      });
    }
    await step("under reduced motion the bell sheet opens at once", async () => {
      await page.emulateMedia({ reducedMotion: "reduce" });
      try {
        await openApp(page, "#/todos");
        await page.getByRole("button", { name: "알림 5" }).click();
        const sheet = page.getByRole("dialog", { name: "알림" });
        await sheet.waitFor();
        // Read in the first frame after the tap: a sliding sheet is still below the window then.
        const seen = await sheet.evaluate((element) => {
          const rect = element.getBoundingClientRect();
          const running = element.getAnimations().filter((animation) => animation.playState === "running").map((animation) => animation.animationName + " " + animation.effect.getTiming().duration + "ms");
          return { bottom: rect.bottom, height: innerHeight, duration: getComputedStyle(element).animationDuration, running };
        });
        check(seen.running.length === 0, "the sheet still animates under reduced motion: " + seen.running.join(", "));
        check(Math.abs(seen.bottom - seen.height) < 1, "in its first frame the sheet ends at " + seen.bottom + " of " + seen.height);
        return "sheet at the bottom in its first frame, animation " + seen.duration;
      } finally {
        await page.emulateMedia({ reducedMotion: "no-preference" });
      }
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await step("at 390, the line on a stream that cannot open keeps the phone rules", async () => {
      await openApp(page, "#/todos", "&live=down", "연결 중");
      return phoneRules(page, "stream down @390");
    });
    await dividerSteps(page, step, 390);
    await focusSteps(page, step);
    await openApp(page, "#/todos");
    await page.getByRole("button", { name: "알림 5" }).click();
    await page.getByRole("dialog", { name: "알림" }).waitFor();
    await step("Escape and a tap outside close the sheet", async () => {
      const sheet = page.getByRole("dialog", { name: "알림" });
      await page.keyboard.press("Escape");
      await sheet.waitFor({ state: "detached" });
      await page.getByRole("button", { name: "알림 5" }).click();
      await sheet.waitFor();
      await page.mouse.click(200, 120);
      await sheet.waitFor({ state: "detached" });
      check(new URL(page.url()).hash === "#/todos", "the outside tap went through to " + new URL(page.url()).hash);
      return "closed by Escape and by a tap on the dimmed screen";
    });
    await step("a pressed row and a pressed button change at once; no tap flash, no zoom delay, no selection on rows", async () => {
      await openApp(page, "#/todos");
      const pressed = async (locator, property) => {
        const box = await locator.boundingBox();
        const rest = await locator.evaluate((element, property) => getComputedStyle(element)[property], property);
        await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
        await page.mouse.down();
        const down = await locator.evaluate((element, property) => ({ value: getComputedStyle(element)[property], running: element.getAnimations().length }), property);
        await page.mouse.move(1, 1);
        await page.mouse.up();
        check(down.value !== rest, property + " stays " + rest + " when pressed");
        check(down.running === 0, "the pressed state waits on a transition");
        return rest + " -> " + down.value;
      };
      // The first screen's rows are what a phone presses first (lina-app#124): the 할 일 view's first row.
      const first = page.locator("[data-testid=todo-row] .row-button, [data-testid=goal-row] .row-button").first();
      const row = await pressed(first, "backgroundColor");
      const bell = await pressed(page.getByRole("button", { name: "알림 5" }), "opacity");
      const look = await first.evaluate((element) => {
        const style = getComputedStyle(element);
        return { flash: style.webkitTapHighlightColor, touch: style.touchAction, select: style.userSelect || style.webkitUserSelect, callout: style.webkitTouchCallout };
      });
      check(look.flash === "rgba(0, 0, 0, 0)", "tap highlight is " + look.flash);
      check(look.touch === "manipulation", "touch-action is " + look.touch);
      check(look.select === "none", "a row is selectable: " + look.select);
      await openApp(page, "#/items/T4");
      const field = await page.getByRole("textbox", { name: "댓글 달기" }).evaluate((element) => getComputedStyle(element).userSelect);
      const body = await page.locator(".comment-text").first().evaluate((element) => getComputedStyle(element).userSelect);
      check(field !== "none" && body !== "none", "a field or a comment is not selectable: " + field + ", " + body);
      return "row " + row + ", bell " + bell + ", flash " + look.flash + ", " + look.touch + ", rows " + look.select + ", fields " + field + ", comments " + body;
    });
    await step("the bars stay put, only the screen scrolls, and the page does not rubber-band", async () => {
      // A short window, so the goal screen has something to scroll.
      await page.setViewportSize({ width: 390, height: 480 });
      await openApp(page, "#/goals/G2");
      await page.getByTestId("screen-goal").waitFor();
      // A quiet strip draws nothing (lina-app#187): the screen's bottom edge is then the window's.
      const before = await page.evaluate(() => ({ bar: document.querySelector(".navbar").getBoundingClientRect().top, bottom: ((strip) => (getComputedStyle(strip).display === "none" ? innerHeight : strip.getBoundingClientRect().bottom))(document.querySelector(".bottombar")) }));
      const after = await page.evaluate(() => {
        const main = document.querySelector(".phone-main");
        main.scrollTo(0, main.scrollHeight);
        return {
          scrolled: main.scrollTop,
          page: document.scrollingElement.scrollTop,
          bar: document.querySelector(".navbar").getBoundingClientRect().top,
          bottom: ((strip) => (getComputedStyle(strip).display === "none" ? innerHeight : strip.getBoundingClientRect().bottom))(document.querySelector(".bottombar")),
          height: innerHeight,
          pane: getComputedStyle(main).overscrollBehaviorY,
          root: getComputedStyle(document.documentElement).overscrollBehaviorY,
          overflow: getComputedStyle(document.body).overflowY,
        };
      });
      check(after.scrolled > 0, "the goal screen did not scroll");
      check(after.page === 0, "the page scrolled by " + after.page);
      check(after.bar === before.bar && after.bottom === before.bottom && after.bottom === after.height, "a bar moved: nav " + before.bar + "->" + after.bar + ", bottom " + before.bottom + "->" + after.bottom);
      check(after.pane === "contain", "the screen's overscroll is " + after.pane);
      check(after.root === "none" && after.overflow === "hidden", "the page can rubber-band: " + after.root + ", " + after.overflow);
      await page.setViewportSize({ width: 390, height: 844 });
      return "screen scrolled " + after.scrolled + " px, page 0, bars fixed, overscroll " + after.pane + "/" + after.root;
    });
  },

  async "phone-nav"(page, step) {
    const wide = page.viewportSize().width >= 900;
    const firstGoal = () => page.locator("[data-testid=goal-row] .row-button").first();
    if (wide) {
      await step("the split view shows the sidebar, the 할 일 list and a goal's panel side by side", async () => {
        await openApp(page, "#/todos");
        await firstGoal().click();
        await page.getByTestId("todo-panel").waitFor();
        check(await page.getByRole("navigation", { name: "메뉴" }).isVisible(), "no sidebar");
        check((await page.getByTestId("screen-todos").isVisible()) && (await page.getByTestId("todo-panel").isVisible()), "the list and the panel do not show together");
        return new URL(page.url()).hash;
      });
      await step("browser back closes the panel", async () => {
        await page.goBack();
        await page.waitForFunction(() => location.hash === "#/todos");
        check((await page.getByTestId("todo-panel").count()) === 0, "the panel is still drawn");
        return new URL(page.url()).hash;
      });
      return;
    }
    await step("the first screen is the chat list: no chat drawn, no menu, the to-do row and the agents", async () => {
      await openApp(page, "#/");
      check((await page.getByTestId("sidebar").isVisible()) && (await page.getByTestId("nav-todos").isVisible()), "the chat list is not the first screen");
      check((await page.getByTestId("agent-talk").count()) === 0, "a chat is drawn on the first screen");
      check((await page.getByTestId("menu").count()) === 0 && (await page.getByTestId("chat-back").count()) === 0, "a menu or a back control is drawn on the first screen");
      check((await page.locator(".large-title").count()) === 0, "a large title repeats the list");
      return "the list; " + new URL(page.url()).hash;
    });
    await step("a list row pushes the next screen; back names the screen it returns to; an item rises as a sheet over its list", async () => {
      await page.getByTestId("nav-todos").getByRole("link").click();
      await page.waitForFunction(() => location.hash === "#/todos");
      const back = (await page.getByTestId("back").innerText()).trim();
      check(back === "대화", "back reads " + back);
      await firstGoal().click();
      await page.waitForFunction(() => location.hash.startsWith("#/todos?detail="));
      await page.getByTestId("screen-goal").getByRole("link").first().click();
      await page.getByTestId("detail-frame").waitFor();
      // The detail is the one frame, a sheet over the list (lina-app#142): the list keeps its title and its back.
      const frame = await page.getByTestId("detail-frame").getAttribute("data-frame");
      check(frame === "sheet", "the item opens in " + frame);
      check((await title(page)) === "할 일", "the list under the sheet reads " + (await title(page)));
      const back2 = (await page.getByTestId("back").innerText()).trim();
      check(back2 === "할 일", "back over the sheet reads " + back2);
      return "Pesk → 할 일 → goal → item sheet";
    });
    await step("a real tap on the dimmed strip between the bar and the sheet closes the sheet", async () => {
      const frame = page.getByTestId("detail-frame");
      await frame.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      const bar = await page.locator(".navbar").boundingBox();
      const sheet = await frame.boundingBox();
      const top = bar.y + bar.height;
      check(sheet.y - top >= 8, "the strip above the sheet is " + (sheet.y - top) + " px tall");
      const y = Math.round((top + sheet.y) / 2);
      // A pointer at the point the owner taps, not a call on the scrim (lina-app#184): whatever is drawn there takes it.
      const hit = await page.evaluate((y) => document.elementFromPoint(200, y)?.className ?? "", y);
      await page.mouse.click(200, y);
      await page.waitForFunction(() => location.hash.startsWith("#/todos?detail="), null, { timeout: 2000 }).catch(() => {});
      const hash = new URL(page.url()).hash;
      check(hash.startsWith("#/todos?detail="), "a tap at y " + y + " landed on " + JSON.stringify(hit) + " and left " + hash);
      check((await page.getByTestId("detail-frame").count()) === 0, "the sheet is still drawn after the tap");
      return "tap at y " + y + " (strip " + top + "-" + sheet.y + ") on " + JSON.stringify(hit) + " closed the sheet";
    });
    await step("the browser back button restores the screen and its scroll", async () => {
      await page.goBack();
      await page.waitForFunction(() => location.hash === "#/todos");
      check((await title(page)) === "할 일", "back did not restore the list");
      // A short window, so the list has something to scroll.
      await page.setViewportSize({ width: 390, height: 480 });
      await openApp(page, "#/todos");
      await page.evaluate(() => document.querySelector(".phone-main").scrollTo(0, 120));
      const before = await page.evaluate(() => document.querySelector(".phone-main").scrollTop);
      check(before === 120, "the list scrolled to " + before + ", not 120");
      await page.evaluate(() => document.querySelector("[data-testid=goal-row] .row-button").click());
      await page.waitForFunction(() => location.hash.startsWith("#/todos?detail="));
      await page.goBack();
      await page.waitForFunction(() => location.hash === "#/todos");
      const after = await page.evaluate(() => document.querySelector(".phone-main").scrollTop);
      check(after === before, "scroll " + after + " after back, " + before + " before");
      await page.setViewportSize({ width: 390, height: 844 });
      return "scroll kept at " + after;
    });
    await step("under reduced motion the screens swap at once", async () => {
      await page.emulateMedia({ reducedMotion: "reduce" });
      await openApp(page, "#/");
      await page.evaluate(() => {
        window.__nav = [];
        new MutationObserver(() => window.__nav.push(document.documentElement.dataset.nav ?? "")).observe(document.documentElement, { attributes: true, attributeFilter: ["data-nav"] });
      });
      await page.getByTestId("nav-todos").getByRole("link").click();
      await page.waitForFunction(() => location.hash === "#/todos");
      const nav = await page.evaluate(() => window.__nav);
      await page.emulateMedia({ reducedMotion: "no-preference" });
      check(nav.length === 0, "a slide ran under reduced motion: " + JSON.stringify(nav));
      return "no slide";
    });
    await step("in the installed app a swipe from the left edge goes back; not in a tab, not vertical, not on the first screen", async () => {
      const tab = await touchContext(page);
      const app = await touchContext(page);
      const countBacks = () => {
        window.__backs = 0;
        const back = history.back.bind(history);
        history.back = () => {
          window.__backs += 1;
          back();
        };
      };
      await tab.addInitScript(countBacks);
      await app.addInitScript(countBacks);
      await app.addInitScript(() => Object.defineProperty(navigator, "standalone", { value: true }));
      try {
        const results = [];
        const tryIt = async (context, hash, from, to) => {
          const touchPage = await context.newPage();
          await openApp(touchPage, hash);
          await swipe(touchPage, from, to);
          // The swipe goes back inside touchend, so a swipe that went back has called history.back by now.
          const backs = await touchPage.evaluate(() => window.__backs);
          const after = new URL(touchPage.url()).hash;
          await touchPage.close();
          return backs ? "back" : after;
        };
        await (async () => {
          const touchPage = await app.newPage();
          await openApp(touchPage, "#/");
          const root = new URL(touchPage.url()).hash;
          await touchPage.getByTestId("nav-todos").getByRole("link").click();
          // A person swipes once the push has slid in.
          await touchPage.waitForFunction(() => location.hash === "#/todos" && !document.documentElement.dataset.nav);
          await swipe(touchPage, { x: 6, y: 400 }, { x: 200, y: 410 });
          await touchPage.waitForFunction((hash) => location.hash === hash, root, { timeout: 5_000 }).catch(() => null);
          results.push(["installed, edge to the right", new URL(touchPage.url()).hash, root]);
          await touchPage.close();
        })();
        results.push(["installed, from the middle", await tryIt(app, "#/todos", { x: 120, y: 400 }, { x: 320, y: 410 }), "#/todos"]);
        results.push(["installed, mostly vertical", await tryIt(app, "#/todos", { x: 6, y: 300 }, { x: 60, y: 600 }), "#/todos"]);
        results.push(["installed, short", await tryIt(app, "#/todos", { x: 6, y: 400 }, { x: 50, y: 400 }), "#/todos"]);
        results.push(["installed, on the first screen", await tryIt(app, "#/", { x: 6, y: 400 }, { x: 200, y: 400 }), "#/"]);
        results.push(["browser tab, edge to the right", await tryIt(tab, "#/todos", { x: 6, y: 400 }, { x: 200, y: 410 }), "#/todos"]);
        const wrong = results.filter(([, got, want]) => got !== want);
        check(wrong.length === 0, wrong.map(([what, got, want]) => what + " ended on " + got + ", not " + want).join("; "));
        return results.map(([what, got]) => what + " -> " + got).join("; ");
      } finally {
        await tab.close();
        await app.close();
      }
    });
    await step("the bars keep clear of the status bar and the home indicator; a quiet strip draws nothing and the screen still clears the indicator", async () => {
      // Headless Chromium has no notch, so the driver sets the safe-area tokens the page reads from env().
      const notch = () =>
        page.evaluate(() => {
          document.documentElement.style.setProperty("--safe-top", "47px");
          document.documentElement.style.setProperty("--safe-bottom", "34px");
        });
      // A stream that cannot open says 연결 중: the strip shows that word above the home indicator.
      await openApp(page, "#/todos", "&live=down", "연결 중");
      await notch();
      const back = await page.getByTestId("back").evaluate((element) => element.getBoundingClientRect().top);
      const bar = await page.locator(".bottombar").evaluate((element) => {
        const line = element.querySelector("[data-testid=freshness]").getBoundingClientRect();
        return { viewport: innerHeight, lineBottom: line.bottom };
      });
      check(back >= 47, "the back control starts at " + back + " px, under a 47 px status bar");
      check(bar.lineBottom <= bar.viewport - 34, "the freshness line ends at " + bar.lineBottom + " px, under the home indicator");
      // All well: no strip at all (lina-app#187); the screen's own bottom padding keeps its end above the indicator.
      await openApp(page, "#/todos");
      await notch();
      const quiet = await page.evaluate(() => ({ strip: getComputedStyle(document.querySelector(".bottombar")).display, padding: parseFloat(getComputedStyle(document.querySelector(".phone-main")).paddingBottom) }));
      check(quiet.strip === "none", "a quiet strip is drawn: " + quiet.strip);
      check(quiet.padding >= 34 + 20, "the screen's bottom padding is " + quiet.padding + " px with a 34 px home indicator");
      return "back at " + back + " px, 연결 중 ends " + (bar.viewport - bar.lineBottom) + " px above the bottom; quiet: no strip, padding " + quiet.padding + " px";
    });
  },

  async live(page, step) {
    const wide = page.viewportSize().width >= 900;
    await step("one socket for the app: moving between screens opens no other", async () => {
      await openApp(page, "#/todos");
      await markPage(page);
      // The sidebar's links on a wide window; a phone has none on this screen, so its address moves.
      const go = async (name, hash) => {
        if (wide) await page.getByRole("link", { name }).first().click();
        else await page.evaluate((to) => (location.hash = to), hash);
        await page.waitForFunction((to) => location.hash === to, hash);
        await settled(page);
      };
      await go(/^Pesk/, "#/talk/ag-1");
      await go(/^Mirel/, "#/talk/ag-2");
      await go(/^설정/, "#/settings");
      const { connections } = await stream(page);
      check(connections.length === 1 && connections[0].open, "the stream had " + JSON.stringify(connections));
      check(await notReloaded(page), "the page reloaded");
      return "1 connection after 3 screens; " + (await freshnessLine(page));
    });
    await step("nothing polls: a still page reads no snapshot", async () => {
      const before = (await stream(page)).reads;
      await page.waitForTimeout(12_000);
      const after = (await stream(page)).reads;
      check(after === before, "the page read " + (after - before) + " snapshot route(s) in 12 s with nothing changing");
      return "0 reads in 12 s, " + before + " before";
    });
    await step("a drop the reconnect mends within the settle time never says 갱신 지연; the reconnect resumes from its cursor and draws what another device did meanwhile", async () => {
      await openApp(page, "#/todos", "&live=drop");
      await recordFreshness(page);
      await markPage(page);
      check((await page.getByTestId("bell").getAttribute("aria-label")) === "알림 5", "the bell does not read 알림 5 before the drop");
      await page.getByRole("button", { name: "알림 4" }).waitFor({ timeout: 10_000 });
      const words = await page.evaluate(() => window.__linaWords);
      check(words.every((word) => word === ""), "the line showed a word during the drop: " + JSON.stringify(words));
      const { connections } = await stream(page);
      check(connections.length === 2, "the stream had " + connections.length + " connections");
      check(connections[1].since !== null && connections[1].first === "missed" && connections[1].missed === 1, "the reconnect was " + JSON.stringify(connections[1]));
      check(await notReloaded(page), "the page reloaded");
      return "no word throughout " + JSON.stringify(words) + ", reconnect " + JSON.stringify(connections[1]) + ", 알림 5 → 알림 4";
    });
    await step("a resync reads the snapshot once", async () => {
      await openApp(page, "#/todos", "&live=resync");
      await markPage(page);
      const before = (await stream(page)).reads;
      await page.waitForFunction((count) => window.__linaStream.reads > count, before, { timeout: 5_000 });
      await page.waitForTimeout(1_500);
      const after = (await stream(page)).reads;
      const { connections } = await stream(page);
      // One refresh reads each of the 5 list routes once, and a detail only while a screen shows it (lina-app#100):
      // the 할 일 view shows none, so a resync reads exactly the 5 lists (lina-app#118, #172).
      const once = 5;
      check(after - before === once, "the resync read " + (after - before) + " route(s), one refresh is " + once);
      check(connections.length === 1, "the resync opened another connection");
      check(await notReloaded(page), "the page reloaded");
      return (after - before) + " reads (one refresh), still 1 connection";
    });
    await step("a core restarted with a new session token: the page reads the token once, resumes from its cursor and draws what it missed, without a reload or a stored token, and the line never shows a word", async () => {
      await openApp(page, "#/todos", "&live=token");
      await recordFreshness(page);
      await markPage(page);
      check((await page.getByTestId("bell").getAttribute("aria-label")) === "알림 5", "the bell does not read 알림 5 before the restart");
      await page.getByRole("button", { name: "알림 4" }).waitFor({ timeout: 10_000 });
      const words = await page.evaluate(() => window.__linaWords);
      check(words.every((word) => word === ""), "the line showed a word during the restart: " + JSON.stringify(words));
      const { connections, renewals } = await stream(page);
      const last = connections.at(-1);
      check(renewals === 1, "the page renewed its token " + renewals + " times");
      check(last.open && last.first === "missed" && last.missed === 1 && last.since !== null, "the reconnect was " + JSON.stringify(last));
      check(connections.filter((connection) => connection.open).length === 1, "open connections: " + JSON.stringify(connections));
      const stored = await page.evaluate(() => Object.keys(localStorage).length + Object.keys(sessionStorage).length);
      check(stored === 0, "the page keeps " + stored + " keys in web storage");
      check(await notReloaded(page), "the page reloaded");
      return "no word throughout, 1 renewal, connections " + connections.map((connection) => connection.first).join(" → ") + ", 알림 5 → 알림 4";
    });
    await step("another device's message to an agent shows in its open window and on its row within 5 s, without a reload", async () => {
      await openApp(page, "#/talk/ag-1", "&live=talk");
      await markPage(page);
      const opened = Date.now();
      const box = page.getByTestId("agent-talk");
      const mine = box.getByTestId("talk-mine");
      check((await mine.count()) === 1, "the window held " + (await mine.count()) + " own messages before the other device wrote");
      // The other device writes 3 s after the stream opens (STREAM_TALK_AFTER_MS); the window has 5 s from then.
      await mine.filter({ hasText: "배포 순서는 정해졌어요?" }).waitFor({ timeout: 8_000 }).catch(() => check(false, "the other device's message did not show within 5 s"));
      const shownMs = Date.now() - opened;
      const reply = (await box.getByTestId("talk-reply").last().innerText()).trim();
      check(reply.endsWith("알려 드릴게요."), "the reply reads " + reply);
      check((await mine.count()) === 2, "the window holds " + (await mine.count()) + " own messages");
      if (!wide) {
        await page.getByTestId("back").click();
        await settled(page);
      }
      const preview = (await page.getByTestId((wide ? "nav-talk-" : "talk-agent-") + "0").getByTestId("talk-preview").innerText()).trim();
      check(preview.endsWith("알려 드릴게요."), "the agent's row reads " + preview);
      check(await notReloaded(page), "the page reloaded");
      return "drawn " + (shownMs / 1000).toFixed(1) + " s after the page opened (the other device writes at 3 s); row reads the reply";
    });
    await step("a stream that cannot open says 연결 중, never 갱신 지연, and retries with growing waits; the screens still draw", async () => {
      await openApp(page, "#/todos", "&live=down", "연결 중");
      await recordFreshness(page);
      await page.getByTestId("screen-todos").waitFor({ timeout: 3_000 }).catch(() => check(false, "the 할 일 view is not drawn"));
      await page.waitForTimeout(5_000);
      const { connections } = await stream(page);
      check(connections.length >= 2 && connections.length <= 5, connections.length + " tries in 5 s");
      check(connections.every((connection) => !connection.open), "a connection opened");
      const words = await page.evaluate(() => window.__linaWords);
      check(words.every((word) => word === "연결 중"), "the line left 연결 중 before the stream was ever open: " + JSON.stringify(words));
      return (await freshnessLine(page)) + ", " + connections.length + " tries in 5 s";
    });
  },

  async "notifications-push"(page, step) {
    const width = page.viewportSize().width;
    const viewport = page.viewportSize();
    const origin = new URL(readState().url).origin;
    const shots = path.join(evidenceRoot, "notifications-push");
    const bell = (where) => where.getByRole("button", { name: /^알림/ });
    const row = (where) => where.getByRole("dialog", { name: "알림" }).getByTestId("push-row");
    const pushSwitch = (where) => row(where).getByRole("switch", { name: "알림 받기" });
    // Opens the bell and reads the row once it has left its loading state.
    const readRow = async (where) => {
      await bell(where).click();
      await row(where).waitFor({ timeout: 10_000 });
      return row(where).evaluate((element) => ({
        state: element.dataset.state,
        line: element.querySelector("[data-testid=push-line]")?.textContent ?? null,
        error: element.querySelector("[data-testid=push-error]")?.textContent ?? null,
        switches: element.querySelectorAll("[role=switch]").length,
        checked: element.querySelector("[role=switch]")?.getAttribute("aria-checked") ?? null,
      }));
    };
    const shot = async (where, state) => {
      mkdirSync(shots, { recursive: true });
      await where.screenshot({ path: path.join(shots, "notifications-push-" + state + "-" + width + ".png"), fullPage: true, animations: "disabled" });
    };
    // Notifications need a full Chromium (the headless shell denies them); it also answers a permission prompt with denied.
    const chromium = await loadChromium();
    const full = await chromium.launch({ channel: "chromium" });
    const open = async (options = {}, hash = "#/todos", query = "") => {
      const context = await full.newContext({ baseURL: origin, viewport, deviceScaleFactor: 1, ...options });
      const tab = await context.newPage();
      await openApp(tab, hash, query);
      return { context, tab };
    };
    const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
    try {
      await step("push off in the core: one line, no switch", async () => {
        const { context, tab } = await open({}, "#/todos", "&push=off");
        const seen = await readRow(tab);
        check(seen.state === "off" && seen.line === null && seen.switches === 0, "the row is " + JSON.stringify(seen));
        await shot(tab, "off");
        await context.close();
        return seen.line;
      });
      await step("iPhone Safari outside the Home Screen: how to add it, no switch", async () => {
        const { context, tab } = await open({ userAgent: IPHONE });
        const seen = await readRow(tab);
        check(seen.state === "home" && seen.line === "공유 › 홈 화면에 추가 후 켤 수 있음" && seen.switches === 0, "the row is " + JSON.stringify(seen));
        await shot(tab, "home");
        await context.close();
        return seen.line;
      });
      await step("the iPhone Home Screen app, and a desktop browser: the switch, off, and the page asked nothing on load", async () => {
        const seen = [];
        for (const options of [{ userAgent: IPHONE }, {}]) {
          const context = await full.newContext({ baseURL: origin, viewport, deviceScaleFactor: 1, ...options });
          await context.addInitScript((standalone) => {
            if (standalone) Object.defineProperty(navigator, "standalone", { configurable: true, get: () => true });
            window.__asked = 0;
            const ask = Notification.requestPermission.bind(Notification);
            Notification.requestPermission = async (...args) => {
              window.__asked += 1;
              window.__answer = await ask(...args);
              return window.__answer;
            };
          }, Boolean(options.userAgent));
          const tab = await context.newPage();
          await openApp(tab, "#/todos");
          const one = await readRow(tab);
          const asked = await tab.evaluate(() => window.__asked);
          check(one.state === "ready" && one.checked === "false" && one.line === null && asked === 0, (options.userAgent ? "Home Screen" : "desktop") + ": " + JSON.stringify(one) + ", asked " + asked);
          if (!options.userAgent) {
            await shot(tab, "ready");
            await pushSwitch(tab).click();
            await tab.waitForFunction(() => window.__answer !== undefined, null, { timeout: 5_000 }).catch(() => check(false, "the switch did not ask for permission"));
            const answer = await tab.evaluate(() => window.__answer);
            await tab.waitForFunction(() => !document.querySelector("[data-testid=push-switch]")?.disabled, null, { timeout: 5_000 });
            const after = await row(tab).getAttribute("data-state");
            const asks = await tab.evaluate(() => window.__asked);
            // The headless prompt is dismissed (default) or refused (denied); neither turns push on.
            check(asks === 1 && after === (answer === "denied" ? "blocked" : "ready"), "the prompt answered " + answer + " after " + asks + " ask(s) and the row is " + after);
            seen.push("desktop asked once from the switch, the prompt answered " + answer + " -> " + after);
          } else seen.push("Home Screen ready");
          await context.close();
        }
        return seen.join("; ");
      });
      await step("turning it on subscribes and the core keeps this device; off removes it and unsubscribes", async () => {
        const { context, tab } = await open({ permissions: ["notifications"] });
        const before = await readRow(tab);
        check(before.state === "ready", "the row is " + JSON.stringify(before));
        await pushSwitch(tab).click();
        await tab.waitForFunction(() => document.querySelector("[data-testid=push-row]")?.dataset.state === "on", null, { timeout: 5_000 }).catch(() => check(false, "the row did not turn on"));
        const core = await tab.evaluate(() => window.__linaPush);
        check(core.subscriptions.length === 1 && core.subscriptions[0].endpoint.startsWith("https://fcm.googleapis.com/"), "the core keeps " + JSON.stringify(core.subscriptions));
        check((await pushSwitch(tab).getAttribute("aria-checked")) === "true", "the switch is not on");
        await shot(tab, "on");
        await pushSwitch(tab).click();
        await tab.waitForFunction(() => document.querySelector("[data-testid=push-row]")?.dataset.state === "ready", null, { timeout: 5_000 }).catch(() => check(false, "the row did not turn off"));
        const after = await tab.evaluate(() => window.__linaPush);
        check(after.subscriptions.length === 0 && after.removes === 1, "after off the core keeps " + JSON.stringify(after));
        await context.close();
        return "on: " + core.subscriptions[0].endpoint.replace(/[^/]+$/, "…") + "; off: 0 kept, 1 removed";
      });
      await step("the service worker shows, replaces by tag and closes the core's messages", async () => {
        const { context, tab } = await open({ permissions: ["notifications"] });
        await tab.reload();
        await tab.waitForFunction(async () => Boolean((await navigator.serviceWorker.getRegistration())?.active), null, { timeout: 15_000 });
        const cdp = await context.newCDPSession(tab);
        const registration = new Promise((resolve) => cdp.on("ServiceWorker.workerRegistrationUpdated", (event) => event.registrations.length && resolve(event.registrations[0].registrationId)));
        await cdp.send("ServiceWorker.enable");
        const registrationId = await registration;
        const watched = await watchWorker(context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker")));
        // One read once the worker's push handler settled: a read while its show is pending deletes it (worker-notes.mjs).
        const push = async (message) => {
          const before = await watched.settled();
          await cdp.send("ServiceWorker.deliverPushMessage", { origin, registrationId, data: JSON.stringify(message) });
          await watched.until(before + 1);
          return watched.read();
        };
        const scene = await tab.evaluate(() => window.__linaScene);
        const key = scene.board.notices.find((notice) => !notice.read).key;
        const ask = { v: 1, type: "show", tag: key, kind: "ask", target: "T2", at: 0, title: "배포 순서 정하기", body: "오늘 저녁에 배포할까요?" };
        let seen = await push(ask);
        check(seen.length === 1 && seen[0].title === ask.title && seen[0].body === "결정 필요\n" + ask.body && seen[0].tag === key, "after show: " + JSON.stringify(seen));
        seen = await push({ ...ask, body: "src/app.tsx 고쳤어요" });
        check(seen.length === 1 && seen[0].body === "결정 필요", "the same tag again did not replace it with the kind line only: " + JSON.stringify(seen));
        seen = await push({ v: 1, type: "show", tag: "reply:T4:n1", kind: "reply", target: "T4", at: 0, title: "입력 폼 정리", body: "간격 맞췄어요." });
        check(seen.length === 2, "a second item did not get its own notification: " + JSON.stringify(seen));
        seen = await push({ v: 1, type: "close", tag: "reply:T4:n1" });
        check(seen.length === 1 && seen[0].tag === key, "close left " + JSON.stringify(seen));
        seen = await push({ v: 1, type: "close", tag: "question:k-102:7" });
        check(seen.length === 1, "a close with nothing to close changed " + JSON.stringify(seen));
        const unread = scene.board.notices.filter((notice) => !notice.read).map((notice) => notice.key);
        for (const tag of unread) seen = await push({ ...ask, tag });
        check(seen.length === unread.length, "one notification per unread notice: " + seen.length + " of " + unread.length);
        // The read mark asks the worker to close the notice's tag (one lina-close message).
        const marked = await watched.settled();
        await bell(tab).click();
        await tab.getByRole("dialog", { name: "알림" }).locator("a[href]").filter({ has: tab.locator(".notice-dot.is-unread") }).first().click();
        await tab.waitForFunction((count) => window.__linaScene.board.notices.filter((notice) => !notice.read).length === count, unread.length - 1, { timeout: 5_000 });
        const left = (await tab.evaluate(() => window.__linaScene)).board.notices.filter((notice) => !notice.read).map((notice) => notice.key).sort();
        await watched.until(marked + 1);
        seen = await watched.read();
        check(JSON.stringify(seen.map((note) => note.tag).sort()) === JSON.stringify(left), "after reading one notice the device shows " + JSON.stringify(seen.map((note) => note.tag)) + ", the unread are " + JSON.stringify(left));
        const overlaps = await watched.overlaps();
        check(!overlaps.length, "a notification read began while a show was pending, which deletes it: " + JSON.stringify(overlaps));
        await cdp.detach();
        await context.close();
        return "show, replace by tag, a second tag, close, an empty close, and the read mark closing it here";
      });
      await step("choosing a notification takes the open window to the item, as the bell does", async () => {
        const { context, tab } = await open({ permissions: ["notifications"] }, "#/todos");
        await tab.reload();
        await tab.waitForFunction(async () => Boolean((await navigator.serviceWorker.getRegistration())?.active), null, { timeout: 15_000 });
        const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker"));
        const watched = await watchWorker(worker);
        const routes = [];
        for (const [kind, target] of [["ask", "T2"], ["reply", "T4"], ["blocked", "k-101"]]) {
          const hash = await chatOf(tab, target);
          // A notification the worker drew, then a click on it; a click sent from a script may not focus, so only the route is read.
          const before = await watched.settled();
          await worker.evaluate(async ({ kind, target }) => {
            await self.registration.showNotification("항목", { tag: kind + ":" + target, body: "", data: { kind, target } });
            const [note] = await self.registration.getNotifications({ tag: kind + ":" + target });
            self.dispatchEvent(new NotificationEvent("notificationclick", { notification: note }));
          }, { kind, target });
          await tab.waitForFunction((hash) => location.hash === hash, hash, { timeout: 5_000 }).catch(() => check(false, kind + " opened " + new URL(tab.url()).hash + ", not " + hash));
          // The opened reply is read-marked, and the worker's close of its tag reads the notifications: the next show waits for it.
          if (kind === "reply") await watched.until(before + 1);
          routes.push(kind + " -> " + hash);
        }
        const overlaps = await watched.overlaps();
        check(!overlaps.length, "a notification read began while a show was pending, which deletes it: " + JSON.stringify(overlaps));
        await context.close();
        return routes.join(", ");
      });
      await step("opening a reply read-marks it once on the synthetic core; a decision, a stopped card or a question does not", async () => {
        const { context, tab } = await open({ permissions: ["notifications"] }, "#/todos");
        await tab.reload();
        await tab.waitForFunction(async () => Boolean((await navigator.serviceWorker.getRegistration())?.active), null, { timeout: 15_000 });
        const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker"));
        const watched = await watchWorker(worker);
        // A successful read mark is what asks this device to close the tag; the synthetic core accepted the key.
        await worker.evaluate(() => {
          self.__closes = [];
          self.addEventListener("message", (event) => {
            if (event.data && event.data.type === "lina-close") self.__closes.push(event.data);
          });
        });
        const click = async (kind, target, tag) => {
          await worker.evaluate(
            async ({ kind, target, tag }) => {
              await self.registration.showNotification("항목", { tag, body: "", data: { kind, target } });
              const [note] = await self.registration.getNotifications({ tag });
              self.dispatchEvent(new NotificationEvent("notificationclick", { notification: note }));
            },
            { kind, target, tag },
          );
        };
        const closes = () => worker.evaluate(() => self.__closes);
        const before = await watched.settled();
        await click("reply", "T4", "reply:T4:n1");
        const replyChat = await chatOf(tab, "T4");
        await tab.waitForFunction((hash) => location.hash === hash, replyChat, { timeout: 5_000 }).catch(() => check(false, "the reply opened " + new URL(tab.url()).hash));
        // The read mark's close settled in the worker before the next show (its read would delete a pending one).
        await watched.until(before + 1).catch((error) => check(false, "the reply's read mark sent no close: " + error.message));
        let seen = await closes();
        check(seen.length === 1 && JSON.stringify(seen[0].tags) === JSON.stringify(["reply:T4:n1"]), "the reply's read mark closed " + JSON.stringify(seen));
        for (const [kind, target, tag] of [
          ["ask", "T2", "ask:T2:1"],
          ["blocked", "k-101", "blocked:k-101"],
          ["question", "k-102", "question:k-102:7"],
        ]) {
          const hash = await chatOf(tab, target);
          await click(kind, target, tag);
          await tab.waitForFunction((hash) => location.hash === hash, hash, { timeout: 5_000 }).catch(() => check(false, kind + " opened " + new URL(tab.url()).hash));
        }
        await tab.waitForTimeout(1000);
        seen = await closes();
        check(seen.length === 1 && JSON.stringify(seen[0].tags) === JSON.stringify(["reply:T4:n1"]), "a decision, a stopped card or a question read-marked " + JSON.stringify(seen));
        const overlaps = await watched.overlaps();
        check(!overlaps.length, "a notification read began while a show was pending, which deletes it: " + JSON.stringify(overlaps));
        await context.close();
        return "reply:T4:n1 read once; ask, blocked and question sent nothing";
      });
    } finally {
      await full.close();
    }
    await step("on this page (the drive's own browser) the bell carries the row", async () => {
      await openApp(page, "#/todos", "&push=off");
      const seen = await readRow(page);
      check(seen.state === "off", "the row is " + JSON.stringify(seen));
      return "row " + seen.state + "; state shots in " + path.relative(repo, shots);
    });
  },

  "talk-tab": async (page, step) => {
    const wide = page.viewportSize().width >= 900;
    const box = () => page.getByTestId("agent-talk");
    const agentsList = page.getByRole("list", { name: "에이전트", exact: true });
    await step("open the full app without a hash: the chat list shows, and on a wide window the first agent's chat beside it", async () => {
      await openApp(page, "");
      await agentsList.getByRole("link").first().waitFor({ state: "visible" });
      check((await agentsList.getByRole("link").count()) === 3, "agents listed: " + (await agentsList.getByRole("link").count()));
      if (wide) await box().waitFor({ state: "visible", timeout: 5_000 });
      else check((await box().count()) === 0, "a phone's first screen draws a chat");
      return `${new URL(page.url()).search}; ${await agentsList.getByRole("link").count()} agents; ${wide ? "chat open" : "no chat"}`;
    });
    await step("open an agent: the sidebar stays closed", async () => {
      await openApp(page, "", "&todos=delegated");
      await agentsList.locator('a[href="#/talk/ag-4"]').click();
      await box().waitFor({ state: "visible" });
      check((await page.getByTestId("agent-card").count()) === 0, "the work panel is beside the chat");
      check((await page.getByTestId("side-panel").count()) === 0, "a sidebar is open with nothing opened");
      return "ag-4, no work panel, no sidebar";
    });
    await step("the chat list: the agents by newest message, each with its first line, its running mark and its wait dot", async () => {
      await openApp(page, "#/talk");
      const rows = page.locator("[data-testid^=nav-talk-]");
      await rows.first().waitFor();
      check((await rows.count()) === 3, "the agents listed: " + (await rows.count()));
      const row = (index) => page.getByTestId("nav-talk-" + index);
      await row(0).getByTestId("talk-preview").waitFor({ timeout: 5_000 });
      const first = await text(row(0).getByTestId("talk-preview"));
      check(first === "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", "the first row reads " + first);
      check((await row(1).getByTestId("talk-preview").count()) === 0, "a row with no message draws a second line");
      const previews = [first, ""];
      // A row is the name, a mark while one of its goals runs, a dot when that agent waits, and one line. No count sits on the name (lina-app#339).
      const running = [];
      const waits = [];
      const widths = [];
      for (let index = 0; index < 3; index += 1) {
        const one = rows.nth(index);
        check((await one.locator(".count").count()) === 0, "row " + index + " shows a bare number");
        check((await one.getByTestId("talk-stopped").count()) === 0, "row " + index + " shows a stopped count");
        const name = await one.locator("a").getAttribute("aria-label");
        const shown = (await one.getByTestId("talk-name-line").locator(".one-line").innerText()).trim();
        check(name === shown && !/진행 중|중단됨/.test(name), "row " + index + " is named " + name);
        check((await one.getByTestId("talk-wait").count()) === 1, "row " + index + " has no wait mark");
        running.push(await one.getByTestId("talk-running").count());
        waits.push(shown);
        const preview = one.getByTestId("talk-preview");
        if (await preview.count()) widths.push(Math.round((await preview.boundingBox()).width));
      }
      check(JSON.stringify(running) === JSON.stringify([1, 0, 1]), "the running marks read " + JSON.stringify(running));
      check(widths.length > 0 && Math.max(...widths) - Math.min(...widths) <= 1, "the last messages' widths differ: " + JSON.stringify(widths));
      // The sidebar carries no build string (lina-app#207).
      check(!(await page.getByTestId("sidebar").innerText()).includes(packageVersion()), "the sidebar shows the build string");
      return "3 agents; " + previews.join(" / ") + "; " + waits.join(", ") + "; running " + JSON.stringify(running);
    });
    await step("choose the first agent: its earlier turns, its mark and name once in the bar, no help line, no work panel", async () => {
      await page.locator("[data-testid=nav-talk-0] a").click();
      await settled(page);
      await box().getByTestId("talk-mine").first().waitFor({ timeout: 10_000 });
      const mine = await box().getByTestId("talk-mine").allInnerTexts();
      check(JSON.stringify(mine) === JSON.stringify(["어디까지 왔어요?"]), "the earlier turns read " + JSON.stringify(mine));
      // lina-app#191: the agent's mark and name are the screen's one title, in the bar, and the window repeats neither.
      const titles = page.getByTestId("screen-title");
      check((await titles.count()) === 1, "screen titles: " + (await titles.count()));
      const name = await text(titles);
      check((await page.locator(wide ? ".toolbar" : ".navbar").locator(".talk-head > .mark").count()) === 1, "the bar's title has no agent mark");
      check((await box().getByTestId("agent-talk-name").count()) === 0 && (await page.getByTestId("agent-talk-name").count()) === 1, "the name " + name + " is not once, in the bar");
      check(!(await page.locator("body").innerText()).includes("메신저 대화와 따로 남음"), "the help line still shows");
      check((await page.getByTestId("agent-card").count()) === 0, "the work panel is open");
      check((await page.getByTestId("card-pane").count()) === 0, "the right column is open");
      return new URL(page.url()).hash;
    });
    await step("send: the message on the right, the reply streams in on the left and stays", async () => {
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill("오늘 어디까지 했어요?");
      await field.press("Enter");
      await box().getByTestId("talk-live").waitFor({ timeout: 5_000 });
      await box().getByTestId("talk-reply").last().filter({ hasText: "알려 드릴게요." }).waitFor({ timeout: 10_000 });
      // The last piece of the reply draws before the turn ends: the dots go with its end, so wait for that, bounded.
      await box().getByTestId("talk-live").waitFor({ state: "detached", timeout: 3_000 }).catch(() => check(false, "the live dot stayed"));
      await turnOver(page);
      check((await field.inputValue()) === "", "the field kept " + (await field.inputValue()));
      return "reply: " + (await box().getByTestId("talk-reply").last().locator(".talk-bubble").innerText());
    });
    await step("a chat's look: a date between days, one mark and name per group of the agent's, and nothing beside 보내기 on an empty field", async () => {
      const days = await box().getByTestId("talk-day").allInnerTexts();
      check(JSON.stringify(days) === JSON.stringify(["어제", "오늘"]), "the dates read " + JSON.stringify(days));
      const groups = await box()
        .getByTestId("talk-group")
        .evaluateAll((all) => all.map((group) => ({ agent: group.classList.contains("is-agent"), marks: group.querySelectorAll(".mark").length, names: group.querySelectorAll("[data-testid=talk-name]").length, times: group.querySelectorAll("[data-testid=talk-time]").length })));
      check(groups.every((group) => group.times === 1 && group.marks === (group.agent ? 1 : 0) && group.names === (group.agent ? 1 : 0)), "the groups read " + JSON.stringify(groups));
      const turns = await box().locator(".agent-talk-turns").innerText();
      for (const word of ["글 입력 대기", "보내는 중", "답하는 중"]) check(!turns.includes(word), "the window reads " + word);
      const send = box().getByRole("button", { name: "보내기", exact: true });
      check((await send.innerText()).trim() === "" && (await send.isDisabled()), "보내기 is not a dim icon on an empty field");
      // An empty field says nothing beside 보내기 (lina-app#200), and with no turn going the line above it is no turn's.
      check((await box().getByTestId("send-why").count()) === 0, "a line is drawn beside 보내기");
      check(!/^(보내는 중|답하는 중)/.test(await text(box().getByTestId("doing-line"))), "a turn's word stays with no turn going");
      return groups.length + " groups under " + days.join(", ");
    });
    await step("Shift+Enter breaks a line and the field grows up to about 5 lines, then scrolls; Enter sends", async () => {
      const field = box().getByRole("textbox", { name: "메시지" });
      const one = (await field.boundingBox()).height;
      await field.fill("첫 줄");
      for (const line of ["둘째 줄", "셋째 줄"]) {
        await field.press("Shift+Enter");
        await field.pressSequentially(line);
      }
      const three = (await field.boundingBox()).height;
      check((await field.inputValue()) === "첫 줄\n둘째 줄\n셋째 줄", "the field holds " + JSON.stringify(await field.inputValue()));
      check(three > one + 20, "the field did not grow: " + one + " -> " + three + " px");
      for (const line of ["넷째 줄", "다섯째 줄", "여섯째 줄", "일곱째 줄", "여덟째 줄"]) {
        await field.press("Shift+Enter");
        await field.pressSequentially(line);
      }
      const eight = await field.evaluate((element) => ({ height: element.getBoundingClientRect().height, scroll: element.scrollHeight, client: element.clientHeight }));
      check(eight.height < (three / 3) * 6.5 && eight.scroll > eight.client, "8 lines: " + JSON.stringify(eight));
      await field.press("Enter");
      await box().getByTestId("talk-reply").nth(2).filter({ hasText: "알려 드릴게요." }).waitFor({ timeout: 10_000 });
      // The turn ends after its last piece draws; the next step's send is refused until it does.
      await box().getByTestId("talk-live").waitFor({ state: "detached", timeout: 3_000 }).catch(() => check(false, "the live dot stayed after the reply"));
      await turnOver(page);
      const after = (await field.boundingBox()).height;
      check(Math.abs(after - one) < 2, "the empty field is " + after + " px, not " + one);
      return Math.round(one) + " -> " + Math.round(three) + " -> " + Math.round(eight.height) + " px; sent, back to " + Math.round(after);
    });
    await step("read up while a reply streams: the window stays put, 맨 아래로 shows and returns to the bottom", async () => {
      const size = page.viewportSize();
      await page.setViewportSize({ width: size.width, height: 480 });
      const scroller = wide ? box().locator(".agent-talk-turns") : page.locator(".phone-main");
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill("하나 더 알려 주세요");
      await field.press("Enter");
      await box().getByTestId("talk-live").waitFor({ timeout: 5_000 });
      const gap = () => scroller.evaluate((element) => Math.round(element.scrollHeight - element.scrollTop - element.clientHeight));
      check((await gap()) <= 48, "the sent message did not go to the bottom: " + (await gap()) + " px from it");
      await scroller.evaluate((element) => element.scrollTo(0, 0));
      const jump = box().getByTestId("talk-jump");
      await jump.waitFor({ timeout: 3_000 });
      await box().getByTestId("talk-reply").last().filter({ hasText: "알려 드릴게요." }).waitFor({ timeout: 10_000 });
      const top = await scroller.evaluate((element) => element.scrollTop);
      check(top === 0, "the reply pulled the window to " + top);
      const label = await jump.getAttribute("aria-label");
      await jump.click();
      await jump.waitFor({ state: "detached", timeout: 3_000 });
      check((await gap()) <= 48, "맨 아래로 left the window " + (await gap()) + " px from the bottom");
      await page.setViewportSize(size);
      return label + " -> at the bottom";
    });
    await step("a goal opened in 대화 is the agent's sidebar beside or over the window, and closing it returns to the plain conversation", async () => {
      const talk = new URL(page.url()).hash.split("?")[0].split("/").slice(0, 3).join("/");
      await openApp(page, talk + "/items/G1");
      const panel = page.getByTestId("side-panel");
      await panel.locator("article.detail .detail-title").filter({ hasText: "릴리스 노트 정리" }).waitFor({ timeout: 5_000 });
      const hash = new URL(page.url()).hash;
      check(hash === talk + "/items/G1", "the goal opened at " + hash);
      check((await box().isVisible()) && (await panel.getByTestId("side-back").count()) === 1, "the chat is hidden or the sidebar has no back");
      await panel.getByTestId("side-close").click();
      await panel.waitFor({ state: "detached", timeout: 5_000 });
      check(new URL(page.url()).hash === talk && (await box().isVisible()), "closing went to " + new URL(page.url()).hash);
      return hash + " -> " + talk;
    });
    if (!wide) {
      await step("phone: the field and 보내기 are 44 px tall, back is an icon named 뒤로, and the head stays in the bar while the window scrolls", async () => {
        const heights = await box().locator(".agent-talk-form textarea, .agent-talk-form button").evaluateAll((items) => items.map((item) => Math.round(item.getBoundingClientRect().height)));
        check(heights.every((height) => height >= 44), "heights " + heights.join(", "));
        const back = page.getByTestId("chat-back");
        check((await text(back)) === "" && (await back.getAttribute("aria-label")) === "뒤로", "back reads " + JSON.stringify(await text(back)) + " named " + (await back.getAttribute("aria-label")));
        const edge = await page.locator(".navbar").evaluate((bar) => getComputedStyle(bar).borderBottomStyle);
        check(edge === "solid", "the bar has no edge over the window: " + edge);
        const title = page.locator(".navbar").getByTestId("screen-title");
        const before = await title.boundingBox();
        // A scroll moves layout at once; the box read after it is the scrolled one.
        await page.locator(".phone-main").evaluate((main) => (main.scrollTop = 0));
        const after = await title.boundingBox();
        check(before && after && Math.round(before.y) === Math.round(after.y) && (await title.isVisible()), "the head moved with the window: " + JSON.stringify([before, after]));
        return heights.join(", ") + " px; head at y " + Math.round(after.y);
      });
      await step("phone: a conversation three screens long keeps the bar in place and draws no work panel", async () => {
        // Its own context with the service worker blocked: the app's worker passes reads past page.route.
        const context = await touchContext(page, { serviceWorkers: "block", storageState: keptTokenAt(page) });
        try {
          const own = await context.newPage();
          const { turns } = await serveScene(own);
          await own.goto("/app/#/talk/ag-1");
          await own.getByTestId("talk-reply").nth(turns - 1).waitFor({ timeout: 10_000 });
          check((await own.getByTestId("agent-card").count()) === 0, "the work panel is on the phone");
          const main = own.locator(".phone-main");
          const size = await main.evaluate((element) => ({ scroll: element.scrollHeight, client: element.clientHeight }));
          check(size.scroll >= 3 * size.client, "the conversation is " + size.scroll + " px in a " + size.client + " px window, under three screens");
          const head = () =>
            own.evaluate(() => {
              const bar = document.querySelector(".navbar").getBoundingClientRect();
              return { top: Math.round(bar.top), title: Boolean(document.querySelector(".navbar [data-testid=screen-title]")) };
            });
          const seen = {};
          await own.waitForFunction(() => {
            const element = document.querySelector(".phone-main");
            return element.scrollHeight - element.scrollTop - element.clientHeight < 2;
          });
          seen.end = await head();
          for (const [name, share] of [
            ["middle", 0.5],
            ["top", 0],
          ]) {
            await main.evaluate((element, at) => element.scrollTo(0, (element.scrollHeight - element.clientHeight) * at), share);
            seen[name] = await head();
          }
          for (const [name, look] of Object.entries(seen)) check(look.title && look.top === seen.end.top, "at the " + name + " the bar reads " + JSON.stringify(look));
          return turns + " replies, " + size.scroll + "/" + size.client + " px; bar stays";
        } finally {
          await context.close();
        }
      });
    }
    await step("pictures: an agent with avatar: true draws its picture in the bar; a picture that fails leaves the letter circle at the same size", async () => {
      // The synthetic scene's first agent has avatar: true; the core's route (lina#738) is served here, then made to fail.
      // Its own context with the service worker blocked: the app's worker passes reads past page.route.
      const context = await touchContext(page, { serviceWorkers: "block", storageState: keptTokenAt(page) });
      try {
        const own = await context.newPage();
        await serveScene(own, {}, (source) => {
          source.scene.agents.agents[0].avatar = true;
        });
        let answer = "picture";
        const picture = '<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="#7c4dff"/></svg>';
        await own.route("**/api/lina/agents/*/avatar", (route) =>
          answer === "picture" && route.request().url().includes("/agents/ag-1/") ? route.fulfill({ status: 200, contentType: "image/svg+xml", body: picture }) : route.fulfill({ status: 404, contentType: "application/json", body: '{"error":"not_found"}' }),
        );
        const mark = own.locator(wide ? ".toolbar" : ".navbar").locator(".talk-head > .mark");
        await own.goto("/app/#/talk/ag-1");
        await own.waitForFunction(() => document.querySelector(".talk-head > .mark img")?.naturalWidth > 0, null, { timeout: 5_000 });
        const shown = await mark.boundingBox();
        answer = "missing";
        await own.goto("about:blank");
        await own.goto("/app/#/talk/ag-1");
        await mark.waitFor();
        await own.waitForFunction(() => !document.querySelector(".talk-head > .mark img"), null, { timeout: 5_000 });
        const fallback = await mark.boundingBox();
        const letter = await text(mark);
        check(letter.length === 1, "the fallback circle reads " + JSON.stringify(letter));
        check(Math.round(shown.width) === Math.round(fallback.width) && Math.round(shown.height) === Math.round(fallback.height), "the mark changed size: " + JSON.stringify([shown, fallback]));
        await own.goto("about:blank");
        await own.goto("/app/#/talk/ag-2");
        await mark.waitFor();
        check((await mark.locator("img").count()) === 0, "an agent with no picture asked for one");
        return "picture " + Math.round(shown.width) + " px, fallback " + JSON.stringify(letter) + " " + Math.round(fallback.width) + " px";
      } finally {
        await context.close();
      }
    });
    await step("between turns one line above the field names an open goal, with 외 N개 for more, and opens the activity; no to-do strip (lina-app#467, #514)", async () => {
      const line = box().locator(".agent-talk-form > button[data-testid=doing-line]");
      const seen = [];
      for (const [agent, title, more] of [
        ["ag-1", "릴리스 노트 정리", ""],
        ["ag-3", "백업 주기 점검", "외 2개"],
      ]) {
        await openApp(page, "#/talk/" + agent);
        await line.waitFor();
        check((await page.locator("[data-testid=pinned-bar], .talk-strip").count()) === 0, agent + " draws a to-do strip");
        const read = { title: await text(line.locator(".doing-title")), status: await text(line.locator(".doing-status")), more: (await line.locator(".doing-more").allInnerTexts()).join("").trim() };
        check(read.title === title && read.status !== "" && read.more === more, agent + "'s line reads " + JSON.stringify(read));
        // Above the field, and under the turns: it takes its own room in the bar and covers no message.
        const edges = await box().evaluate((talk) => {
          const at = (selector) => talk.querySelector(selector).getBoundingClientRect();
          return { turns: at(".agent-talk-turns").bottom, top: at("[data-testid=doing-line]").top, bottom: at("[data-testid=doing-line]").bottom, field: at(".agent-talk-form textarea").top };
        });
        check(edges.top >= edges.turns - 1 && edges.bottom <= edges.field + 1, agent + "'s line is not between the turns and the field: " + JSON.stringify(edges));
        seen.push([read.title, read.status, read.more].filter(Boolean).join(" "));
      }
      await line.click();
      const activity = page.getByTestId("side-panel");
      await activity.getByTestId("side-title").filter({ hasText: "활동" }).waitFor({ timeout: 5_000 });
      await activity.getByTestId("side-goal").filter({ hasText: "백업 주기 점검" }).waitFor();
      await openApp(page, "#/talk/ag-4", "&todos=delegated");
      await box().getByRole("textbox", { name: "메시지" }).waitFor();
      check((await box().getByTestId("doing-line").count()) === 0, "an agent with no open goal draws a line");
      return seen.join(" / ") + "; ag-4 has no line";
    });
    // lina-app#213: every text on the first screens of the three tabs, against what it is drawn on, from computed styles.
    await step("every text on the chat list's, the to-do list's and the settings' first screens reaches 4.5:1 (3:1 large), light and dark", async () => {
      const seen = [];
      for (const colorScheme of ["light", "dark"]) {
        await page.emulateMedia({ colorScheme });
        for (const [hash, drawn] of [["#/talk", "talk-preview"], ["#/todos", "todo-row"], ["#/settings", "row"]]) {
          await openApp(page, hash);
          await page.getByTestId(drawn).first().waitFor();
          // The current row's fill fades in (--motion): read the colours it settles on. The running mark's loop never ends.
          await page.evaluate(() => Promise.all(document.getAnimations().filter((animation) => animation.effect?.getComputedTiming().endTime !== Infinity).map((animation) => animation.finished.catch(() => undefined))));
          const nodes = await page.evaluate(readTextLayers);
          const failing = failingPairs(nodes).filter((pair) => !OPEN_CONTRAST.has(`${pair.text} on ${pair.surface}`));
          check(nodes.length > 10 && failing.length === 0, `${colorScheme} ${hash}, ${nodes.length} texts: ` + failing.map((pair) => `${pair.where} ${pair.text} on ${pair.surface} ${pair.ratio}:1 < ${pair.needs}:1`).join("; "));
          seen.push(`${colorScheme} ${hash} ${nodes.length}`);
        }
      }
      await page.emulateMedia({ colorScheme: "light" });
      return seen.join(", ") + " texts, none under but the open pairs";
    });
    await turnControls(page, step, { hash: "#/talk/ag-1", testid: "agent-talk", earlier: ["어디까지 왔어요?"], liveReplies: 2 });
  },

  // lina-app#293: an item's card in the chat, on the synthetic cards (`&cards=demo`): its row and marks, the ring, the
  // checkbox's pause, a question's tiles, the rest control, a typed answer, the folded line, the file strip and the
  // report row. The writes are read back from the record (window.__linaScene).
  "item-card": async (page, step) => {
    const card = (id) => page.locator(`[data-testid=item-card][data-item="${id}"]`);
    const row = (id) => page.evaluate((id) => window.__linaScene.rows.find((each) => each.id === id), id);
    const open = async () => {
      await openApp(page, "#/talk/ag-1", "&cards=demo");
      await card("c-ask-3").waitFor({ timeout: 10_000 });
    };
    const folded = async (id) => {
      await card(id).getByRole("group").waitFor({ state: "detached", timeout: 10_000 });
      return card(id).evaluate((element) => ({ folded: element.classList.contains("is-folded"), text: element.innerText.replace(/\s+/g, " ").trim(), size: getComputedStyle(element.querySelector(".item-card-title")).fontSize, check: element.querySelector(".item-card-mark").classList.contains("is-done") }));
    };
    await step("open the first agent's window on the cards: the row's frame, title and status line", async () => {
      await open();
      const look = await card("c-todo").evaluate((element) => {
        const style = (node) => getComputedStyle(node);
        const rowNode = element.querySelector(".item-card-row");
        const title = element.querySelector(".item-card-title");
        const status = element.querySelector(".item-card-status");
        const face = status.firstElementChild.getBoundingClientRect();
        const column = element.closest("[data-testid=agent-talk] .talk").getBoundingClientRect().width;
        return {
          width: Math.round(element.getBoundingClientRect().width), column: Math.round(column), border: `${style(element).borderTopWidth} ${style(element).borderTopStyle}`, radius: style(element).borderTopLeftRadius,
          padding: `${style(rowNode).paddingTop} ${style(rowNode).paddingLeft}`, gap: Math.round(title.getBoundingClientRect().left - element.querySelector(".item-card-mark").getBoundingClientRect().right),
          title: `${style(title).fontSize} ${style(title).fontWeight}`, status: style(status).fontSize, face: `${Math.round(face.width)}x${Math.round(face.height)}`, faceFirst: status.firstElementChild.classList.contains("mark"),
        };
      });
      check(look.width === Math.min(460, look.column) && look.border === "1px solid" && look.radius === "7px", `the card is ${look.width} px in a ${look.column} px column, ${look.border}, ${look.radius}`);
      check(look.padding === "13px 14px" && look.gap === 12 && look.title === "17px 600" && look.status === "14px" && look.face === "18x18" && look.faceFirst, "the row reads " + JSON.stringify(look));
      return JSON.stringify(look);
    });
    await step("read the marks: checkbox, question's circle, rings, done check; no chevron, count or time on a face", async () => {
      const marks = await page.evaluate(() => {
        const of = (id) => document.querySelector(`[data-testid=item-card][data-item="${id}"]`);
        const box = (node) => node.getBoundingClientRect();
        const style = (node) => getComputedStyle(node);
        const checkbox = of("c-todo").querySelector(".item-card-mark");
        const question = of("c-ask-1").querySelector(".item-card-mark");
        const ring = (id) => {
          const svg = of(id).querySelector(".item-card-ring");
          const fill = svg.querySelector(".item-card-ring-fill");
          return { size: `${Math.round(box(svg).width)}x${Math.round(box(svg).height)}`, part: fill ? Number(fill.getAttribute("stroke-dasharray").split(" ")[0]) : 0, stroke: fill ? style(fill).strokeWidth : style(svg.querySelector(".item-card-ring-track")).strokeWidth, colour: fill ? style(fill).stroke : null };
        };
        const faces = [...document.querySelectorAll("[data-testid=agent-talk] .talk-card")].map((node) => node.innerText.replace(/\s+/g, " ").trim());
        return {
          checkbox: { tag: checkbox.tagName, size: `${Math.round(box(checkbox).width)}x${Math.round(box(checkbox).height)}`, border: `${style(checkbox).borderTopWidth} ${style(checkbox).borderTopStyle}`, radius: style(checkbox).borderTopLeftRadius },
          question: { tag: question.tagName, size: `${Math.round(box(question).width)}x${Math.round(box(question).height)}`, border: `${style(question).borderTopWidth} ${style(question).borderTopStyle}`, focusable: question.tabIndex >= 0 },
          agentColour: style(document.querySelector("[data-testid=agent-talk] .item-card-status .mark")).backgroundColor,
          G6: ring("G6"), G7: ring("G7"), G8: ring("G8"),
          G8status: of("G8").querySelector(".item-card-status > .one-line").innerText.trim(),
          G9: { check: of("G9").querySelector(".item-card-mark").classList.contains("is-done"), size: Math.round(box(of("G9").querySelector(".item-card-mark")).width), struck: style(of("G9").querySelector(".item-card-title")).textDecorationLine, file: of("G9").querySelector(".item-card-file")?.innerText.trim(), divider: `${style(of("G9").querySelector(".item-card-file")).borderTopWidth} ${style(of("G9").querySelector(".item-card-file")).borderTopStyle}` },
          goalFaces: ["G6", "G7", "G8", "G9"].map((id) => of(id).innerText.replace(/\s+/g, " ").trim()),
          chevrons: document.querySelectorAll("[data-testid=agent-talk] .talk-card .disclosure, [data-testid=agent-talk] .talk-card svg.chevron").length,
          timed: faces.filter((face) => /\d+\s*(초|분|시간|일)\s*전|방금|업데이트|소요/.test(face)),
        };
      });
      check(marks.checkbox.tag === "BUTTON" && marks.checkbox.size === "26x26" && marks.checkbox.border === "2px solid" && marks.checkbox.radius === "50%", "the checkbox is " + JSON.stringify(marks.checkbox));
      check(marks.question.tag !== "BUTTON" && marks.question.size === "26x26" && marks.question.border === "2px dashed" && !marks.question.focusable, "the question's mark is " + JSON.stringify(marks.question));
      check(marks.G6.size === "28x28" && marks.G6.part === 0 && marks.G6.stroke === "4px", "the goal before its plan has the ring " + JSON.stringify(marks.G6));
      check(Math.abs(marks.G7.part - 1 / 3) < 0.01 && marks.G7.stroke === "4px" && marks.G7.colour === marks.agentColour, `the planned goal's ring is ${JSON.stringify(marks.G7)}, the agent's colour ${marks.agentColour}`);
      check(Math.abs(marks.G8.part - 1 / 3) < 0.01 && marks.G8status.startsWith("문제 생김 · "), `the stuck goal keeps its ring ${JSON.stringify(marks.G8)} and reads "${marks.G8status}"`);
      check(marks.G9.check && marks.G9.size === 26 && marks.G9.struck === "line-through" && marks.G9.file === "이사 체크리스트.pdf" && marks.G9.divider === "1px solid", "the done goal is " + JSON.stringify(marks.G9));
      check(marks.goalFaces.every((face) => !/\d/.test(face.replace(/\.pdf$/, ""))), "a goal's card shows a number: " + JSON.stringify(marks.goalFaces));
      check(marks.chevrons === 0 && marks.timed.length === 0, `chevrons ${marks.chevrons}; faces with a time: ${JSON.stringify(marks.timed)}`);
      return JSON.stringify(marks);
    });
    await step("read the questions: tiles, the recommended one first and filled, pictures two in a row, the rest control", async () => {
      const asks = await page.evaluate(() => {
        const of = (id) => document.querySelector(`[data-testid=item-card][data-item="${id}"]`);
        const style = (node) => getComputedStyle(node);
        const tiles = (id) => [...of(id).querySelectorAll(".item-card-tile")];
        const filled = (node) => style(node).backgroundColor !== style(of("c-ask-3").querySelector(".item-card-tile")).backgroundColor;
        const text = tiles("c-ask-1").map((node) => node.getBoundingClientRect());
        const pictures = tiles("c-ask-2").map((node) => node.getBoundingClientRect());
        const images = [...of("c-ask-2").querySelectorAll(".item-card-tile img")].map((node) => node.getBoundingClientRect());
        const title = of("c-ask-1").querySelector(".item-card-title");
        return {
          text: tiles("c-ask-1").map((node) => node.innerText.trim() + (filled(node) ? "*" : "")), radius: style(tiles("c-ask-1")[0]).borderTopLeftRadius,
          textGap: Math.round(text[1].top - text[0].bottom), onePerLine: text.every((each, index) => index === 0 || each.top >= text[index - 1].bottom),
          pictures: tiles("c-ask-2").map((node) => node.innerText.trim() + (filled(node) ? "*" : "")), pictureRow: Math.round(pictures[0].top) === Math.round(pictures[1].top), pictureGap: Math.round(pictures[1].left - pictures[0].right),
          pictureAbove: images.every((image, index) => image.bottom <= tiles("c-ask-2")[index].querySelector("span").getBoundingClientRect().top + 1), ratios: images.map((image) => Number((image.width / image.height).toFixed(2))),
          plain: tiles("c-ask-3").map((node) => node.innerText.trim() + (filled(node) ? "*" : "")),
          rest: ["c-ask-1", "c-ask-2", "c-ask-3"].filter((id) => [...of(id).querySelectorAll("button")].some((node) => node.innerText.trim() === "나머지는 추천대로")),
          status: ["c-todo", "c-ask-1", "c-ask-3"].map((id) => of(id).querySelector(".item-card-status > .one-line").innerText.trim()),
          titleCut: title.scrollHeight > title.clientHeight + 1 || style(title).whiteSpace === "nowrap",
          fields: document.querySelectorAll("[data-testid=agent-talk] .talk-card input, [data-testid=agent-talk] .talk-card textarea").length,
        };
      });
      check(JSON.stringify(asks.text) === JSON.stringify(["가족만*", "친구까지", "링크 받은 사람 모두"]) && asks.radius === "7px" && asks.textGap === 10 && asks.onePerLine, "the text tiles read " + JSON.stringify(asks));
      check(asks.pictures[0] === "바다*" && asks.pictures[1] === "산" && asks.pictureRow && asks.pictureGap === 10 && asks.pictureAbove && asks.ratios.every((ratio) => Math.abs(ratio - 4 / 3) < 0.02), "the picture tiles read " + JSON.stringify(asks));
      check(JSON.stringify(asks.plain) === JSON.stringify(["화요일 오전", "목요일 오후"]), "with no recommendation the tiles read " + JSON.stringify(asks.plain));
      check(JSON.stringify(asks.rest) === JSON.stringify(["c-ask-1", "c-ask-2"]), "the rest control sits under " + JSON.stringify(asks.rest));
      check(/^(오늘|\d+월 \d+일) · \S+/.test(asks.status[0]) && asks.status[1] === "가족 사진첩 정리" && asks.status[2] === asks.status[0].split(" · ")[1], "the status lines read " + JSON.stringify(asks.status));
      check(!asks.titleCut && asks.fields === 0, `the question's title is cut: ${asks.titleCut}; answer fields: ${asks.fields}`);
      return JSON.stringify(asks);
    });
    await step("tick the to-do and take it back within the pause: nothing is sent", async () => {
      const box = card("c-todo").getByRole("button", { name: "세탁소 옷 찾기 완료로 표시" });
      await box.click();
      const shown = { pressed: await box.getAttribute("aria-pressed"), struck: await card("c-todo").locator(".item-card-title").evaluate((node) => getComputedStyle(node).textDecorationLine) };
      await page.waitForTimeout(800);
      await box.click();
      await page.waitForTimeout(2_700);
      const record = await row("c-todo");
      check(shown.pressed === "true" && shown.struck === "line-through", "the tick did not show at once: " + JSON.stringify(shown));
      check((await box.getAttribute("aria-pressed")) === "false" && record.state === "waiting" && record.todo.answer === null, `after taking it back: pressed ${await box.getAttribute("aria-pressed")}, record ${record.state}, answer ${record.todo.answer}`);
      return `tick ${JSON.stringify(shown)}, taken back at 0.8 s; 3.5 s later the record is ${record.state}, answer ${record.todo.answer}`;
    });
    await step("tick the to-do and leave it: the answer goes after 2.5 s, the to-do is done and stays done", async () => {
      const node = await card("c-todo").elementHandle();
      await card("c-todo").getByRole("button", { name: "세탁소 옷 찾기 완료로 표시" }).click();
      await page.waitForTimeout(1_800);
      const before = await row("c-todo");
      await page.waitForFunction(() => window.__linaScene.rows.find((each) => each.id === "c-todo").state === "done", null, { timeout: 3_000 });
      const after = await row("c-todo");
      await card("c-todo").locator(".item-card-mark.is-done").waitFor({ timeout: 5_000 });
      const look = await card("c-todo").evaluate((element) => ({ mark: element.querySelector(".item-card-mark").tagName, struck: getComputedStyle(element.querySelector(".item-card-title")).textDecorationLine, controls: element.querySelectorAll(".item-card-row button").length }));
      check(before.state === "waiting" && before.todo.answer === null, `at 1.8 s the record is already ${before.state}`);
      check(after.todo.answer === "" && after.todo.answered_by === "person", "the answer recorded is " + JSON.stringify(after.todo.answer));
      check(look.mark === "SPAN" && look.struck === "line-through" && look.controls === 1 && (await node.evaluate((element) => element.isConnected)), "the done to-do reads " + JSON.stringify(look));
      await page.waitForTimeout(1_000);
      const later = await row("c-todo");
      check(later.state === "done", "the to-do reopened: " + later.state);
      return `at 1.8 s ${before.state}; then ${after.state} with answer ""; the mark a ${look.mark} check, the title struck, the same card in place; a second later still ${later.state}`;
    });
    await step("answer the text question by a tile: it folds in place to one line with the check", async () => {
      await card("c-ask-1").getByRole("button", { name: "친구까지", exact: true }).click();
      const look = await folded("c-ask-1");
      const record = await row("c-ask-1");
      check(record.todo.answer === "친구까지" && look.folded && look.check && look.size === "15px" && look.text === "가족 앨범을 누구까지 볼 수 있게 할까요? · 친구까지", `the record answers ${record.todo.answer}; the card reads ${JSON.stringify(look)}`);
      check((await card("c-ask-2").getByRole("button", { name: "나머지는 추천대로" }).count()) === 0, "the rest control stays with one question left on the goal");
      return `answer ${record.todo.answer}; ${JSON.stringify(look)}`;
    });
    await step("answer the question with no goal by a line typed in the chat", async () => {
      await page.getByRole("textbox", { name: "메시지" }).fill("화요일 오전이 좋아요");
      await page.getByRole("textbox", { name: "메시지" }).press("Enter");
      const look = await folded("c-ask-3");
      const record = await row("c-ask-3");
      check(record.todo.answer === "화요일 오전이 좋아요" && look.folded && look.check, `the record answers ${record.todo.answer}; the card reads ${JSON.stringify(look)}`);
      check((await page.getByTestId("agent-talk").getByTestId("write-error").count()) === 0 && !(await page.getByTestId("agent-talk").innerText()).includes("답을 받지 못함"), "the chat shows an error after the typed answer");
      return `answer ${record.todo.answer}; ${JSON.stringify(look)}`;
    });
    await step("answer the picture question by a tile", async () => {
      await card("c-ask-2").getByRole("button", { name: "산", exact: true }).click();
      const look = await folded("c-ask-2");
      const record = await row("c-ask-2");
      check(record.todo.answer.startsWith("![산](") && look.text.endsWith(" · 산") && look.folded, `the record answers ${record.todo.answer.slice(0, 12)}…; the card reads ${JSON.stringify(look)}`);
      return `answer ${record.todo.answer.slice(0, 12)}…; ${look.text}`;
    });
    await step("tap a goal's title: its detail opens in the agent's sidebar, and the browser's back closes it", async () => {
      await card("G7").getByRole("button", { name: "가족 사진첩 정리" }).click();
      await page.waitForFunction(() => location.hash === "#/talk/ag-1/items/G7");
      await page.getByTestId("side-panel").getByTestId("side-title").filter({ hasText: "목표" }).waitFor();
      await page.goBack();
      await page.getByTestId("side-panel").waitFor({ state: "detached" });
      await card("G9").waitFor();
      return "#/talk/ag-1/items/G7";
    });
    await step("tap the done goal's file strip: the file opens, not the goal's detail", async () => {
      await card("G9").getByRole("button", { name: "이사 체크리스트.pdf" }).click();
      await page.waitForFunction(() => /^#\/talk\/ag-1\/runs\/[^/]+\/%EC%9D%B4%EC%82%AC%20%EC%B2%B4%ED%81%AC%EB%A6%AC%EC%8A%A4%ED%8A%B8\.pdf$/.test(location.hash));
      const opened = await page.evaluate(() => location.hash);
      await page.getByTestId("side-panel").getByTestId("screen-file").getByText("이사 체크리스트.pdf").first().waitFor();
      await page.goBack();
      await card("G9").waitFor();
      return decodeURIComponent(opened);
    });
    await step("read and tap the report row: document mark, conclusion, the agent's action; it opens the report", async () => {
      const report = page.getByTestId("agent-talk").locator(".talk-card").getByTestId("report-card");
      const look = await report.evaluate((element) => ({ tag: element.tagName, title: element.querySelector(".item-card-title").innerText.trim(), status: element.querySelector(".item-card-status").innerText.replace(/\s+/g, " ").trim(), mark: Math.round(element.querySelector(".item-card-mark").getBoundingClientRect().width), face: element.querySelector(".item-card-status").firstElementChild.classList.contains("mark") }));
      check(look.tag === "A" && look.title === "차트, 흐름도, 확인 기록까지" && look.status.endsWith("읽어만 보시면 돼요.") && look.face && look.mark === 26, "the report row reads " + JSON.stringify(look));
      await report.click();
      await page.waitForFunction(() => location.hash === "#/talk/ag-1/reports/rep_5e1f0a7c2b90");
      return JSON.stringify(look);
    });
    await step("on a fresh scene, the rest control answers each open question of the goal with its recommendation", async () => {
      await open();
      await card("c-ask-1").getByRole("button", { name: "나머지는 추천대로" }).click();
      const [one, two] = [await folded("c-ask-1"), await folded("c-ask-2")];
      const [first, second, third] = [await row("c-ask-1"), await row("c-ask-2"), await row("c-ask-3")];
      check(first.todo.answer === "가족만" && second.todo.answer.startsWith("![바다](") && third.state === "waiting" && (await card("c-ask-3").getByRole("group").count()) === 1, `answers ${first.todo.answer}, ${second.todo.answer.slice(0, 12)}…, c-ask-3 ${third.state}`);
      check(one.folded && two.folded && two.text.endsWith(" · 바다"), `the cards read ${one.text} and ${two.text}`);
      return `${one.text} / ${two.text}; c-ask-3 still open`;
    });
  },

  // lina-app#50, #83, #114: the report card in the chat, the inspector beside it or the sheet over it, the reading
  // layout, images, blocks, updates and history, on the synthetic reports (`&reports=demo`).
  async reports(page, step) {
    const wide = page.viewportSize().width >= 900;
    const LONG = "rep_5e1f0a7c2b90";
    const BROKEN = "rep_9c2e7f41d6a3";
    // The report opens in the agent's sidebar: beside the chat on a wide window, a sheet over it on a phone (lina-app#514).
    const viewer = () => page.getByTestId("side-panel");
    const heading = () => viewer().getByRole("heading", { level: 1 });
    await step("open the first agent's window: one card per report, its conclusion and the agent, no body and no time", async () => {
      await openApp(page, "#/talk/ag-1", "&reports=demo");
      const cards = page.getByTestId("agent-talk").getByTestId("report-card");
      await cards.nth(1).waitFor({ timeout: 10_000 });
      // The same row as an item's card (lina-app#293): the summary as the title, the agent's face and name under it.
      const lines = await cards.evaluateAll((nodes) => nodes.map((node) => [node.querySelector(".item-card-title").innerText.trim(), node.querySelector(".item-card-status > .one-line").innerText.trim()].join(" | ")));
      check(lines.length === 2 && lines[0] === "차트, 흐름도, 확인 기록까지 | Pesk" && lines[1] === "백업 세 곳의 상태 | Pesk", "the cards read " + JSON.stringify(lines));
      const words = await page.getByTestId("agent-talk").innerText();
      check(!words.includes("묶음별 변경") && !words.includes("[[report:"), "the chat holds the report's body or its reference line");
      return lines.join(" / ");
    });
    await step(wide ? "tap the card: the report opens beside the chat, which stays usable" : "tap the card: a sheet rises to about half the screen over the chat", async () => {
      await page.getByTestId("report-card").first().click();
      await heading().waitFor({ timeout: 10_000 });
      check((await text(heading())) === "가상 릴리스 변경 정리 · 중간 보고", "the viewer reads " + (await text(heading())));
      if (wide) {
        check(await page.getByRole("textbox", { name: "메시지" }).isVisible(), "the chat's field is hidden");
        // The chat is measured inside its own separator line (lina-app#274: a 360 px pane held 359.5 px of chat).
        const [chat, inspector] = await Promise.all([page.getByTestId("agent-talk").boundingBox(), viewer().boundingBox()]);
        check(chat.width >= 360 && inspector.x >= chat.x + chat.width - 1, "the chat is " + chat.width + " px beside the inspector at " + inspector.x);
        return "chat " + chat.width + " px, inspector " + inspector.width + " px";
      }
      // Measured once the sheet's rise has ended, not part way up.
      await viewer().evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
      const sheet = await viewer().boundingBox();
      check((await viewer().getAttribute("data-height")) === "half" && sheet.y > 300 && sheet.y < 520, "the sheet starts at " + Math.round(sheet.y));
      return "sheet top " + Math.round(sheet.y);
    });
    await step(wide ? "drag the inspector's edge: it widens and the chat keeps its room" : "drag the sheet's bar up: it takes the whole screen", async () => {
      if (wide) {
        const edge = await page.getByTestId("side-resize").boundingBox();
        const before = Number(await page.getByTestId("side-resize").getAttribute("aria-valuenow"));
        await page.mouse.move(edge.x + 4, edge.y + 200);
        await page.mouse.down();
        await page.mouse.move(edge.x - 160, edge.y + 200, { steps: 8 });
        await page.mouse.up();
        const after = Number(await page.getByTestId("side-resize").getAttribute("aria-valuenow"));
        check(after > before + 100, "the width went " + before + " -> " + after);
        // Past its widest (lina-app#274): it stops where the chat keeps 360 px inside its line, and says so.
        const dragged = await page.getByTestId("side-resize").boundingBox();
        await page.mouse.move(dragged.x + 4, edge.y + 200);
        await page.mouse.down();
        await page.mouse.move(edge.x - 900, edge.y + 200, { steps: 8 });
        await page.mouse.up();
        const separator = await page.getByTestId("side-resize").evaluate((element) => ({ now: Number(element.getAttribute("aria-valuenow")), max: Number(element.getAttribute("aria-valuemax")), min: Number(element.getAttribute("aria-valuemin")) }));
        const [chat, drawn] = await Promise.all([page.getByTestId("agent-talk").boundingBox(), viewer().boundingBox()]);
        check(separator.max >= separator.min && separator.now === separator.max && Math.abs(drawn.width - separator.max) < 0.5 && chat.width >= 360, "at its widest " + JSON.stringify(separator) + ", inspector " + drawn.width + " px, chat " + chat.width + " px");
        // Back to where the first drag left it, so the steps after read the width they always have.
        const widestEdge = await page.getByTestId("side-resize").boundingBox();
        await page.mouse.move(widestEdge.x + 4, edge.y + 200);
        await page.mouse.down();
        await page.mouse.move(edge.x - 160, edge.y + 200, { steps: 8 });
        await page.mouse.up();
        const restored = Number(await page.getByTestId("side-resize").getAttribute("aria-valuenow"));
        check(Math.abs(restored - after) <= 1, "back from its widest the width is " + restored + ", not " + after);
        // A window narrowed under it: the inspector gives way so the chat keeps its 360 px, and takes its width back after.
        const size = page.viewportSize();
        await page.setViewportSize({ width: 1100, height: size.height });
        await page.waitForFunction((width) => Number(document.querySelector("[data-testid=side-resize]").getAttribute("aria-valuenow")) < width, restored);
        const narrowed = await page.getByTestId("side-resize").evaluate((element) => ({ now: Number(element.getAttribute("aria-valuenow")), max: Number(element.getAttribute("aria-valuemax")) }));
        const narrowChat = await page.getByTestId("agent-talk").boundingBox();
        check(narrowed.now === narrowed.max && narrowChat.width >= 360, "at 1100 " + JSON.stringify(narrowed) + ", chat " + narrowChat.width + " px");
        // Too narrow for the chat's 360 px, its line and the inspector's 320 px (lina-app#274): at 920 the sidebar is the
        // narrow screen's sheet over a window that stays wide; 닫기 leaves the chat and the kept width as they were; at
        // 930 the inspector stands again at its narrowest.
        const frame = page.getByTestId("side-panel");
        const asSheet = async (at) => {
          await page.waitForFunction(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-form") === "sheet");
          await frame.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
          const look = await page.evaluate(() => ({ frame: document.querySelector("[data-testid=side-panel]")?.getAttribute("data-form"), height: document.querySelector("[data-testid=side-panel]")?.getAttribute("data-height"), inspector: Boolean(document.querySelector("[data-testid=side-resize]")), wide: Boolean(document.querySelector("[data-layout=wide]")), overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth }));
          check(look.frame === "sheet" && look.height === "half" && !look.inspector && look.wide && look.overflow === 0, "at " + at + " " + JSON.stringify(look));
          return look;
        };
        await page.setViewportSize({ width: 920, height: size.height });
        await asSheet(920);
        await frame.getByTestId("side-close").click();
        await frame.waitFor({ state: "detached" });
        const stored = await page.evaluate(() => localStorage.getItem("lina.report.width"));
        check(new URL(page.url()).hash === "#/talk/ag-1" && stored === String(restored), "closed at 920: " + page.url() + ", kept " + stored);
        await page.getByTestId("report-card").first().click();
        await asSheet(920);
        await page.setViewportSize({ width: 930, height: size.height });
        await page.getByTestId("side-resize").waitFor();
        const narrowest = await page.getByTestId("side-resize").evaluate((element) => Number(element.getAttribute("aria-valuenow")));
        const chat921 = await page.getByTestId("agent-talk").boundingBox();
        check(narrowest >= 320 && narrowest <= 340 && chat921.width >= 360 && (await frame.getAttribute("data-form")) === "aside", "at 930 the inspector is " + narrowest + " px, chat " + chat921.width + " px");
        await page.setViewportSize(size);
        await page.waitForFunction((width) => Number(document.querySelector("[data-testid=side-resize]").getAttribute("aria-valuenow")) === width, restored);
        return before + " -> " + after + " px; widest " + separator.max + " px, chat " + chat.width + " px; back to " + restored + "; at 1100 " + narrowed.now + " px, chat " + narrowChat.width + " px; at 920 the sheet, closed and reopened; at 930 the inspector at " + narrowest + " px, chat " + chat921.width + " px";
      }
      const bar = await page.getByTestId("side-grab").boundingBox();
      await page.mouse.move(bar.x + 40, bar.y + bar.height / 2);
      await page.mouse.down();
      await page.mouse.move(bar.x + 40, bar.y - 250, { steps: 8 });
      await page.mouse.up();
      await page.waitForFunction(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-height") === "full");
      return "full";
    });
    await step("tap the wide image: it opens large; next and previous stay inside the report's three images", async () => {
      await viewer().locator(".report-image").first().click();
      const box = page.getByTestId("report-lightbox");
      const count = () => text(box.getByTestId("report-lightbox-count"));
      check((await count()) === "1 / 3", "the lightbox opened at " + (await count()));
      await box.getByRole("button", { name: "다음 그림" }).click();
      await box.getByRole("button", { name: "다음 그림" }).click();
      check((await count()) === "3 / 3" && (await box.getByRole("button", { name: "다음 그림" }).isDisabled()), "next stopped at " + (await count()));
      await box.getByRole("button", { name: "이전 그림" }).click();
      check((await count()) === "2 / 3", "previous went to " + (await count()));
      // It covers the whole window, above the app's bars (lina-app#274).
      const size = page.viewportSize();
      const rect = await box.boundingBox();
      const top = await page.evaluate(() => Boolean(document.elementFromPoint(window.innerWidth / 2, 20)?.closest("[data-testid=report-lightbox]")));
      check(rect.x === 0 && rect.y === 0 && Math.round(rect.width) === size.width && Math.round(rect.height) === size.height && top, "the large image covers " + JSON.stringify(rect) + ", on top " + top);
      await box.getByRole("button", { name: "닫기" }).click();
      const outside = await viewer().getByTestId("report-image-outside").count();
      check(outside === 1, "outside images shown as notes: " + outside);
      return "1/3 -> 3/3 -> 2/3, one outside image refused";
    });
    await step("the agent edits the report: it updates in place with a small mark; its versions open from the viewer", async () => {
      await page.evaluate((id) => window.__linaReportElsewhere.edit(id), LONG);
      await viewer().getByTestId("report-updated").waitFor({ timeout: 10_000 });
      check((await viewer().getByTestId("report").getAttribute("data-version")) === "4", "the viewer shows v" + (await viewer().getByTestId("report").getAttribute("data-version")));
      await viewer().getByTestId("report-history").click();
      const versions = await viewer().getByTestId("report-versions").locator(".report-version-n").allInnerTexts();
      check(JSON.stringify(versions) === JSON.stringify(["v4", "v3", "v2", "v1"]), "the versions read " + JSON.stringify(versions));
      const v1At = await viewer().getByTestId("report-versions").locator(".report-version-at").last().innerText();
      await viewer().getByTestId("report-versions").getByRole("button").last().click();
      await viewer().getByTestId("report-older").waitFor({ timeout: 5_000 });
      const shownAt = await viewer().getByTestId("report-time").getAttribute("title");
      check(shownAt === v1At.trim(), "v1's head reads " + shownAt + ", its version line " + v1At);
      await viewer().getByTestId("report-older").getByRole("button", { name: "최신 보기" }).click();
      await viewer().getByTestId("report-older").waitFor({ state: "detached", timeout: 5_000 });
      return "v4 with the mark; v1 opened and back";
    });
    await step("only the report's images change: the open viewer redraws them at the same version", async () => {
      const first = viewer().locator(".report-body img").first();
      const before = await first.getAttribute("src");
      const version = await viewer().getByTestId("report").getAttribute("data-version");
      await page.evaluate((id) => window.__linaReportElsewhere.images(id), LONG);
      await page.waitForFunction(([selector, old]) => document.querySelector(selector)?.getAttribute("src") !== old, ["[data-testid=side-panel]" + " .report-body img", before], { timeout: 10_000 });
      const after = await first.getAttribute("src");
      check(decodeURIComponent(after ?? "").includes("교체 1"), "the first image is not the replaced one");
      check((await viewer().getByTestId("report").getAttribute("data-version")) === version, "the version moved from " + version);
      return "image redrawn at v" + version;
    });
    await step("맞춤 fits the whole diagram in its box; minus stops at the smallest step", async () => {
      const figure = viewer().locator(".report-diagram");
      await figure.scrollIntoViewIfNeeded();
      await figure.locator(".report-diagram-box svg").waitFor({ timeout: 10_000 });
      await figure.getByRole("button", { name: "맞춤" }).click();
      const fit = await figure.evaluate((element) => {
        const box = element.querySelector(".report-diagram-box").getBoundingClientRect();
        const svg = element.querySelector(".report-diagram-box svg").getBoundingClientRect();
        return { inside: svg.left >= box.left - 0.5 && svg.right <= box.right + 0.5, zoom: element.querySelector("[data-testid=diagram-zoom]").textContent, minus: element.querySelector('button[aria-label="축소"]').disabled };
      });
      check(fit.inside && fit.minus, "at 맞춤 " + JSON.stringify(fit));
      if (!wide) return "맞춤 " + fit.zoom + ", inside its box, minus disabled";
      // The inspector narrowed: 맞춤 is the fit of the box as it is now (lina-app#274).
      await page.getByTestId("side-resize").focus();
      for (let press = 0; press < 4; press += 1) await page.keyboard.press("ArrowRight");
      await figure.getByRole("button", { name: "맞춤" }).click();
      const narrow = await figure.evaluate((element) => {
        const box = element.querySelector(".report-diagram-box").getBoundingClientRect();
        const svg = element.querySelector(".report-diagram-box svg").getBoundingClientRect();
        return { inside: svg.right <= box.right + 0.5 && svg.left >= box.left - 0.5, zoom: element.querySelector("[data-testid=diagram-zoom]").textContent };
      });
      check(narrow.inside && narrow.zoom !== fit.zoom, "at 맞춤 after narrowing " + JSON.stringify(narrow) + ", before " + fit.zoom);
      return "맞춤 " + fit.zoom + " then " + narrow.zoom + " after narrowing, inside its box, minus disabled";
    });
    await step("Escape closes the large image first, then the viewer", async () => {
      await viewer().locator(".report-image").first().click();
      await page.getByTestId("report-lightbox").waitFor();
      await page.keyboard.press("Escape");
      await page.getByTestId("report-lightbox").waitFor({ state: "detached" });
      check(await viewer().isVisible(), "the viewer closed with the large image");
      await page.keyboard.press("Escape");
      await viewer().waitFor({ state: "detached", timeout: 5_000 });
      return "image, then viewer; " + new URL(page.url()).hash;
    });
    await step("open a report whose images sit only inside blocks: each is drawn, none stays loading", async () => {
      await openApp(page, "#/reports/rep_3a7c0e5f9b21", "&reports=demo");
      const view = wide ? page.getByTestId("detail-pane") : page.getByTestId("detail-frame");
      await view.locator(".report-body img").nth(2).waitFor({ state: "attached", timeout: 10_000 });
      const placed = await view.locator(".report-body img").evaluateAll((images) => images.map((image) => (image.closest("details") ? "fold" : image.closest(".report-callout") ? "callout" : image.closest("td") ? "cell" : "body")));
      const loading = await view.getByTestId("report-image-loading").count();
      check(JSON.stringify(placed) === JSON.stringify(["fold", "callout", "cell"]) && loading === 0, "images " + JSON.stringify(placed) + ", loading " + loading);
      const failed = await view.getByTestId("report-image-failed").allInnerTexts();
      check(failed.length === 1 && failed[0].includes("그림을 불러오지 못함"), "the image the core does not give reads " + JSON.stringify(failed));
      return placed.join(", ") + "; one image not given";
    });
    await step("a late first image does not move the large image open on the third", async () => {
      await openApp(page, "#/reports/rep_6c1e8d3f5a27", "&reports=demo");
      const view = wide ? page.getByTestId("detail-pane") : page.getByTestId("detail-frame");
      await view.locator(".report-body img").nth(1).waitFor({ state: "attached", timeout: 10_000 });
      check((await view.getByTestId("report-image-loading").count()) === 1, "the first image is not still loading");
      await view.getByRole("button", { name: "그림 크게 보기: 셋째 그림" }).click();
      const box = page.getByTestId("report-lightbox");
      const read = async () => [await text(box.locator(".report-lightbox-caption")), await text(box.getByTestId("report-lightbox-count"))];
      const before = await read();
      await view.locator(".report-body img").nth(2).waitFor({ state: "attached", timeout: 10_000 });
      const after = await read();
      check(JSON.stringify(before) === JSON.stringify(["셋째 그림", "2 / 2"]) && JSON.stringify(after) === JSON.stringify(["셋째 그림", "3 / 3"]), "the large image read " + JSON.stringify(before) + " then " + JSON.stringify(after));
      await page.keyboard.press("Escape");
      return before.join(" ") + " -> " + after.join(" ");
    });
    await step("a share chart with a negative value is refused with its source; bar and line draw theirs", async () => {
      await openApp(page, "#/reports/rep_7d4b2e9a1c06", "&reports=demo");
      const view = wide ? page.getByTestId("detail-pane") : page.getByTestId("detail-frame");
      await view.getByTestId("report-block-broken").nth(1).waitFor({ timeout: 10_000 });
      const errors = await view.getByTestId("report-block-broken").locator(".report-block-error").allInnerTexts();
      const kinds = await view.locator(".chart").evaluateAll((charts) => charts.map((chart) => chart.getAttribute("data-kind")));
      check(errors.length === 2 && errors.every((line) => line.includes("비율 차트에 음수 값")) && JSON.stringify(kinds) === JSON.stringify(["bar", "line"]), "errors " + JSON.stringify(errors) + ", charts " + JSON.stringify(kinds));
      return errors.join(" | ") + "; drawn " + kinds.join(", ");
    });
    await step("open a report of broken blocks: each shows its source and one error line", async () => {
      await openApp(page, "#/reports/" + BROKEN, "&reports=demo");
      const broken = (wide ? page.getByTestId("detail-pane") : page.getByTestId("detail-frame")).getByTestId("report-block-broken");
      await broken.nth(5).waitFor({ timeout: 10_000 });
      const errors = await broken.locator(".report-block-error").allInnerTexts();
      const sources = await broken.locator("pre").count();
      check(errors.length === 6 && sources === 6, "broken blocks " + errors.length + ", sources " + sources);
      return errors.join(" | ");
    });
  },

  async install(page, step) {
    await step("open the app", async () => {
      await openApp(page, "#/");
      return "opened";
    });
    await step("read the web app manifest", async () => {
      const href = await page.locator('link[rel="manifest"]').getAttribute("href");
      check(href === "/app/manifest.webmanifest", "the page links the manifest at " + href);
      const manifest = await (await page.request.get(href)).json();
      check(manifest.display === "standalone", "manifest display is " + manifest.display);
      for (const icon of manifest.icons) {
        const status = (await page.request.get(new URL(icon.src, "http://x" + href).pathname)).status();
        check(status === 200, "icon " + icon.src + " returned " + status);
      }
      return manifest.name + ", display " + manifest.display + ", " + manifest.icons.length + " icons";
    });
    await step("read the Home Screen icon", async () => {
      const href = await page.locator('link[rel="apple-touch-icon"]').getAttribute("href");
      const status = (await page.request.get(href)).status();
      check(status === 200, "apple-touch-icon returned " + status);
      return href + " 200";
    });
    await step("reload and wait for the service worker", async () => {
      await page.reload();
      await page.waitForFunction(async () => Boolean((await navigator.serviceWorker.getRegistration())?.active), null, { timeout: 15_000 });
      return "service worker active";
    });
  },
};

function featureFiles() {
  return readdirSync(featuresDir)
    .filter((name) => name.endsWith(".md") && name !== "README.md")
    .map((name) => name.slice(0, -3))
    .sort();
}

function mapDrift() {
  const drift = [];
  const files = featureFiles();
  const index = readFileSync(path.join(featuresDir, "README.md"), "utf8");
  const linked = [...index.matchAll(/\]\(\.\/([\w-]+)\.md\)/g)].map((match) => match[1]);
  for (const id of files) {
    if (!linked.includes(id)) drift.push(`${id}.md is not listed in features/README.md`);
    if (!drivers[id]) drift.push(`${id}.md has no driver in scripts/verify.mjs`);
    const body = readFileSync(path.join(featuresDir, `${id}.md`), "utf8");
    const h2s = [...body.matchAll(/^## (.+)$/gm)].map((match) => match[1].trim());
    if (JSON.stringify(h2s) !== JSON.stringify(H2S)) drift.push(`${id}.md sections are [${h2s.join(", ")}], expected [${H2S.join(", ")}]`);
  }
  for (const id of linked) if (!files.includes(id)) drift.push(`features/README.md links ${id}.md, which does not exist`);
  for (const id of Object.keys(drivers)) if (!files.includes(id)) drift.push(`driver ${id} has no feature file`);
  return drift;
}

function map() {
  const drift = mapDrift();
  for (const line of drift) log(`map drift: ${line}`);
  log(drift.length ? `${drift.length} map drift finding(s)` : `map ok: ${featureFiles().join(", ")}`);
  if (drift.length) process.exit(1);
}

async function drive(args) {
  const state = readState();
  const all = args.includes("--all");
  const ids = all ? featureFiles().filter((id) => !Object.hasOwn(SKIPPED, id)) : args.filter((arg) => !arg.startsWith("--"));
  if (all) for (const id of Object.keys(SKIPPED).sort()) log(`skip ${id}: ${SKIPPED[id]}`);
  if (!ids.length) fail("name one or more feature ids, or --all");
  for (const id of ids) if (!drivers[id]) fail(`no driver for feature "${id}"; known: ${Object.keys(drivers).join(", ")}`);

  const chromium = await loadChromium();
  const browser = await chromium.launch();
  const results = [];
  try {
    for (const id of ids) {
      for (const width of WIDTHS) {
        const dir = path.join(evidenceRoot, id);
        mkdirSync(dir, { recursive: true });
        const context = await browser.newContext({ baseURL: state.url, viewport: { width, height: width > 600 ? 800 : 844 }, deviceScaleFactor: 1 });
        const page = await context.newPage();
        const steps = [];
        let defect = null;
        const step = async (action, run) => {
          if (defect) return;
          try {
            steps.push({ action, result: await run(), ok: true });
          } catch (error) {
            defect = `${action}: ${error.message}`;
            steps.push({ action, result: error.message, ok: false });
          }
        };
        await drivers[id](page, step);
        const stem = path.join(dir, `${id}-${width}`);
        await page.screenshot({ path: `${stem}.png`, fullPage: true });
        writeFileSync(`${stem}.aria.yml`, `${await page.locator("body").ariaSnapshot()}\n`);
        const result = { feature: id, width, url: state.url, version: state.version, revision: state.revision, at: new Date().toISOString(), ok: !defect, defect, steps };
        writeFileSync(`${stem}.json`, `${JSON.stringify(result, null, 2)}\n`);
        results.push(result);
        await context.close();
        log(`${defect ? "DEFECT" : "ok"} ${id} @${width}: ${defect ?? `${steps.length} steps`} -> ${path.relative(repo, stem)}.{png,aria.yml,json}`);
      }
    }
  } finally {
    await browser.close();
  }

  const drift = mapDrift();
  for (const line of drift) log(`map drift: ${line}`);
  const defects = results.filter((result) => !result.ok);
  if (process.env.GITHUB_STEP_SUMMARY) {
    const lines = ["## Browser QA (scripted part)", "", `Run ${runId}, ${state.url}, revision ${state.revision}.`, "", "### Defects", ""];
    lines.push(...(defects.length ? defects.map((result) => `- \`${result.feature}\` at ${result.width}: ${result.defect}`) : ["- none"]));
    lines.push("", "### Map drift", "", ...(drift.length ? drift.map((line) => `- ${line}`) : ["- none"]), "");
    lines.push("Confirmed Done when items and suggestions come from the agent's QA run (see .agents/skills/verify-lina-app/SKILL.md).", "");
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, lines.join("\n"));
  }
  if (defects.length) process.exit(1);
}

// Run as a command; imported (a spec reading rowLines), it does nothing.
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [command, ...rest] = process.argv.slice(2);
  const commands = { launch, doctor, drive, map, cleanup };
  if (!commands[command]) fail(`usage: verify.mjs launch [--no-build] | doctor | drive <feature-id>... | drive --all | map | cleanup`);
  await commands[command](rest);
}
