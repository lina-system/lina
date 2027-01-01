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

const skillDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const repo = path.resolve(skillDir, "..", "..", "..");
const featuresDir = path.join(skillDir, "features");
const runId = process.env.VERIFY_RUN_ID || "local";
if (!/^[\w.-]+$/.test(runId)) fail(`VERIFY_RUN_ID must be letters, digits, '.', '_' or '-', got ${runId}`);
const runDir = path.join(repo, "verify-runs", runId);
const statePath = path.join(runDir, "state.json");
const evidenceRoot = path.join(runDir, "evidence");
const viteBin = path.join(repo, "node_modules", "vite", "bin", "vite.js");

// The synthetic scene's first screen (src/fixtures/synthetic.ts): the first agent's chat, four weekday questions and
// the three agents in core order. Doctor compares that screen, so a page showing anything else is not this
// run's instance. The board sidebar's counts are gone (lina-app#302).
const APP_PATH = "/app/?source=synthetic";
// A 10 by 10 picture for the picker.
const PICTURE_PNG = "iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAYAAACNMs+9AAAAGElEQVQYV2NkYPhfz0AEYBxVSF+FABJADveWkH6oAAAAAElFTkSuQmCC";
const FIXTURE = { todos: "4", agents: "Pesk, Mirel, Quenna" };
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
      [process.execPath, [viteBin, "build", "--config", "web/vite.config.ts", "--outDir", distDir, "--emptyOutDir"]],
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
    [viteBin, "preview", "--config", "web/vite.config.ts", "--outDir", distDir, "--host", "127.0.0.1", "--port", String(port), "--strictPort"],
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
    const page = await browser.newPage({ locale: "ko-KR", viewport: { width: 1280, height: 800 } });
    // Probe a weekday. The sample adds a personal to-do to today's count on Sundays.
    await page.clock.setFixedTime(new Date(2026, 11, 16, 12));
    await page.goto(state.url + APP_PATH);
    await page.getByTestId("agent-talk").waitFor({ timeout: 10_000 });
    // The build string is no screen text (lina-app#207): the sidebar carries it as data-version.
    const version = await page.getByTestId("sidebar").first().getAttribute("data-version");
    if (version !== state.version) problems.push(`page shows version ${version}, the build of this run has ${state.version}`);
    const todos = (await page.getByTestId("home-todos").locator("small").textContent())?.trim();
    const labels = [];
    for (const index of [0, 1, 2]) {
      const label = await page.getByTestId(`goal-talk-${index}`).locator(".goal-agent-name").innerText();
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

const hashOf = (page) => new URL(page.url()).hash;

async function waitCheck(promise, message) {
  try {
    await promise;
  } catch {
    check(false, message);
  }
}

async function waitHash(page, hash, message, timeout = 3_000) {
  await waitCheck(page.waitForFunction((target) => location.hash === target, hash, { timeout }), message);
}

async function finishAnimations(locator) {
  await locator.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
}

async function dragBy(page, locator, dx, dy) {
  const box = await locator.boundingBox();
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + dx, y + dy, { steps: 8 });
  await page.mouse.up();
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

// The core's client API answering with the synthetic scene and the first agent's long conversation (web/tests/long-talk.ts),
// for a page that loads /app/ without ?source=synthetic. The routes are read in Node through Vite, from the same modules
// the specs import, so the drive and web/tests/layout-qa15.spec.ts serve one shape (lina-app#206).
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
    api = await server.ssrLoadModule("/client/src/api/client.ts");
    const { SyntheticSource } = await server.ssrLoadModule("/web/src/data/synthetic-source.ts");
    const { longTalk, LONG_TALK_TURNS } = await server.ssrLoadModule("/web/tests/long-talk.ts");
    const source = new SyntheticSource(sourceOptions);
    edit(source);
    for (const [name, id] of [["items"], ["items", api.finalItems()], ["agents"], ["settingsModels"], ["quota"]]) {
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
  // kept copy at that cursor. `cut(true)` drops the stream and refuses every reconnect until `cut(false)`.
  let stream = null;
  let down = false;
  await page.routeWebSocket(
    (url) => url.pathname === api.EVENTS_PATH,
    (socket) => {
      if (down) return void socket.close();
      stream = socket;
      socket.send(JSON.stringify({ cursor: "c1", events: [] }));
    },
  );
  const cut = async (lost) => {
    down = lost;
    if (lost) await stream.close();
  };
  return { turns: talk.turns, scene, cut, tail: (cursor) => stream?.send(JSON.stringify({ cursor, events: [] })) };
}

// A context like the drive's, with touch, to send the touches a finger would.
async function touchContext(page, options = {}) {
  const { width, height } = page.viewportSize();
  const context = await page.context().browser().newContext({ baseURL: new URL(page.url()).origin, locale: "ko-KR", viewport: { width, height }, deviceScaleFactor: 1, hasTouch: true, ...options });
  return context;
}

async function swipe(page, from, to) {
  await page.evaluate(
    ({ from, to }) => {
      const touch = (point) => new Touch({ identifier: 1, target: document.elementFromPoint(point.x, point.y) || document.body, clientX: point.x, clientY: point.y });
      const target = document.elementFromPoint(from.x, from.y);
      let timeStamp = 0;
      const send = (type, point, active) => {
        const event = new TouchEvent(type, { bubbles: true, cancelable: true, touches: active ? [touch(point)] : [], changedTouches: [touch(point)] });
        Object.defineProperty(event, "timeStamp", { value: timeStamp });
        timeStamp += 100;
        target.dispatchEvent(event);
      };
      send("touchstart", from, true);
      for (let step = 1; step <= 6; step += 1) send("touchmove", { x: from.x + ((to.x - from.x) * step) / 6, y: from.y + ((to.y - from.y) * step) / 6 }, true);
      send("touchend", to, false);
    },
    { from, to },
  );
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
    if (page.viewportSize().width >= 900) {
      const row = page.getByTestId("goal-talk-0");
      check(await text(row.locator(".goal-agent-state")) === "답하는 중", "the agent row missed the reply");
    }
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
    await waitCheck(stopped.waitFor({ timeout: 5_000 }), "the turn did not read 중단됨");
    check((await stopped.innerText()).trim() === "중단됨", "the stopped line reads " + (await stopped.innerText()));
    check((await box.getByTestId("write-error").count()) === 0, "a stopped turn reads 답을 받지 못함");
    check((await box.getByTestId("talk-live").count()) === 0, "the typing dots stayed");
    check((await box.getByTestId("talk-stop").count()) === 0, "the stopped message still offers Stop");
    await field().fill("다시");
    await field().press("Enter");
    await waitCheck(box.getByTestId("talk-live").waitFor({ timeout: 5_000 }), "the next message did not start a turn");
    return "중단됨, then a new turn";
  });
}

export async function deskContext(page) {
  const original = "inbox/G3/contract.pdf", search = page.getByTestId("desk-search");
  const file = page.getByTestId("screen-file"), context = file.getByTestId("file-context");
  const find = async (query) => {
    const field = search.getByRole("textbox");
    await field.fill(query);
    await field.press("Enter");
  };
  const openContract = async () => {
    await openApp(page, "#/desk");
    await find("contract.pdf");
    await search.getByRole("link", { name: "contract.pdf home/G3/contract.pdf", exact: true }).waitFor();
    await search.getByRole("link", { name: `contract.pdf ${original}`, exact: true }).click();
    await file.locator("canvas").waitFor();
    check(new URL(page.url()).hash === `#/desk/${original}`, "opened a different contract");
  };
  await openApp(page, "#/desk");
  await find("Backup schedule");
  await search.getByText("기억 · brain/client.md", { exact: true }).waitFor();
  await openContract();
  await file.getByText("최종본", { exact: true }).waitFor();
  await context.getByRole("link", { name: "client.md", exact: true }).click();
  await file.getByText(/Backup schedule/).waitFor();
  for (const target of ["#/goals/G3", "#/items/G3-ask"]) {
    await openContract();
    const work = context.locator(`a[href="${target}"]`);
    const run = await context.locator('a[href^="#/runs/"]').getAttribute("href");
    await work.click();
    if (target.startsWith("#/goals/")) await page.getByRole("tab", { name: "결과물", exact: true }).click();
    const result = page.getByTestId("item-results").getByRole("link").nth(1);
    check(await text(result) === "contract.pdf", "the second result is not the contract");
    await result.click();
    const source = file.getByRole("link", { name: "데스크에서 열기", exact: true });
    await source.waitFor();
    check(new URL(page.url()).hash === run, "opened a different run");
    check((await source.getAttribute("href")) === `#/desk/${original}`, "the result's Desk button opens " + (await source.getAttribute("href")));
    await source.click();
    await work.waitFor();
    await file.locator("canvas").waitFor();
    check(new URL(page.url()).hash === `#/desk/${original}`, "the result led to a different original");
  }
  return original;
}

const drivers = {
  async "item-detail"(page, step) {
    const wide = page.viewportSize().width > 900;
    const frame = page.getByTestId("detail-frame");
    // A panel ends where the content's frame does: the window's edge less the mat left round the frame.
    const frameEnd = () => page.locator(".split").evaluate((split) => window.innerWidth - parseFloat(getComputedStyle(split).paddingRight));
    for (const [hash, content] of [
      ["#/goals/G1", "screen-goal"], ["#/items/k-101", "screen-item"], ["#/cards/k-105", "screen-item"],
      ["#/runs/00000000-0000-4000-8000-000000000009/백업 기록 요약", "screen-file"],
      ["#/reports/rep_3a7c0e5f9b21", "report"], ["#/settings/device/모래톱", "device-page"], ["#/items/T2", "screen-item"],
      ["#/todos?detail=G1", "screen-goal"], ["#/todos?detail=T3", "screen-item"],
    ]) {
      await step(`open ${hash} in the shared detail frame`, async () => {
        await openApp(page, hash, "&reports=demo");
        await page.getByTestId(content).waitFor();
        check(await frame.count() === 1 && await frame.getByTestId(content).isVisible(), `${hash} is outside the detail frame`);
        await finishAnimations(frame);
        const box = await frame.boundingBox(), { height } = page.viewportSize();
        const form = await frame.getAttribute("data-frame");
        check(wide ? form === "panel" && box.x > 0 && box.x + box.width === (await frameEnd()) : form === "page" && box.x === 0 && box.width === page.viewportSize().width && box.y === (await page.locator(".navbar").boundingBox()).height && box.y + box.height === height, `${hash} opened in ${form} at ${JSON.stringify(box)}`);
        if (content === "screen-file") await frame.getByTestId("head-line").waitFor();
        return { form, box };
      });
    }
    const history = async () => {
      const rows = page.getByTestId("item-history").getByTestId("history-row");
      await rows.first().waitFor();
      const wrapped = await rows.evaluateAll((lines) => lines.filter((line) => line.offsetHeight > Math.ceil(parseFloat(getComputedStyle(line).lineHeight))).map((line) => line.innerText));
      check(!wrapped.length, "history wraps: " + JSON.stringify(wrapped));
      return (await rows.allInnerTexts()).map((line) => line.trim());
    };
    const clock = /^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · /;
    await step("a card tapped in a chat opens in the same frame, the chat's sidebar (lina#68)", async () => {
      await openApp(page, "#/talk/ag-1", "&cards=demo");
      await page.locator('[data-testid=item-card][data-item="G7"]').getByRole("button", { name: "가족 사진첩 정리", exact: true }).click();
      const side = page.locator("[data-frame]");
      await side.getByTestId("screen-goal").waitFor();
      await finishAnimations(side);
      const box = await side.boundingBox(), { height } = page.viewportSize(), form = await side.getAttribute("data-frame");
      check(await side.count() === 1 && (wide ? form === "panel" && Math.abs(box.x + box.width - (await frameEnd())) <= 1 : form === "page" && box.y === 0 && box.width === page.viewportSize().width && Math.abs(box.y + box.height - height) <= 1), `the card opened in ${form} at ${JSON.stringify(box)}`);
      return { form, box };
    });
    await step("a closed goal's record: a question, a merge and the close, one timed sentence each, oldest first (lina#68)", async () => {
      await openApp(page, "#/goals/G9", "&cards=demo");
      const lines = await history();
      const said = lines.map((line) => line.replace(clock, ""));
      check(lines.every((line) => clock.test(line)) && JSON.stringify(said) === JSON.stringify(["이사 날짜 결정 필요 · 다음 달 첫 주", "병합 승인 · 검사 통과 후 병합", "완료 · 새 집 체크리스트를 공유 폴더에 올림"]), "기록 reads " + JSON.stringify(lines));
      return lines.join(" | ");
    });
    await step("a done goal's card opens its report: the result beside the expected line, the tasks by who checked them, and back to the chat by keyboard (lina#125)", async () => {
      await openApp(page, "#/talk/ag-1", "&cards=demo");
      const card = page.locator('[data-testid=item-card][data-item="G9"]'), title = card.getByRole("button", { name: "이사 체크리스트", exact: true });
      await title.waitFor();
      const line = (await card.locator(".item-card-status .one-line").innerText()).trim();
      await title.focus();
      await page.keyboard.press("Enter");
      const goal = page.getByTestId("screen-goal");
      const tab = (name) => goal.getByRole("tab", { name, exact: true });
      const read = async () => {
        const boxes = {};
        for (const name of ["진행", "근거", "질문·승인"]) {
          await tab(name).click();
          const shown = goal.getByRole("tabpanel");
          check(await shown.count() === 1, `${await shown.count()} tabs show at once`);
          boxes[name] = await shown.locator("section.box").evaluateAll((all) => Object.fromEntries(all.map((box) => [box.dataset.testid, box.innerText.split("\n").map((text) => text.trim()).filter(Boolean)])));
        }
        return boxes;
      };
      const boxes = await read(), order = Object.fromEntries(Object.entries(boxes).map(([name, each]) => [name, Object.keys(each)])), told = Object.assign({}, ...Object.values(boxes));
      check(JSON.stringify(order) === JSON.stringify({ "진행": ["item-why", "item-expected", "finish-result", "item-history"], "근거": ["finish-proven", "finish-not_proven"], "질문·승인": ["item-decided"] }), "the report's boxes are " + JSON.stringify(order));
      const wanted = {
        "item-expected": ["기대 결과", "이사 전날까지 할 일 14개가 날짜순으로 한 장에 있음"], "finish-result": ["실제 결과", line],
        "finish-proven": ["자동 검증", "업체 연락처 모으기", "업체 세 곳의 전화번호가 표에 있음", "공유 폴더 열어 보기", "공유 폴더에서 체크리스트가 열림"],
        "finish-not_proven": ["에이전트 판단", "체크리스트 쓰기", "할 일이 날짜순으로 한 장에 있음", "이사 체크리스트.pdf", "짐 배치도.png", "이사 경로.png", "이사 메모.md", "이삿짐 사진.png", "견적 비교.md"],
      };
      for (const [id, lines] of Object.entries(wanted)) check(JSON.stringify(told[id]) === JSON.stringify(lines), `${id} reads ${JSON.stringify(told[id])}`);
      await tab("근거").click();
      const task = goal.getByTestId("finish-proven").getByRole("link").first();
      await task.focus();
      await page.keyboard.press("Enter");
      await page.getByTestId("screen-item").locator(".detail-title").filter({ hasText: "업체 연락처 모으기" }).waitFor();
      await page.getByTestId("side-back").click();
      check(await tab("근거").getAttribute("aria-selected") === "true", "going back from the task left the tab it was opened from");
      check(JSON.stringify(await read()) === JSON.stringify(boxes), "the report reads otherwise after its task");
      await tab("진행").click();
      await goal.getByTestId("finish-result").scrollIntoViewIfNeeded();
      await page.screenshot({ path: path.join(evidenceRoot, "item-detail", `goal-finish-${page.viewportSize().width}.png`) });
      await page.keyboard.press("Escape");
      await waitHash(page, "#/talk/ag-1", "Escape does not return to the chat");
      await page.getByTestId("side-panel").waitFor({ state: "detached" });
      await settled(page);
      check(await page.getByTestId("side-panel").count() === 0 && await title.isVisible(), "the chat is not back at the goal's card");
      return told;
    });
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
      const activity = page.getByRole("region", { name: "실행", exact: true });
      check(await activity.getByRole("button").count() === 1, "one stop button on a running task");
      await activity.getByRole("button", { name: "중단", exact: true }).click();
      await activity.getByRole("status").filter({ hasText: "중단됨" }).waitFor();
      check(await activity.getByRole("button").count() === 0, "a cancelled run has no stop button");
      return lines.join(" | ");
    });
    await step("a long history entry stays on one line with enlarged text and its end remains reachable", async () => {
      await page.addStyleTag({ content: "[data-testid=item-history] { --t-sub: 48px; --lh-sub: 64px; }" });
      const lines = await history();
      const end = await page.getByTestId("history-row").nth(1).evaluate((row) => {
        row.scrollLeft = row.scrollWidth;
        return { font: getComputedStyle(row).fontSize, width: row.clientWidth, full: row.scrollWidth, offset: row.scrollLeft };
      });
      check(end.font === "48px", "history text did not enlarge: " + end.font);
      check(end.offset > 0 && end.width + end.offset >= end.full - 1, "cannot reach the end of " + lines[1]);
      return end;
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
    await step("a goal's tabs: 진행 first, the arrow keys move along them, 워커 reads each step's latest run, and an empty tab reads 없음", async () => {
      await openApp(page, "#/items/G9", "&cards=demo");
      const goal = page.getByTestId("screen-goal"), tabs = goal.getByRole("tab"), selected = goal.getByRole("tab", { selected: true });
      await tabs.first().waitFor();
      check((await tabs.allInnerTexts()).join() === "진행,근거,워커,질문·승인,결과물" && (await selected.innerText()) === "진행", "the tabs read " + (await tabs.allInnerTexts()).join() + ", open on " + (await selected.innerText()));
      await selected.focus();
      await page.keyboard.press("ArrowRight");
      await page.keyboard.press("ArrowRight");
      check((await selected.innerText()) === "워커" && (await page.evaluate(() => document.activeElement.textContent)) === "워커", "two steps right opened " + (await selected.innerText()));
      const workers = await goal.getByRole("tabpanel").getByRole("link").evaluateAll((rows) => rows.map((row) => [row.querySelector("strong").innerText, row.querySelector("small").innerText.split(" · ")[0], row.lastElementChild.innerText].join(" | ")));
      check(JSON.stringify(workers) === JSON.stringify(["체크리스트 쓰기 | Pesk | 검증 통과", "업체 연락처 모으기 | Pesk | 검증 통과", "공유 폴더 열어 보기 | Pesk | 검증 통과"]), "the workers read " + JSON.stringify(workers));
      await openApp(page, "#/items/G1");
      await goal.getByRole("tab", { name: "결과물", exact: true }).click();
      const none = (await goal.getByRole("tabpanel").innerText()).trim();
      check(none === "없음", "a goal with no result reads " + none);
      return workers.join("; ");
    });
    await step("a goal keeps each task's state and shows current work when folded", async () => {
      await openApp(page, "#/items/G2");
      const plan = page.getByTestId("goal-plan"), rows = plan.getByTestId("row");
      await rows.nth(2).waitFor();
      const states = await rows.getByTestId("state").allTextContents();
      check(states.join(",") === "진행 중,중단됨,대기", "step states read " + states.join(","));
      const toggle = plan.getByText("계획", { exact: true });
      await toggle.click();
      check(await plan.getByRole("link", { name: /위키: 결제 화면 문서 정리/ }).isVisible(), "current work disappeared");
      await toggle.click();
      await rows.nth(1).getByRole("link").click();
      await page.getByTestId("screen-item").waitFor();
      check(new URL(page.url()).hash === "#/items/k-103", "the stopped task did not open");
      return states.join(", ");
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
    await step("an unverified run reads 검증 안 됨, never 검증 중 or 완료", async () => {
      await openApp(page, "#/items/k-104");
      await history();
      const run = (await page.getByTestId("item-history").locator("[data-kind=run]").first().innerText()).trim();
      check(Boolean(run && run.includes("검증 안 됨") && !run.includes("검증 중") && !run.includes("완료")), "the item run reads " + run);
      const status = await page.getByRole("region", { name: "실행" }).getByRole("status").innerText();
      check(status === "검증 안 됨 · 테스트 4개 통과, 2개 실패" && run.endsWith(status), "run and history disagree: " + status + " / " + run);
      await page.getByTestId("screen-item").screenshot({ path: path.join(evidenceRoot, "item-detail", `run-line-${page.viewportSize().width}.png`) });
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
      await waitHash(page, "#/items/G3-ask", "the link opened " + page.url());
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
      await waitHash(page, "#/items/k-105", "the link opened " + page.url());
      return title + " → " + hashOf(page);
    });
    await step("a running run's preview (lina#601): offered runs draw 미리보기 among the run's actions, after 브랜치; its button opens the address in a new tab that cannot reach back; a queued or stopped run draws none and no empty box", async () => {
      await openApp(page, "#/items/k-102");
      const box = page.getByTestId("run-preview");
      await box.waitFor();
      const run = await page.evaluate(() => window.__linaScene.rows.find((r) => r.id === "k-102").task.runs[0].run);
      const order = await page.getByTestId("screen-item").evaluate((card) => [...card.querySelectorAll("[data-testid=item-history], [data-testid=run-branch], [data-testid=run-preview]")].map((el) => el.dataset.testid));
      check(JSON.stringify(order) === JSON.stringify(["item-history", "run-branch", "run-preview"]), "the card's boxes read " + JSON.stringify(order));
      const fits = await box.evaluate((el) => el.scrollWidth <= el.clientWidth + 1 && el.getBoundingClientRect().right <= document.documentElement.clientWidth + 1);
      check(fits, "미리보기 spills past the card");
      const button = box.getByRole("button", { name: "미리보기 열기" });
      check((await button.count()) === 1 && (await box.innerText()).trim().split("\n").filter(Boolean).length === 2, "미리보기 reads " + JSON.stringify(await box.innerText()));
      await box.screenshot({ path: path.join(evidenceRoot, "item-detail", `run-preview-${page.viewportSize().width}.png`) });
      const [tab] = await Promise.all([page.waitForEvent("popup"), button.click()]);
      await waitCheck(tab.waitForURL((url) => url.pathname === `/preview/${run}/`, { timeout: 5_000 }), "the tab never went to the run's address: " + tab.url());
      const opener = await tab.evaluate(() => window.opener === null);
      await tab.close();
      check(opener, "the preview tab can reach back to the app");
      await openApp(page, "#/items/k-101");
      await page.getByTestId("run-preview").waitFor();
      check((await page.getByTestId("run-branch").count()) === 0, "a task with no branch draws 브랜치 beside 미리보기");
      for (const id of ["k-107", "k-103"]) {
        await openApp(page, `#/items/${id}`);
        await page.waitForFunction(() => document.querySelector("[data-testid=screen-item]") && !document.querySelector("[data-testid=detail-loading]"));
        check((await page.getByTestId("run-preview").count()) === 0 && (await page.getByTestId("screen-item").locator(".box:empty").count()) === 0, id + " draws 미리보기 or an empty box");
      }
      return `k-102 ${order.join(" → ")} → /preview/${run}/`;
    });
    await step("a code task's branch (lina#600): its commit and open command, a take-over to the person's own branch and start command, and a hand-back at their pushed commit that keeps the branch theirs until the run found it; a task with no repository draws no box", async () => {
      await openApp(page, "#/items/k-102");
      const box = page.getByTestId("run-branch");
      await box.waitFor();
      const text = async (id) => (await box.getByTestId(id).innerText()).trim();
      const scene = () => page.evaluate(() => { const row = window.__linaScene.rows.find((r) => r.id === "k-102"); return { holder: row.task.branch_holder, runs: row.task.runs.map((r) => [r.state, r.branch?.name, r.branch?.head]) }; });
      // A word of a command, an option such as --detach or a commit id, stays on one line wherever the box wraps.
      const splitWords = (id) => box.getByTestId(id).locator(".command-word").evaluateAll((words) => words.filter((word) => word.getClientRects().length > 1).map((word) => word.textContent));
      const opened = { name: await text("branch-name"), head: await text("branch-head"), command: await text("branch-command") };
      check((await splitWords("branch-command")).length === 0, "the open command splits " + JSON.stringify(await splitWords("branch-command")));
      check(opened.name === "lina/k-102", "the branch reads " + opened.name);
      check(/^마지막 커밋 [0-9a-f]{7}$/.test(opened.head), "the commit reads " + opened.head);
      check(opened.command.startsWith("git fetch origin lina/k-102 && git worktree add --detach ") && !/push|:\/\//.test(opened.command), "the open command reads " + opened.command);
      await box.getByRole("button", { name: "내가 넘겨받기" }).click();
      await waitCheck(box.getByTestId("branch-yours").waitFor({ timeout: 5_000 }), "the take-over drew no branch of the person's");
      const mine = { name: await text("branch-name"), yours: await text("branch-yours"), start: await text("branch-start-command") };
      check(mine.name === "lina/k-102-2" && mine.yours === "내가 맡는 중 · 실행 없음", "the person's branch reads " + JSON.stringify(mine));
      check(mine.start.includes("git worktree add -b lina/k-102-2 ") && !mine.start.includes("push") && (await box.getByTestId("branch-command").count()) === 0, "the start command reads " + mine.start);
      check((await splitWords("branch-start-command")).length === 0, "the start command splits " + JSON.stringify(await splitWords("branch-start-command")));
      check((await scene()).runs[0][0] === "cancelled", "the run goes on: " + JSON.stringify(await scene()));
      const rows = await box.locator(".branch-line").evaluateAll((lines) => lines.map((line) => Math.round(line.getBoundingClientRect().top)));
      check(rows.length === 3 && new Set(rows).size === 3, "the repository, the commit and who holds the branch share a row: " + JSON.stringify(rows));
      const field = box.getByRole("textbox", { name: "올린 커밋 ID" });
      const handBack = box.getByRole("button", { name: "돌려주기" });
      check((await box.getByTestId("branch-hand-back-note").count()) === 0 && !(await box.innerText()).includes("push한 뒤"), "a note on pushing is drawn beside 돌려주기");
      for (const typed of ["", "main", "c0ffee", "c0ffee".padEnd(41, "0"), "g".repeat(40), "C0FFEE".padEnd(40, "0")]) {
        await field.fill(typed);
        check(await handBack.isDisabled(), "돌려주기 is enabled for " + JSON.stringify(typed));
      }
      // A pasted id is in view whole, its first and last digits included, with nothing scrolled out of the field.
      const whole = () => field.evaluate((el) => el.scrollHeight <= el.clientHeight + 1 && el.scrollWidth <= el.clientWidth + 1 && el.scrollTop === 0);
      const pushed = "c0ffee".padEnd(39, "0") + "9";
      for (const id of ["b".repeat(63) + "c", pushed]) {
        await field.fill(id);
        check(!(await handBack.isDisabled()) && (await whole()) && (await field.inputValue()) === id, "a " + id.length + " digit id is not in view whole or not taken");
      }
      await handBack.click();
      await waitCheck(page.waitForFunction(() => document.querySelector("[data-testid=branch-yours]")?.textContent?.includes("찾는 중"), null, { timeout: 5_000 }), "the hand-back did not read that the run looks for the commit");
      const looking = { yours: await text("branch-yours"), buttons: await box.getByRole("button", { name: /돌려주기|넘겨받기/ }).count(), holder: (await scene()).holder };
      check(looking.yours === "실행이 origin에서 그 커밋을 찾는 중 · 찾을 때까지 내 브랜치" && looking.buttons === 0 && looking.holder === "owner", "while the run looks: " + JSON.stringify(looking));
      await waitCheck(box.getByTestId("branch-yours").waitFor({ state: "detached", timeout: 5_000 }), "the branch never went back to the runs");
      const back = await scene();
      check(back.holder === "run" && JSON.stringify(back.runs[1]) === JSON.stringify(["running", "lina/k-102-2", pushed]), "after the run found it: " + JSON.stringify(back));
      check((await box.getByRole("button", { name: "내가 넘겨받기" }).count()) === 1, "no take-over is offered once the runs hold it again");
      await openApp(page, "#/items/k-103");
      await page.getByTestId("item-history").waitFor();
      check((await page.getByTestId("run-branch").count()) === 0 && (await page.getByTestId("screen-item").locator(".box:empty").count()) === 0, "a task with no repository draws a branch box or an empty one");
      return opened.name + " → " + mine.name + " → " + back.runs[1].join(" ");
    });
    const article = page.getByTestId("screen-item");
    // lina-app#386: who keeps the to-do, and no place to talk on its detail. Only a question without options has a field (lina#2926).
    const keptOnly = async (id) => {
      await article.getByTestId("item-keeper").waitFor();
      const keeper = (await article.getByTestId("item-keeper").innerText()).trim();
      check(/^\S+ 챙김$/.test(keeper), id + " keeper reads " + keeper);
      check((await article.getByRole("textbox").count()) === (id === "T12" ? 1 : 0), id + " has " + (await article.getByRole("textbox").count()) + " text fields");
      for (const testid of ["talk", "item-talk-history", "decision", "decision-answer"]) check((await article.getByTestId(testid).count()) === 0, id + " draws " + testid);
      return keeper;
    };
    await step("an agent's to-do with choices, an agent's question with none and the person's own to-do: the keeper and the way to its chat, and a field only on the question with none (lina-app#386, lina#2926)", async () => {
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
      await openApp(page, "#/items/T12");
      await article.getByRole("textbox", { name: "답 달기" }).fill("배송, 환불, 교환");
      await article.getByRole("button", { name: "답하기" }).click();
      await waitCheck(page.waitForFunction(() => window.__linaScene.rows.find((row) => row.id === "T12").todo.answer === "배송, 환불, 교환", null, { timeout: 5_000 }), "the field did not answer the to-do");
      check((await article.getByRole("textbox").count()) === 0, "the answered question keeps its field");
      return read.join(" | ");
    });
    await step("the way to the chat opens the keeper's chat at the card: its window, and in the 할 일 view its panel; the one text box is 메시지", async () => {
      const read = [];
      for (const [from, to] of [["#/items/T2", "#/talk/ag-1?card=T2"], ["#/todos?detail=T3", "#/todos?chat=ag-1&card=T3"]]) {
        await openApp(page, from);
        await page.getByTestId("item-chat").click();
        await waitHash(page, to, from + " opened " + hashOf(page));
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
      const ways = await article.getByTestId("item-chat").count();
      check(ways === 0, "ways to the chat: " + ways);
      const boxes = page.getByRole("textbox");
      if (!wide) {
        check(await boxes.count() === 0 && await chat.isHidden(), "the phone detail exposes the chat or an answer field");
        await page.getByTestId("side-close").click();
        await page.getByTestId("side-panel").waitFor({ state: "detached" });
        await settled(page);
      }
      check(await boxes.count() === 1 && await chat.getByRole("textbox", { name: "메시지" }).isEditable(), "expected only the chat's message field");
      await chat.getByRole("button", { name: "친구까지", exact: true }).click();
      await waitCheck(page.waitForFunction(() => window.__linaScene.rows.find((row) => row.id === "c-ask-1").todo.answer === "친구까지", null, { timeout: 5_000 }), "the tile did not answer the to-do");
      await chat.getByRole("button", { name: new RegExp("가족 앨범") }).first().click();
      const row = page.getByTestId("item-history").getByTestId("history-row").filter({ hasText: question + " · 친구까지" });
      await waitCheck(row.waitFor({ timeout: 15_000 }), "기록 has no question with the answer");
      return (await row.innerText()).trim();
    });
    await step("select the second file from a goal and a linked to-do, keeping each run distinct", async () => {
      const documents = { earlier: "Earlier document", retry: "Retried document", later: "Verified document" };
      const context = await touchContext(page, { serviceWorkers: "block", storageState: keptTokenAt(page) });
      try {
        const own = await context.newPage(), reads = [];
        const { scene } = await serveScene(own, {}, (source) => {
          const task = source.scene.rows.find((item) => item.id === "k-105").task;
          const run = task.runs[0];
          task.runs = [
            { ...run, run: "earlier", state: "rejected", artifacts: ["archive/notes.md"] },
            { ...run, run: "retry", attempt: 2, state: "rejected", artifacts: ["archive/notes.md"] },
            { ...run, run: "later", attempt: 3, artifacts: ["summary.txt", "archive/notes.md"] },
          ];
        });
        await own.route("**/goals/items?conversation=*", (route) => {
          const id = new URL(route.request().url()).searchParams.get("conversation");
          return route.fulfill({ json: { items: scene.rows.filter((row) => row.conversation_id === id) } });
        });
        await own.route("**/runs/*/artifacts/**", (route) => {
          const address = new URL(route.request().url()).pathname;
          reads.push(address);
          return route.fulfill({ contentType: "application/octet-stream", body: documents[address.split("/")[4]] });
        });
        const title = scene.rows.find((row) => row.id === "k-105").title;
        const headings = { later: "검증 통과", earlier: "검증 실패 · 실행 1", retry: "검증 실패 · 실행 2" };
        for (const id of ["G3", "G3-ask"]) for (const parent of ["", "talk/ag-3/"]) {
          for (const [run, status] of Object.entries(headings)) {
            const before = reads.length;
            await own.goto(`/app/#/${parent}items/${id}`);
            if (id === "G3") await own.getByRole("tab", { name: "결과물", exact: true }).click();
            const list = own.getByTestId("item-results"), group = list.getByRole("group", { name: `${title} · ${status}`, exact: true });
            const link = group.getByRole("link", { name: "archive/notes.md" });
            await link.waitFor();
            check(await list.getByRole("link", { name: "archive/notes.md" }).count() === 3, "same-name result missing");
            if (run === "later") check(await group.getByRole("link").nth(1).innerText() === "archive/notes.md", "the selected file was not second");
            check(reads.length === before, "opened a file before selection");
            const stem = path.join(evidenceRoot, "item-detail", `${id}-${parent ? "panel" : "direct"}-${page.viewportSize().width}`);
            if (run === "later") await own.screenshot({ path: `${stem}-choices.png` });
            await link.click();
            await own.getByTestId("screen-file").getByText(documents[run], { exact: true }).waitFor();
            check(reads.length === before + 1 && reads[before] === `/api/lina/runs/${run}/artifacts/archive/notes.md`, `unexpected result reads ${reads}`);
            await own.screenshot({ path: `${stem}-${run}.png` });
          }
        }
        await own.goto("/app/#/items/k-105");
        const historyRuns = own.getByTestId("item-history").locator("[data-kind=run]");
        await historyRuns.nth(2).waitFor();
        const lines = await historyRuns.allInnerTexts();
        check(lines.length === 3 && lines.every((line) => clock.test(line.trim())), "missing run time in history");
        await own.screenshot({ path: path.join(evidenceRoot, "item-detail", `history-${page.viewportSize().width}.png`) });
        return reads.join(", ");
      } finally { await context.close(); }
    });
  },

  // lina#1982: what the agent's page says about the agent, from the records the other screens read.
  async "agent-panel"(page, step) {
    const side = page.getByTestId("side-panel");
    const list = (name) => side.getByRole("list", { name, exact: true });
    const button = (name) => side.getByRole("button", { name, exact: true });
    const open = async (hash) => {
      await openApp(page, hash);
      await side.getByTestId("side-agent").waitFor();
    };
    await step("the panel button shows the running goal and the tastes, with no number or gauge", async () => {
      await openApp(page, "#/talk/ag-1");
      await page.getByTestId("talk-panel").click();
      await list("취향").waitFor();
      const now = await text(side.getByTestId("agent-now")), tastes = await text(list("취향"));
      check(now.includes("릴리스 노트 정리") && now.includes("진행 중"), "now reads " + now);
      check(tastes === "짧은 목록을 좋아해요.", "tastes read " + tastes);
      check(!/\d/.test(now + tastes) && (await side.locator("meter, progress, [role=meter], [role=progressbar]").count()) === 0, "the agent's state holds a number or a gauge");
      check((await side.getByText("요즘 사이").count()) === 0, "the page shows the fixed relationship line");
      return `${now}; ${tastes}`;
    });
    await step("the goal it works on opens above the page", async () => {
      await side.getByTestId("agent-now").getByRole("button").click();
      await waitHash(page, "#/talk/ag-1/items/G1", "the goal opened " + hashOf(page));
      await side.getByTestId("side-back").click();
      await side.getByTestId("side-agent").waitFor();
      return "items/G1 and back";
    });
    await step("a pause in the list shows on the routine's page, and a resume there shows in the list", async () => {
      const toggle = (checked) => side.getByRole("switch", { name: "아침 요약 사용 중", exact: true, checked });
      await side.getByRole("button", { name: /^반복 작업/ }).click();
      await toggle(true).click();
      await toggle(false).waitFor();
      await list("정기 실행").getByRole("button", { name: /아침 요약.*일시 중지됨/ }).click();
      await button("재개").click();
      await button("일시 중지").waitFor();
      await side.getByTestId("side-back").click();
      await toggle(true).waitFor();
      await side.getByTestId("side-back").click();
      return "paused in the list, resumed on the routine's page";
    });
    await step("an agent without tastes has no section for them, and no routine to list", async () => {
      await open("#/talk/ag-2/me");
      await side.getByRole("button", { name: /^반복 작업.*없음/ }).waitFor();
      check((await list("취향").count()) === 0, "an empty section is drawn");
      const shown = await side.getByRole("heading", { level: 3 }).allInnerTexts();
      await open("#/talk/ag-1/me");
      await list("취향").waitFor();
      return shown.join(", ");
    });
  },

  // lina-app#514: the agent's sidebar, a stack of what the chat opened, beside the chat or on its own page, and the
  // chat list's order and dot. The first agent's chat holds goal cards and a report card (`&cards=demo&reports=demo`).
  async sidebar(page, step) {
    const wide = page.viewportSize().width >= 900;
    const prefix = "goal-talk-";
    const agent = index => page.getByTestId(prefix + index);
    const QUERY = "&chats=demo&cards=demo&reports=demo";
    const side = () => page.getByTestId("side-panel");
    const panel = () => page.getByTestId("talk-panel");
    const card = () => page.locator('[data-testid=item-card][data-item="G7"]').getByRole("button", { name: "가족 사진첩 정리", exact: true });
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
        // Unrounded: the thread's lines sit on fractions of a pixel, and rounded offsets pass or fail by where the fraction falls.
        return { index, offset: items[index].getBoundingClientRect().top - top, scroll: Math.round(scroller.scrollTop) };
      }, !wide);
    const waitFor = (fn, arg) => page.waitForFunction(fn, arg, { timeout: 5_000 });
    await step("agent settings keep refused edits, save the five fields and return focus to the same draft", async () => {
      await openChat();
      const field = page.getByRole("textbox", { name: "메시지", exact: true });
      await field.fill("Draft");
      const settings = async () => {
        await panel().click();
        await side().getByRole("button", { name: "에이전트 설정" }).click();
        await side().getByText("요즘 함께 계획을 짜고 있어요.").waitFor();
        check(await side().getByText("취향").count() === 0, "the settings show the tastes");
      };
      await settings();
      const edits = { 이름: "Elm", "다른 색": "#325680", 역할: "Notes", "생각 깊이": "low", 시간대: "Asia/Seoul" };
      // A select's label also holds the words of its options, so it is found by its role and name.
      const input = (label) => label === "생각 깊이" ? side().getByRole("combobox", { name: label, exact: true }) : side().getByLabel(label, { exact: true });
      for (const [label, value] of Object.entries(edits)) {
        if (label === "생각 깊이") await input(label).selectOption(value); else await input(label).fill(value);
      }
      const name = side().getByLabel("이름", { exact: true }), color = side().getByLabel("다른 색", { exact: true }), save = side().getByRole("button", { name: "저장" });
      await name.fill(" ");
      await save.click();
      const refusal = side().getByText("display_name: the name must not be empty");
      await refusal.waitFor();
      if (!wide) {
        await side().getByTestId("side-body").evaluate((body) => body.scrollTop = body.scrollHeight);
        for (const control of [save, refusal]) check(await control.evaluate((node) => {
          const rect = node.getBoundingClientRect(), body = node.closest(".side-body").getBoundingClientRect();
          return rect.top >= body.top && rect.bottom <= Math.min(body.bottom, innerHeight);
        }), "the refused edit cannot be reviewed and saved at the bottom");
        await save.click();
        await refusal.waitFor();
        check(await name.inputValue() === " " && await color.inputValue() === "#325680", "lost the refused edit");
        check(await save.evaluate((node) => getComputedStyle(node).backgroundColor !== "rgba(0, 0, 0, 0)"), "save lost its background after a tap");
      }
      await name.fill(edits["이름"]);
      await save.click();
      await side().getByText("Elm", { exact: true }).waitFor();
      const chatName = page.getByTestId("agent-talk-name").filter({ hasText: /^Elm$/ });
      if (wide) await chatName.waitFor();
      await side().getByTestId("side-close").click();
      await side().waitFor({ state: "detached" });
      await chatName.waitFor();
      await settings();
      for (const [label, value] of Object.entries(edits)) check(await input(label).inputValue() === value, label);
      await side().getByRole("button", { name: "대화로 바꾸기" }).click();
      await side().waitFor({ state: "detached" });
      check(await field.evaluate((input) => input === document.activeElement && input.value === "Draft"), "lost the draft or focus");
      await field.fill("");
      await openApp(page, "#/talk/ag-2/settings", QUERY);
      await side().getByText("아직 관계 기록이 없어요.").waitFor();
    });
    await step("the agent's page has one way back to chat; a card's item has back and close; back returns; closing clears the stack", async () => {
      await openChat();
      await panel().click();
      await side().getByTestId("side-agent").waitFor();
      check((await side().getByTestId("side-back").count()) === 0 && (await side().getByTestId("side-close").count()) === 1, "expected one control to close the agent's page");
      if (!wide) check(await side().getByRole("button", { name: "뒤로", exact: true }).isVisible(), "the agent's page has no Back button");
      check(hash() === "#/talk/ag-1/me", "the address is " + hash());
      await side().getByTestId("side-close").click();
      await side().waitFor({ state: "detached" });
      await card().click();
      await waitFor(() => location.hash === "#/talk/ag-1/items/G7");
      check((await text(side().getByTestId("side-title"))) === "목표", "the head reads " + (await text(side().getByTestId("side-title"))));
      check((await side().getByTestId("side-back").count()) === 1 && (await side().getByTestId("side-close").count()) === 1, "the item has no back and close");
      await side().getByTestId("side-back").click();
      await side().getByTestId("side-agent").waitFor();
      if (!wide) await side().getByTestId("side-close").click();
      await card().click();
      await side().getByTestId("side-back").waitFor();
      await side().getByTestId("side-close").click();
      await side().waitFor({ state: "detached" });
      await panel().click();
      await side().getByTestId("side-agent").waitFor();
      check((await side().getByTestId("side-back").count()) === 0, "the panel button reopened on the item");
      return "me -> items/G7 -> back -> close -> panel: the agent's page";
    });
    await step("the agent's goals and routine open above the agent page", async () => {
      await openApp(page, "#/talk/ag-1");
      await panel().click();
      const goals = side().getByRole("list", { name: "목표" }).getByRole("button");
      await goals.nth(1).waitFor();
      check((await text(goals.first())).includes("릴리스 노트 정리") && (await text(goals.last())).includes("온보딩 문서 갱신"), "expected the running goal before the completed goal");
      await goals.last().click();
      await waitFor(() => location.hash === "#/talk/ag-1/items/G4");
      await side().getByTestId("side-back").click();
      await side().getByRole("button", { name: /^반복 작업/ }).click();
      await waitFor(() => location.hash === "#/talk/ag-1/automations");
      await side().getByRole("button", { name: /아침 요약/ }).click();
      const fires = side().getByRole("list", { name: "실행 기록" }).getByRole("listitem");
      await fires.first().waitFor();
      const count = await fires.count();
      const pause = side().getByRole("button", { name: "일시 중지", exact: true });
      const resume = side().getByRole("button", { name: "재개", exact: true });
      await pause.click();
      await resume.waitFor();
      await side().getByRole("button", { name: "지금 실행", exact: true }).click();
      await fires.nth(count).waitFor();
      await resume.click();
      await pause.waitFor();
      await side().getByTestId("side-back").click();
      await side().getByRole("button", { name: /아침 요약.*사용 중/ }).waitFor();
      await side().getByRole("button", { name: /^Inventory/ }).click();
      await fires.nth(1).getByText(/사전 확인으로 건너뜀/).waitFor();
      const history = await fires.allTextContents();
      check(history[0].includes("Inventory unavailable") && history[2].includes("변경 없음"), "monitor history out of order");
      await side().getByTestId("side-back").click();
      return `G1 before G4, opened G4, ran the paused routine once (${count} to ${count + 1} runs), resumed, saw ${history.join(", ")}`;
    });
    await step("a monitor's card shows its name and value and opens the monitor above the agent's recurring work", async () => {
      await openChat();
      const monitor = page.getByRole("button", { name: "Paper stock Restock the shelf: Paper is 8 units (below 10 units)", exact: true });
      await monitor.click();
      await waitFor(() => /^#\/talk\/ag-1\/automations\/.+/.test(location.hash));
      const opened = hash();
      await side().getByTestId("automation-detail").getByText("Paper stock", { exact: true }).waitFor();
      check((await text(side().getByTestId("side-title"))) === "반복 작업", "the head reads " + (await text(side().getByTestId("side-title"))));
      await side().getByTestId("side-back").click();
      await side().getByRole("list", { name: "모니터" }).waitFor();
      await side().getByTestId("side-back").click();
      await side().getByTestId("side-agent").waitFor();
      return opened + " -> recurring work -> the agent's page";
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
      if (!wide) { await side().getByTestId("side-close").click(); await page.getByTestId("chat-back").click(); }
      await agent(2).getByRole("link").click();
      await page.getByTestId("agent-talk").waitFor();
      check((await side().count()) === 0, "another agent's chat opened with a sidebar");
      if (!wide) return "the third agent opens plain";
      await agent(0).getByRole("link").click();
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
          await settled(page);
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
        // The scroller stops on whole pixels: beside the open sidebar the same message is less than a pixel from where it was.
        check(now.index === start.index && Math.abs(now.offset - start.offset) < 1, name + ": the top message is " + now.index + " at " + now.offset + ", it was " + start.index + " at " + start.offset);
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
    await step(wide ? "beside the chat at 1280 and 900, a page once the list is unfolded" : "full-screen page and return to chat", async () => {
      await openChat();
      await panel().click();
      await side().waitFor();
      if (wide) {
        check((await side().getAttribute("data-form")) === "aside", "the form is " + (await side().getAttribute("data-form")));
        const size = page.viewportSize();
        await page.setViewportSize({ width: 900, height: size.height });
        await page.getByTestId("goal-strip").waitFor();
        check((await side().getAttribute("data-form")) === "aside", "no room beside the folded list at 900");
        await page.getByTestId("toggle-goals").click();
        await waitFor(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-form") === "page");
        await page.setViewportSize(size);
        await waitFor(() => document.querySelector("[data-testid=side-panel]")?.getAttribute("data-form") === "aside");
        return "aside at 1280 and 900, page beside the unfolded list, aside again";
      }
      await finishAnimations(side());
      const box = await side().boundingBox(), { width, height } = page.viewportSize();
      check((await side().getAttribute("data-form")) === "page" && box.x === 0 && box.y === 0 && box.width === width && box.height === height, "sidebar bounds " + JSON.stringify(box));
      check(!(await page.getByTestId("side-grab").count()), "unexpected grabber");
      await page.goBack();
      await side().waitFor({ state: "detached" });
      check(hash() === "#/talk/ag-1", "Back went to " + hash());
      return "page, chat";
    });
    await step("the list: the agents by newest message, a dot on a chat not shown, gone after opening it and after a reload", async () => {
      const rows = page.locator(`[data-testid^=${prefix}]`);
      const dotted = () => rows.evaluateAll(rows => rows.filter(row => row.querySelector("[data-testid=talk-unseen]")).map(row => row.dataset.testid));
      // A device that has shown no chat yet: the earlier steps opened chats and this page keeps what it showed.
      await page.evaluate(() => localStorage.removeItem("lina-app:seen"));
      await openApp(page, wide ? "" : "#/talk", "&chats=demo");
      await agent(0).waitFor();
      const order = await rows.evaluateAll(rows => rows.map(row => row.dataset.testid));
      check(JSON.stringify(order) === JSON.stringify([0, 2, 1].map(i => prefix + i)), "the rows read " + JSON.stringify(order));
      const first = await dotted();
      check(JSON.stringify(first) === JSON.stringify(wide ? ["goal-talk-2"] : ["goal-talk-0", "goal-talk-2"]), "the dots read " + JSON.stringify(first));
      await agent(2).getByRole("link").click();
      await page.getByTestId("agent-talk").waitFor();
      if (!wide) await page.getByTestId("chat-back").click();
      await agent(2).getByTestId("talk-unseen").waitFor({ state: "detached" });
      await page.reload();
      await page.getByTestId("freshness-line").filter({ hasText: /^$/ }).waitFor({ state: "attached" });
      if (!wide && (await page.getByTestId("chat-back").count())) await page.getByTestId("chat-back").click();
      await agent(0).waitFor();
      const after = await dotted();
      check(!after.includes(prefix + 2), "the dot came back after a reload: " + JSON.stringify(after));
      return "order " + order.join(" ") + "; dots " + first.join(" ") + " -> " + after.join(" ");
    });
    await step("the destinations reach the nodes list through settings", async () => {
      await openApp(page, "#/talk");
      const order = await page.locator(".destinations > button").evaluateAll(rows => rows.map(row => row.dataset.testid));
      const rail = page.viewportSize().width >= 900 ? ["chat-search", "nav-preferences"] : [];
      const phone = page.viewportSize().width < 600;
      check(JSON.stringify(order) === JSON.stringify(phone ? ["nav-home", "nav-todos", "nav-desk", "nav-feed", "nav-settings"] : ["nav-home", "nav-feed", "nav-desk", ...rail, "nav-settings"]), "unexpected tabs " + order);
      await page.getByTestId("nav-settings").click();
      await page.getByTestId("nav-nodes").getByRole("link").click();
      await page.getByTestId("screen-nodes").waitFor();
      check(new URL(page.url()).hash === "#/settings/device", "the address is " + new URL(page.url()).hash);
      check(await page.getByTestId(rail.length ? "nav-preferences" : "nav-settings").getAttribute("aria-current") === "page", "the settings tab lost selection");
      return order.join(" ") + "; " + new URL(page.url()).hash;
    });
  },

  async desk(page, step) {
    const tree = page.getByTestId("screen-desk"), file = page.getByTestId("screen-file");
    await step("open the review tool from the Desk and keep a draft when returning", async () => {
      await openApp(page, "#/desk");
      const tool = page.getByTestId("desk-views").getByText("Review queue");
      await tool.click();
      const field = page.getByLabel("What to review");
      await field.fill("Review the contract");
      await page.goBack();
      await tool.click();
      check(await field.inputValue() === "Review the contract", "lost the draft when reopening the tool");
      return field.inputValue();
    });
    await step("open a PDF from the Desk inbox", async () => {
      await openApp(page, "#/talk");
      await page.getByRole("navigation").getByRole("button", { name: "데스크", exact: true }).click();
      await tree.getByRole("link", { name: "quote.pdf" }).click();
      await file.locator("canvas").waitFor();
      return new URL(page.url()).hash;
    });
    await step("follow a nested text link and close it to see its folder", async () => {
      await openApp(page, "#/desk/studio/notes/mix/take-1.txt");
      await file.getByText(/vocal -3 dB/).waitFor();
      await page.getByRole("banner").getByRole("button", { name: "데스크", exact: true }).click();
      await file.waitFor({ state: "detached" });
      await tree.getByRole("link", { name: "take-1.txt" }).waitFor();
      return new URL(page.url()).hash;
    });
    await step("open a large file with no address and retry", async () => {
      await tree.getByRole("button", { name: "media" }).click();
      await tree.getByRole("link", { name: "session.wav" }).click();
      await file.getByText(/파일 주소 없음/).waitFor();
      await file.getByRole("button", { name: "다시 시도" }).click();
      await file.getByText(/파일 주소 없음/).waitFor();
      return text(file);
    });
    await step("search the Desk and follow the contract through its citing page and work", () => deskContext(page));
    if (page.viewportSize().width >= 900) await step("open a folder, follow the way back and filter by kind", async () => {
      await openApp(page, "#/desk");
      const way = tree.getByRole("navigation", { name: "파일", exact: true });
      await tree.getByRole("button", { name: "studio", exact: true }).click();
      await way.getByText("studio", { exact: true }).waitFor();
      await way.getByRole("button", { name: "데스크", exact: true }).click();
      await way.waitFor({ state: "detached" });
      await tree.getByRole("button", { name: "필터", exact: true }).click();
      await tree.getByRole("combobox", { name: "종류" }).click();
      await tree.getByRole("option", { name: "TXT", exact: true }).click();
      const place = tree.getByRole("heading", { name: "studio/notes/mix · TXT 1개", exact: true });
      await place.waitFor();
      return text(place);
    });
    await step("a file with a history lists its versions, compares an earlier one and closes the compare", async () => {
      await openApp(page, "#/desk/studio/notes/mix/take-1.txt", "&desk=versions");
      const versions = file.getByRole("group", { name: "버전 기록" }).getByRole("button");
      await versions.nth(2).waitFor();
      const names = await versions.allInnerTexts();
      check(JSON.stringify(names) === JSON.stringify(["v1", "v2", "v3 현재"]), "the versions read " + JSON.stringify(names));
      await versions.first().click();
      const sum = await text(file.getByTestId("version-diff-sum"));
      check(sum === "v1 → v3 · 추가 2줄 · 삭제 2줄", "the compare reads " + sum);
      check((await file.getByRole("region", { name: "파일 버전" }).getByRole("button", { name: "v1 복원", exact: true }).count()) === 1, "the earlier version has no restore");
      await file.getByRole("button", { name: "비교 닫기", exact: true }).click();
      await file.getByTestId("version-diff").waitFor({ state: "detached" });
      return names.join(" ") + "; " + sum;
    });
  },

  async settings(page, step) {
    await step("show current goals on the agents page in Settings", async () => {
      await openApp(page, "#/settings/agents");
      const doing = await text(page.getByTestId("settings-doing"));
      check(doing.includes("릴리스 노트 정리") && !doing.includes("중단됨"), "current work reads " + doing);
      return doing;
    });
    const header = page.getByRole("banner");
    await step("open the profile menu from the owner's card; it starts on its notices row", async () => {
      await openApp(page, "#/talk");
      check(!await page.getByTestId("notification-switch").count(), "the notification switch shows on Home");
      await page.getByRole("button", { name: "나", exact: true }).click();
      await page.getByTestId("person").click();
      const menu = page.getByTestId("profile-menu"), bell = menu.getByTestId("bell");
      await bell.waitFor();
      if (page.viewportSize().width > 900) check(await bell.evaluate((element) => element === document.activeElement), "the menu did not open on its notices row");
      if (page.viewportSize().width > 900) await page.keyboard.press("Escape"); else await page.goBack();
      await menu.waitFor({ state: "detached" });
      check(await page.getByTestId("person").evaluate((element) => element === document.activeElement), "closing the menu did not return the focus to the owner's card");
      await page.getByTestId("person").click();
      await bell.waitFor();
      return "opened, closed and opened again";
    });
    await step("turn every device's notifications off in the profile menu and on again on Me; both always show the same", async () => {
      const wide = page.viewportSize().width > 900, menu = page.getByTestId("profile-menu"), me = page.getByTestId("me-quick");
      const press = async (from, before, after, on) => {
        // The keyboard passes from the notices to the switch and on to the scheme.
        await before.focus();
        await page.keyboard.press("Tab");
        const toggle = from.getByTestId("notification-switch"), word = on ? "켜짐" : "꺼짐";
        check(await toggle.evaluate((element) => element === document.activeElement), "Tab did not go from the notices to the switch");
        await page.keyboard.press("Space");
        for (const place of [menu, me]) {
          if (!await place.count()) continue;
          // A phone's profile page covers Me, so its switch is read without being seen.
          await place.locator('[data-testid="notification-switch"][aria-checked="' + on + '"]').waitFor({ state: "attached" });
          check((await place.getByTestId("notification-switch").textContent()).includes(word), "a switch does not say " + word);
        }
        check(await page.getByRole("dialog").count() === (wide && from === menu ? 1 : 0), "the switch opened another dialog");
        await page.keyboard.press("Tab");
        check(await after.evaluate((element) => element === document.activeElement), "Tab did not go from the switch to the scheme");
      };
      await press(menu, menu.getByTestId("bell"), page.getByTestId("theme-light"), false);
      if (wide) await page.keyboard.press("Escape"); else await page.goBack();
      await menu.waitFor({ state: "detached" });
      await press(me, page.getByTestId("me-bell"), page.getByTestId("me-theme-light"), true);
      await page.getByTestId("person").click();
      check(await menu.getByTestId("notification-switch").getAttribute("aria-checked") === "true", "the menu does not show what was chosen on Me");
      return "off in the menu, on again on Me";
    });
    await step("choose each scheme in the same menu; Me shows the choice, a reload keeps it and the system scheme stores none", async () => {
      const chosen = () => page.evaluate(() => [document.documentElement.dataset.theme ?? null, localStorage.getItem("lina-app:theme")]);
      for (const scheme of ["dark", "light", "system"]) {
        await page.getByTestId("theme-" + scheme).click();
        const want = scheme === "system" ? null : scheme, read = await chosen();
        check(read.every((value) => value === want), "after " + scheme + " the page and the store hold " + JSON.stringify(read));
        check(await page.getByTestId("me-theme-" + scheme).getAttribute("aria-pressed") === "true", "Me does not show the " + scheme + " scheme");
      }
      for (const scheme of ["light", "dark"]) {
        await page.getByTestId("theme-" + scheme).click();
        await page.reload();
        // A phone keeps the profile page over the card.
        await page.getByTestId(page.viewportSize().width > 900 ? "person" : "theme-" + scheme).waitFor();
        check((await chosen())[0] === scheme, "a reload lost the " + scheme + " scheme");
        if (page.viewportSize().width > 900) await page.getByTestId("person").click();
      }
      await page.getByTestId("theme-system").click();
      return "dark, light, system; light and dark after a reload";
    });
    await step("open the notice switch and inspect usage, connections and the gateway", async () => {
      await page.getByTestId("profile-menu").getByRole("link", { name: "설정", exact: true }).click();
      // A wide window changes the page from the menu beside it. A phone goes Back to the index first.
      const wide = page.viewportSize().width > 900, back = header.getByRole("button", { name: "설정", exact: true });
      const section = async (name) => {
        if (!wide && await back.count()) await back.click();
        await page.getByTestId((wide ? "menu-" : "index-") + name).getByRole("link").click();
        await page.locator('[data-testid="setting-page"][data-page="' + name + '"]').waitFor();
      };
      await section("alerts");
      await page.getByTestId("push-switch").waitFor();
      await section("usage");
      await page.getByTestId("usage-total").waitFor();
      await section("connections");
      await page.getByTestId("settings-connections").waitFor();
      await page.getByTestId("model-gateway").getByText("연결됨", { exact: true }).waitFor();
      return "notice switch, totals, connections and the gateway visible";
    });
    await step("read the tokens of each use in a chosen period", async () => {
      await openApp(page, "#/settings/usage", "&usage=demo");
      const uses = page.getByTestId("usage-use");
      await uses.first().waitFor();
      const read = async () => (await uses.allInnerTexts()).map((line) => line.replace(/\s+/g, " "));
      const month = await read();
      check(month.length === 7 && month[0] === "목표 작업 미집계 3건 54% 892,400 토큰", "the uses of the month read " + JSON.stringify(month));
      await page.getByRole("radiogroup", { name: "기간" }).getByRole("radio", { name: "오늘" }).click();
      const today = await read();
      check(today[0] === "목표 작업 53% 40,000 토큰", "the uses of today read " + JSON.stringify(today));
      check(await page.getByTestId("usage-agent").count() > 0, "the agents are not listed");
      return month.join(" / ");
    });
    await step("read one line per service for what is left, without a model name", async () => {
      await openApp(page, "#/settings");
      await page.getByTestId("settings-search").fill("한도");
      await page.getByTestId("settings-result").locator('a[href="#/settings/accounts"]').click();
      await page.locator('[data-testid="setting-page"][data-page="accounts"]').waitFor();
      const lines = page.getByTestId("settings-remaining").getByTestId("service-quota");
      await lines.first().waitFor();
      const read = (await lines.allInnerTexts()).map((line) => line.replace(/\s+/g, " "));
      check(read.length === 2 && read[0].startsWith("ChatGPT 다 씀 · ") && read[1].startsWith("Claude 가장 적은 한도 · 남은 양 40% · "), "the services read " + JSON.stringify(read));
      check(!read.join().includes("model-"), "a line names a model: " + JSON.stringify(read));
      return read.join(" / ");
    });
    await step("read each account that gives nothing under its service, by its number alone", async () => {
      await openApp(page, "#/settings/accounts", "&settings=accounts");
      const lines = page.getByTestId("settings-remaining").getByTestId("service-quota");
      await lines.first().waitFor();
      const read = (await lines.allInnerTexts()).map((line) => line.replace(/\s+/g, " ").trim());
      const wanted = [/^ChatGPT 쓸 수 있는 계정 없음 계정 1 일시 중지됨 계정 2 로그인 필요$/, /^Claude 가장 적은 한도 · 남은 양 40% · \d+일 후 계정 1 다 씀 · \d+일 후 계정 3 로그인 필요 계정 4 확인 못 함 · 9시간 전 측정 · 남은 양 90%$/, /^Grok 확인 못 함 · 7시간 전 측정 · 가장 적은 한도 · 남은 양 40%$/, /^Gemini 확인 못 함$/, /^Antigravity 확인 못 함$/, /^Cursor 확인 못 함 · 측정 시각 모름 · 남은 양 55%$/];
      check(read.length === wanted.length && wanted.every((line, index) => line.test(read[index])), "the services read " + JSON.stringify(read));
      const html = await page.getByTestId("settings-remaining").innerHTML();
      check(!/digest-|plan-max|weekly|monthly|custom:|model-/.test(html), "a line shows an id, a plan or a limit's key");
      check(await lines.locator("progress").count() === 1, "a service without a current amount has a bar");
      return read.join(" / ");
    });
    await step("read a gateway that could not be read as a failed read, not as no service", async () => {
      await openApp(page, "#/settings/accounts", "&settings=models-down");
      const list = page.getByTestId("settings-remaining");
      await list.getByText("읽기 실패", { exact: true }).waitFor();
      check(!await list.getByTestId("service-quota").count() && !(await list.innerText()).includes("없음"), "the list reads " + await list.innerText());
      await openApp(page, "#/settings", "&settings=models-down");
      await page.getByTestId("index-accounts").getByText("읽기 실패", { exact: true }).waitFor();
      return "읽기 실패 on the page and on its row";
    });
    await step("name no model and no command in the history and before an undo", async () => {
      await openApp(page, "#/settings/history");
      await page.evaluate(() => {
        window.__linaSettingsElsewhere.write({ worker: { models: { aliases: { quick: { provider: "openai", id: "hidden-old" } } } } });
        window.__linaSettingsElsewhere.write({ worker: { models: { aliases: { quick: { id: "hidden-new" } } }, runners: { codex: { argv: ["codex", "--model", "hidden-new"] } } } });
      });
      const values = page.getByTestId("latest-values"), question = page.getByTestId("rollback-question");
      await values.getByText("quick 별칭 바뀜", { exact: true }).waitFor();
      await page.locator('[data-testid="rollback"]:enabled').click();
      for (const place of [values, question]) for (const line of ["quick 별칭 바뀜", "Codex 명령 바뀜"]) await place.getByText(line, { exact: true }).waitFor();
      check(!(await page.content()).includes("hidden-"), "a model's name is on the page");
      const read = (await question.innerText()).replace(/\s+/g, " ");
      await page.getByTestId("rollback-cancel").click();
      return read;
    });
    await step("open Settings from the removed model pages' addresses and find nothing under their names", async () => {
      for (const former of ["#/settings/models", "#/settings/fallback", "#/settings/runner/codex/model", "#/settings/runner/a%2Fb/model"]) {
        await openApp(page, former);
        await page.getByTestId("screen-settings").waitFor();
        check(new URL(page.url()).hash === "#/settings", "the address stays " + page.url());
        check(!await page.locator("[data-testid=index-models], [data-testid=menu-models]").count(), "the models page is still listed");
      }
      for (const name of ["용도별 모델", "대체 모델"]) {
        await page.getByTestId("settings-search").fill(name);
        await page.getByTestId("settings-none").waitFor();
      }
      return "#/settings each time, no result";
    });
    await step("find a setting by another name, read an empty result and leave the search with Escape", async () => {
      await openApp(page, "#/settings");
      const field = page.getByTestId("settings-search"), results = page.getByTestId("settings-result");
      await field.fill("커넥터");
      const found = results.locator('a[href="#/settings/connections"]').first();
      await found.waitFor();
      const line = await found.innerText();
      check(line.includes("설정"), "the result shows no path: " + line);
      await field.fill("없는설정이름");
      await page.getByTestId("settings-none").waitFor();
      check(!await results.count(), "a result is left beside the empty state");
      await field.press("Escape");
      check(await field.inputValue() === "" && new URL(page.url()).hash === "#/settings", "Escape did more than clear the search");
      return line.replace(/\s+/g, " ");
    });
    await step("save a spending limit by keyboard, and keep the typed text over the limit in force when it is invalid, overtaken or refused", async () => {
      const group = page.getByTestId("settings-spending"), field = (name) => group.getByRole("textbox", { name });
      const writes = () => page.evaluate(() => window.__linaSettingsWrites.map(({ status }) => status).join());
      await openApp(page, "#/settings/advanced");
      const read = [];
      for (const name of ["하루 지출 상한", "월 지출 상한", "지출 초과 허용 (%)"]) read.push(await field(name).inputValue());
      check(read.join() === "120,600,50", "the limits in force read " + read.join());
      const day = field("하루 지출 상한"), month = field("월 지출 상한");
      await day.fill("1.0000001");
      await day.press("Enter");
      await group.getByRole("alert").getByText("0부터 9007199254.740991까지, 소수 6자리까지", { exact: true }).waitFor();
      check(await writes() === "", "an invalid limit was sent");
      await day.fill("200.5");
      await day.press("Enter");
      await group.getByText("적용 중").waitFor({ state: "detached" });
      check(await day.inputValue() === "200.5" && await writes() === "200", "the day reads " + await day.inputValue() + " after the writes " + await writes());
      await month.fill("90");
      await page.evaluate(() => window.__linaSettingsElsewhere.write({ spending: { day: 300000000, month: 700000000, margin_percent: 10 } }));
      await group.getByText("적용 중 700", { exact: true }).waitFor();
      check(await month.inputValue() === "90" && await day.inputValue() === "300", "after a change from elsewhere the day reads " + await day.inputValue() + " and the month " + await month.inputValue());
      await openApp(page, "#/settings/advanced", "&settings=refused");
      await day.fill("200");
      await group.getByRole("button", { name: "저장", exact: true }).click();
      const refusal = group.getByRole("alert");
      await refusal.waitFor();
      await group.getByText("적용 중 120", { exact: true }).waitFor();
      check(await day.inputValue() === "200", "a refused save left " + await day.inputValue());
      return "120, 600, 50; 200.5 saved; 90 over 700; " + await refusal.innerText();
    });
    await step("choose no thinking and maximum on the same runner", async () => {
      await openApp(page, "#/settings/runner/claude/effort");
      for (const name of ["없음", "최대"]) {
        await page.getByRole("radio", { name, exact: true }).click();
        await page.getByRole("radio", { name, exact: true, checked: true }).waitFor();
      }
      await header.getByRole("button", { name: "Claude Code", exact: true }).click();
      await page.locator('[data-testid="setting-page"][data-page="runner/claude"]').waitFor();
      await page.getByText("Claude Code", { exact: true }).first().waitFor();
      await page.getByText("최대", { exact: true }).first().waitFor();
      await settled(page);
      return "없음 → 최대, Claude Code";
    });
    await step("name the side to update for a core of another release, and nothing for the app's own or an unknown one", async () => {
      const release = packageVersion(), notice = page.getByTestId("version-notice");
      const cases = [["0.0.1", release === "0.0.1" ? null : "코어 업데이트 필요"], ["99.0.0", "앱 업데이트 필요"], [release + "-nightly.20261220", null], ["unknown", null]];
      for (const [core, line] of cases) {
        await openApp(page, "#/settings/advanced", "&core=" + encodeURIComponent(core));
        await page.getByTestId("version-core").getByText(core, { exact: true }).waitFor();
        if (line) await notice.getByText(line, { exact: true }).waitFor();
        else check(!await notice.count(), "a core at " + core + " shows " + (await notice.allInnerTexts()).join());
      }
      return cases.map(([, line]) => line ?? "none").join(", ");
    });
  },

  async "pair-device"(page, step) {
    const sheet = page.getByTestId("pair-sheet"), qr = page.getByRole("img", { name: "기기 연결 QR" });
    await step("the devices page makes a QR for a named device and says how long it is valid", async () => {
      await openApp(page, "#/settings/devices");
      await page.getByTestId("device-pair").click();
      await page.getByRole("textbox", { name: "기기 이름" }).fill("거실 태블릿");
      await page.getByTestId("pair-start").click();
      await qr.waitFor({ timeout: 3_000 });
      check(/^[A-HJ-NP-Z2-9]{10}$/.test(await page.getByTestId("pair-code").innerText()), "the code does not stand under the QR");
      const line = await page.getByTestId("pair-state").innerText();
      check(line === "거실 태블릿 · 10분 동안 유효", "the state reads " + line);
      return line;
    });
    await step("once a device has used the QR it is gone and the pairing stands under its name", async () => {
      await sheet.and(page.locator("[data-step=joined]")).waitFor({ timeout: 10_000 });
      check(await qr.count() === 0, "the used QR is still drawn");
      const line = await page.getByTestId("pair-done").innerText();
      check(line === "거실 태블릿 · 연결됨", "the pairing reads " + line);
      return line;
    });
    await step("the pairing can be ended there", async () => {
      await page.getByTestId("pair-remove").click();
      await sheet.waitFor({ state: "detached", timeout: 3_000 });
      const notice = await page.getByTestId("toast").innerText();
      check(notice === "거실 태블릿 연결 해제됨", "the notice reads " + notice);
      return notice;
    });
    await step("a code nobody made stops at the code check, and the address drops it", async () => {
      const code = "ABCDEFGHJK";
      await page.goto("about:blank");
      await page.goto(APP_PATH + "#pair=" + code);
      await page.getByTestId("pair-checks").waitFor({ timeout: 3_000 });
      const states = await page.getByTestId("pair-checks").locator("li").evaluateAll((rows) => rows.map((row) => row.dataset.state));
      check(states.join() === "done,done,failed", "the checks read " + states.join());
      const line = await page.getByRole("alert").innerText();
      check(line === "쓸 수 없는 코드 · 새 QR 필요", "the alert reads " + line);
      check(!page.url().includes(code), "the address still holds the code");
      return line;
    });
  },

  async nodes(page, step) {
    const COMMAND = /^lina-node join http:\/\/127\.0\.0\.1:\d+ k7m2-p9x4$/;
    const rows = () => page.getByTestId("node-row");
    await step("the screen lists the work nodes: a connected one, and the failing tools named with what failed", async () => {
      await openApp(page, "#/nodes");
      await rows().first().waitFor();
      const lines = await rows().allInnerTexts();
      check(await page.getByTestId("screen-nodes").locator("ul").count() === 1, "the nodes stand in more than one list");
      const capacity = await rows().first().locator(".sub").innerText();
      check(capacity === "사용 가능 · 메모리 6 GB · 프로세서 2.5개 · GPU 0개", "unexpected node capacity " + capacity);
      check(lines.length === 3, "the rows read " + JSON.stringify(lines));
      check(lines.some((line) => line.includes("연결됨 · 탐색 로그인 필요")) && lines.some((line) => line.includes("연결 끊김 · 글결 시간 초과")), "no row says what failed: " + JSON.stringify(lines));
      return lines.map((line) => line.replace(/\s+/g, " ")).join(" | ");
    });
    await step("a row opens the node's own page", async () => {
      await rows().first().getByRole("link").click();
      const frame = page.getByTestId("detail-frame");
      await frame.getByTestId("device-page").waitFor();
      const load = (await frame.getByTestId("node-load").innerText()).replace(/\s+/g, " ");
      check(load === "작업 / 한도 2 / 2", "the node's load reads " + load);
      await frame.getByRole("switch", { name: "새 작업 받기", exact: true }).waitFor();
      const wide = page.viewportSize().width > 900;
      // A phone slides the node over the list, which is still drawn until the slide ends.
      await page.getByTestId("screen-nodes").waitFor({ state: wide ? "detached" : "hidden" });
      if (wide) check((await page.getByTestId("settings-menu").locator("[aria-current=page]").innerText()).includes(decodeURIComponent(new URL(page.url()).hash.split("/").pop())), "the menu does not mark the open device");
      check(await frame.getAttribute("data-frame") === (wide ? "panel" : "page"), "unexpected node detail form");
      check(new URL(page.url()).hash.startsWith("#/settings/device/"), "the address is " + new URL(page.url()).hash);
      await page.goBack();
      await frame.waitFor({ state: "detached" });
      await page.getByTestId("screen-nodes").waitFor();
      return "back on #/nodes";
    });
    await step("a node's page tells an allowed permission from a denied one and from one nobody checked", async () => {
      await rows().filter({ hasText: "탐색 로그인 필요" }).getByRole("link").click();
      const permissions = await text(page.getByTestId("node-permissions")), facts = await text(page.getByTestId("node-facts"));
      check(/화면 기록\s*허용됨\s*화면 제어\s*거부됨\s*브라우저\s*확인 안 됨/.test(permissions), "the permissions read " + permissions);
      check(facts.includes("기기 전체") && !facts.includes("마지막 값"), "the measured facts read " + facts);
      await page.screenshot({ animations: "disabled", path: path.join(evidenceRoot, "nodes", `permissions-${page.viewportSize().width}.png`) });
      await page.getByTestId("back").click();
      await page.getByTestId("detail-frame").waitFor({ state: "detached" });
      return permissions;
    });
    await step("a disconnected node shows its last values with their time, and Back returns to the list", async () => {
      await rows().filter({ hasText: "연결 끊김" }).getByRole("link").click();
      const status = await text(page.getByTestId("node-status")), facts = await text(page.getByTestId("node-facts")), permissions = await text(page.getByTestId("node-permissions"));
      check(status === "연결 끊김 · 글결 시간 초과 · 마지막 확인 3시간 전", "the status line reads " + status);
      check(["마지막 값 3시간 전", "리눅스", "x86_64", "컨테이너 슬롯", "40 GB"].every((word) => facts.includes(word)), "the measured facts read " + facts);
      check(permissions.split("확인 안 됨").length === 4 && permissions.includes("마지막 값 3시간 전") && permissions.includes("글결 시간 초과 · 탐색 정상"), "the permissions read " + permissions);
      check(!(await text(page.getByTestId("device-page"))).includes("사용 가능"), "a disconnected node reads as usable");
      await page.screenshot({ animations: "disabled", path: path.join(evidenceRoot, "nodes", `offline-${page.viewportSize().width}.png`) });
      await page.getByTestId("back").click();
      await page.getByTestId("detail-frame").waitFor({ state: "detached" });
      await page.getByTestId("screen-nodes").waitFor();
      check(new URL(page.url()).hash === "#/nodes", "Back opened " + new URL(page.url()).hash);
      return status + "; " + facts;
    });
    const tool = page.getByTestId("machine-tool").filter({ hasText: "글결" });
    const captureLogin = (state) => page.screenshot({ animations: "disabled", path: path.join(evidenceRoot, "nodes", `login-${state}-${page.viewportSize().width}.png`) });
    await step("only the checked tool shows signed in", async () => {
      await rows().filter({ has: page.getByText("연결됨", { exact: true }) }).getByRole("link").click();
      await tool.getByText(/로그인 여부 미확인/).waitFor();
      await page.getByTestId("machine-tool").filter({ hasText: "탐색" }).getByText(/로그인됨/).waitFor();
      await captureLogin("results");
      return (await page.getByTestId("machine-tool").allInnerTexts()).join(" | ");
    });
    const requestLogin = async () => {
      await tool.getByRole("button", { name: "글결 로그인", exact: true }).click();
      await tool.getByText(/로그인 요청됨/).waitFor();
      await tool.getByRole("button", { name: "글결 로그인 취소" }).waitFor();
      return text(tool);
    };
    await step("request a tool sign-in", requestLogin);
    await step("cancellation ends the request without restarting it", async () => {
      await tool.getByRole("button", { name: "글결 로그인 취소" }).click();
      await tool.getByText(/로그인 취소됨/).waitFor();
      await captureLogin("cancelled");
      return text(tool);
    });
    await step("retry only on a new click", async () => {
      const pending = await requestLogin();
      await captureLogin("retry");
      await page.goBack();
      await page.getByTestId("detail-frame").waitFor({ state: "detached" });
      return pending;
    });
    await step("a name a node already has is refused in words, and the form stays on the name", async () => {
      const taken = (await rows().first().locator(".title").innerText()).trim();
      await page.getByTestId("node-join").click();
      await page.getByTestId("node-sheet").waitFor();
      if (page.viewportSize().width <= 900) check(await page.getByTestId("node-sheet").getAttribute("data-frame") === "page", "missing node page");
      await page.getByRole("textbox", { name: "노드 이름" }).fill(taken);
      await page.getByTestId("node-invite").click();
      await waitCheck(page.getByTestId("write-error").filter({ hasText: "이미 참여한 이름" }).waitFor({ timeout: 3_000 }), "the refusal is not shown");
      check((await page.getByTestId("node-sheet").getAttribute("data-step")) === "naming" && (await page.getByTestId("node-command").count()) === 0, "the form left the name");
      await page.getByTestId("node-close").click();
      return "refused: " + taken;
    });
    const phone = page.viewportSize().width <= 900;
    const invite = async (name) => {
      await page.getByTestId("node-join").click();
      await page.getByTestId("node-sheet").waitFor();
      if (phone) check(await page.getByTestId("node-sheet").getAttribute("data-frame") === "page", "missing node page");
      await page.getByRole("textbox", { name: "노드 이름" }).fill(name);
      await page.getByTestId("node-invite").click();
      await waitCheck(page.getByTestId("node-command").waitFor({ timeout: 3_000 }), "no command after the invite");
      const command = (await page.getByTestId("node-command").innerText()).trim();
      check(COMMAND.test(command), "the command reads " + command);
      check((await page.getByTestId("node-waiting").innerText()) === "참여 대기 · 10분 동안 유효", "the wait line reads " + (await page.getByTestId("node-waiting").innerText()));
      check((await page.getByTestId("node-copy").innerText()) === "복사", "no copy button");
      return command;
    };
    const nodeRow = (name, status) => rows().filter({ has: page.getByText(name, { exact: true }) }).filter({ has: page.getByText(status, { exact: true }) });
    await step("one button joins a node: the command with the code and its time, the node listed as waiting, then joined with what it measured", async () => {
      const command = await invite("새 노드");
      // The phone form makes the underlying list inert. Check it visibly on Back as well.
      await waitCheck(nodeRow("새 노드", "참여 대기").waitFor({ state: phone ? "attached" : "visible", timeout: 3_000 }), "the invited node is not listed as waiting");
      await page.getByTestId("node-sheet").and(page.locator("[data-step=joined]")).waitFor({ timeout: 10_000 });
      const measured = await page.getByTestId("node-measured").innerText();
      check(measured === "리눅스 · x86_64 · 프로세서 8개 · 메모리 16 GB · GPU 0개", "the node measured " + measured);
      await page.getByTestId("node-close").click();
      await waitCheck(nodeRow("새 노드", "연결됨").waitFor({ timeout: 3_000 }), "the joined node is not listed as connected");
      const joined = await page.evaluate(() => window.__linaScene.devices.nodes.find((n) => n.name === "새 노드")?.joined);
      check(joined === true, "the record does not hold the node as joined");
      return command + "; " + measured;
    });
    await step("a node's page renames it and moves to the new address, and a new token waits for the node's name before it shows the new command", async () => {
      await rows().filter({ hasText: "새 노드" }).getByRole("link").click();
      await page.getByTestId("node-rename").click();
      const sheet = page.getByTestId("node-action-sheet");
      if (page.viewportSize().width <= 900) check(await sheet.getAttribute("data-frame") === "page", "missing action page");
      await sheet.getByRole("textbox", { name: "노드 이름" }).fill("다른 노드");
      await page.getByTestId("node-save").click();
      await page.waitForURL((url) => url.hash === "#/settings/device/" + encodeURIComponent("다른 노드"), { timeout: 3_000 });
      await page.getByTestId("node-renew").click();
      check((await page.getByTestId("node-confirm-text").innerText()) === "다른 노드 · 토큰 교체", "the confirmation does not name the node");
      check(await page.getByTestId("node-confirm").isDisabled(), "the button is on before the name is typed");
      await sheet.getByRole("textbox", { name: "노드 이름" }).fill("다른 노드");
      await page.getByTestId("node-confirm").click();
      await waitCheck(page.getByTestId("node-command").waitFor({ timeout: 3_000 }), "no command after the new token");
      const command = (await page.getByTestId("node-command").innerText()).trim();
      check(COMMAND.test(command), "the command reads " + command);
      return "renamed to 다른 노드; " + command;
    });
    await step("renewed token waits for a fresh report before showing measurements", async () => {
      await page.waitForFunction(() => window.__linaScene.devices.nodes.some(
        (n) => n.name === "다른 노드" && n.joined && !n.reported && n.seenAt !== null,
      ));
      await page.getByTestId("node-waiting").waitFor();
      check(await page.getByTestId("node-measured").count() === 0, "previous measurements shown");
      await page.getByTestId("node-joined").waitFor({ timeout: 10_000 });
      return page.getByTestId("node-measured").innerText();
    });
    await step("removal waits for the node's name and goes back to the list without the node", async () => {
      await page.getByTestId("node-close").click();
      await page.getByTestId("node-remove").click();
      check((await page.getByTestId("node-confirm-text").innerText()) === "다른 노드 · 노드 제거", "the confirmation does not name the node");
      await page.getByTestId("node-action-sheet").getByRole("textbox", { name: "노드 이름" }).fill("다른 노드");
      await page.getByTestId("node-confirm").click();
      await page.waitForURL((url) => url.hash === "#/nodes", { timeout: 3_000 });
      await waitCheck(rows().filter({ hasText: "다른 노드" }).waitFor({ state: "detached", timeout: 3_000 }), "the removed node is still listed");
      return "removed";
    });
    if (phone) await step("Back from an invitation shows the waiting row before the node joins", async () => {
      await invite("대기 노드");
      await page.getByTestId("node-close").click();
      await page.getByTestId("node-sheet").waitFor({ state: "detached" });
      await settled(page);
      const waiting = nodeRow("대기 노드", "참여 대기");
      await waiting.waitFor({ timeout: 3_000 });
      return waiting.innerText();
    });
  },

  async talk(page, step) {
    const phone = page.viewportSize().width < 900;
    const openList = async () => {
      await openApp(page, "#/talk/ag-1");
      if (phone) await page.getByRole("button", { name: "뒤로", exact: true }).click();
      const list = page.getByTestId("goal-list");
      await list.waitFor();
      return list;
    };
    await step("open a goal conversation, then switch to the keeper's ordinary conversation", async () => {
      const list = await openList();
      const everyone = list.getByLabel("전체 에이전트");
      check(await everyone.getAttribute("aria-pressed") === "true", "the list did not start at everyone");
      await list.getByTestId("goal-talk-0").getByTestId("talk-preview").waitFor();
      check(await text(list.getByTestId("goal-talk-0").locator(".goal-agent-state")) === "진행 중", "missing agent status");
      await list.getByLabel("Pesk 목표만 보기").click();
      check(await list.locator(".goal-agent").count() === 1, "the face filter did not narrow the groups");
      await everyone.click();
      check(await list.locator(".goal-agent").count() === 3, "the people icon did not restore all groups");
      await list.getByLabel("Pesk 목표만 보기").click();
      const row = list.locator('[data-goal="G1"] a'), before = page.url();
      await row.focus();
      await page.keyboard.down("Space");
      await list.getByTestId("goal-solo").getByText("릴리스 노트 정리", { exact: true }).waitFor();
      await page.keyboard.up("Space");
      await list.getByTestId("goal-solo").waitFor({ state: "detached" });
      check(page.url() === before, "releasing the goal preview navigated away");
      await row.click();
      const thread = page.getByTestId("goal-thread");
      await thread.getByText("깨지는 변경은 맨 위에 올려 주세요.").waitFor();
      check((await list.isVisible()) === !phone, "the wrong number of panes remained open");
      // The header: the title renames in place and gives way to its field; the ways out stand in its menu on desktop.
      const head = page.locator(".thread-head"), openMenu = async () => { if (!phone) await head.getByRole("button", { name: "목표 메뉴" }).click(); };
      await head.getByRole("button", { name: "릴리스 노트 정리 이름 바꾸기" }).click();
      const name = page.getByRole("textbox", { name: "목표 이름" });
      check((await name.inputValue()) === "릴리스 노트 정리", "the name field does not hold the goal's title");
      check((await page.getByTestId("goal-rename").getByRole("button").evaluateAll((all) => all.map((each) => each.getAttribute("aria-label")))).join(" ") === "저장 취소", "the name field lacks 저장 and 취소");
      await name.press("Escape");
      await head.getByRole("button", { name: "릴리스 노트 정리 이름 바꾸기" }).waitFor();
      await openMenu();
      await head.getByRole("link", { name: "진행 상황과 결과물" }).click();
      await page.getByTestId("screen-goal").waitFor();
      await page.goBack();
      await thread.getByText("깨지는 변경은 맨 위에 올려 주세요.").waitFor();
      await thread.locator("textarea").fill("Release draft");
      await openMenu();
      await page.getByRole("link", { name: "Pesk 일반 대화" }).click();
      check((await page.getByTestId("agent-talk").locator("textarea").inputValue()) === "", "a goal draft crossed into chat");
      return new URL(page.url()).hash;
    });
    await step("hover on desktop or hold a goal on a phone to reveal its related-work button, then open and close related work", async () => {
      const list = await openList(), row = list.locator('[data-goal="G2"]'), button = row.getByRole("button");
      const preview = list.getByTestId("goal-solo").getByText("결제 화면 개편", { exact: true });
      await row.waitFor();
      await page.mouse.move(0, 0);
      check(await button.evaluate(el => getComputedStyle(el).opacity === "0" && getComputedStyle(el).pointerEvents === "none"), "the button occupies the row at rest");
      await row.getByRole("link").hover();
      if (phone) {
        await page.mouse.down();
        await preview.waitFor();
        await page.mouse.up();
        await preview.waitFor({ state: "detached" });
      }
      await page.waitForFunction(el => getComputedStyle(el).opacity === "1" && getComputedStyle(el).pointerEvents !== "none", await button.elementHandle());
      await button.click();
      if (phone) {
        const view = page.getByTestId("goal-related");
        await view.getByText("결제 화면 개편", { exact: true }).waitFor();
        const address = hashOf(page);
        check(address === "#/talk?goal=G2&page=related", "the connection view is at " + address);
        await page.reload();
        await view.getByText("결제 화면 개편", { exact: true }).waitFor();
        await page.getByTestId("page-back").click();
        await view.waitFor({ state: "detached" });
        await list.waitFor();
        return "hidden at rest, revealed by long press, opened at " + address + ", kept on reload, Back to the list";
      }
      await preview.waitFor();
      check((await button.getAttribute("aria-label")) === "결제 화면 개편 · 관련 작업 닫기", "the open button is named " + (await button.getAttribute("aria-label")));
      await page.keyboard.press("Escape");
      await list.getByTestId("goal-solo").waitFor({ state: "detached" });
      return "hidden at rest, revealed by hover, opened and closed";
    });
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
    await step("a to-do another agent prepared: its face on the row, its record on the open row and the detail, nothing on a plain to-do (lina#60)", async () => {
      await openApp(page, "#/todos", "&todos=prepared");
      const scene = await page.evaluate(() => window.__linaScene), name = (id) => scene.agents.agents.find((a) => a.id === id).name;
      const desk = scene.rows.find((row) => row.id === "T16"), run = scene.rows.find((row) => row.id === "T17").todo.prepared.results.run;
      const row = page.locator('[data-testid=todo-row][data-id="T16"]');
      check(await row.getByTestId("todo-assigned").getAttribute("aria-label") === `${name(desk.todo.assignedAgent)} 맡음`, "the row has no assigned face");
      check(await page.locator('[data-testid=todo-row][data-id="T3"]').locator("[data-testid=todo-assigned], [data-testid=prepared]").count() === 0, "a plain to-do draws more");
      await row.locator(".row-button").click();
      const open = row.getByTestId("todo-open").getByTestId("prepared");
      check((await open.innerText()).includes("남은 일 · 계약금 결제"), "the open row has no needs line");
      check(await open.getByRole("link", { name: "quote.pdf" }).getAttribute("href") === "#/desk/inbox/quote.pdf", "the Desk link is wrong");
      await openApp(page, "#/items/T17", "&todos=prepared");
      const box = page.getByTestId("item-prepared");
      await box.getByRole("link", { name: "contract.pdf" }).click();
      check(new URL(page.url()).hash === `#/runs/${run}/contract.pdf`, "the run's file opened " + new URL(page.url()).hash);
      await openApp(page, "#/items/T3", "&todos=prepared");
      check(await page.getByTestId("item-prepared").count() === 0, "a plain to-do has a 준비 box");
      return "T16 desk quote.pdf; T17 run " + run + "/contract.pdf; T3 none";
    });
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
      await waitCheck(page.getByRole("button", { name: "영수증 정리 완료로 표시" }).waitFor({ timeout: 3_000 }), "the new row is not drawn");
      check((await field.inputValue()) === "", "the field kept its text");
      check((await page.getByTestId("toast").count()) === 0, "the add showed a toast");
      const rows = await page.evaluate(() => window.__linaScene.rows.filter((row) => row.title === "영수증 정리").map((row) => row.kind + " " + row.state));
      check(rows.length === 1 && rows[0] === "todo waiting", "the record holds " + JSON.stringify(rows));
      return "row 영수증 정리, record " + rows[0];
    });
  },

  async connection(page, step) {
    await openApp(page, "#/todos");
    // Its own context with the service worker blocked: the app's worker passes reads past page.route.
    const context = await touchContext(page, { serviceWorkers: "block", storageState: keptTokenAt(page) });
    try {
      const own = await context.newPage();
      const { cut } = await serveScene(own);
      const banner = own.getByTestId("connection-banner");
      const said = own.getByTestId("connection-status");
      const rows = own.getByTestId("todo-row");
      let count = 0;
      await step("connected: the to-dos carry no banner", async () => {
        await own.goto("/app/#/todos");
        await freshnessReads(own, "");
        count = await rows.count();
        check(count > 0, "no to-do row");
        check((await banner.count()) === 0, "a banner over a live list");
        check((await text(said)) === "", "an outage is read out over a live list");
        return count + " rows, no banner";
      });
      await step("the stream is lost: the banner says so with the last update, over the same rows", async () => {
        await cut(true);
        await waitCheck(banner.waitFor({ timeout: 10_000 }), "no banner");
        const words = await text(banner);
        check(/실시간 연결을 다시 잇는 중\s*마지막 갱신 \d{2}:\d{2}$/.test(words), "the banner reads " + words);
        check((await text(said)) === "연결 끊김", "read out: " + (await text(said)));
        check((await rows.count()) === count, "the rows changed");
        return words;
      });
      await step("the stream returns: the banner leaves", async () => {
        await cut(false);
        await waitCheck(banner.waitFor({ state: "detached", timeout: 40_000 }), "the banner stayed");
        check((await text(said)) === "", "the outage is still read out");
        return "no banner";
      });
    } finally {
      await context.close();
    }
  },

  async scenarios(page, step) {
    const catalog = page.getByTestId("screen-scenarios"), hash = () => new URL(page.url()).hash;
    await step("the row in 나 opens the catalog, which says 없음 without a row or a search field", async () => {
      await openApp(page, "#/me");
      await page.getByTestId("nav-scenarios").getByRole("link").click();
      const empty = catalog.locator(".empty");
      check((await text(empty)) === "없음", "the catalog reads " + (await catalog.innerText()));
      check(hash() === "#/scenarios", "the address is " + hash());
      check((await catalog.locator("a, input").count()) === 0, "the catalog has a row or a search field");
      const box = await empty.boundingBox();
      check(box.width === (page.viewportSize().width > 900 ? 520 : 358), "the empty state measures " + JSON.stringify(box));
      return hash() + " " + (await catalog.innerText()).trim();
    });
    await step("a scenario's address says 없음 and its start button is off", async () => {
      await openApp(page, "#/scenarios/one");
      const detail = page.getByTestId("screen-scenario");
      check((await text(detail.locator(".empty"))) === "없음", "the scenario reads " + (await detail.innerText()));
      check(await detail.getByRole("button", { name: "대화로 시작" }).isDisabled(), "the start button is on");
      return (await detail.innerText()).replace(/\s+/g, " ");
    });
    await step("Back opens the catalog and then 나", async () => {
      await page.getByTestId("back").click();
      await catalog.waitFor();
      check(hash() === "#/scenarios", "the address is " + hash());
      await page.getByTestId("back").click();
      await page.getByTestId("screen-me").waitFor();
      return hash();
    });
    await page.goto(APP_PATH + "#/scenarios");
    await catalog.locator(".empty").waitFor();
  },

  async "phone-nav"(page, step) {
    const wide = page.viewportSize().width >= 900;
    const tabTo = async (id, key = "Tab") => {
      const icon = page.getByTestId(id);
      for (let tab = 0; tab < 20; tab += 1) {
        await page.keyboard.press(key);
        if (await icon.evaluate(el => el.matches(":focus-visible"))) return icon;
      }
      throw new Error(`${key} did not reach ${id}`);
    };
    const iconName = async (icon, shown) => {
      const state = await icon.evaluate(el => ({
        focused: el.matches(":focus-visible"),
        label: el.getAttribute("aria-label"),
        name: getComputedStyle(el, "::after").content,
        pointer: getComputedStyle(el, "::before").content,
      }));
      check(state.focused && state.label && (shown
        ? state.name.replace(/^"|"( \/ "")?$/g, "") === state.label
        : state.name === "none" && state.pointer === "none"), `expected ${shown ? "a name" : "no name or pointer"}: ${JSON.stringify(state)}`);
      return state;
    };
    await step("Home and the same destinations", async () => {
      await openApp(page, "#/talk");
      const tabs = page.getByTestId(wide ? "rail" : "tab-bar");
      await tabs.waitFor();
      check(await tabs.locator("button").count() === (wide ? 6 : 5), "missing destinations");
      check(!await page.locator(".menu-button, .navbar .back").count(), "extra root control");
      check(await page.getByTestId("agent-talk").count() === Number(wide), "wrong chat visibility");
      const tasks = page.getByTestId("home-todos");
      check(!await page.getByTestId("goal-list").getByRole("radiogroup").count(), "unexpected Home filter");
      if (wide) check(!await page.getByTestId("todos-dot").count(), "a second mark on the rail");
      else check(await page.getByTestId("nav-todos").getAttribute("aria-label") === "할 일 " + await tasks.locator("small").innerText(), "different counts");
      await tasks.click();
      await page.getByTestId("todo-quick-add").waitFor();
      check(wide ? await tasks.getAttribute("aria-current") === "page" : !await tasks.count(), "wrong task layout");
      return new URL(page.url()).hash;
    });
    await step("selection, search and browser Back", async () => {
      await page.goBack();
      await page.getByTestId("goal-talk-1").getByRole("link").click();
      await page.getByTestId("agent-talk").waitFor();
      check(!await page.getByTestId("tab-bar").count(), "tab bar over chat");
      await page.getByTestId("chat-search").click();
      const overlay = page.getByTestId("search-palette");
      await overlay.waitFor();
      check(await overlay.getByRole("textbox").evaluate(el => document.activeElement === el), "search not focused");
      const besideSearch = wide ? await iconName(await tabTo("nav-settings", "Shift+Tab"), false) : undefined;
      check(await overlay.isVisible(), "search closed before Back");
      await page.goBack();
      await overlay.waitFor({ state: "detached" });
      check(new URL(page.url()).hash === "#/talk/ag-2", "lost chat");
      await page.goBack();
      await page.getByTestId("goal-list").waitFor();
      return { hash: new URL(page.url()).hash, besideSearch };
    });
    await step("a tab remembers its child until re-tapped", async () => {
      await page.getByTestId("nav-settings").click();
      await page.getByTestId("nav-nodes").getByRole("link").click();
      await page.getByTestId("screen-nodes").waitFor();
      await page.getByTestId("nav-desk").click();
      await page.getByTestId("screen-desk").waitFor();
      await page.getByTestId("nav-settings").click();
      await page.getByTestId("screen-nodes").waitFor();
      await page.getByTestId("nav-settings").click();
      await page.getByTestId("screen-me").waitFor();
      return new URL(page.url()).hash;
    });
    if (wide) await step("Tab through recent screens to the folded goal list", async () => {
      await openApp(page, "#/talk");
      await page.getByTestId("goal-talk-1").getByRole("link").click();
      await page.getByTestId("agent-talk").waitFor();
      await page.getByTestId("toggle-goals").click();
      await page.getByTestId("goal-strip").waitFor();
      await page.getByTestId("nav-home").hover();
      await page.mouse.down();
      const list = page.getByRole("region", { name: "최근 항목" });
      try { await list.waitFor(); } finally { await page.mouse.up(); }
      const clear = await iconName(await tabTo("nav-settings"), true);
      await page.keyboard.press("Tab");
      check(await list.getByRole("link").first().evaluate(el => el.matches(":focus-visible")), "Tab missed the first recent screen");
      const todos = await tabTo("home-todos");
      check(!await list.isVisible(), "recent screens still cover the folded to-dos");
      return { hash: new URL(page.url()).hash, clear, todos: await iconName(todos, true) };
    });
  },

  "feed": async (page, step) => {
    const wide = page.viewportSize().width >= 900;
    const reader = page.locator(".feed-reader"), memo = reader.getByRole("textbox", { name: "메모" });
    const openMemo = async () => {
      await reader.locator(".feed-copy").first().click();
      await reader.locator("summary:visible").first().click();
      await memo.waitFor();
    };
    await step("read the timeline", async () => {
      await openApp(page, "#/feed?view=timeline");
      await page.locator('.feed-post a[href="#/feed/a/studio"]').waitFor();
      return `${await page.locator(".feed-post").count()} posts`;
    });
    await step("list the articles by day", async () => {
      await page.getByRole("radio", { name: "아티클" }).click();
      await page.getByText("지난번 이후").waitFor();
      const last = page.locator(".feed-group").last(), story = last.locator(".feed-story").last();
      check(await story.isVisible() === !wide, "the oldest day has the wrong fold");
      if (wide) {
        await last.locator("summary").click();
        await story.waitFor();
      }
      return `${await page.locator(".feed-story").count()} articles`;
    });
    await step("open an article with its underline and memo", async () => {
      await page.locator(".feed-story").first().click();
      await reader.locator("u").waitFor();
      await settled(page);
      check(await page.locator(".feed-list").count() === Number(wide), "the list is in the wrong place");
      return text(reader.locator(".feed-comment > div"));
    });
    await step("leave with an unsaved memo and find it again, then cancel it", async () => {
      const saved = await text(reader.locator(".feed-comment > div"));
      await openMemo();
      await memo.fill("쓰다 만 메모");
      await page.getByTestId("back").click();
      await reader.waitFor({ state: "detached" });
      await settled(page);
      await page.locator('a[href="#/feed/a/studio"]').first().click();
      await memo.waitFor();
      await settled(page);
      check(await memo.inputValue() === "쓰다 만 메모", "the typed memo is gone");
      await reader.getByRole("button", { name: "취소" }).click();
      check(await text(reader.locator(".feed-comment > div")) === saved, "cancel changed the saved memo");
    });
    await step("save a memo", async () => {
      await openMemo();
      await memo.fill("창가에서 다시 듣기");
      await reader.getByRole("button", { name: "저장" }).click();
      check(await text(reader.locator(".feed-comment > div")) === "창가에서 다시 듣기", "the memo was not saved");
    });
    await step("publish a post", async () => {
      await openApp(page, "#/feed?view=timeline");
      await page.getByRole("button", { name: "글쓰기" }).click();
      const send = page.getByRole("button", { name: "게시" });
      await send.waitFor();
      check(await send.isDisabled(), "an empty post can be published");
      await page.getByRole("textbox", { name: "글쓰기" }).fill("창가의 기타");
      await send.click();
      await page.locator(".feed-post").first().getByText("창가의 기타").waitFor();
      await settled(page);
    });
  },

  "notebook": async (page, step) => {
    const side = page.getByTestId("side-panel");
    const open = async () => {
      await page.getByTestId("talk-panel").click();
      await side.getByRole("button", { name: "실험 노트" }).click();
      await side.getByRole("list", { name: "실험 노트" }).waitFor();
      await settled(page);
      if (page.viewportSize().width <= 900) check(await side.getAttribute("data-frame") === "page", "notebook is not a page");
    };
    await step("read all three verdicts", async () => {
      await openApp(page, "#/talk/ag-1");
      await open();
      for (const label of ["유지", "버림", "진행 중"]) await side.getByText(label, { exact: true }).waitFor();
      await page.screenshot({ path: path.join(evidenceRoot, "notebook", "ideas-" + page.viewportSize().width + ".png") });
    });
    await step("prepare a reopen request in the same chat", async () => {
      await side.getByText("주간 묶음 발송").click();
      await side.getByRole("button", { name: "다시 열기" }).click();
      await side.waitFor({ state: "detached" });
      const field = page.getByRole("textbox", { name: "메시지", exact: true });
      check(/다시 열어 줘.*000000000002/.test(await field.inputValue()), "missing entry reference");
    });
    await step("read the prediction and both tries", async () => {
      await open();
      await side.getByText("이미지 크기 줄이기").click();
      await side.getByText("첫 화면 2초 이내").waitFor();
      const tries = await side.getByRole("listitem").allTextContents();
      check(tries.length === 2 && tries[0].includes("첫 화면 3초") && tries[1].includes("새 압축 방식 지원") && tries[1].includes("첫 화면 2초"), "unexpected evidence");
      await settled(page);
    });
  },
  "talk-tab": async (page, step) => {
    const wide = page.viewportSize().width >= 900;
    const box = () => page.getByTestId("agent-talk");
    const rows = page.locator(".goal-agent");
    const row = index => page.getByTestId(("goal-talk-") + index);
    await step("open the full app without a hash: the chat list shows, and on a wide window the first agent's chat beside it", async () => {
      await openApp(page, "");
      await rows.getByRole("link").first().waitFor({ state: "visible" });
      check((await rows.getByRole("link").count()) === 3, "agents listed: " + (await rows.getByRole("link").count()));
      if (wide) await box().waitFor({ state: "visible", timeout: 5_000 });
      else check((await box().count()) === 0, "a phone's first screen draws a chat");
      return `${new URL(page.url()).search}; ${await rows.getByRole("link").count()} agents; ${wide ? "chat open" : "no chat"}`;
    });
    await step("search repeated chat text and open the oldest matching message", async () => {
      await openApp(page, "#/talk/ag-1", "&chat=long");
      const first = box().getByTestId("talk-mine").first();
      const phrase = await text(first.locator(".talk-bubble"));
      await openApp(page, "#/talk", "&chat=long");
      await page.getByTestId("chat-search").click();
      const palette = page.getByTestId("search-palette");
      await palette.getByRole("textbox").fill(phrase);
      const hits = palette.locator('[data-kind="talk"]');
      await hits.nth(1).waitFor();
      await hits.last().click();
      await first.locator(".talk-bubble").waitFor();
      await settled(page);
      await page.waitForFunction(() => {
        const first = document.querySelector('[data-testid="talk-mine"]');
        if (!first?.hasAttribute("data-search-hit")) return false;
        const { top, bottom } = first.getBoundingClientRect();
        return top >= 0 && bottom <= document.querySelector(".agent-talk-form").getBoundingClientRect().top;
      }, null, { timeout: 5_000 });
      return "the first message is in view above the composer";
    });
    await step("reply to one agent message and cancel without losing text", async () => {
      await openApp(page, "#/talk/ag-1");
      const answer = box().locator(".talk-by").first();
      const reply = answer.getByRole("button", { name: "답장", exact: true });
      const field = box().getByRole("textbox", { name: "메시지" });
      const cancel = box().getByRole("button", { name: "답장 취소" });
      await reply.click();
      await field.fill("1 done");
      await cancel.click();
      check(await field.inputValue() === "1 done", "cancelling a reply lost the draft");
      await reply.click();
      check((await text(box().locator(".talk-target"))).includes("변경 목록"), "wrong reply target");
      await settled(page);
      await page.screenshot({ path: path.join(evidenceRoot, "talk-tab", `reply-${page.viewportSize().width}.png`) });
      await box().getByRole("button", { name: "보내기", exact: true }).click();
      await box().getByTestId("talk-mine").filter({ hasText: "1 done" }).waitFor();
      await cancel.waitFor({ state: "detached" });
      return "cancel kept 1 done, send cleared the reply target";
    });
    await step("open an agent: the sidebar stays closed", async () => {
      await openApp(page, "", "&todos=delegated");
      await rows.locator('a[href="#/talk/ag-4"]').click();
      await box().waitFor({ state: "visible" });
      check((await page.getByTestId("agent-card").count()) === 0, "the work panel is beside the chat");
      check((await page.getByTestId("side-panel").count()) === 0, "a sidebar is open with nothing opened");
      return "ag-4, no work panel, no sidebar";
    });
    await step("keep a goal instruction on its retry line after a gateway error", async () => {
      await openApp(page, "#/talk/ag-1", "&talk=down");
      const goal = "릴리스 노트 정리", words = "날짜를 확인해 주세요";
      await box().getByTestId("choose-goal").click();
      await box().getByTestId("goal-options").getByText(goal, { exact: true }).click();
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill(words);
      await box().getByRole("button", { name: "보내기", exact: true }).click();
      const line = box().getByTestId("talk-mine").filter({ hasText: words });
      await line.getByTestId("talk-resend").waitFor();
      check(await field.inputValue() === "" && await text(line.getByTestId("talk-to-goal")) === goal, "lost the pending goal");
      await page.screenshot({ path: path.join(evidenceRoot, "talk-tab", `goal-timeout-${page.viewportSize().width}.png`) });
      return text(line);
    });
    await step("send to one goal and read its receipt without claiming a result", async () => {
      await openApp(page, "#/talk/ag-1");
      await box().getByTestId("choose-goal").click();
      await box().getByTestId("goal-options").getByText("릴리스 노트 정리", { exact: true }).click();
      await box().getByRole("textbox", { name: "메시지" }).fill("검토 표에서 소나무를 빼 주세요");
      await box().getByRole("button", { name: "보내기", exact: true }).click();
      const line = box().getByTestId("talk-mine").filter({ hasText: "검토 표에서 소나무를 빼 주세요" });
      const receipt = await text(line.getByTestId("talk-delivery"));
      check(receipt === "읽음" && !(await box().getByTestId("talk-target").count()), "receipt or target changed: " + receipt);
      await page.screenshot({ path: path.join(evidenceRoot, "talk-tab", `goal-receipt-${page.viewportSize().width}.png`) });
      return receipt;
    });
    await step("recover a refused message in the empty field with its original goal", async () => {
      await openApp(page, "#/talk/ag-1", "&talk=busy");
      await box().getByTestId("choose-goal").click();
      const goal = "릴리스 노트 정리", message = "사진을 넣어 주세요";
      await box().getByTestId("goal-options").getByText(goal, { exact: true }).click();
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill(message);
      await box().getByRole("button", { name: "보내기", exact: true }).click();
      await box().getByTestId("write-error").waitFor();
      const target = await text(box().getByTestId("talk-target"));
      check(target.includes(goal) && await field.inputValue() === message, "refusal lost the message or its goal");
      return `${target} · ${message}`;
    });
    await step("preview a saved page and cancel without sending or changing the earlier draft", async () => {
      await openApp(page, "#/talk/ag-1");
      const field = box().getByRole("textbox"), mine = box().getByTestId("talk-mine");
      await mine.first().waitFor();
      const before = await mine.count();
      await field.fill("Earlier draft");
      await box().getByTestId("talk-quote-open").click();
      await box().getByTestId("talk-quote-option").first().click();
      const origin = await text(box().getByTestId("talk-quote-origin"));
      check(origin.includes("example.test") && (await field.inputValue()) === "", "the source and the question are not separate");
      await field.fill("Which step comes first?");
      await page.screenshot({ path: path.join(evidenceRoot, "talk-tab", `talk-quote-${page.viewportSize().width}.png`) });
      await box().getByTestId("talk-quote-cancel").click();
      check((await field.inputValue()) === "Earlier draft" && (await mine.count()) === before, "cancel changed the draft or posted a message");
      return origin;
    });
    await step("the chat list: the agents by newest message, each with its first line, its running mark and its wait dot", async () => {
      await openApp(page, "#/talk");
      await rows.first().waitFor();
      check((await rows.count()) === 3, "the agents listed: " + (await rows.count()));
      if (wide) {
        const list = page.getByTestId("goal-list");
        check(await page.getByLabel(/^(목표 고정|고정 해제|목표 닫기|목표 열기)$/).count() === 0, "extra goal list control");
        await page.reload();
        await list.waitFor();
        check(await page.getByTestId("rail").isVisible(), "missing rail after reload");
      }
      await row(0).getByTestId("talk-preview").waitFor({ timeout: 5_000 });
      const first = await text(row(0).getByTestId("talk-preview"));
      check(first === "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", "the first row reads " + first);
      check((await row(1).getByTestId("talk-preview").count()) === 0, "a row with no message draws a second line");
      const previews = [first, ""];
      // A row is the name, one dot for its state (working, else waiting on the person), and one line. No count sits on the name (lina-app#339).
      const running = [];
      const waits = [];
      const widths = [];
      for (let index = 0; index < 3; index += 1) {
        const one = rows.nth(index);
        check((await one.locator(".count").count()) === 0, "row " + index + " shows a bare number");
        check((await one.getByTestId("talk-stopped").count()) === 0, "row " + index + " shows a stopped count");
        const name = await one.locator("a").getAttribute("aria-label");
        const shown = (await one.getByTestId("talk-name-line").locator(".one-line").innerText()).trim();
        check(name === (shown + " 대화") && !/진행 중|중단됨/.test(name), "row " + index + " is named " + name);
        if (wide) {
          check(await text(one.locator(".goal-agent-state")) === (index === 1 ? "결정 대기" : "진행 중"), "wrong agent status");
          check(Number(await text(one.locator("small"))) === await one.locator("..").locator(".goal-row").count(), "wrong goal count");
        }
        check((await one.getByTestId("talk-wait").count()) === Number(index === 1), "row " + index + " has the wrong wait mark");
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
      await row(0).getByRole("link").click();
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
      await waitCheck(box().getByTestId("talk-live").waitFor({ state: "detached", timeout: 3_000 }), "the live dot stayed");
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
      check(groups.every((group) => [group.times, group.marks, group.names].every((count) => count === (group.agent ? 1 : 0))), "the groups read " + JSON.stringify(groups));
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
      await waitCheck(box().getByTestId("talk-live").waitFor({ state: "detached", timeout: 3_000 }), "the live dot stayed after the reply");
      await turnOver(page);
      const after = (await field.boundingBox()).height;
      check(Math.abs(after - one) < 2, "the empty field is " + after + " px, not " + one);
      return Math.round(one) + " -> " + Math.round(three) + " -> " + Math.round(eight.height) + " px; sent, back to " + Math.round(after);
    });
    await step("read up while a reply streams: the window stays put, 최신 글로 shows and returns to the bottom", async () => {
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
      check((await gap()) <= 48, "최신 글로 left the window " + (await gap()) + " px from the bottom");
      await page.setViewportSize(size);
      return label + " -> at the bottom";
    });
    await step("a goal opens beside the chat on desktop or as a phone page, and closing it returns to the plain conversation", async () => {
      const talk = new URL(page.url()).hash.split("?")[0].split("/").slice(0, 3).join("/");
      await openApp(page, talk + "/items/G1");
      const panel = page.getByTestId("side-panel");
      await panel.locator("article.detail .detail-title").filter({ hasText: "릴리스 노트 정리" }).waitFor({ timeout: 5_000 });
      const hash = new URL(page.url()).hash;
      check(hash === talk + "/items/G1", "the goal opened at " + hash);
      check(await panel.getByRole("button", { name: "뒤로", exact: true }).isVisible(), "the goal has no visible Back button");
      if (wide) {
        check(await panel.getAttribute("data-form") === "aside" && await box().isVisible(), "the goal is not beside the chat");
      } else {
        check(await panel.getAttribute("data-form") === "page", "the goal did not open as a phone page");
        check(await box().evaluate(chat => !!chat.closest("[inert]")) && await box().isHidden(), "the covered chat must stay mounted, inert and hidden");
      }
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
    await step("a private picture fills the mark and a missing one leaves the initial on the saved colour at the same size", async () => {
      // Its own context with the service worker blocked: the app's worker passes reads past page.route.
      const context = await touchContext(page, { serviceWorkers: "block", storageState: keptTokenAt(page) });
      try {
        const own = await context.newPage();
        await serveScene(own, {}, (source) => {
          source.scene.agents.agents[0].color = "#f0f0f0";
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
        check(await mark.evaluate((node) => getComputedStyle(node).backgroundColor === "rgb(240, 240, 240)" && getComputedStyle(node).color === "rgb(0, 0, 0)"), "the initial lacks contrast on the saved colour");
        check(Math.round(shown.width) === Math.round(fallback.width) && Math.round(shown.height) === Math.round(fallback.height), "the mark changed size: " + JSON.stringify([shown, fallback]));
        await own.goto("about:blank");
        await own.goto("/app/#/talk/ag-2");
        await mark.waitFor();
        check((await mark.locator("img").count()) === 0, "an agent with no picture shows an image");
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
        const read = { title: await text(line.locator(".doing-title")), status: (await line.locator(".doing-status").allInnerTexts()).join("").trim(), more: (await line.locator(".doing-more").allInnerTexts()).join("").trim() };
        // The goal's name, its progress once it has a plan (neither fixture goal has one), never the goal's sentence.
        check(read.title === title && read.status === "" && read.more === more, agent + "'s line reads " + JSON.stringify(read));
        // Inside the composer above the field, and under the turns: the thread at its end stops above the composer
        // (docs/design/chat.md), so the line covers no message.
        const edges = await box().evaluate((talk) => {
          const at = (selector) => talk.querySelector(selector).getBoundingClientRect();
          const last = talk.querySelector(".talk > li:last-child");
          return { form: at(".agent-talk-form").top, turns: last ? last.getBoundingClientRect().bottom : 0, top: at("[data-testid=doing-line]").top, bottom: at("[data-testid=doing-line]").bottom, field: at(".agent-talk-form textarea").top };
        });
        check(edges.top >= edges.form - 1 && edges.turns <= edges.form + 1 && edges.bottom <= edges.field + 1, agent + "'s line is not between the turns and the field: " + JSON.stringify(edges));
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
        for (const [hash, drawn] of [["#/talk", "talk-preview"], ["#/todos", "todo-row"], ["#/settings", "index-usage"]]) {
          await openApp(page, hash);
          await page.getByTestId(drawn).first().waitFor();
          // The current row's fill fades in (--motion): read the colours it settles on. The running mark's loop never ends.
          await page.evaluate(() => Promise.all(document.getAnimations().filter((animation) => animation.effect?.getComputedTiming().endTime !== Infinity).map((animation) => animation.finished.catch(() => undefined))));
          const nodes = await page.evaluate(readTextLayers);
          const failing = failingPairs(nodes);
          check(nodes.length > 10 && failing.length === 0, `${colorScheme} ${hash}, ${nodes.length} texts: ` + failing.map((pair) => `${pair.where} ${pair.text} on ${pair.surface} ${pair.ratio}:1 < ${pair.needs}:1`).join("; "));
          seen.push(`${colorScheme} ${hash} ${nodes.length}`);
        }
      }
      await page.emulateMedia({ colorScheme: "light" });
      return seen.join(", ") + " texts, none under the minimum";
    });
    await turnControls(page, step, { hash: "#/talk/ag-1", testid: "agent-talk", earlier: ["어디까지 왔어요?"], liveReplies: 2 });
    // lina#91: pictures and @ references. `&attached=demo` adds one earlier message of the owner with a picture and a reference.
    const drawnPictures = (count) => page.waitForFunction((n) => [...document.querySelectorAll("[data-testid=talk-picture]")].filter((img) => img.complete && img.naturalWidth > 0).length >= n, count, { timeout: 5_000 });
    await step("the history's message with a picture and a reference draws both, after a fresh load", async () => {
      await openApp(page, "#/talk/ag-1", "&attached=demo");
      const mine = box().getByTestId("talk-mine").filter({ hasText: "이 화면 좀 봐 주세요" });
      await mine.waitFor({ timeout: 10_000 });
      await waitCheck(drawnPictures(1), "the history's picture was not drawn");
      const chip = (await mine.getByTestId("talk-chip").innerText()).trim();
      check(chip === "docs/release-notes.md", "the history's chip reads " + chip);
      check(!(await mine.innerText()).includes("@"), "the message shows its reference as text");
      return "picture drawn, chip " + chip;
    });
    await step("attach a picture through the picker: a preview with a named remove button shows inside the composer, above the field", async () => {
      const chooser = page.waitForEvent("filechooser");
      await box().getByRole("button", { name: "파일 추가" }).click();
      await (await chooser).setFiles({ name: "화면.png", mimeType: "image/png", buffer: Buffer.from(PICTURE_PNG, "base64") });
      const preview = box().getByTestId("attach-picture");
      await preview.waitFor({ timeout: 5_000 });
      check((await preview.getByRole("button", { name: "사진 1 빼기" }).count()) === 1, "the preview has no remove button named 사진 1 빼기");
      const at = await page.evaluate(() => {
        const rect = (selector) => document.querySelector(selector).getBoundingClientRect();
        const form = rect(".agent-talk-form"), row = rect("[data-testid=attach-row]"), field = rect(".agent-talk-form textarea");
        return { inside: row.left >= form.left && row.right <= form.right && row.top >= form.top, above: row.bottom <= field.top + 1 };
      });
      check(at.inside && at.above, "the previews are not inside the composer above the field: " + JSON.stringify(at));
      return "one preview, inside the composer, above the field";
    });
    await step("attach a CSV through the picker: a chip with its name; a file above 8 MiB adds none and is refused with a line", async () => {
      const choose = async (name, mimeType, buffer) => {
        const chooser = page.waitForEvent("filechooser");
        await box().getByRole("button", { name: "파일 추가" }).click();
        await (await chooser).setFiles({ name, mimeType, buffer });
      };
      await choose("합계.csv", "text/csv", Buffer.from("day,sum\n1,3\n"));
      await box().getByTestId("attach-file").waitFor({ timeout: 5_000 });
      await choose("backup.zip", "application/zip", Buffer.alloc(8 * 1024 * 1024 + 1));
      const refusal = box().getByTestId("write-error");
      await refusal.waitFor({ timeout: 5_000 });
      check((await refusal.innerText()).trim() === "backup.zip · 파일 하나는 8MB까지", "the refusal reads " + (await refusal.innerText()));
      const chips = await box().getByTestId("attach-file").allInnerTexts();
      check(chips.length === 1 && chips[0].trim() === "합계.csv", "the file chips read " + JSON.stringify(chips));
      await box().getByRole("button", { name: "합계.csv 빼기" }).click();
      check((await box().getByTestId("attach-file").count()) === 0, "the removed file stayed");
      return "chip 합계.csv, backup.zip refused, chip removed";
    });
    await step("type @: the list opens above the field; choosing a file adds a chip beside the preview and takes the @word out", async () => {
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill("@release");
      const list = box().getByTestId("mention-list");
      await list.waitFor({ timeout: 5_000 });
      const above = await page.evaluate(() => document.querySelector("[data-testid=mention-list]").getBoundingClientRect().bottom <= document.querySelector(".agent-talk-form").getBoundingClientRect().top);
      check(above, "the list is not above the composer");
      await list.getByRole("option", { name: "docs/release-notes.md" }).click();
      check((await box().getByTestId("attach-chip").innerText()).trim() === "docs/release-notes.md", "the chip reads " + (await box().getByTestId("attach-chip").allInnerTexts()));
      check((await field.inputValue()) === "", "the field kept " + (await field.inputValue()));
      check((await box().getByTestId("mention-list").count()) === 0, "the list stayed open");
      return "chip docs/release-notes.md, field empty";
    });
    await step("send: the message shows its picture and its chip in the thread, and the composer's row is gone", async () => {
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill("이 파일 봐 주세요");
      await box().getByRole("button", { name: "보내기" }).click();
      const mine = box().getByTestId("talk-mine").filter({ hasText: "이 파일 봐 주세요" });
      await mine.waitFor({ timeout: 5_000 });
      await waitCheck(drawnPictures(2), "the sent picture was not drawn");
      const chip = (await mine.getByTestId("talk-chip").innerText()).trim();
      check(chip === "docs/release-notes.md", "the sent chip reads " + chip);
      check((await box().getByTestId("attach-row").count()) === 0, "the composer kept its attachments row");
      await box().getByTestId("talk-reply").last().filter({ hasText: "알려 드릴게요." }).waitFor({ timeout: 10_000 });
      await turnOver(page);
      return "sent with a picture and the chip " + chip;
    });
    // lina#32: `&talk=lost` takes the page's first send in full and gives it no answer, as a dropped link does.
    await step("a send nobody answered that the core had is found in the history: one message and its reply, no mark, no button", async () => {
      await openApp(page, "#/talk/ag-1", "&talk=arrived");
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill("오늘 어디까지 했어요?");
      await field.press("Enter");
      await box().getByTestId("talk-reply").last().filter({ hasText: "알려 드릴게요." }).waitFor({ timeout: 10_000 });
      const sent = await box().getByTestId("talk-mine").filter({ hasText: "오늘 어디까지 했어요?" }).count();
      check(sent === 1, "the message shows " + sent + " times");
      check((await box().getByTestId("talk-unsent").count()) === 0 && (await box().getByTestId("talk-resend").count()) === 0, "a mark or a button stayed");
      check((await box().getByTestId("talk-reply").count()) === 2, "the thread holds " + (await box().getByTestId("talk-reply").count()) + " replies");
      await turnOver(page);
      return "one message, its reply from the history, no mark";
    });
    await step("a send nobody answered stays in the thread marked 보내지 못함 with 다시 보내기, and the field stays free", async () => {
      await openApp(page, "#/talk/ag-1", "&talk=lost");
      const field = box().getByRole("textbox", { name: "메시지" });
      await field.fill("오늘 어디까지 했어요?");
      await field.press("Enter");
      const unsent = box().locator("[data-testid=talk-mine][data-state=unsent]");
      await unsent.waitFor({ timeout: 5_000 });
      check((await unsent.innerText()).includes("오늘 어디까지 했어요?"), "the unsent message lost its words");
      check((await unsent.getByText("보내지 못함").count()) === 1, "the mark 보내지 못함 is not drawn once");
      check((await unsent.getByRole("button", { name: "다시 보내기" }).count()) === 1, "no button named 다시 보내기");
      check((await field.inputValue()) === "" && (await field.isEditable()), "the field is not empty and free");
      check((await box().getByTestId("write-error").count()) === 0, "an error line stands beside the mark");
      return "one message marked 보내지 못함 with 다시 보내기, the field empty";
    });
    await step("send again: one message and its reply, no mark", async () => {
      await box().locator("[data-testid=talk-mine][data-state=unsent]").getByRole("button", { name: "다시 보내기" }).click();
      await box().getByTestId("talk-reply").last().filter({ hasText: "알려 드릴게요." }).waitFor({ timeout: 10_000 });
      const sent = await box().getByTestId("talk-mine").filter({ hasText: "오늘 어디까지 했어요?" }).count();
      check(sent === 1, "the message shows " + sent + " times");
      check((await box().getByTestId("talk-unsent").count()) === 0, "the mark stayed");
      check((await box().getByTestId("talk-reply").count()) === 2, "the thread holds " + (await box().getByTestId("talk-reply").count()) + " replies");
      await turnOver(page);
      return "one message, one reply, mark gone";
    });
  },

  // lina-app#293: an item's card in the chat, on the synthetic cards (`&cards=demo`): its row and marks, the ring, the
  // checkbox's pause, a question's tiles, the rest control, a typed answer, the folded line, the file strip and the
  // report row. The writes are read back from the record (window.__linaScene).
  "item-card": async (page, step) => {
    const phone = page.viewportSize().width <= 900;
    const labelSize = phone ? "15px" : "14px";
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
    await step("open the first agent's window: raised cards span the column, with a title and one small line on the to-do", async () => {
      await open();
      const surfaces = page.getByTestId("agent-talk").locator(".talk-card :is(.item-card, .item-card-file)");
      for (const colorScheme of ["light", "dark"]) {
        await page.emulateMedia({ colorScheme });
        const cards = await surfaces.evaluateAll((nodes) => nodes.map((node) => {
          const { backgroundColor, boxShadow, borderWidth, borderRadius } = getComputedStyle(node);
          const column = node.closest(".talk").getBoundingClientRect(), box = node.getBoundingClientRect();
          return { id: node.dataset.item ?? node.className, aligned: box.left === column.left && box.right === column.right, backgroundColor, boxShadow, borderWidth, borderRadius };
        }));
        const background = colorScheme === "light" ? "rgb(255, 255, 255)" : "rgb(35, 37, 48)";
        const attached = cards.filter((card) => card.id === "c-todo");
        check(attached.length === 1 && attached[0].aligned && attached[0].borderRadius === "14px" && attached[0].backgroundColor === "rgba(0, 0, 0, 0)" && attached[0].boxShadow.includes("inset"), `${colorScheme} attached to-do: ${JSON.stringify(attached)}`);
        check(cards.filter((card) => card.id.includes("monitor-card")).length === 1, "the chat shows one monitor card");
        for (const card of cards.filter((each) => !attached.includes(each))) check(card.aligned && card.borderWidth === (card.id.includes("monitor-card") ? "1px" : "0px") && card.borderRadius === "14px" && card.backgroundColor === background && card.boxShadow !== "none" && (colorScheme === "light" || card.boxShadow.includes("inset")), `${colorScheme} card: ${JSON.stringify(card)}`);
      }
      await page.emulateMedia({ colorScheme: "light" });
      const look = await card("c-todo").evaluate((element) => {
        const style = (node) => getComputedStyle(node);
        const rowNode = element.querySelector(".item-card-row");
        const title = element.querySelector(".item-card-title");
        const status = element.querySelector(".item-card-status, .item-card-due");
        // On phones the title's touch target extends over the status. Compare the text itself.
        const ink = document.createRange();
        ink.selectNodeContents(title);
        return {
          padding: style(rowNode).padding, tall: rowNode.getBoundingClientRect().height, gap: style(rowNode).columnGap,
          start: title.getBoundingClientRect().left - element.getBoundingClientRect().left,
          title: `${style(title).fontSize} ${style(title).fontWeight}`, status: style(status).fontSize, under: status.getBoundingClientRect().top >= ink.getBoundingClientRect().bottom - 1,
          beside: status.getBoundingClientRect().left >= title.getBoundingClientRect().left && status.getBoundingClientRect().bottom <= rowNode.getBoundingClientRect().bottom && status.getBoundingClientRect().top < ink.getBoundingClientRect().bottom,
          oneLine: status.offsetHeight === parseFloat(style(status).lineHeight), faces: status.querySelectorAll(".mark").length,
        };
      });
      check(look.padding === "8px 16px" && look.tall >= (phone ? 48 : 54) && look.gap === "12px" && look.start === 48 && look.title === `${labelSize} 400` && look.status === (phone ? "13px" : "12px") && (phone ? look.under && look.oneLine && look.faces === 0 : look.beside && look.faces === 1), "the card reads " + JSON.stringify(look));
      return JSON.stringify(look);
    });
    await step("read the marks: checkbox, rings, done check, none on a question; no count or time on a face, a chevron on the monitor's card only", async () => {
      const marks = await page.evaluate((phone) => {
        const of = (id) => document.querySelector(`[data-testid=item-card][data-item="${id}"]`);
        const box = (node) => node.getBoundingClientRect();
        const style = (node) => getComputedStyle(node);
        const checkbox = of("c-todo").querySelector(".item-card-mark");
        const glyph = getComputedStyle(checkbox, phone ? "::after" : null);
        const ring = (id) => {
          const svg = of(id).querySelector(".item-card-ring");
          const fill = svg.querySelector(".item-card-ring-fill"), track = svg.querySelector(".item-card-ring-track");
          return { size: `${Math.round(box(svg).width)}x${Math.round(box(svg).height)}`, part: fill ? Number(fill.getAttribute("stroke-dasharray").split(" ")[0]) : 0, stroke: fill ? style(fill).strokeWidth : track ? style(track).strokeWidth : null, colour: fill ? style(fill).stroke : null, circle: Boolean(track), dash: Boolean(svg.querySelector(".item-card-ring-dash")), name: svg.getAttribute("role") === "img" ? svg.getAttribute("aria-label") : null };
        };
        const faces = [...document.querySelectorAll("[data-testid=agent-talk] .talk-card")].map((node) => node.innerText.replace(/\s+/g, " ").trim());
        return {
          checkbox: { tag: checkbox.tagName, target: `${box(checkbox).width}x${box(checkbox).height}`, size: `${glyph.width} ${glyph.height}`, border: `${glyph.borderTopWidth} ${glyph.borderTopStyle}`, radius: glyph.borderRadius },
          questionMarks: document.querySelectorAll("[data-testid=agent-talk] .item-card.is-question .item-card-mark").length,
          agentColour: style(document.querySelector(".talk-head .mark")).backgroundColor,
          G6: ring("G6"), G7: ring("G7"), G8: ring("G8"),
          G8status: of("G8").querySelector(".item-card-status > .one-line").innerText.trim(),
          G9: { check: of("G9").querySelector(".item-card-mark").classList.contains("is-done"), size: Math.round(box(of("G9").querySelector(".item-card-mark")).width), struck: style(of("G9").querySelector(".item-card-title")).textDecorationLine, file: of("G9").querySelector(".item-card-file")?.innerText.trim(), fileEdge: `${style(of("G9").querySelector(".item-card-file")).borderLeftWidth} ${style(of("G9").querySelector(".item-card-file")).borderLeftStyle} ${style(of("G9").querySelector(".item-card-file")).borderTopLeftRadius}`, fileTall: Math.round(box(of("G9").querySelector(".item-card-file")).height) },
          goalFaces: ["G6", "G7", "G8", "G9"].map((id) => of(id).innerText.replace(of(id).querySelector(".item-card-spend")?.innerText ?? "", "").replace(/\s+/g, " ").trim()),
          chevrons: [...document.querySelectorAll("[data-testid=agent-talk] .talk-card .disclosure, [data-testid=agent-talk] .talk-card svg.chevron")].map((node) => node.closest("[data-testid]").dataset.testid),
          timed: faces.filter((face) => /\d+\s*(초|분|시간|일)\s*전|방금|업데이트|소요/.test(face)),
        };
      }, phone);
      check(marks.checkbox.tag === "BUTTON" && marks.checkbox.target === (phone ? "44x44" : "20x20") && marks.checkbox.size === "20px 20px" && /^1(\.\d+)?px solid$/.test(marks.checkbox.border) && marks.checkbox.radius === "6px", "the checkbox is " + JSON.stringify(marks.checkbox));
      check(marks.questionMarks === 0, `${marks.questionMarks} questions carry a mark`);
      check(marks.G6.size === (phone ? "20x20" : "32x32") && !marks.G6.circle && marks.G6.dash === phone && marks.G6.name === "진행률 미상", "the goal before its plan, with no count, has no ring " + JSON.stringify(marks.G6));
      check(marks.G7.circle && !marks.G7.dash && marks.G7.name === "33%", "a counted goal's ring is a circle named by its part " + JSON.stringify(marks.G7));
      check(Math.abs(marks.G7.part - 1 / 3) < 0.01 && marks.G7.stroke === "2.6px" && marks.G7.colour === marks.agentColour, `the planned goal's ring is ${JSON.stringify(marks.G7)}, the agent's colour ${marks.agentColour}`);
      check(Math.abs(marks.G8.part - 1 / 3) < 0.01 && marks.G8status.startsWith("문제 생김 · "), `the stuck goal keeps its ring ${JSON.stringify(marks.G8)} and reads "${marks.G8status}"`);
      check(marks.G9.check && marks.G9.size === 19 && marks.G9.struck === "line-through" && marks.G9.file === "이사 체크리스트.pdf" && marks.G9.fileEdge === "0px none 14px" && marks.G9.fileTall === 44, "the done goal is " + JSON.stringify(marks.G9));
      const spend = card("G7").getByTestId("item-card-spend");
      check((await spend.textContent()) === "예산 50 · 사용 12 · 남음 38 · 앨범", "missing goal budget or result");
      const result = spend.getByRole("link", { name: "앨범" });
      check(await result.getAttribute("href") === "https://example.org/album", "wrong result address");
      await result.click({ trial: true });
      check(marks.goalFaces.every((face) => !/\d/.test(face.replace(/\.pdf$/, ""))), "a goal's card shows a number: " + JSON.stringify(marks.goalFaces));
      check(JSON.stringify(marks.chevrons) === JSON.stringify(["monitor-card"]) && marks.timed.length === 0, `chevrons on ${JSON.stringify(marks.chevrons)}; faces with a time: ${JSON.stringify(marks.timed)}`);
      return JSON.stringify(marks);
    });
    await step("read the questions: the kind line, round chips in a row, the recommended one first, filled and marked, the reason under them, pictures two in a row over the same chips, the rest control", async () => {
      const asks = await page.evaluate(() => {
        const of = (id) => document.querySelector(`[data-testid=item-card][data-item="${id}"]`);
        const style = (node) => getComputedStyle(node);
        const tiles = (id) => [...of(id).querySelectorAll(".item-card-tile")];
        const chip = (node) => node.querySelector("img + .item-card-word") ?? node;
        const filled = (node) => style(chip(node)).backgroundColor !== style(of("c-ask-3").querySelector(".item-card-tile")).backgroundColor;
        const words = (node) => node.innerText.replace(/\s+/g, " ").trim();
        const text = tiles("c-ask-1").map((node) => node.getBoundingClientRect());
        const pictures = tiles("c-ask-2").map((node) => node.getBoundingClientRect());
        const images = [...of("c-ask-2").querySelectorAll(".item-card-tile img")].map((node) => node.getBoundingClientRect());
        const title = of("c-ask-1").querySelector(".item-card-title");
        return {
          text: tiles("c-ask-1").map((node) => words(node) + (filled(node) ? "*" : "")), radius: style(tiles("c-ask-1")[0]).borderTopLeftRadius, tall: [...tiles("c-ask-1"), ...tiles("c-ask-2")].map((node) => Math.round(chip(node).getBoundingClientRect().height)),
          chipGap: Math.round(text[1].left - text[0].right), inRow: Math.round(text[0].top) === Math.round(text[1].top),
          pictures: tiles("c-ask-2").map((node) => words(node) + (filled(node) ? "*" : "")), pictureRow: Math.round(pictures[0].top) === Math.round(pictures[1].top), pictureGap: Math.round(pictures[1].left - pictures[0].right),
          pictureAbove: images.every((image, index) => image.bottom <= tiles("c-ask-2")[index].querySelector("span").getBoundingClientRect().top + 1), ratios: images.map((image) => Number((image.width / image.height).toFixed(2))),
          plain: tiles("c-ask-3").map((node) => node.innerText.trim() + (filled(node) ? "*" : "")),
          rest: ["c-ask-1", "c-ask-2", "c-ask-3"].filter((id) => [...of(id).querySelectorAll("button")].some((node) => node.innerText.trim() === "나머지는 추천대로")),
          status: of("c-todo").querySelector(".item-card-status > .one-line")?.innerText.trim() ?? [of("c-todo").querySelector(".due-date").innerText.trim(), of("c-todo").querySelector(".item-card-due [role=img]").getAttribute("aria-label")].join(" · "),
          above: ["c-ask-1", "c-ask-3"].map((id) => of(id).querySelector(".item-card-above").innerText.trim()),
          aboveTitle: ["c-ask-1", "c-ask-3"].every((id) => of(id).querySelector(".item-card-above").getBoundingClientRect().bottom <= of(id).querySelector(".item-card-title").getBoundingClientRect().top),
          frame: `${style(of("c-ask-1")).borderLeftWidth} ${style(of("c-ask-1")).borderLeftStyle} ${style(of("c-ask-1")).borderTopLeftRadius}`,
          titleCut: title.scrollHeight > title.clientHeight + 1 || style(title).whiteSpace === "nowrap",
          reasons: ["c-ask-1", "c-ask-2", "c-ask-3"].map((id) => {
            const reason = of(id).querySelector(".item-card-reason"), box = reason.getBoundingClientRect();
            return { text: reason.innerText.trim(), size: style(reason).fontSize, whole: reason.scrollWidth <= reason.clientWidth + 1 && box.right <= of(id).getBoundingClientRect().right, placed: tiles(id).every((tile) => box.top >= tile.getBoundingClientRect().bottom) };
          }),
          fields: document.querySelectorAll("[data-testid=agent-talk] .talk-card input, [data-testid=agent-talk] .talk-card textarea").length,
        };
      });
      check(JSON.stringify(asks.text) === JSON.stringify(["가족만 추천*", "친구까지", "링크 받은 사람 모두"]) && asks.radius === "20px" && asks.chipGap === 8 && asks.inRow, "the text chips read " + JSON.stringify(asks));
      check(asks.pictures[0] === "바다 추천*" && asks.pictures[1] === "산" && asks.pictureRow && asks.pictureGap === 12 && asks.pictureAbove && asks.ratios.every((ratio) => Math.abs(ratio - 4 / 3) < 0.02), "the picture tiles read " + JSON.stringify(asks));
      check(JSON.stringify(asks.plain) === JSON.stringify(["화요일 오전", "목요일 오후"]), "with no recommendation the tiles read " + JSON.stringify(asks.plain));
      check(JSON.stringify(asks.rest) === JSON.stringify(["c-ask-1", "c-ask-2"]), "the rest control sits under " + JSON.stringify(asks.rest));
      check(asks.tall.every((tall) => tall === (page.viewportSize().width < 900 ? 44 : 36)), "the chips are " + JSON.stringify(asks.tall) + " px tall");
      const name = asks.status.split(" · ")[1];
      check(/^(오늘|내일|\d+일 남음|\d+월 \d+일) · \S+/.test(asks.status) && JSON.stringify(asks.above) === JSON.stringify([`질문 · ${name} · 가족 사진첩 정리`, `질문 · ${name}`]) && asks.aboveTitle && asks.frame === "0px none 14px", "the kind lines read " + JSON.stringify(asks));
      check(JSON.stringify(asks.reasons.map((reason) => reason.text)) === JSON.stringify(["아이 사진이 많아요. 가족만 열어 두면 나중에 넓히기 쉬워요.", "바다 사진이 가장 많이 나온 여행이에요.", "두 날 모두 비어 있어요."]) && asks.reasons.every((reason) => reason.size === (phone ? "14px" : "13px") && reason.whole && reason.placed), "the reasons read " + JSON.stringify(asks.reasons));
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
    await step("answer the text question by a tile: it folds in place, keeping its reason, with the check", async () => {
      await card("c-ask-1").getByRole("button", { name: "친구까지", exact: true }).click();
      const look = await folded("c-ask-1");
      const record = await row("c-ask-1");
      check(record.todo.answer === "친구까지" && look.folded && look.check && look.size === labelSize && look.text === "가족 앨범을 누구까지 볼 수 있게 할까요? 아이 사진이 많아요. 가족만 열어 두면 나중에 넓히기 쉬워요. 친구까지", `the record answers ${record.todo.answer}; the card reads ${JSON.stringify(look)}`);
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
      check(record.todo.answer.startsWith("![산](") && look.text.endsWith("? 바다 사진이 가장 많이 나온 여행이에요. 산") && look.folded, `the record answers ${record.todo.answer.slice(0, 12)}…; the card reads ${JSON.stringify(look)}`);
      return `answer ${record.todo.answer.slice(0, 12)}…; ${look.text}`;
    });
    await step("tap a goal's title: its detail opens in the agent's sidebar, and the browser's back closes it", async () => {
      await card("G7").getByRole("button", { name: "가족 사진첩 정리", exact: true }).click();
      await page.waitForFunction(() => location.hash === "#/talk/ag-1/items/G7");
      await page.getByTestId("side-panel").getByTestId("side-title").filter({ hasText: "목표" }).waitFor();
      await page.goBack();
      await page.getByTestId("side-panel").waitFor({ state: "detached" });
      await card("G9").waitFor();
      return "#/talk/ag-1/items/G7";
    });
    await step("tap the done goal's file card: the file opens, not the goal's detail", async () => {
      await card("G9").getByRole("button", { name: "이사 체크리스트.pdf" }).click();
      await page.waitForFunction(() => /^#\/talk\/ag-1\/runs\/[^/]+\/%EC%9D%B4%EC%82%AC%20%EC%B2%B4%ED%81%AC%EB%A6%AC%EC%8A%A4%ED%8A%B8\.pdf$/.test(location.hash));
      const opened = await page.evaluate(() => location.hash);
      const file = page.getByTestId("side-panel").getByTestId("screen-file");
      await page.getByTestId("side-panel").getByTestId("side-title").filter({ hasText: "이사 체크리스트.pdf" }).waitFor();
      await file.locator("canvas").waitFor();
      await page.screenshot({ path: path.join(evidenceRoot, "item-card", `pdf-${page.viewportSize().width}.png`) });
      await page.goBack();
      await card("G9").waitFor();
      return decodeURIComponent(opened);
    });
    const results = page.getByTestId("item-results"), panel = page.getByTestId("side-panel"), width = page.viewportSize().width;
    const capture = (view) => page.screenshot({ path: path.join(evidenceRoot, "item-card", `${view}-${width}.png`) });
    await step("open the goal's work record and read the pull request row and the missing image", async () => {
      await card("G9").getByRole("button", { name: "이사 체크리스트", exact: true }).click();
      await panel.getByRole("tab", { name: "결과물", exact: true }).click();
      const pull = results.getByTestId("result-pull");
      check((await pull.innerText()).replace(/\s+/g, " ").trim() === "PR lina/k-204", "the pull request row does not read PR and its branch");
      check(await pull.locator("a").count() === 0 && !(await results.innerText()).includes("/forge/pulls"), "the core's pull request path is shown or linked");
      // A row reads its file once it scrolls into view; at 390 the page shows the first rows only, so scroll as a person would.
      const gone = results.getByRole("listitem").filter({ hasText: "이삿짐 사진.png" });
      await gone.scrollIntoViewIfNeeded();
      await gone.getByText("찾을 수 없음").waitFor();
      check(await gone.locator("a").count() === 0, "the missing image is still a link");
      const thumbnail = results.getByRole("link", { name: "짐 배치도.png" });
      await thumbnail.scrollIntoViewIfNeeded();
      const image = thumbnail.locator("img");
      await image.evaluate((img) => img.decode());
      const dimensions = await image.evaluate((img) => [img.width, img.naturalWidth]);
      check(dimensions[0] < dimensions[1] && dimensions[1] === 1600, "the thumbnail lost the original size");
      await capture("results");
      return JSON.stringify(dimensions);
    });
    await step("open the full image, move to the next image and return directly to the list", async () => {
      await results.getByRole("link", { name: "짐 배치도.png" }).click();
      const image = panel.getByRole("img", { name: "짐 배치도.png" });
      await image.evaluate((img) => img.decode());
      const dimensions = await image.evaluate((img) => [img.width, img.naturalWidth, img.parentElement.clientWidth]);
      check(dimensions[0] > 84 && dimensions[0] <= dimensions[2] && dimensions[1] === 1600, "wrong image size");
      if (width === 390) {
        const session = await page.context().newCDPSession(page);
        const box = await image.boundingBox();
        const swipe = (type, dx) => session.send("Input.dispatchTouchEvent", { type, touchPoints: dx ? [{ x: box.x + dx, y: box.y + box.height / 2 }] : [] });
        try { await swipe("touchStart", 240); await swipe("touchMove", 100); await swipe("touchEnd", 0); } finally { await session.detach(); }
      } else await panel.getByRole("button", { name: "다음 그림" }).click();
      await panel.getByRole("img", { name: "이사 경로.png" }).evaluate((img) => img.decode());
      await capture("image");
      await panel.getByTestId("side-back").click();
      await results.waitFor();
      return JSON.stringify(dimensions);
    });
    await step("read the markdown document and handle an expired preview", async () => {
      await results.getByRole("link", { name: "이사 메모.md" }).click();
      await panel.getByText("전입 신고", { exact: true }).waitFor();
      await capture("markdown");
      await panel.getByTestId("side-back").click();
      await page.context().route("**/app/unavailable-for-preview.md", (route) => route.fulfill({ status: 410 }));
      const expired = page.waitForResponse((response) => response.url().endsWith("/app/unavailable-for-preview.md") && response.status() === 410);
      await results.getByRole("link", { name: "견적 비교.md" }).click();
      await expired;
      await panel.getByText(/읽기 실패|찾을 수 없음/).waitFor();
      await capture("expired");
      await panel.getByTestId("side-close").click();
      return "markdown table rendered, preview returned 410";
    });
    await step("read and tap the report card: document mark, conclusion, the agent's action; it opens the report", async () => {
      const report = page.getByTestId("agent-talk").locator(".talk-card").getByTestId("report-card");
      await report.scrollIntoViewIfNeeded();
      const look = await report.evaluate((element) => ({ tag: element.tagName, title: element.querySelector(".report-card-title").innerText.trim(), status: element.querySelector(".report-card-line").innerText.replace(/\s+/g, " ").trim(), mark: element.firstElementChild.tagName, face: Math.round(element.querySelector(".report-card-line > .mark").getBoundingClientRect().width) }));
      check(look.tag === "A" && look.title === "차트, 흐름도, 확인 기록까지" && look.status.endsWith("읽어만 보시면 돼요.") && look.face === 19 && look.mark === "svg", "the report card reads " + JSON.stringify(look));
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
      check(one.folded && two.folded && two.text.endsWith("? 바다 사진이 가장 많이 나온 여행이에요. 바다"), `the cards read ${one.text} and ${two.text}`);
      const options = card("c-ask-3").getByRole("group").getByRole("button");
      check(await options.count() === 2 && await options.first().isEnabled() && await options.last().isEnabled(), "the question without a recommendation lost its options");
      check(await page.getByRole("button", { name: "나머지는 추천대로" }).count() === 0, "the bulk button remains after the answers");
      return `${one.text} / ${two.text}. Both options on c-ask-3 stay enabled. No bulk button remains.`;
    });
  },

  // lina-app#50, #83, #114: the report card in the chat, the inspector beside it or the page over it, the reading
  // layout, images, blocks, updates and history, on the synthetic reports (`&reports=demo`).
  async reports(page, step) {
    const wide = page.viewportSize().width > 900;
    const LONG = "rep_5e1f0a7c2b90";
    const BROKEN = "rep_9c2e7f41d6a3";
    // The report opens in the agent's sidebar: beside the chat on a wide window, a full-screen page on a phone (lina-app#514).
    const viewer = () => page.getByTestId("side-panel");
    const heading = () => viewer().getByTestId("side-title");
    await step("open the first agent's window: one card per report, its conclusion and the agent, no body and no time", async () => {
      await openApp(page, "#/talk/ag-1", "&reports=demo");
      const cards = page.getByTestId("agent-talk").getByTestId("report-card");
      await cards.first().getByText("차트, 흐름도, 확인 기록까지").waitFor({ timeout: 10_000 });
      await cards.nth(1).getByText("백업 세 곳의 상태").waitFor({ timeout: 10_000 });
      // The summary as the title (lina-app#293), under it the agent's face and name and the report's own title.
      const lines = await cards.evaluateAll((nodes) => nodes.map((node) => [node.querySelector(".report-card-title").innerText.trim(), node.querySelector(".report-card-line > .one-line").innerText.trim()].join(" | ")));
      check(lines.length === 2 && lines[0] === "차트, 흐름도, 확인 기록까지 | Pesk · 가상 릴리스 변경 정리 · 중간 보고" && lines[1] === "백업 세 곳의 상태 | Pesk · 가상 백업 점검 메모", "the cards read " + JSON.stringify(lines));
      const words = await page.getByTestId("agent-talk").innerText();
      check(!words.includes("묶음별 변경") && !words.includes("[[report:"), "the chat holds the report's body or its reference line");
      return lines.join(" / ");
    });
    await step(wide ? "tap the card: the report opens beside the chat, which stays usable" : "tap the card: a full-screen page opens", async () => {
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
      await finishAnimations(viewer());
      const box = await viewer().boundingBox(), size = page.viewportSize();
      check(await viewer().getAttribute("data-frame") === "page" && box.y === 0 && box.height === size.height && box.width === size.width, "report bounds " + JSON.stringify(box));
      return box;
    });
    await step(wide ? "drag the inspector's edge: it widens and the chat keeps its room" : "verify the report has no height controls", async () => {
      if (wide) {
        const edge = await page.getByTestId("side-resize").boundingBox();
        const before = Number(await page.getByTestId("side-resize").getAttribute("aria-valuenow"));
        await dragBy(page, page.getByTestId("side-resize"), -160, 0);
        const after = Number(await page.getByTestId("side-resize").getAttribute("aria-valuenow"));
        check(after > before + 100, "the width went " + before + " -> " + after);
        // Past its widest (lina-app#274): it stops where the chat keeps 360 px inside its line, and says so.
        await dragBy(page, page.getByTestId("side-resize"), -900, 0);
        const separator = await page.getByTestId("side-resize").evaluate((element) => ({ now: Number(element.getAttribute("aria-valuenow")), max: Number(element.getAttribute("aria-valuemax")), min: Number(element.getAttribute("aria-valuemin")) }));
        const [chat, drawn] = await Promise.all([page.getByTestId("agent-talk").boundingBox(), viewer().boundingBox()]);
        check(separator.max >= separator.min && separator.now === separator.max && Math.abs(drawn.width - separator.max) < 0.5 && chat.width >= 360, "at its widest " + JSON.stringify(separator) + ", inspector " + drawn.width + " px, chat " + chat.width + " px");
        // Back to where the first drag left it, so the steps after read the width they always have.
        const widestEdge = await page.getByTestId("side-resize").boundingBox();
        await dragBy(page, page.getByTestId("side-resize"), edge.x - widestEdge.x - 160, 0);
        const restored = Number(await page.getByTestId("side-resize").getAttribute("aria-valuenow"));
        check(Math.abs(restored - after) <= 1, "back from its widest the width is " + restored + ", not " + after);
        // A window narrowed under it: the inspector gives way so the chat keeps its 360 px, and takes its width back after.
        const size = page.viewportSize();
        await page.setViewportSize({ width: 1100, height: size.height });
        await page.waitForFunction((width) => Number(document.querySelector("[data-testid=side-resize]").getAttribute("aria-valuenow")) < width, restored);
        const narrowed = await page.getByTestId("side-resize").evaluate((element) => ({ now: Number(element.getAttribute("aria-valuenow")), max: Number(element.getAttribute("aria-valuemax")) }));
        const narrowChat = await page.getByTestId("agent-talk").boundingBox();
        check(narrowed.now === narrowed.max && narrowChat.width >= 360, "at 1100 " + JSON.stringify(narrowed) + ", chat " + narrowChat.width + " px");
        // At 1000 the goal list folds for the inspector. Unfolded by hand, it leaves the two no room side by side.
        const frame = page.getByTestId("side-panel");
        const asPage = async () => {
          await page.getByTestId("goal-strip").waitFor();
          await page.getByTestId("toggle-goals").click();
          await frame.and(page.locator('[data-form="page"]')).waitFor();
          await finishAnimations(frame);
          const look = await frame.evaluate((panel) => {
            const box = panel.getBoundingClientRect(), panes = panel.parentElement.getBoundingClientRect();
            return {
              fills: box.left === panes.left && box.top === panes.top && box.width === panes.width && box.height === panes.height,
              controls: panel.querySelectorAll("[data-testid=side-resize], [data-testid=side-grab], [data-testid=side-expand]").length,
              wide: Boolean(panel.closest("[data-layout=wide]")), overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            };
          });
          check(look.fills && !look.controls && look.wide && look.overflow === 0, "at 1000 " + JSON.stringify(look));
          check(await frame.getByTestId("report").isVisible() && await page.getByTestId("agent-talk").isHidden(), "the report page did not replace the chat");
        };
        await page.setViewportSize({ width: 1000, height: size.height });
        await asPage();
        await frame.getByTestId("side-close").click();
        await frame.waitFor({ state: "detached" });
        const stored = await page.evaluate(() => localStorage.getItem("lina.report.width"));
        check(new URL(page.url()).hash === "#/talk/ag-1" && stored === String(restored), "closed at 1000: " + page.url() + ", kept " + stored);
        await page.getByTestId("report-card").first().click();
        await asPage();
        await page.setViewportSize({ width: 1010, height: size.height });
        await page.getByTestId("toggle-goals").click();
        await page.getByTestId("side-resize").waitFor();
        const narrowest = await page.getByTestId("side-resize").evaluate((element) => Number(element.getAttribute("aria-valuenow")));
        const chat1010 = await page.getByTestId("agent-talk").boundingBox();
        check(narrowest >= 320 && chat1010.width >= 360 && (await frame.getAttribute("data-form")) === "aside", "at 1010 the inspector is " + narrowest + " px, chat " + chat1010.width + " px");
        await page.setViewportSize(size);
        await page.waitForFunction((width) => Number(document.querySelector("[data-testid=side-resize]").getAttribute("aria-valuenow")) === width, restored);
        return before + " -> " + after + " px; widest " + separator.max + " px, chat " + chat.width + " px; back to " + restored + "; at 1100 " + narrowed.now + " px, chat " + narrowChat.width + " px; at 1000 the page, closed and reopened; at 1010 the inspector at " + narrowest + " px, chat " + chat1010.width + " px";
      }
      check(!(await page.locator(".side-grab, [data-testid=side-expand]").count()), "unexpected height controls");
      return "full page";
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
      const versions = await viewer().getByTestId("report-versions").getByRole("button").allInnerTexts();
      check(JSON.stringify(versions) === JSON.stringify(["v1", "v2", "v3", "v4 현재"]), "the versions read " + JSON.stringify(versions));
      const v1At = (await viewer().getByTestId("report-versions").getByRole("button").first().getAttribute("title")).split(" · ")[0];
      await viewer().getByTestId("report-versions").getByRole("button").first().click();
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
      await page.getByTestId("agent-talk").getByTestId("report-card").first().getByText("추가 문단 1개").waitFor({ timeout: 5_000 });
      return "image, then viewer, back to the updated card at " + new URL(page.url()).hash;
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

  async search(page, step) {
    const wide = page.viewportSize().width >= 900, palette = page.getByTestId("search-palette");
    const search = page.getByRole("button", { name: "검색", exact: true });
    const input = palette.getByRole("textbox", { name: "검색", exact: true });
    const find = async (query, expected) => {
      await openApp(page, "");
      await search.waitFor({ state: "visible" });
      if (wide) await page.keyboard.press("Meta+k"); else await search.click();
      await input.waitFor({ state: "visible" });
      check(await input.evaluate((el) => document.activeElement === el), "the search field has no focus");
      await input.fill(query);
      for (const [kind, title] of expected) {
        await row(kind, title).first().waitFor({ state: "visible" });
        const line = await row(kind, title).first().locator(".sub").innerText();
        check(line.split(" · ")[0] === KIND[kind], "the " + kind + " row's second line reads " + line);
      }
      return palette.getByTestId("search-row").allInnerTexts();
    };
    const row = (kind, title) => palette.locator('[data-testid=search-row][data-kind="' + kind + '"]').filter({ hasText: title });
    const KIND = { goal: "목표", todo: "내 할 일", task: "작업", card: "카드", result: "작업 결과", file: "파일" };
    const backup = [["goal", "백업 주기 점검"], ["task", "백업: 지난 기록 살펴보기"], ["task", "백업: 복구 연습 준비하기"], ["result", "지난 한 달 기록을 살펴봄"], ["file", "백업 기록 요약"]];
    for (const [query, kind, title, id] of [["백업", "task", "백업: 지난 기록 살펴보기", "k-105"], ["검색", "goal", "검색 속도 개선", "G5"], ["검색", "card", "자주 쓰는 검색어 열 개 확인 필요", "T12"], ["문구 확인", "todo", "공지 문구 확인", "T3"]]) {
      await step("search for " + query + " and open the " + kind, async () => {
        await find(query, [[kind, title]]);
        await row(kind, title).click();
        await palette.waitFor({ state: "detached" });
        await page.waitForFunction((item) => location.hash.includes(item), id);
        await page.getByTestId(kind === "goal" ? "screen-goal" : "screen-item").filter({ hasText: title }).waitFor({ state: "visible" });
        return hashOf(page);
      });
    }
    await step("check the kinds listed for 백업", async () => (await find("백업", backup)).join(" / "));
    await step("open the file 백업 기록 요약 and go back", async () => {
      await find("기록 요", [["file", "백업 기록 요약"]]);
      const before = await hashOf(page);
      await row("file", "백업 기록 요약").click();
      await palette.waitFor({ state: "detached" });
      await page.waitForFunction((hash) => location.hash !== hash, before);
      await page.getByTestId("screen-file").waitFor();
      const opened = await hashOf(page);
      await page.goBack();
      await page.waitForFunction((hash) => location.hash === hash, before);
      await input.waitFor();
      check(await input.inputValue() === "기록 요", "Back did not restore the search query");
      await row("file", "백업 기록 요약").waitFor();
      await palette.getByRole("button", { name: "뒤로", exact: true }).click();
      await palette.waitFor({ state: "detached" });
      await search.waitFor({ state: "visible" });
      await settled(page);
      return opened + " -> " + before + " -> " + hashOf(page);
    });
  },

  async language(page, step) {
    const DRAFT = "보내지 않고 둔 말", choices = page.getByTestId("settings-language");
    const reads = async (where, lang, name) => {
      await where.locator('html[lang="' + lang + '"]').waitFor({ state: "attached", timeout: 10_000 });
      await where.getByRole("heading", { name, exact: true }).first().waitFor();
    };
    const find = async (query, href) => {
      await page.getByTestId("settings-search").fill(query);
      const found = page.getByTestId("settings-result").first().getByRole("link");
      check((await found.getAttribute("href")) === href, query + " finds " + (await found.getAttribute("href")) + " first");
      return found;
    };
    const choose = async (name, lang, heading) => {
      const loaded = page.waitForEvent("load");
      await choices.getByRole("radio", { name, exact: true }).click();
      await loaded;
      await reads(page, lang, heading);
      await choices.getByRole("radio", { name, exact: true, checked: true }).waitFor();
    };
    const field = page.locator(".agent-talk-form textarea");
    await step("leave a draft in Pesk's chat and choose English under 설정, found by its name", async () => {
      await openApp(page, "#/talk/ag-1");
      await field.fill(DRAFT);
      await page.evaluate(() => { location.hash = "#/settings"; });
      await reads(page, "ko", "설정");
      await (await find("영어", "#/settings/language")).click();
      await choose("English", "en", "Language");
      return hashOf(page) + ", lang en, English checked";
    });
    await step("the service worker keeps its address and is told English", async () => {
      await waitCheck(page.waitForFunction(async () => (await navigator.serviceWorker.getRegistration())?.active?.scriptURL.endsWith("/sw.js") && (await (await caches.match("/app/language"))?.text()) === "en", null, { timeout: 15_000 }), "no active worker told English");
      return "sw.js, en";
    });
    await step("the draft is still in Pesk's chat", async () => {
      await page.evaluate(() => { location.hash = "#/talk/ag-1"; });
      await field.waitFor();
      check((await field.inputValue()) === DRAFT, "the field holds " + JSON.stringify(await field.inputValue()));
      return (await field.getAttribute("placeholder")) + ": " + DRAFT;
    });
    await step("English holds after a reload, and 한국어 brings Korean back", async () => {
      await openApp(page, "#/settings");
      await reads(page, "en", "Settings");
      const found = await find("알람", "#/settings/alerts"), line = await found.innerText();
      check(line.includes("Notifications"), "알람 finds " + line);
      await page.evaluate(() => { location.hash = "#/settings/language"; });
      await choose("한국어", "ko", "언어");
      return "알람 finds Notifications, then 언어";
    });
    await step("with nothing chosen, an English browser shows English and a French one Korean", async () => {
      const shown = [];
      for (const [locale, lang, settings] of [["en-US", "en", "Settings"], ["fr-FR", "ko", "설정"]]) {
        const context = await touchContext(page, { locale });
        try {
          const own = await context.newPage();
          await openApp(own, "#/settings");
          await reads(own, lang, settings);
          shown.push(locale + " " + settings);
        } finally {
          await context.close();
        }
      }
      return shown.join(", ");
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
  async "notifications-push"(page, step) {
    const wide = page.viewportSize().width >= 900;
    for (const [form, hash] of [["the core's address", "#/talk/ag-1?card=G7"], ["the card alone", "#/talk?card=G7"]]) {
      await step(`open ${form} ${hash}`, async () => {
        await openApp(page, hash, "&cards=demo");
        await waitHash(page, "#/talk/ag-1?card=G7", `${hash} did not open ag-1's chat at G7: ${hashOf(page)}`);
        const card = page.locator('.agent-talk [data-testid=item-card][data-item="G7"]');
        await waitCheck(card.and(page.locator(".is-marked")).waitFor({ timeout: 5_000 }), "the card G7 is not marked");
        const field = page.locator(".agent-talk-form textarea");
        check(await field.isEditable(), "the write field is not editable");
        if (wide) await waitCheck(page.waitForFunction(() => document.activeElement?.matches(".agent-talk-form textarea"), null, { timeout: 3_000 }), "the write field has no focus");
        return `${hashOf(page)}, card marked, field ${wide ? "focused" : "editable"}`;
      });
    }
    await step("open the first row of what waits", async () => {
      await openApp(page, "#/todos?at=first");
      await waitHash(page, "#/todos", `the list kept ${hashOf(page)}`);
      const focused = await page.evaluate(() => document.activeElement === document.querySelector("[data-testid=screen-todos] .todo-row .row-button"));
      check(focused, "the first row has no focus");
      return "#/todos, first row focused";
    });
    const list = page.getByTestId("notices"), rows = list.getByTestId("notice"), tab = (name) => list.getByRole("button", { name });
    await step("open the notice list and narrow it to the unread", async () => {
      await openApp(page, "#/me");
      await page.getByTestId("person").click();
      await page.getByTestId("bell").click();
      await rows.nth(2).waitFor();
      const all = await text(tab(/^전체/)), unread = await text(tab(/^안 읽음/)), dots = await list.getByRole("img", { name: "안 읽음" }).count();
      check(/3$/.test(all) && /2$/.test(unread) && dots === 2, `the tabs read ${all} and ${unread} with ${dots} unread rows`);
      await tab(/^안 읽음/).click();
      await waitCheck(rows.nth(2).waitFor({ state: "detached", timeout: 3_000 }), "the unread tab still holds a read row");
      check(await rows.count() === 2, `the unread tab holds ${await rows.count()} rows`);
      return `${all}, ${unread}, ${dots} rows with a dot, the unread tab holds 2`;
    });
    await step("open the list again: opening it marked its notices read", async () => {
      await page.getByTestId("close-notices").click();
      await page.getByTestId("bell").click();
      await rows.nth(2).waitFor();
      const unread = await text(tab(/^안 읽음/)), dots = await list.getByRole("img", { name: "안 읽음" }).count();
      check(/0$/.test(unread) && dots === 0, `the reopened list reads ${unread} with ${dots} unread rows`);
      return `${unread}, no row with a dot`;
    });
    await step("open a notice from the list", async () => {
      await rows.first().getByRole("link").click();
      await waitHash(page, "#/talk/ag-1?card=G1", `the notice opened ${hashOf(page)}`);
      await settled(page);
      return hashOf(page);
    });
    await step("open the notices from their row on Me and close them back to it", async () => {
      await openApp(page, "#/me");
      const row = page.getByTestId("me-bell");
      await row.click();
      await rows.nth(2).waitFor();
      if (wide) await page.keyboard.press("Escape"); else await page.goBack();
      await list.waitFor({ state: "detached" });
      check(await row.evaluate((el) => el === document.activeElement), "the focus did not return to the notices row");
      const left = await text(row);
      check(/읽지 않음 0/.test(left), `the row reads ${left} after its notices were opened`);
      return left;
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
  const ids = all ? featureFiles() : args.filter((arg) => !arg.startsWith("--"));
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
        const context = await browser.newContext({ baseURL: state.url, locale: "ko-KR", viewport: { width, height: width > 600 ? 800 : 844 }, deviceScaleFactor: 1 });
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
