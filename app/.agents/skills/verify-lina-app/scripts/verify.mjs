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
// `drive --all` skips these. `drive <id>` still runs one. The value is the reason the log prints.
// A name that opens a screen lina-app#285 retires says so. The other reasons are what a drive of this head showed.
const SKIPPED = {
  running: "lina-app#285 retires the running list",
  "work-cards": "lina-app#285 retires the work-card pages",
  "card-detail": "lina-app#285 retires the work-card pages and the worker-round pages",
  done: "lina-app#285 retires the groups",
  goals: "lina-app#285 retires the groups",
  "agent-screen": "lina-app#285 retires the running list, which this drive opens",
  actions: "lina-app#285 retires the running list, which this drive opens",
  phone: "lina-app#285 retires the running list, the work-card pages and the worker-round pages, which this drive measures",
  "phone-nav": "lina-app#285 retires the running list, which this drive opens",
  live: "lina-app#285 retires the running list, which this drive opens",
  inbox: "lina-app#285 retires the work-card pages, and this drive opens one",
  "notifications-push": "lina-app#285 retires the work-card pages, and this drive expects a notification to open one",
  bell: "the bell is named 알림 and lists no notices",
  due: "the sidebar has no 마감일 link",
  freshness: "a failed quota source on 수신함 draws no read-failed line",
  settings: "the sidebar is not 상태's sidebar",
  status: "the frame has no 상태 tab",
  "talk-tab": "the frame has no tab bar",
};
const WIDTHS = [1280, 390];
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
  const state = { runId, pid: child.pid, port, url, version: packageVersion(), revision: gitHead(), startedAt: new Date().toISOString() };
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
    // The app opens on the first agent's chat. #/inbox is the retired board.
    await page.goto(state.url + APP_PATH);
    await page.getByTestId("agent-talk").waitFor({ timeout: 10_000 });
    // The build string is no screen text (lina-app#207): the sidebar carries it as data-version.
    const version = await page.getByTestId("sidebar").first().getAttribute("data-version");
    if (version !== packageVersion()) problems.push(`page shows version ${version}, package.json has ${packageVersion()}`);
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

// A card the core serves no steps for keeps its old record (its rounds, its worker runs' box) in one closed 이전 기록
// fold (G138, lina-app#269): a drive that reads that record opens it as a reader does. Outside a card's own page, nothing.
async function openEarlier(page) {
  const hash = new URL(page.url()).hash;
  if (!hash.startsWith("#/cards/") || hash.includes("/runs/")) return;
  const fold = page.getByTestId("screen-card").getByTestId("earlier-records");
  await fold.waitFor({ state: "attached", timeout: 10_000 });
  if (!(await fold.evaluate((element) => element.open))) await fold.getByTestId("earlier-records-head").click();
}

// An empty line draws nothing, so it is waited for attached, not visible.
async function freshnessReads(page, line) {
  await page.getByTestId("freshness-line").filter({ hasText: new RegExp("^" + line + "$") }).waitFor({ state: "attached", timeout: 10_000 });
}

// On a phone the 작업 tab's first screen is the home; the sidebar's rows open from 메뉴 in its header as a sheet
// (lina-app#124). Anywhere else (a wide window, another screen) there is no 메뉴 and this does nothing.
async function openMenu(page) {
  if (!(await page.getByTestId("menu").count()) || (await page.getByRole("dialog", { name: "메뉴" }).count())) return;
  await page.getByTestId("menu").click();
  await page.getByRole("dialog", { name: "메뉴" }).waitFor();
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

async function title(page) {
  return text(page.locator("[data-testid=screen-title]").first());
}

async function rowNames(list) {
  await list.first().waitFor({ timeout: 10_000 });
  return list.getByRole("link").evaluateAll((links) => links.map((link) => link.getAttribute("aria-label") ?? link.textContent));
}

// A group's rows, one each (a `×n` line too), and the rows its fold `외 n개` holds back (lina-app#221).
// The cards some rows stand for, a `×n` row counting n (lina-app#225).
async function cardsOf(rows) {
  return (await rows.allInnerTexts()).reduce((sum, text) => sum + Number(/(?:×|제목 없는 )(\d+)/.exec(text)?.[1] ?? 1), 0);
}

// The lines a 완료 group's fold `외 n개` opens, once the group has read every finished card and says so (lina-app#237).
async function finishedFold(section) {
  await section.evaluate((group) => new Promise((done) => {
    const settled = () => { const fold = group.querySelector(".more-row:not([data-testid=fold-hide])"); return !fold || /^외 \d+개$/.test(fold.textContent.trim()); };
    if (settled()) return done();
    const watch = new MutationObserver(() => { if (settled()) { watch.disconnect(); done(); } });
    watch.observe(group, { subtree: true, childList: true, characterData: true });
  }));
  const fold = section.locator(".more-row:not([data-testid=fold-hide])");
  return (await fold.count()) ? Number(/외 (\d+)개/.exec(await fold.innerText())?.[1] ?? 0) : 0;
}

// The cards a 완료 group's lines stand for (a `×n` line counting n, lina-app#225): read with its fold open, then folded back.
async function cardsAndFold(section) {
  const more = await finishedFold(section);
  if (more) await section.locator(".more-row:not([data-testid=fold-hide])").getByRole("button").click();
  const cards = await cardsOf(section.locator("li[data-testid=row]"));
  if (more) await section.getByRole("button", { name: "완료 닫기", exact: true }).click();
  return cards;
}

// The scroll of the element a list scrolls in: the nearest one above it that may scroll, else the page (lina-app#221).
async function listScroll(locator) {
  return locator.evaluate((element) => {
    for (let at = element.parentElement; at; at = at.parentElement) if (/auto|scroll/.test(getComputedStyle(at).overflowY)) return Math.round(at.scrollTop);
    return Math.round((document.scrollingElement ?? document.documentElement).scrollTop);
  });
}

// Red marks the problem, not the row: a stopped card's title keeps the label colour, its state words are red when
// they name who it waits on and grey when the core does not say (lina-app#116), and its time is the same grey as any
// card's time.
async function stoppedCardColours(list) {
  const rows = await list.locator("[data-testid=row]").evaluateAll((items) =>
    items.map((item) => ({
      stopped: item.classList.contains("is-stopped"),
      // A work card always draws a title (its checked one, or its own until written); a run without one draws its kind
      // word in grey. Only a title in colour is compared: a kind word is grey on purpose.
      title: item.querySelector(".title:not(.is-kind)") ? getComputedStyle(item.querySelector(".title:not(.is-kind)")).color : null,
      state: getComputedStyle(item.querySelector("[data-testid=state]")).color,
      plain: item.querySelector("[data-testid=state]").classList.contains("is-plain"),
      time: item.querySelector(".time") ? getComputedStyle(item.querySelector(".time")).color : null,
    })),
  );
  const stopped = rows.find((row) => row.stopped && row.title);
  const running = rows.find((row) => !row.stopped);
  check(stopped && running, "the list needs a stopped and a running card to compare");
  // With no titled running card in the list, the label colour is the page's own text colour.
  const label = rows.find((row) => !row.stopped && row.title)?.title ?? (await list.evaluate((element) => getComputedStyle(element.closest(".list") ?? document.body).color));
  check(stopped.title === label, "the stopped card's title is " + stopped.title + ", the label colour " + label);
  check(stopped.state === (stopped.plain ? stopped.time : "rgb(255, 59, 48)"), "the stopped card's state words are " + stopped.state + (stopped.plain ? ", its time " + stopped.time : ""));
  check(stopped.time === running.time, "the stopped card's time is " + stopped.time + ", a running card's " + running.time);
  return "title " + stopped.title + ", state " + stopped.state + ", time " + stopped.time;
}

// The selected row's paint (lina-app#212): the box drawn in the selection colour against the row's own box and its
// trailing words or button, and what the selection reads in its colours. Read from the DOM and computed styles.
async function selectedRowPaint(page) {
  return page.locator('.row:has(> a[aria-current="page"])').evaluate((row) => {
    const box = (element) => {
      const rect = element.getBoundingClientRect();
      return { left: Math.round(rect.left * 10) / 10, right: Math.round(rect.right * 10) / 10, top: Math.round(rect.top * 10) / 10, bottom: Math.round(rect.bottom * 10) / 10 };
    };
    const link = row.querySelector(':scope > a[aria-current="page"]');
    const filled = (element) => !/^(transparent|rgba\(0, 0, 0, 0\))$/.test(getComputedStyle(element).backgroundColor);
    const painter = [row, link].find(filled) ?? null;
    const trail = row.querySelector(":scope > .retry, :scope > .requested");
    return {
      row: box(row),
      paint: painter ? box(painter) : null,
      painter: painter === row ? "row" : painter ? "link" : null,
      fill: painter ? getComputedStyle(painter).backgroundColor : null,
      outline: painter ? `${getComputedStyle(painter).outlineStyle} ${getComputedStyle(painter).outlineColor}` : null,
      linkColour: getComputedStyle(link).color,
      trail: trail ? { kind: trail.classList.contains("retry") ? "retry" : "requested", box: box(trail), colour: getComputedStyle(trail).color } : null,
    };
  });
}

// The painted box holds the trailing cell and runs to the row's inset (the link's own 6 px margin) on both sides.
function paintCovers(paint) {
  if (!paint.paint) return false;
  const inside = (outer, inner) => inner.left >= outer.left - 0.5 && inner.right <= outer.right + 0.5 && inner.top >= outer.top - 0.5 && inner.bottom <= outer.bottom + 0.5;
  return paint.paint.left <= paint.row.left + 6.5 && paint.paint.right >= paint.row.right - 6.5 && (!paint.trail || inside(paint.paint, paint.trail.box));
}

// A keyboard focus ring on an element of the selected row: drawn, and 3:1 against the selection it sits on.
async function focusRing(locator, fill) {
  await locator.focus();
  return locator.evaluate((element, under) => {
    const style = getComputedStyle(element);
    const rgb = (value) => value.match(/[\d.]+/g).slice(0, 3).map(Number);
    const lum = (value) => {
      const [r, g, b] = rgb(value).map((c) => (c / 255 <= 0.03928 ? c / 255 / 12.92 : ((c / 255 + 0.055) / 1.055) ** 2.4));
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    const [a, b] = [lum(style.outlineColor), lum(under)];
    return { visible: element.matches(":focus-visible"), style: style.outlineStyle, width: parseFloat(style.outlineWidth), colour: style.outlineColor, ratio: Math.round(((Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05)) * 100) / 100 };
  }, fill);
}

async function decisionNames(list) {
  await list.first().waitFor({ timeout: 10_000 });
  return list.locator(":scope > li > a").evaluateAll((links) => links.map((link) => link.getAttribute("aria-label")));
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
]);

// A text button reads as a button: accent text when enabled, secondary grey only when disabled, 44 px tall on a phone.
async function buttonLook(page, locator) {
  const look = await locator.evaluate((button) => ({ text: button.textContent.trim(), colour: getComputedStyle(button).color, disabled: button.disabled, height: button.getBoundingClientRect().height }));
  if (look.disabled) check(look.colour !== ACCENT, look.text + " is disabled but drawn in the accent colour");
  else check(look.colour === ACCENT, look.text + " is enabled but drawn " + look.colour);
  if (page.viewportSize().width < 900) check(look.height >= 44, look.text + " is " + look.height + " px tall on a phone");
  return look.text + "=" + look.colour + (look.disabled ? " (disabled)" : "") + ", " + Math.round(look.height) + " px";
}

// 대화's 보내기 is a round icon (lina-app#187): its fill is the accent while it can send and not while it is dim.
async function sendLook(page, locator) {
  const look = await locator.evaluate((button) => ({ name: button.getAttribute("aria-label"), text: button.textContent.trim(), fill: getComputedStyle(button).backgroundColor, disabled: button.disabled, height: button.getBoundingClientRect().height }));
  check(look.text === "", look.name + " shows the text " + look.text);
  if (look.disabled) check(look.fill !== ACCENT, look.name + " is disabled but filled with the accent colour");
  else check(look.fill === ACCENT, look.name + " is enabled but filled " + look.fill);
  if (page.viewportSize().width < 900) check(look.height >= 44, look.name + " is " + look.height + " px tall on a phone");
  return look.name + " icon=" + look.fill + (look.disabled ? " (disabled)" : "") + ", " + Math.round(look.height) + " px";
}

async function sidebarCount(page, testid) {
  const nav = page.getByTestId(testid);
  if (!(await nav.count())) return null;
  return (await nav.getByTestId("nav-count").innerText()).trim();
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
// `sourceOptions` picks the scene (`{ hubRound22: true }`, lina-app#231); the first page of the finished cards
// (`finished_limit`, lina#729) and every card's and item's detail are served too, so a page keeps its copy and opens details.
async function serveScene(page, sourceOptions = {}) {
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
    for (const name of ["board", "items", "goals", "cards", "inbox", "devices", "quota", "modelsState", "checks", "settingsModels"]) {
      const result = await source.read(name);
      if (result.kind === "data") bodies.set(api.routePath(name), result.data);
    }
    const details = [["cards", "5"], ...source.scene.cards.cards.map((card) => ["card", card.id]), ...Object.keys(source.scene.itemDetails).map((id) => ["item", id])];
    for (const [name, id] of details) {
      const result = await source.read(name, id);
      if (result.kind === "data") bodies.set(api.routePath(name, id), result.data);
    }
    for (const range of api.USAGE_RANGES) {
      const result = await source.read("usage", range);
      if (result.kind === "data") bodies.set(api.routePath("usage", range), result.data);
    }
    talk = { history: longTalk("ag-1", Math.floor(Date.now() / 1000)), turns: LONG_TALK_TURNS };
    scene = source.scene;
  } finally {
    await server.close();
  }
  await page.route("**/api/**", (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/api/auth/ws-ticket") return route.fulfill({ json: { ticket: "one-use" } });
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

const PHONE_SCREENS = ["#/", "#/inbox", "#/running", "#/due", "#/done", "#/agents/ag-2", "#/goals", "#/goals/G2", "#/goals/G3", "#/items/T2", "#/items/T4", "#/cards/k-101", "#/cards/k-102", "#/runs/r6", "#/status"];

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
    // A to-do's detail has no text field (lina-app#386); a goal's has its talk box.
    for (const [where, hash] of [["goal", "#/goals/G2"]]) {
      await step("at 390x" + height + ", " + where + ": focusing each text field leaves the page and the nav bar still", async () => {
        await openApp(page, hash);
        await page.getByTestId("talk").waitFor();
        return await focusStill(page, where + " @390x" + height);
      });
    }
    await step("at 390x" + height + ", the bell sheet: the page and the nav bar stay still", async () => {
      await openApp(page, "#/inbox");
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
  ["home", "#/"],
  ["수신함", "#/inbox"],
  ["마감일", "#/due"],
  ["진행 중인 작업", "#/running"],
  ["goal detail", "#/goals/G2"],
];

async function dividerSteps(page, step, width) {
  for (const [where, hash] of DIVIDER_SCREENS) {
    await step("at " + width + ", " + where + ": every divider lies on its row's top edge, from the row's text", async () => {
      await openApp(page, hash);
      await page.locator("[data-testid=screen-title], .detail-head").first().waitFor();
      await page.locator("[data-testid=row], .nav-row").first().waitFor();
      return await dividers(page, where + " @" + width);
    });
  }
  await step("at " + width + ", the bell's notices: every divider lies on its row's top edge", async () => {
    await openApp(page, "#/inbox");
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
    check((await box.getByTestId("send-why").innerText()).trim() === "답하는 중", "the line by 보내기 is not 답하는 중");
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

const drivers = {
  async inbox(page, step) {
    const wide = page.viewportSize().width >= 900;
    await step("open the app on 수신함", async () => {
      await openApp(page, "#/inbox");
      return await title(page);
    });
    await step("read the three groups in order", async () => {
      const decide = await decisionNames(page.getByRole("list", { name: "결정 필요" }));
      const review = await rowNames(page.getByRole("list", { name: "검토 필요" }));
      const mine = await rowNames(page.getByRole("list", { name: "내 할 일" }));
      // 검토 필요: the work card waiting for review; r6, a worker run, is no row (lina-app#141).
      check(decide.length === 4 && review.length === 1 && mine.length === 2, "groups have " + decide.length + "/" + review.length + "/" + mine.length + " rows, expected 4/1/2");
      // k-104 is titled by its goal (결제 화면 개편, lina-app#122): find it by its address.
      const k104 = await page.getByRole("list", { name: "검토 필요" }).locator('a[href="#/cards/k-104"]').count();
      check(k104 === 1, "the card waiting for review is not in 검토 필요: " + review.join(" | "));
      // Each row says its record's state line, the one its head reads (lina-app#179): T12 waits on feedback, the rest on the decision.
      check(decide.filter((name) => name.endsWith("결정 필요")).length === 4, "decisions do not read four 결정 필요: " + decide.join(" | "));
      const all = [...decide, ...review, ...mine];
      check(new Set(all).size === all.length, "an item appears twice");
      const shown = await sidebarCount(page, "nav-inbox");
      if (shown !== null) check(shown === String(all.length), "the 수신함 count is " + shown + ", not " + all.length);
      return [...decide, ...review, ...mine].join(" | ");
    });
    await step("decisions run oldest first", async () => {
      const days = await page.getByRole("list", { name: "결정 필요" }).locator(".trail .time").allInnerTexts();
      const ages = days.map((text) => Number(text.match(/\d+/)?.[0] ?? 0) * (text.includes("일") ? 1440 : text.includes("시간") ? 60 : 1));
      check(ages.every((age, index) => index === 0 || age <= ages[index - 1]), "decisions are not oldest first: " + days.join(", "));
      return days.join(", ");
    });
    await step("each decision opens the record it is aimed at, which shows the decision", async () => {
      const list = page.getByRole("list", { name: "결정 필요" });
      // Each row is a link to its record (lina-app#142): its line names the record, its address opens it in the frame.
      const rows = await list.locator(":scope > li").evaluateAll((items) =>
        items.map((item) => ({ href: item.querySelector(":scope > a").getAttribute("href"), text: item.querySelector(":scope > a .title").textContent.trim(), context: item.querySelector(":scope > a .context").textContent.trim(), kind: item.querySelector(".kind-word").textContent.trim() })),
      );
      const seen = { item: 0, card: 0 };
      for (const row of rows) {
        await openApp(page, row.href);
        const box = page.getByTestId("decision").first();
        await box.waitFor({ timeout: 5_000 }).catch(() => check(false, row.href + " shows no decision box"));
        const boxText = await box.innerText();
        if (row.href.startsWith("#/cards/")) {
          check(boxText.includes(row.text), row.href + " shows a different decision: " + boxText);
          check(boxText.includes(row.kind) && /\d+(분|시간|일) 전/.test(boxText), row.href + " decision box lacks kind word or age: " + boxText);
        } else {
          // A goal or a to-do says its decision once (lina-app#161): the question is the head's second line, its state word
          // (the row's, lina-app#179) and its age the state line; the box names the agent only and holds the place to answer.
          const article = (await page.locator(".detail").first().innerText()).replace(/\s+/g, " ");
          check(article.split(row.text).length - 1 === 1, row.href + " says its question " + (article.split(row.text).length - 1) + " times");
          const state = (await page.locator(".detail-head .sub").first().innerText()).trim();
          check(/^(?:결정|피드백|다른 일) 대기 · \d+(분|시간|일) 전$/.test(state), row.href + " state line " + state);
          check(state.startsWith(row.kind + " · ") && !boxText.includes(row.kind) && !(await box.locator(".box-head").count()), row.href + " decision box reads " + boxText + ", its state line " + state + ", its row " + row.kind);
        }
        // A work card's head reads its row's name; its own title, the name the question gives it, is the line under the
        // head when it differs (lina-app#153).
        const own = page.locator("[data-testid=card-own-title]");
        const title = (await own.count()) ? (await own.first().innerText()).trim() : (await page.locator(".detail-title").count()) ? (await page.locator(".detail-title").first().innerText()).trim() : "";
        if (row.href.startsWith("#/cards/")) {
          seen.card += 1;
          const first = (await page.locator(".detail .box").first().locator(".box-head").innerText()).trim();
          check(first === "결정 필요", "the card's question box is not on top (first box " + first + ")");
          check(title ? row.context.endsWith(" › " + title) : !row.context.includes(" › "), "card question context " + row.context + " for the card titled " + JSON.stringify(title));
        } else {
          check(/^#\/(items|goals)\//.test(row.href), "a decision opens " + row.href + ", not a goal or to-do");
          seen.item += 1;
          check(row.context === title || row.context.endsWith(" › " + title), "context " + row.context + " does not read 목표 › 할 일 for " + title);
        }
      }
      check(seen.item >= 1 && seen.card >= 1, "expected decisions on records and a card question: " + JSON.stringify(seen));
      await openApp(page, "#/inbox");
      return rows.length + " decisions: " + seen.item + " on goals or to-dos, " + seen.card + " on a card";
    });
    await step("a decision's row opens its record in the detail frame at once, with its answers there", async () => {
      const first = page.getByRole("list", { name: "결정 필요" }).locator(":scope > li").first();
      await first.locator(":scope > a").click();
      const frame = page.getByTestId("detail-frame");
      await frame.locator(".detail-title").waitFor();
      check(/#\/items\//.test(page.url()), "the row opened " + page.url());
      check((await frame.getAttribute("data-frame")) === (wide ? "panel" : "sheet"), "the decision opens in " + (await frame.getAttribute("data-frame")));
      await frame.getByRole("button", { name: /추천$/ }).waitFor({ timeout: 5_000 }).catch(() => check(false, "the first decision shows no recommended answer in its frame"));
      return (await frame.locator(".detail-title").innerText()) + " at " + new URL(page.url()).hash;
    });
  },

  async running(page, step) {
    await step("open 진행 중인 작업", async () => {
      await openApp(page, "#/");
      await openMenu(page);
      await page.getByRole("link", { name: /^진행 중인 작업/ }).click();
      await settled(page);
      return await title(page);
    });
    await step("the stopped card in its own 중단됨 group, then the running cards under 진행 중", async () => {
      const names = await rowNames(page.getByRole("list", { name: "진행 중인 작업", exact: true }));
      check(names.length === 2, "expected 2 running cards, got " + names.length);
      // A running card's name ends with its state, then on a wide window its to-do count (할 일 n/m).
      check(names.every((name) => / · 진행 중( · 할 일 \d+\/\d+)?$/.test(name)), "a card under 진행 중 is not running: " + names.join(" | "));
      const stopped = await rowNames(page.getByRole("list", { name: "중단됨", exact: true }));
      check(stopped.length === 1 && stopped[0].endsWith("중단됨 · 응답 없음"), "the 중단됨 group reads " + stopped.join(" | "));
      // What runs comes first, then the owner's to-dos, then the stopped group (lina-app#152).
      const order = await page.getByTestId("section-active").evaluate((active) => Boolean(active.compareDocumentPosition(document.querySelector("[data-testid=section-stopped]")) & Node.DOCUMENT_POSITION_FOLLOWING));
      check(order, "the 중단됨 group is not under 진행 중");
      check((await page.getByTestId("screen-running").locator('ul[aria-label="진행 중인 작업"], ul[aria-label="중단됨"]').locator('a[href="#/cards/k-104"]').count()) === 0, "a waiting card is in the list");
      names.push(...stopped);
      const grey = await sidebarCount(page, "nav-running");
      if (grey !== null) {
        // The stopped cards read as their own words after the running number, never a lone red number (lina-app#156).
        const mark = (await page.getByTestId("nav-running").getByTestId("nav-stopped-mark").innerText()).trim();
        check(grey === "2" && mark === "중단됨 1", "sidebar reads " + grey + " and " + mark + ", expected 2 and 중단됨 1");
      }
      return names.join(" | ");
    });
    await step("each card has one grey state line with its time", async () => {
      // Line 2, the card's own name (lina-app#152), is no state line.
      const lines = await page.getByRole("list", { name: "진행 중인 작업", exact: true }).locator(".sub:not(.now):not(.row-sub)").allInnerTexts();
      const stopped = await page.getByRole("list", { name: "중단됨", exact: true }).locator(".sub:not(.now):not(.row-sub)").allInnerTexts();
      check(stopped.length === 1 && /^중단됨 · 응답 없음 · \d+분 전$/.test(stopped[0]), "stopped line reads " + stopped.join(", "));
      check(lines.every((line) => /^진행 중 · \d+(분|시간) 전 시작$/.test(line)), "running lines read " + lines.join(", "));
      return [...stopped, ...lines].join(", ");
    });
    await step("a stopped card: label title, red state words, grey time", async () => stoppedCardColours(page.getByTestId("screen-running").locator('ul[aria-label="진행 중인 작업"], ul[aria-label="중단됨"]')));
    await step("with no running card there is no 진행 중 group: the stopped one is under 중단됨 1, with 다시 시도", async () => {
      await openApp(page, "#/running", "&running=none");
      const list = page.getByRole("list", { name: "중단됨", exact: true });
      await list.waitFor({ timeout: 5_000 }).catch(() => check(false, "the screen shows its empty state with a stopped card"));
      const names = await rowNames(list);
      check(names.length === 1 && names[0].endsWith("중단됨 · 응답 없음"), "the list reads " + names.join(" | "));
      // Nothing runs but a card is stopped: the 진행 중 head alone reads 0, with no rows (lina-app#148).
      const active = (await page.getByTestId("head-active").innerText().catch(() => "")).replace(/\s+/g, " ").trim();
      check(active === "진행 중 0" && (await page.getByTestId("section-active").locator("[data-testid=row]").count()) === 0, "the 진행 중 head reads " + JSON.stringify(active));
      const head = (await page.getByTestId("head-stopped").innerText()).replace(/\s+/g, " ").trim();
      check(head === "중단됨 1" && (await page.getByTestId("head-stopped").getByTestId("count").count()) === 0, "the group heads " + head);
      // Nothing runs: the sidebar item draws no number of its own, only 중단됨 1 (lina-app#156).
      if ((await page.getByTestId("nav-running").count()) > 0) {
        const nav = page.getByTestId("nav-running");
        const mark = (await nav.getByTestId("nav-stopped-mark").innerText()).trim();
        check((await nav.getByTestId("nav-count").count()) === 0 && mark === "중단됨 1", "the sidebar item reads " + JSON.stringify((await nav.innerText()).replace(/\s+/g, " ").trim()));
      }
      const retry = await buttonLook(page, page.getByRole("button", { name: /다시 시도$/ }));
      check((await page.getByText("없음", { exact: true }).count()) === 0, "the empty state shows beside the stopped card");
      await openApp(page, "#/running");
      return names[0] + "; " + retry;
    });
    // The live shape (lina-app#119): the board lists the runs of cards, each naming its card; none is a row of its own.
    await step("live shape: the stopped group is the stopped cards alone, owner first, each saying who waits", async () => {
      await openApp(page, "#/running", "&runs=ended");
      // The group shows its first five rows and one fold for the rest (lina-app#152).
      const visible = await page.getByRole("list", { name: "중단됨", exact: true }).locator("[data-testid=row].is-stopped").count();
      check(visible === 5, "the stopped group shows " + visible + " rows before its fold, expected 5");
      await page.getByRole("button", { name: "중단됨 외 2개", exact: true }).click();
      const list = page.getByRole("list", { name: "중단됨", exact: true });
      const rows = await list.locator("[data-testid=row].is-stopped").evaluateAll((items) =>
        items.map((item) => {
          const state = item.querySelector("[data-testid=state]");
          const title = item.querySelector(".title");
          const lines = Math.round(title.getBoundingClientRect().height / parseFloat(getComputedStyle(title).lineHeight));
          const ask = item.querySelector("[data-testid=stop-ask]");
          return { href: item.querySelector("a").getAttribute("href"), title: title.textContent, state: state.textContent, plain: state.classList.contains("is-plain"), colour: getComputedStyle(state).color, retry: Boolean(item.querySelector("[data-testid=retry]")), cut: title.scrollHeight > title.clientHeight + 1 || (getComputedStyle(title).textOverflow === "ellipsis" && title.scrollWidth > title.clientWidth + 1), lines, ask: ask ? ask.textContent : null };
        }),
      );
      const hrefs = rows.map((row) => row.href);
      // No worker run is a row (lina-app#141): r14 and r20, with no card, neither.
      check(rows.length === 7, "expected 7 stopped rows, got " + rows.length + ": " + hrefs.join(" "));
      check(!hrefs.some((href) => href.startsWith("#/runs/")), "a worker run is a row of its own: " + hrefs.join(" "));
      // Why each waits on the owner, never on whom (lina-app#156): the reason in words, then the core's ask.
      // A stop with no sentence of why reads its words alone, never 이유 기록 없음 (G138).
      const OWNER = { "#/cards/k-108": "중단됨 · 확인 필요 · 야간 보고서를 받을 사람", "#/cards/k-107": "중단됨 · 결정 필요", "#/cards/k-112": "중단됨 · 결정 필요" };
      check(rows.slice(0, 3).every((row) => OWNER[row.href] === row.state), "the rows waiting on the owner are not first, or read otherwise: " + rows.map((row) => row.state).join(" | "));
      check(rows.slice(3).every((row) => !Object.hasOwn(OWNER, row.href)), "an owner row is below another row");
      check(!rows.some((row) => /도윤|확인 필요$/.test(row.state.replace(OWNER["#/cards/k-108"], ""))), "a state line names a person: " + rows.map((row) => row.state).join(" | "));
      // k-112, with no goal, reads its own title, never whose stopped card it is; no row title holds a Latin word (lina-app#222).
      check(rows.every((row) => !/[A-Za-z]/.test(row.title)), "a row title holds a Latin word: " + rows.map((row) => row.title).join(" | "));
      check(rows.some((row) => row.href === "#/cards/k-112" && row.title === "배포 순서 정하기"), "k-112 is not drawn by its own title: " + rows.map((row) => row.title).join(" | "));
      check(!rows.some((row) => / 중단 카드$/.test(row.title)), "a stopped row says whose stopped card it is: " + rows.map((row) => row.title).join(" | "));
      check(rows.some((row) => / 검토 대기$/.test(row.state)) && rows.some((row) => row.state === "중단됨 · 예산 초과 · 다시 시도 예정") && rows.some((row) => row.state === "중단됨 · 응답 없음 · 다시 시도 안 함"), "the states read " + rows.map((row) => row.state).join(" | "));
      for (const row of rows) check(row.plain === (row.state === "중단됨 · 응답 없음") && (row.plain || row.colour === "rgb(255, 59, 48)"), row.title + " reads " + row.state + " in " + row.colour);
      check(rows.filter((row) => row.title === "제목 없음").length === 0, "rows titled 제목 없음: " + rows.filter((row) => row.title === "제목 없음").length);
      const text = await page.getByTestId("screen-running").innerText();
      check((await page.getByTestId("home-untitled").count()) === 0 && !/이름 없는 실행|제목 없는 \d+건/.test(text), "an untitled line or row is drawn");
      const grey = await sidebarCount(page, "nav-running");
      if (grey !== null) {
        const red = (await page.getByTestId("nav-running").getByTestId("nav-stopped").innerText()).trim();
        check(red === "7", "the sidebar's red number is " + red + ", the list has 7 stopped rows");
      }
      const header = (await page.getByTestId("head-stopped").getByTestId("stopped-count").innerText()).trim();
      check(header === "7", "the group header's red number is " + header);
      // The core's ask (lina#690) is said in the state line after the reason, never as a line of its own (lina-app#156).
      check(rows.every((row) => row.ask === null), "an ask is a line of its own: " + JSON.stringify(rows.filter((row) => row.ask).map((row) => [row.href, row.ask])));
      // 다시 시도 only where running again can clear the stop (lina-app#134): never on a row waiting on an answer or a review,
      // nor on one the core already runs again by itself (lina-app#160).
      const asks = rows.filter((row) => Object.hasOwn(OWNER, row.href) || / 검토 대기$/.test(row.state) || / 다시 시도 예정$/.test(row.state));
      check(asks.length === 5 && asks.every((row) => !row.retry), "a row waiting on an answer or a review offers 다시 시도: " + asks.filter((row) => row.retry).map((row) => row.title).join(" | "));
      check(rows.filter((row) => !asks.includes(row)).every((row) => row.retry), "a row running again can clear has no 다시 시도");
      // A stopped title is never cut: it wraps and the row grows (lina-app#156).
      check(rows.every((row) => !row.cut), "a stopped title is cut: " + rows.filter((row) => row.cut).map((row) => row.title).join(" | "));
      await openApp(page, "#/running");
      return rows.map((row) => row.title + " — " + row.state + (row.retry ? " [다시 시도]" : "") + (row.lines > 1 ? " (" + row.lines + "줄)" : "")).join(" | ");
    });
    await step("no work row's title or second line is cut, on the home with every fold open (lina-app#156)", async () => {
      await openApp(page, "#/", "&runs=ended");
      const more = page.getByRole("button", { name: /외 \d+개$/ });
      while (await more.count()) await more.first().click();
      const cut = await page.locator("[data-testid=screen-running] .card-row .lines > .title, [data-testid=screen-running] .card-row .lines > .row-sub").evaluateAll((all) =>
        all.filter((line) => line.scrollHeight > line.clientHeight + 1 || (getComputedStyle(line).textOverflow === "ellipsis" && line.scrollWidth > line.clientWidth + 1) || getComputedStyle(line).webkitLineClamp !== "none").map((line) => line.textContent),
      );
      const measured = await page.locator("[data-testid=screen-running] .card-row .lines > .title").count();
      check(measured > 0 && cut.length === 0, measured + " titles, cut: " + cut.join(" | "));
      await openApp(page, "#/running");
      return measured + " titles and second lines, none cut";
    });
    // lina-app#225 (QA round 20, the real hub): two stopped cards with no goal and a Latin word in their own title read 제목 없음.
    await step("on the hub's shape (&hub=round20), all 13 stopped cards are rows under a red 13, none 제목 없음, a title with a product name, a hash and refs reading what is left (lina-app#225)", async () => {
      await openApp(page, "#/", "&hub=round20");
      const group = page.getByTestId("section-stopped");
      await group.locator(".more-row:not([data-testid=fold-hide])").getByRole("button").click();
      const rows = await group.locator("li[data-testid=row]").count();
      const red = Number((await group.getByTestId("head-stopped").getByTestId("stopped-count").innerText()).trim());
      const titles = (await group.locator("li[data-testid=row] .lines > .title").allInnerTexts()).map((title) => title.trim());
      const grey = await group.locator("li[data-testid=row] .lines > .title.is-kind").count();
      const named = ["Grafana 대시보드 패널 순서 맞추기", "Figma 시안의 버튼 간격을 Tailwind 기준으로 다시 맞추기"].filter((title) => titles.includes(title));
      check(rows === 13 && red === 13 && !titles.some((title) => title.includes("제목 없음")) && named.length === 2 && grey === 0, rows + " rows under a red " + red + ": " + titles.join(" | "));
      await openApp(page, "#/running");
      return rows + " stopped rows, red " + red + ", both Latin-bearing titles read";
    });
    // lina-app#212: the selected stopped row's selection ran to its link and left 다시 시도 (or `<agent>에게 요청함`)
    // outside it on the panel, so the row read cut in two.
    await step("a selected stopped row is painted whole, its 다시 시도 and 요청함 inside, in light, dark and forced colours", async () => {
      if (page.viewportSize().width < 900) {
        // On a phone the detail is a sheet over the list: the row under it is never what the page shows.
        await openApp(page, "#/cards/k-103");
        const shown = await page.locator('.row > a[aria-current="page"]').evaluateAll((links) =>
          links.filter((link) => {
            const rect = link.getBoundingClientRect();
            return link.contains(document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2));
          }).length,
        );
        check(shown === 0, shown + " selected rows show beside the sheet on a phone");
        return "the detail is a sheet; no selected row shows";
      }
      const seen = [];
      for (const colorScheme of ["light", "dark"]) {
        await page.emulateMedia({ colorScheme });
        await openApp(page, "#/cards/k-103");
        const paint = await selectedRowPaint(page);
        check(paint.trail?.kind === "retry" && paintCovers(paint), colorScheme + ": the selection is " + JSON.stringify(paint.paint) + " in the row " + JSON.stringify(paint.row) + ", 다시 시도 at " + JSON.stringify(paint.trail?.box));
        check(paint.trail.colour === paint.linkColour, colorScheme + ": 다시 시도 reads " + paint.trail.colour + " on the selection, its row " + paint.linkColour);
        for (const [name, locator] of [["link", page.locator('.row > a[aria-current="page"]')], ["다시 시도", page.getByTestId("retry")]]) {
          const ring = await focusRing(locator, paint.fill);
          check(ring.visible && ring.style !== "none" && ring.width >= 2 && ring.ratio >= 3, colorScheme + ": the focus ring on the selected row's " + name + " is " + JSON.stringify(ring));
        }
        // A row with no trailing cell keeps its selection on its link, as before.
        await openApp(page, "#/cards/k-101");
        const plain = await selectedRowPaint(page);
        check(plain.painter === "link" && !plain.trail && paintCovers(plain), colorScheme + ": a row with no trailing cell is painted " + JSON.stringify(plain));
        seen.push(colorScheme + " " + paint.painter + " " + JSON.stringify(paint.paint) + " holds 다시 시도 " + JSON.stringify(paint.trail.box));
      }
      await page.emulateMedia({ colorScheme: "light" });
      // 다시 시도 writes to the page's copy of the scene; the row then reads `<agent>에게 요청함` inside the selection.
      await openApp(page, "#/cards/k-103");
      await page.getByTestId("retry").click();
      await page.getByTestId("retry-requested").waitFor();
      const asked = await selectedRowPaint(page);
      check(asked.trail?.kind === "requested" && paintCovers(asked) && asked.trail.colour === asked.linkColour, "요청함 sits outside the selection: " + JSON.stringify(asked));
      seen.push("요청함 " + JSON.stringify(asked.trail.box));
      // Forced colours drop the fill: the selection still reads, in the system's highlight.
      await page.emulateMedia({ forcedColors: "active" });
      await openApp(page, "#/cards/k-103");
      const forced = await selectedRowPaint(page);
      const other = await page.locator(".row:not(:has(> a[aria-current='page']))").first().evaluate((row) => getComputedStyle(row).backgroundColor + " " + getComputedStyle(row).outlineStyle);
      check(forced.painter === "row" && paintCovers(forced) && forced.fill + " " + forced.outline.split(" ")[0] !== other, "in forced colours the selection is " + JSON.stringify(forced) + ", another row " + other);
      await page.emulateMedia({ forcedColors: "none" });
      seen.push("forced colours " + forced.fill);
      return seen.join("; ");
    });
    await step("the now line shows at 1280 only", async () => {
      await openApp(page, "#/running");
      const wide = page.viewportSize().width >= 900;
      const shown = await page.getByText("변경마다 한 줄 요약을 붙이는 중").first().isVisible();
      check(shown === wide, "now line visible=" + shown + " at width " + page.viewportSize().width);
      return wide ? "now line shown" : "no now line on a phone";
    });
    await step("on &hub=now, a stopped row with no sentence of why reads its words alone, never 이유 기록 없음; a feedback stop nobody asks the owner for reads 다른 일 대기; a running row's now line is its top line, never a bot comment (G138)", async () => {
      await openApp(page, "#/running", "&hub=now");
      const list = page.getByTestId("screen-running");
      // The stopped group shows its first five rows; its fold holds the rest (lina-app#152).
      for (const more of await list.locator(".more-row button").all()) await more.click();
      const state = (id) => list.locator(`li:has(> a[href="#/cards/${id}"]) [data-testid=state]`).innerText();
      const device = (await state("k-462")).trim();
      const bare = (await state("k-463")).trim();
      check(device === "중단됨 · 다른 일 대기" && bare === "중단됨 · 결정 필요", "the stopped rows read " + device + " / " + bare);
      const all = await list.innerText();
      check(!all.includes("이유 기록 없음") && !all.includes("가짜 묶음 셋을 나눠 맡겼다."), "a row reads 이유 기록 없음 or a bot comment");
      const wide = page.viewportSize().width >= 900;
      const nowOf = async (id) => {
        const line = list.locator(`a[href="#/cards/${id}"] .now`);
        return (await line.count()) ? (await line.innerText()).trim() : null;
      };
      const lines = [await nowOf("k-464"), await nowOf("k-465"), await nowOf("k-460")];
      check(JSON.stringify(lines) === JSON.stringify(wide ? ["가짜 목록 셋을 차례로 맞추는 중", "결정 필요", null] : [null, null, null]), "the running rows' now lines read " + JSON.stringify(lines));
      return device + " / " + bare + "; now lines " + JSON.stringify(lines);
    });
    await step("on &hub=round25, a stopped or waiting row reads the card's now line under its state line at every width, and one with none its state line alone (lina-app#269)", async () => {
      await openApp(page, "#/running", "&hub=round25");
      const list = page.getByTestId("screen-running");
      for (const more of await list.locator(".more-row button").all()) await more.click();
      const nowOf = async (id) => {
        const line = list.locator(`a[href="#/cards/${id}"] [data-testid=row-now]`);
        return (await line.count()) ? (await line.innerText()).trim() : null;
      };
      const lines = [];
      for (const id of ["k-471", "k-472", "k-473", "k-474", "k-475"]) lines.push(await nowOf(id));
      check(JSON.stringify(lines) === JSON.stringify(["가짜 기기 재시작 승인을 기다리는 중", "가짜 화면 배포 확인을 기다리는 중", "가짜 로그인 승인과 앱 다시 로그인을 기다리는 중", null, "가짜 검사 결과를 기다리는 중"]), "the stopped and waiting rows' now lines read " + JSON.stringify(lines));
      const cut = await list.locator("[data-testid=row-now]").evaluateAll((lines) => lines.filter((line) => line.scrollWidth > line.clientWidth + 1).map((line) => line.textContent));
      check(cut.length === 0, "now lines cut: " + JSON.stringify(cut));
      return "now lines " + JSON.stringify(lines);
    });
  },

  async due(page, step) {
    await step("open 마감일", async () => {
      await openApp(page, "#/");
      await openMenu(page);
      await page.getByRole("link", { name: /^마감일/ }).click();
      await settled(page);
      return await title(page);
    });
    await step("read the groups", async () => {
      const groups = {};
      for (const name of ["지남", "오늘", "이번 주", "이후"]) {
        const list = page.getByRole("list", { name, exact: true });
        groups[name] = (await list.count()) ? (await list.getByRole("link").count()) : 0;
      }
      const total = Object.values(groups).reduce((sum, n) => sum + n, 0);
      check(total === 5, "due rows total " + total + ", expected 5");
      check(groups["지남"] >= 1 && groups["오늘"] >= 1, "no overdue or today group: " + JSON.stringify(groups));
      const shown = await sidebarCount(page, "nav-due");
      if (shown !== null) check(shown === String(total), "the 마감일 count is " + shown + ", not " + total);
      return JSON.stringify(groups);
    });
    await step("overdue dates are red and today's orange", async () => {
      const overdue = page.getByRole("list", { name: "지남", exact: true }).locator(".due-date").first();
      const today = page.getByRole("list", { name: "오늘", exact: true }).locator(".due-date").first();
      const red = await overdue.evaluate((element) => getComputedStyle(element).color);
      const orange = await today.evaluate((element) => getComputedStyle(element).color);
      check(red === "rgb(255, 59, 48)", "overdue colour " + red);
      check(orange === "rgb(255, 149, 0)", "today colour " + orange);
      return "overdue " + red + ", today " + orange;
    });
  },

  async done(page, step) {
    await step("open 완료", async () => {
      await openApp(page, "#/");
      await openMenu(page);
      await page.getByRole("link", { name: /^완료/ }).first().click();
      await settled(page);
      return await title(page);
    });
    await step("read the finished cards", async () => {
      const list = page.getByRole("list", { name: "완료" });
      const names = await rowNames(list);
      const lines = await list.locator(".sub:not(.row-sub)").allInnerTexts();
      // One finished row, k-105: r7 and r8 are worker runs with no card, no row (lina-app#141).
      check(names.length === 1 && names.every((name) => name.endsWith("완료")), "done list " + names.join(" | "));
      check((await list.locator('a[href^="#/runs/"]').count()) === 0, "a worker run is a row in 완료: " + names.join(" | "));
      // A finished card says when it ended; how long it took is in its detail.
      check(lines.every((line) => /^완료 · \d+(분|시간|일) 전$/.test(line)), "done lines read " + lines.join(", "));
      return names.join(" | ") + " / " + lines.join(", ");
    });
    await step("how long a finished card took is in its detail", async () => {
      await page.getByRole("list", { name: "완료" }).getByRole("link").first().click();
      await settled(page);
      const head = (await page.locator(".detail-head .sub").first().innerText()).trim();
      check(/^완료 · \d+(분|시간|일) 전 · 소요 \d+(분|시간)( \d+분)?$/.test(head), "the detail reads " + head);
      return head;
    });
    await step("on the hub's shape (&hub=round11), 완료 counts the cards its lines stand for, as the work tab does (×3 counts three, lina-app#225)", async () => {
      await openApp(page, "#/running", "&hub=round11");
      const finished = await cardsAndFold(page.getByTestId("section-finished"));
      await openApp(page, "#/done", "&hub=round11");
      const list = page.getByTestId("screen-done").getByRole("list", { name: "완료", exact: true }).locator(":scope > li");
      const rows = await list.count();
      const cards = await cardsOf(list);
      const all = (await page.getByTestId("done-filter").getByRole("button").first().getAttribute("aria-label")) ?? "";
      await openMenu(page);
      const nav = await sidebarCount(page, "nav-done");
      check(cards === finished && cards === rows + 2 && all.endsWith(" " + cards) && (nav === null || Number(nav) === cards), "완료 says " + nav + " and " + all + ", lists " + rows + " lines standing for " + cards + " cards; the work tab " + finished);
      // k-131's three cards hold a hash outside a bracket, so they are the grey line that says its three (lina-app#231).
      check((await page.getByTestId("screen-done").getByText(/(?:×3|제목 없는 3건)$/).count()) === 1, "no ×3 line in 완료");
      return "완료 " + (nav ?? "(phone)") + ", " + rows + " lines, " + cards + " cards, work tab " + finished;
    });
    await step("on the hub's shape (&hub=round24), the grey line opens its own address in its list: every agent's #/group/<card>, one agent's #/group/<card>?agent=<id> with that agent's count and name, even when its newest card is every agent's newest; that card opens as itself, back is that 완료, and a reload draws the same (lina-app#244)", async () => {
      await openApp(page, "#/done", "&hub=round24");
      const grey = () => page.getByTestId("screen-done").getByRole("list", { name: "완료", exact: true }).locator("li[data-testid=row]").filter({ has: page.locator(".title.is-kind") });
      const everyone = { name: (await grey().locator(".title").innerText()).trim(), href: (await grey().getByRole("link").getAttribute("href")) ?? "" };
      check(/^#\/group\/[^?]+$/.test(everyone.href), "every agent's grey line opens " + everyone.href);
      const newest = everyone.href.split("/")[2];
      // The agent whose grey line has the same newest card as every agent's.
      const choices = page.getByTestId("done-filter").getByRole("button");
      let scoped = null;
      for (let index = 1; index < (await choices.count()) && !scoped; index++) {
        const choice = choices.nth(index);
        await choice.click();
        await page.getByTestId("done-filter").locator(`button:nth-child(${index + 1})[aria-pressed=true]`).waitFor();
        const target = (await grey().count()) ? ((await grey().getByRole("link").getAttribute("href")) ?? "") : "";
        if (target.startsWith("#/group/" + newest + "?agent=")) scoped = { href: target, agent: ((await choice.innerText()).replace(/\d+$/, "")).trim(), name: (await grey().locator(".title").innerText()).trim(), list: new URL(page.url()).hash };
      }
      check(scoped !== null, "no agent's grey line has every agent's newest card " + newest);
      await grey().getByRole("link").click();
      const head = page.getByTestId("group-head");
      await head.waitFor();
      const detail = page.locator("article.detail", { has: head });
      const shown = { hash: new URL(page.url()).hash, name: (await detail.locator("h1").innerText()).trim(), who: (await detail.getByTestId("group-agents").innerText()).trim(), cards: await detail.getByTestId("fold-member").count() };
      check(shown.hash === scoped.href && shown.name === scoped.name && shown.name !== everyone.name && shown.who === scoped.agent && shown.cards === Number(/(\d+)/.exec(scoped.name)?.[1]), "opened " + JSON.stringify(shown) + " for " + JSON.stringify(scoped) + ", every agent's " + everyone.name);
      await openApp(page, scoped.href, "&hub=round24");
      await head.waitFor();
      const again = (await page.locator("article.detail", { has: head }).locator("h1").innerText()).trim();
      check(again === shown.name, "reloaded " + again);
      await page.locator("article.detail", { has: head }).getByTestId("fold-member").first().getByRole("link").click();
      await page.waitForFunction((hash) => location.hash === hash, "#/cards/" + newest);
      await page.getByTestId("screen-card").first().waitFor();
      check((await head.count()) === 0, "the card's address " + newest + " draws the group");
      await openApp(page, scoped.list, "&hub=round24");
      await grey().getByRole("link").click();
      await head.waitFor();
      if (await page.getByTestId("back").count()) await page.getByTestId("back").click();
      else await page.goBack();
      await page.waitForFunction((hash) => location.hash === hash, scoped.list);
      return everyone.name + " at " + everyone.href + "; " + scoped.agent + ": " + shown.name + " at " + shown.hash + "; card " + newest + " opens as a card; back to " + scoped.list;
    });
  },

  async "agent-screen"(page, step) {
    let agent = "";
    await step("open an agent from the sidebar", async () => {
      await openApp(page, "#/");
      await openMenu(page);
      const link = page.getByRole("list", { name: "에이전트" }).getByRole("link").nth(1);
      agent = (await link.locator(".nav-label").innerText()).trim();
      await link.click();
      await settled(page);
      return agent + " at " + new URL(page.url()).hash;
    });
    await step("the screen reads 진행 중, 검토 필요, 목표, then one done line", async () => {
      const heads = await page.locator(".list h2.section-head > span:first-child").allInnerTexts();
      check(JSON.stringify(heads) === JSON.stringify(["진행 중", "검토 필요", "목표"]), "sections " + heads.join(", "));
      const doneLine = await page.getByTestId("done-today").innerText();
      check(/^완료 · 오늘 \d+$/.test(doneLine.trim()), "done line reads " + doneLine);
      return heads.join(" → ") + " → " + doneLine.trim();
    });
    await step("a stopped card in 진행 중: label title, red state words, grey time", async () => stoppedCardColours(page.getByTestId("section-running")));
    await step("the head draws its counts like the sidebar and the section headings: grey, stopped in red", async () => {
      const read = (locator) => locator.evaluateAll((nodes) => nodes.map((node) => ({ text: node.textContent.trim(), colour: getComputedStyle(node).color, pair: Boolean(node.closest(".count-pair")) })));
      const head = await read(page.getByTestId("agent-counts").locator(".count"));
      const sections = await read(page.locator(".list .section-head .count"));
      const sidebar = await read(page.locator(".nav-row:not(.is-current) .count"));
      const red = "rgb(255, 59, 48)";
      const grey = sections.find((entry) => entry.colour !== red)?.colour;
      const stopped = await page.getByTestId("agent-counts").getByLabel(/^중단됨 \d+$/).evaluateAll((nodes) => nodes.map((node) => getComputedStyle(node).color));
      check(stopped.length === 1 && stopped[0] === red, "the head's stopped count is drawn " + stopped.join(", ") + ", expected " + red);
      const plain = head.filter((entry) => entry.colour !== red);
      check(plain.every((entry) => entry.colour !== "rgb(0, 0, 0)" && entry.colour !== "rgb(255, 255, 255)"), "a head count is drawn in the label colour: " + plain.map((entry) => entry.text + "=" + entry.colour).join(", "));
      check(plain.every((entry) => entry.colour === grey), "head counts are " + plain.map((entry) => entry.colour).join(", ") + ", section headings " + grey);
      check(head.length > 0 && head.every((entry) => entry.pair), "the head does not use the shared count component");
      check(sidebar.every((entry) => entry.pair) && sections.every((entry) => entry.pair), "the sidebar or a section heading does not use the shared count component");
      return "grey " + grey + ", stopped " + stopped[0];
    });
    await step("the header shows counts only; stopped cards get their own red number", async () => {
      const header = (await page.getByTestId("agent-counts").innerText()).trim();
      for (const id of ["running", "review", "planned", "goals"]) {
        const head = page.getByTestId("agent-count-" + id);
        const grey = Number(await head.locator(".count").first().innerText());
        const red = (await head.getByTestId("stopped-count").count()) ? Number(await head.getByTestId("stopped-count").innerText()) : 0;
        const list = page.getByTestId("section-" + id);
        const rows = (await list.count()) ? await list.getByTestId("row").count() : 0;
        const stopped = (await list.count()) ? await list.locator("[data-testid=row].is-stopped").count() : 0;
        check(grey === rows - stopped && red === stopped, id + " head " + grey + "/" + red + " but rows " + rows + " with " + stopped + " stopped");
      }
      return header;
    });
    await step("its 완료 · 오늘 line opens 완료 filtered to this agent", async () => {
      const target = await page.getByTestId("done-today").getByRole("link").getAttribute("href");
      const id = new URL(page.url()).hash.split("/").pop();
      check(target === "#/done?agent=" + id, "the done line opens " + target);
      return target;
    });
    await step("a card just created (예정) shows on its agent's screen after 검토 필요, with no time, and in the home's 예정 group", async () => {
      await openApp(page, "#/agents/ag-3");
      const heads = await page.locator(".list h2.section-head > span:first-child").allInnerTexts();
      check(heads.includes("예정") && heads.indexOf("예정") === heads.length - 2 && heads.at(-1) === "목표", "sections " + heads.join(", "));
      const row = page.getByTestId("section-planned").locator('li:has(> a[href="#/cards/k-106"])');
      const state = (await row.locator(".state").innerText()).trim();
      check(state === "예정" && (await row.locator(".time").count()) === 0, "the planned card reads " + state + " with " + (await row.locator(".time").count()) + " time");
      const header = (await page.getByTestId("agent-counts").innerText()).replace(/\s+/g, " ").trim();
      check(/예정 1( |$)/.test(header), "the header reads " + header);
      // The latest-activity line sits under the counts, inset like them, and clear of the first section's head.
      const lines = await page.getByTestId("screen-agent").evaluate((screen) => {
        const box = (selector) => screen.querySelector(selector).getBoundingClientRect();
        // The text starts: the counts line's first part and the latest line itself (both sit inside padded boxes).
        return { counts: box("[data-testid=agent-counts] > span").left, latest: box("[data-testid=agent-latest]").left, latestBottom: box("[data-testid=agent-latest]").bottom, head: box(".section-head").top };
      });
      check(Math.abs(lines.latest - lines.counts) <= 1 && lines.latestBottom <= lines.head, "the latest line starts at " + lines.latest + " (counts " + lines.counts + ") and ends at " + lines.latestBottom + " under a head at " + lines.head);
      await openApp(page, "#/running");
      check((await page.getByTestId("section-planned").locator('a[href="#/cards/k-106"]').count()) === 1, "the planned card is not in the home's 예정 group");
      return heads.join(" → ") + "; " + header;
    });
  },

  async goals(page, step) {
    await step("open 목표", async () => {
      await openApp(page, "#/");
      await openMenu(page);
      await page.getByRole("link", { name: /^목표/ }).click();
      await settled(page);
      return await title(page);
    });
    await step("read the goal lines", async () => {
      const names = await rowNames(page.getByRole("list", { name: "목표" }));
      check(names.length === 5, "expected 5 goals, got " + names.length);
      return names.join(" | ");
    });
    // lina-app#237 (QA round 23, the real hub): goals the record closed at 0/1 and 4/16, and one planned whose cards were done.
    await step("on the hub's shape (&hub=round23), a goal whose record state and to-do count or cards disagree keeps the record's words and says why in one line", async () => {
      await openApp(page, "#/goals", "&hub=round23");
      const list = page.getByRole("list", { name: "목표" });
      await list.waitFor();
      const read = async (title) => {
        const row = list.locator(".goal-row").filter({ has: page.locator(".title", { hasText: new RegExp("^" + title + "$") }) });
        const text = async (selector) => ((await row.locator(selector).count()) ? (await row.locator(selector).first().innerText()).trim() : null);
        return { state: await text("[data-testid=goal-state] .state"), why: await text("[data-testid=goal-why]"), label: await row.getByRole("link").getAttribute("aria-label") };
      };
      const early = await read("가상 시험 앱 따로 띄우기");
      const four = await read("가상 프록시 교체 시험");
      const planned = await read("가상 결함 여덟 가지 고치기");
      check(early.state === "완료" && early.why === "할 일 1개 남음" && / 0\/1$/.test(early.label ?? ""), "closed at 0/1: " + JSON.stringify(early));
      check(four.state === "완료" && four.why === "할 일 12개 남음" && / 4\/16$/.test(four.label ?? ""), "closed at 4/16: " + JSON.stringify(four));
      check(planned.state === "예정" && planned.why === "작업 2건 완료", "planned with its cards done: " + JSON.stringify(planned));
      await openApp(page, "#/goals");
      return [early, four, planned].map((goal) => goal.state + " · " + goal.why).join(" | ");
    });
    await step("open a goal and read its boxes", async () => {
      await page.getByRole("list", { name: "목표" }).getByRole("link", { name: /결제 화면 개편/ }).click();
      await page.locator(".detail-title").waitFor();
      const heads = await page.locator(".detail .box-head").allInnerTexts();
      for (const head of ["왜", "내 말", "할 일", "작업"]) check(heads.some((text) => text.includes(head)), "no " + head + " box: " + heads.join(", "));
      const fold = await page.locator("details.fold").evaluate((element) => element.open);
      check(fold === false, "the owner's words are not folded");
      const boxes = page.locator(".detail").getByRole("list", { name: "할 일" }).getByRole("checkbox", { name: /완료로 표시$/ });
      check((await boxes.count()) === 3, "expected 3 to-do check boxes");
      const all = await page.locator(".detail").getByRole("checkbox").count();
      check(all === 4 && (await page.locator(".detail-head").getByRole("checkbox", { name: "결제 화면 개편 완료로 표시" }).count()) === 1, "expected the goal's head box plus 3, got " + all);
      check((await boxes.first().getAttribute("aria-disabled")) === null, "an open to-do's check box is inert");
      const cards = await rowNames(page.getByRole("list", { name: "작업" }));
      check(cards.length === 3, "expected 3 work cards, got " + cards.length);
      check(await page.getByRole("textbox", { name: "댓글 달기" }).isVisible(), "the goal page has no comment field");
      return heads.join(", ") + "; cards " + cards.join(" | ");
    });
    await step("on the hub's shape (&hub=round24), a goal whose title holds a Latin word lists the finished cards nothing names as one grey 제목 없는 n건 line with its agents and newest time, never a row named 작업 (lina-app#242)", async () => {
      await openApp(page, "#/goals/G10", "&hub=round24");
      const list = page.getByTestId("screen-goal").getByRole("list", { name: "작업", exact: true });
      await list.waitFor();
      const firsts = (await list.locator("li[data-testid=row] .lines > .title").allInnerTexts()).map((title) => title.trim());
      const grey = list.locator("li[data-testid=row]").filter({ has: page.locator(".title.is-kind") });
      const sub = (await grey.count()) ? (await grey.getByTestId("row-sub").innerText()).trim() : null;
      const time = (await grey.count()) ? (await grey.locator(".time").innerText()).replace(/^\s*·\s*/, "").trim() : null;
      check(!firsts.includes("작업") && firsts.filter((title) => /^제목 없는 \d+건$/.test(title)).length === 1 && firsts.length === 3 && sub === "에이전트 3명" && /^가장 최근 \d+시간 전$/.test(time ?? ""), "rows " + JSON.stringify(firsts) + ", grey " + sub + " · " + time);
      return firsts.join(" | ") + "; grey " + sub + " · " + time;
    });
    await step("on &hub=round24, G10's grey line opens #/group/<card>?goal=G10: the goal's 5 cards of 3 agents, never every agent's group, the same after a reload; its newest card's address opens that card (lina-app#244)", async () => {
      await openApp(page, "#/goals/G10", "&hub=round24");
      const grey = page.getByTestId("screen-goal").getByRole("list", { name: "작업", exact: true }).locator("li[data-testid=row]").filter({ has: page.locator(".title.is-kind") });
      const target = (await grey.getByRole("link").getAttribute("href")) ?? "";
      check(/^#\/group\/[^?]+\?goal=G10$/.test(target), "the goal's grey line opens " + target);
      await grey.getByRole("link").click();
      const head = page.getByTestId("group-head");
      const read = async () => {
        await head.waitFor();
        const detail = page.locator("article.detail", { has: head });
        const counts = (await detail.getByTestId("fold-agent").allInnerTexts()).map((line) => Number(/(\d+)건$/.exec(line.trim())?.[1] ?? 0));
        return { name: (await detail.locator("h1").innerText()).trim(), who: (await detail.getByTestId("group-agents").innerText()).trim(), cards: counts.reduce((sum, n) => sum + n, 0) };
      };
      const shown = await read();
      check(new URL(page.url()).hash === target && JSON.stringify(shown) === JSON.stringify({ name: "제목 없는 5건", who: "에이전트 3명", cards: 5 }), "opened " + JSON.stringify(shown) + " at " + page.url());
      await openApp(page, target, "&hub=round24");
      const again = await read();
      check(JSON.stringify(again) === JSON.stringify(shown), "reloaded " + JSON.stringify(again));
      const card = target.split("/")[2].split("?")[0];
      await openApp(page, "#/cards/" + card, "&hub=round24");
      // The hub keeps no history of this card: its address says so, as every such card's does, and draws no group.
      await page.getByTestId("screen-card").or(page.getByText("찾을 수 없음", { exact: true })).first().waitFor();
      check((await head.count()) === 0, "the card's address " + card + " draws the group");
      return shown.name + " / " + shown.who + " at " + target + "; #/cards/" + card + " opens the card, not the group";
    });
    await step("on the hub's shape (&hub=round23), a goal page whose record's state and progress disagree says why in one line under its head's state, as its row does (lina-app#242)", async () => {
      const heads = [];
      for (const [id, why] of [["G7", "할 일 1개 남음"], ["G8", "할 일 12개 남음"], ["G9", "작업 2건 완료"]]) {
        await openApp(page, "#/goals/" + id, "&hub=round23");
        const line = page.locator(".detail-head").getByTestId("goal-why");
        await line.waitFor();
        const state = (await page.locator(".detail-head [data-testid=state]").innerText()).trim();
        const said = (await line.innerText()).trim();
        check(said === why, id + " reads " + said);
        heads.push(id + ": " + state + " / " + said);
      }
      await openApp(page, "#/goals/G1");
      await page.locator(".detail-head").waitFor();
      check((await page.locator(".detail-head").getByTestId("goal-why").count()) === 0, "G1, whose record agrees with itself, says why");
      return heads.join(" | ");
    });
    await step("a done goal's history (기록) is its lines oldest first, ending with its close, and never 등록", async () => {
      await openApp(page, "#/goals/G4");
      const rows = page.getByTestId("item-history").getByTestId("history-row");
      await rows.first().waitFor();
      const lines = (await rows.allInnerTexts()).map((line) => line.trim());
      const event = /^(어제 |\d+월 \d+일 )?\d\d:\d\d · \S/;
      check(!lines.includes("등록") && lines.every((line) => event.test(line) && !line.includes("\n")), "기록 reads " + JSON.stringify(lines));
      check(lines[lines.length - 1].endsWith(" · 완료"), "the last row is not the close: " + lines[lines.length - 1]);
      return lines.join(" | ");
    });
  },

  async "item-detail"(page, step) {
    const history = async () => {
      const rows = page.getByTestId("item-history").getByTestId("history-row");
      await rows.first().waitFor();
      return (await rows.allInnerTexts()).map((line) => line.trim());
    };
    const clock = /^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · /;
    const onMachine = / · 글결 · (?:솔방울|징검돌|모래톱|물레방아)$/;
    await step("a running task: why, then three runs", async () => {
      await openApp(page, "#/items/k-101");
      await page.getByTestId("screen-item").waitFor();
      const why = (await page.getByTestId("item-why").innerText()).replace(/\s+/g, " ");
      check(why.includes("병합된 변경이 빠짐없이 목록에 있음"), "왜 reads " + why);
      const lines = await history();
      check(lines.length === 3 && !lines.includes("등록"), "기록 reads " + JSON.stringify(lines));
      check(lines.every((line) => clock.test(line) && onMachine.test(line)), "a run does not end with its worker and machine: " + JSON.stringify(lines));
      check(lines[0].includes("검증 통과") && !lines[0].includes("완료"), "the first run reads " + lines[0]);
      check(lines[1].includes("검증 실패") && lines[1].includes("변경마다 한 줄 요약을 붙여 달라고 함"), "the second run reads " + lines[1]);
      check(lines[2].includes("진행 중"), "the last run reads " + lines[2]);
      return lines.join(" | ");
    });
    await step("the status line is the core's reading: a queued task reads 대기열, its waiting goal 대기, a checking task 검증 중, a goal waiting on the person 결정 필요, never 진행 중 (lina-app#337)", async () => {
      const state = async (id) => {
        await openApp(page, "#/items/" + id);
        const shown = page.locator("[data-testid=screen-item], [data-testid=screen-goal]").getByTestId("state").first();
        await shown.waitFor();
        return (await shown.innerText()).trim();
      };
      const read = { "k-107": await state("k-107"), G10: await state("G10"), "k-108": await state("k-108"), G3: await state("G3") };
      check(read["k-107"] === "대기열", "the queued task reads " + read["k-107"]);
      check(read.G10 === "대기", "its goal reads " + read.G10);
      check(read["k-108"] === "검증 중", "the checking task reads " + read["k-108"]);
      check(read.G3 === "결정 필요", "the goal waiting on the person reads " + read.G3);
      return JSON.stringify(read);
    });
    await step("a goal shows its own line and its conversation, the same after a reload (lina-app#337)", async () => {
      await openApp(page, "#/items/G1");
      const goal = page.getByTestId("screen-goal");
      await goal.getByTestId("goal-line").waitFor();
      const said = async () => {
        await goal.getByTestId("talk-mine").first().waitFor();
        return (await goal.locator("[data-testid=talk-mine], [data-testid=talk-reply]").allInnerTexts()).map((text) => text.trim());
      };
      const line = (await goal.getByTestId("goal-line").innerText()).trim();
      const before = await said();
      check(line.length > 0, "the goal line is empty");
      check(before.length >= 3, "the conversation reads " + JSON.stringify(before));
      await page.reload();
      await goal.getByTestId("goal-line").waitFor();
      const after = await said();
      check(JSON.stringify(after) === JSON.stringify(before), "after a reload it reads " + JSON.stringify(after));
      return line + " | " + before.join(" | ");
    });
    await step("an unverified run reads 검증 중 on the item and on the card, never 완료", async () => {
      await openApp(page, "#/items/k-104");
      const lines = await history();
      const run = lines.find((line) => line.includes("글결"));
      check(Boolean(run && run.includes("검증 중") && !run.includes("완료")), "the item run reads " + run);
      await openApp(page, "#/cards/k-104");
      await page.getByTestId("card-runs").waitFor();
      const card = (await page.getByTestId("card-runs").getByTestId("history-row").allInnerTexts()).map((line) => line.trim());
      check(card.length === 1 && card[0].includes("검증 중") && !card[0].includes("완료"), "the card run reads " + JSON.stringify(card));
      return (run ?? "") + " | " + card.join(" | ");
    });
    await step("a stopped task: head 중단됨 · 52분 전, and the last 기록 line holds why it stopped", async () => {
      await openApp(page, "#/items/k-103");
      const head = (await page.locator(".detail-head .sub").first().innerText()).trim();
      check(head === "중단됨 · 52분 전", "the head reads " + head);
      const lines = await history();
      check(lines.at(-1).includes("중단됨 · 응답 없음"), "the last 기록 line reads " + lines.at(-1));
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
      for (const testid of ["talk", "decision", "decision-answer"]) check((await article.getByTestId(testid).count()) === 0, id + " draws " + testid);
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
    await step("from the chat: beside it at 1280 the detail draws no way to it; the card's tile answers, and 기록 holds the question with the answer", async () => {
      const wide = page.viewportSize().width >= 900;
      const question = "가족 앨범을 누구까지 볼 수 있게 할까요?";
      await openApp(page, "#/talk/ag-1", "&cards=demo");
      const chat = page.getByTestId("agent-talk");
      await chat.getByRole("button", { name: question }).click();
      await keptOnly("c-ask-1");
      const ways = await article.getByTestId("item-chat").count();
      check(ways === (wide ? 0 : 1), "ways to the chat: " + ways);
      if (wide) check((await page.getByRole("textbox").count()) === 1, "text boxes on screen: " + (await page.getByRole("textbox").count()));
      else await article.getByTestId("item-chat").click();
      await chat.getByRole("button", { name: "친구까지", exact: true }).click();
      await page.waitForFunction(() => window.__linaScene.rows.find((row) => row.id === "c-ask-1").todo.answer === "친구까지", null, { timeout: 5_000 }).catch(() => check(false, "the tile did not answer the to-do"));
      await chat.getByRole("button", { name: new RegExp("가족 앨범") }).first().click();
      const row = page.getByTestId("item-history").getByTestId("history-row").filter({ hasText: question + " · 친구까지" });
      await row.waitFor({ timeout: 15_000 }).catch(() => check(false, "기록 has no question with the answer"));
      return (await row.innerText()).trim();
    });
  },

  async talk(page, step) {
    const box = page.getByTestId("talk");
    const field = box.getByRole("textbox", { name: "메시지" });
    const send = box.getByRole("button", { name: "보내기", exact: true });
    let row = "";
    await step("open a goal: the page ends with 대화", async () => {
      await openApp(page, "#/items/G2");
      await page.getByTestId("screen-goal").waitFor();
      const heads = (await page.locator(".detail .box-head").allInnerTexts()).map((head) => head.trim());
      check(heads.at(-1) === "대화", "the page ends with " + heads.at(-1));
      check((await box.getByTestId("talk-mine").count()) === 0, "the conversation shows turns before any was sent on this page");
      row = await page.evaluate(() => JSON.stringify(window.__linaScene.rows.find((item) => item.id === "G2")));
      check(await send.isDisabled(), "보내기 is enabled on an empty field");
      return heads.join(", ") + "; " + (await sendLook(page, send));
    });
    await step("type and press Enter: the message sits on the right and the reply streams on the left with a live mark", async () => {
      await field.fill("입력 폼 간격 봐 주세요");
      const ready = await sendLook(page, send);
      if (page.viewportSize().width < 900) {
        const height = (await field.boundingBox()).height;
        check(height >= 44, "the field is " + height + " px tall on a phone");
      }
      await field.press("Enter");
      await box.getByTestId("talk-live").waitFor({ state: "attached", timeout: 3_000 }).catch(() => check(false, "no live mark while the reply streams"));
      const mine = await box.getByTestId("talk-mine").locator(".talk-bubble").boundingBox();
      const reply = box.getByTestId("talk-reply");
      await reply.filter({ hasText: /확인했어요/ }).waitFor({ timeout: 3_000 }).catch(() => check(false, "no words of the reply while it streams"));
      const partial = (await reply.locator(".talk-bubble").innerText()).trim();
      const theirs = await reply.locator(".talk-bubble").boundingBox();
      const area = await box.boundingBox();
      check(mine.x + mine.width > area.x + area.width - 24 && mine.x > theirs.x, "the owner's message is not on the right");
      check((await box.getByTestId("talk-group").filter({ has: page.getByTestId("talk-reply") }).locator(".mark").count()) === 1, "the reply's group has no agent mark");
      // The reason 보내기 is off is one line in the field's bar, never in the turns (lina-app#200).
      const turns = await box.evaluate((element) => [...element.children].filter((child) => !child.classList.contains("talk-form")).map((child) => child.innerText).join("\n"));
      for (const word of ["글 입력 대기", "보내는 중", "답하는 중"]) check(!turns.includes(word), "the window reads " + word);
      const why = (await box.getByTestId("send-why").innerText().catch(() => "")).trim();
      check(why === "답하는 중", "the line by 보내기 reads " + JSON.stringify(why) + " while the reply streams");
      check((await field.inputValue()) === "", "the field still holds the sent text");
      check(await send.isDisabled(), "보내기 is enabled while the reply streams");
      return "mid-stream: " + partial + " (" + ready + ")";
    });
    await step("the reply ends: the live mark goes and one line says the agent keeps the exchange", async () => {
      const carried = box.getByTestId("talk-carried");
      await carried.waitFor({ timeout: 10_000 }).catch(() => check(false, "no carried line after the reply"));
      const line = (await carried.innerText()).trim();
      check(/^\S+ 대화에 남음$/.test(line), "the carried line reads " + line);
      check((await box.getByTestId("talk-live").count()) === 0, "the live mark stayed after the reply");
      const reply = (await box.getByTestId("talk-reply").locator(".talk-bubble").innerText()).trim();
      check(reply === "네, 확인했어요. 입력 폼 간격부터 맞추고 오늘 안에 다시 알려 드릴게요.", "the reply reads " + reply);
      check((await box.getByTestId("write-error").count()) === 0, "an error line shows after a full reply");
      const after = await page.evaluate(() => JSON.stringify(window.__linaScene.rows.find((item) => item.id === "G2")));
      check(after === row, "the talk changed the goal's row");
      return reply + " / " + line;
    });
    await step("the next message takes the carried line away", async () => {
      await page.waitForTimeout(1_200);
      await field.fill("고마워요");
      await send.click();
      await box.getByTestId("talk-mine").nth(1).waitFor({ timeout: 3_000 });
      check((await box.getByTestId("talk-carried").count()) === 0, "the carried line stays while the next reply streams");
      await box.getByTestId("talk-carried").waitFor({ timeout: 10_000 });
      return (await box.getByTestId("talk-mine").count()) + " messages, carried line on the last reply only: " + (await box.getByTestId("talk-carried").count());
    });
    await step("with reduced motion the live mark holds still", async () => {
      await page.emulateMedia({ reducedMotion: "reduce" });
      await openApp(page, "#/items/G2");
      await field.fill("입력 폼 간격 봐 주세요");
      await field.press("Enter");
      const live = box.getByTestId("talk-live");
      await live.waitFor({ state: "attached", timeout: 3_000 });
      const animation = await live.evaluate((node) => [...node.children].map((dot) => getComputedStyle(dot).animationName).join(","));
      check(animation === "none,none,none", "the typing dots animate (" + animation + ") under prefers-reduced-motion");
      await page.emulateMedia({ reducedMotion: null });
      return "animation " + animation;
    });
    for (const [talk, status, line] of [["busy", 429, "에이전트가 바쁨"], ["down", 503, "에이전트 연결 안 됨"], ["none", 409, "맡은 에이전트 없음"]]) {
      await step("refused " + status + ": one line, the message stays in the field", async () => {
        await openApp(page, "#/items/G2", "&talk=" + talk);
        await field.fill("오늘 어디까지 했어요?");
        await field.press("Enter");
        const error = box.getByTestId("write-error");
        await error.waitFor({ timeout: 3_000 }).catch(() => check(false, "no refusal line"));
        const shown = (await error.innerText()).trim();
        check(shown === line, "the refusal reads " + shown + ", expected " + line);
        check((await field.inputValue()) === "오늘 어디까지 했어요?", "the message left the field");
        check((await box.getByTestId("talk-mine").count()) === 0, "a refused message shows as sent");
        check(!(await send.isDisabled()), "보내기 stays disabled after a refusal");
        return status + " " + shown;
      });
    }
    await turnControls(page, step, { hash: "#/items/G2", testid: "talk", earlier: [], liveReplies: 1 });
  },

  async "card-detail"(page, step) {
    await step("open a running card", async () => {
      await openApp(page, "#/running");
      await page.getByRole("list", { name: "진행 중인 작업" }).getByRole("link", { name: /릴리스 노트 정리/ }).click();
      await page.getByTestId("screen-card").waitFor();
      return new URL(page.url()).hash;
    });
    await step("read its state, now line, to-dos, dimmed runs and comments", async () => {
      const state = await page.locator(".detail-head .sub").first().innerText();
      check(/^진행 중 · \d+분 전 시작$/.test(state), "state reads " + state);
      await page.getByTestId("timeline").waitFor();
      await openEarlier(page);
      const heads = await page.locator(".detail .box-head").allInnerTexts();
      // One round list: the record's blocks; the worker runs' box does not stand beside them.
      check(JSON.stringify(heads) === JSON.stringify(["지금", "할 일", "기록", "댓글"]), "boxes " + heads.join(", "));
      check((await page.getByTestId("worker-runs").count()) === 0, "the worker runs' box stands beside the record");
      check((await page.getByTestId("card-now").innerText()).includes("변경마다 한 줄 요약을 붙이는 중"), "the now box does not read the checked now line");
      const todos = page.locator(".detail .box").filter({ has: page.locator(".box-head", { hasText: /^할 일$/ }) });
      // A to-do mark the card cannot change is a plain status mark: no control and no action name (lina-app#128).
      check((await todos.getByTestId("todo-mark").count()) === 3, "expected 3 to-do marks");
      check((await todos.getByRole("checkbox").count()) === 0 && (await todos.getByRole("button").count()) === 0, "a to-do mark is a control");
      check((await page.locator('.detail [aria-label$="완료로 표시"], .detail [aria-disabled="true"]').count()) === 0, "an action-named control that does nothing");
      const order = await todos.locator(".title").allInnerTexts();
      check(JSON.stringify(order) === JSON.stringify(["변경 목록 모으기", "모은 변경 확인", "공지 문구 확인"]), "the to-dos read " + order.join(", "));
      const links = page.getByTestId("timeline-link");
      const hrefs = await links.evaluateAll((items) => items.map((item) => item.getAttribute("href")));
      check(JSON.stringify(hrefs) === JSON.stringify(["#/cards/k-101/runs/3", "#/cards/k-101/runs/2", "#/cards/k-101/runs/1"]), "the round heads link to " + JSON.stringify(hrefs));
      const comments = await page.getByTestId("card-comments").getByTestId("history-row").allInnerTexts();
      check(comments.length === 4 && comments.every((line) => /^(어제 )?\d\d:\d\d · \S[^\n]*$/.test(line.trim())), "expected 4 one-line comments, got " + JSON.stringify(comments));
      return state + "; " + heads.join(", ") + "; " + order.join(", ");
    });
    // lina-app#238: on the hub a history head linked to `#/runs/OT-…`, a task id that shows on hover and in the status
    // bar. A card's worker run is named by the card and its place among the card's worker runs, after a reload too.
    await step("on the hub's shape (&hub=round23), no link on a card holds a task id; a round's head opens its run by its place, and a reload keeps the page", async () => {
      await openApp(page, "#/cards/k-101", "&hub=round23");
      await openEarlier(page);
      await page.getByTestId("timeline-link").first().waitFor();
      const hrefs = await page.locator("a[href]").evaluateAll((links) => links.map((link) => link.getAttribute("href")));
      const named = hrefs.filter((href) => /OT-[A-Z]+\d+/.test(href) || href.startsWith("#/runs/"));
      check(named.length === 0, "links name a run by its id: " + JSON.stringify(named));
      const head = page.getByTestId("timeline-link").first();
      const target = await head.getAttribute("href");
      check(target === "#/cards/k-101/runs/3", "the newest round's head links to " + target);
      await head.click();
      await page.waitForFunction((hash) => location.hash === hash, target, { timeout: 3_000 }).catch(() => check(false, "the head did not open " + target));
      const read = async () => {
        await page.getByTestId("screen-run").getByTestId("timeline").waitFor();
        return [(await page.getByTestId("screen-run").locator(".detail-title").innerText()).trim(), (await page.getByTestId("run-state").innerText()).trim()].join(" · ");
      };
      const opened = await read();
      check(opened === "릴리스 노트 정리 · 진행 중", "the round's page reads " + opened);
      await page.reload();
      await freshnessReads(page, "");
      const again = await read();
      check(again === opened && (await page.evaluate(() => location.hash)) === target, "after a reload the page reads " + again);
      return hrefs.length + " links, none with a task id; " + target + " reads " + opened + ", also after a reload";
    });
    // lina-app#245: on the hub each worker run serves its own record, numbered from 1, and every record block's head
    // opened the card's first run. Each head opens the run it was recorded from; a run of two rounds both times.
    await step("on &hub=round24, k-450's record blocks each open their own worker run, and the page a head opens holds that block", async () => {
      await openApp(page, "#/cards/k-450", "&hub=round24");
      await openEarlier(page);
      await page.getByTestId("timeline-link").first().waitFor();
      const links = page.getByTestId("timeline-link");
      const hrefs = await links.evaluateAll((items) => items.map((item) => item.getAttribute("href")));
      const expected = [4, 3, 3, 2, 1].map((n) => "#/cards/k-450/runs/" + n);
      check(JSON.stringify(hrefs) === JSON.stringify(expected), "the record blocks link to " + JSON.stringify(hrefs));
      const head = (await links.nth(3).innerText()).trim();
      await links.nth(3).click();
      await page.waitForFunction((hash) => location.hash === hash, expected[3], { timeout: 3_000 }).catch(() => check(false, "the head did not open " + expected[3]));
      await page.getByTestId("screen-run").getByTestId("timeline").waitFor();
      const opened = (await page.getByTestId("screen-run").locator(".timeline-head").allInnerTexts()).map((text) => text.trim());
      check(JSON.stringify(opened) === JSON.stringify([head]), "the run's page holds " + JSON.stringify(opened) + ", not " + head);
      return hrefs.join(" ") + "; " + expected[3] + " holds " + head;
    });
    // lina-app#248: a card whose own title no rule draws (Latin words in it) is named by its goal's title on its row and
    // head, and its worker run's page read 제목 없음. It reads the card's name, as its head does, also after a reload.
    await step("on &hub=round24, k-830's worker run page reads its card's name, the goal's title, as the card's head does, never 제목 없음", async () => {
      await openApp(page, "#/cards/k-830", "&hub=round24");
      const cardHead = (await page.getByTestId("screen-card").locator(".detail-title").innerText()).trim();
      await openEarlier(page);
      await page.getByTestId("timeline-link").first().waitFor();
      const target = await page.getByTestId("timeline-link").first().getAttribute("href");
      check(target === "#/cards/k-830/runs/1", "the round's head links to " + target);
      await page.getByTestId("timeline-link").first().click();
      await page.waitForFunction((hash) => location.hash === hash, target, { timeout: 3_000 }).catch(() => check(false, "the head did not open " + target));
      const read = async () => {
        await page.getByTestId("screen-run").getByTestId("timeline").waitFor();
        return (await page.getByTestId("screen-run").locator(".detail-title").innerText()).trim();
      };
      const opened = await read();
      check(opened === "가상 기록 화면 다듬기" && opened === cardHead, "the run page reads " + opened + ", the card's head " + cardHead);
      await page.reload();
      await freshnessReads(page, "");
      const again = await read();
      check(again === opened, "after a reload the run page reads " + again);
      return target + " reads " + opened + " as the card's head, also after a reload";
    });
    // lina-app#232: the hub's long card showed only 불러오는 중 for about 20 s on a phone's first open, while 110 reads of
    // its one record came. With every record read taking 1.5 s, the head and the newest history stand within 2 s, the
    // rest fills below one 불러오는 중 line, and the first history row neither moves nor changes when it lands.
    await step("a card whose records come slowly draws its head and newest history first, then fills below in place", async () => {
      await openApp(page, "#/running", "&records=slow");
      const opened = Date.now();
      await page.getByRole("list", { name: "진행 중인 작업" }).getByRole("link", { name: /릴리스 노트 정리/ }).click();
      const detail = page.getByTestId("screen-card");
      // k-101 has no steps (G138): its record is the closed 이전 기록 fold, which a reader opens as soon as it stands.
      const fold = detail.getByTestId("earlier-records");
      await fold.waitFor({ state: "attached", timeout: 2_000 }).catch(() => check(false, "no 이전 기록 fold within 2 s of opening the card"));
      await fold.getByTestId("earlier-records-head").click();
      const first = detail.getByTestId("timeline").locator("li").first();
      await first.waitFor({ timeout: 2_000 }).catch(() => check(false, "no history row within 2 s of opening the card"));
      const drawn = Date.now() - opened;
      const read = async () => ({ box: await first.boundingBox(), text: (await first.innerText()).trim(), loading: await detail.getByTestId("detail-loading").count(), comments: await detail.getByTestId("card-comments").count(), head: (await detail.locator(".detail-title").innerText()).trim() });
      await page.waitForTimeout(400);
      const before = await read();
      check(before.loading === 1 && before.comments === 0, "while the other records are read: " + JSON.stringify(before));
      await detail.getByTestId("card-comments").waitFor({ timeout: 10_000 }).catch(() => check(false, "the comments never came"));
      const after = await read();
      check(after.loading === 0 && after.text === before.text && after.head === before.head && Math.abs(after.box.y - before.box.y) < 0.5 && Math.abs(after.box.x - before.box.x) < 0.5, "the first row moved or changed: " + JSON.stringify({ before, after }));
      return "first row in " + drawn + " ms at y " + Math.round(before.box.y * 10) / 10 + ", still " + Math.round(after.box.y * 10) / 10 + " once the comments came";
    });
    await step("a work card with no checked title: its head reads its row's name, its own title under it, and its kind", async () => {
      await openApp(page, "#/cards/k-102");
      const detail = page.getByTestId("screen-card");
      await detail.waitFor();
      // The head reads the row's name: its own, for its goal's title is a 완료 line on the work tab, and the goal is the line
      // under it; no second line repeats the own title (lina-app#153, #242).
      await detail.getByTestId("detail-loading").waitFor({ state: "detached", timeout: 10_000 }).catch(() => null);
      const head = (await detail.locator(".detail-title").innerText()).trim();
      check(head === "위키: 결제 화면 문서 정리", "the card head reads " + head);
      check((await detail.getByTestId("card-own-title").count()) === 0, "the card draws its own title again under a head that reads it");
      const goal = (await detail.getByTestId("card-goal").innerText()).trim();
      check(goal.includes("결제 화면 개편"), "the card's goal line reads " + goal);
      check((await detail.locator(".detail-title.is-kind").count()) === 0, "the head shows a kind word instead of the title");
      const kind = (await detail.getByTestId("kind").innerText()).trim();
      check(kind === "문서", "the kind reads " + kind);
      // No checked now line, and its question is in the work inbox: its top line is the wait for the owner's decision (G138).
      check((await text(detail.getByTestId("card-now").locator(".box-text"))) === "결정 필요", "the card's now line reads " + (await detail.getByTestId("card-now").innerText()));
      return head + " / " + goal + "; " + kind + "; now line 결정 필요";
    });
    await step("a worker record's comment rows have no author: they read through the one gate, never as saved, whole or folded (lina-app#230, #236)", async () => {
      // k-102's record (r2) holds an agent's English verdict note and a note the core cut inside a word at 300 characters.
      const rows = page.getByTestId("card-comments").getByTestId("history-row");
      await rows.first().waitFor();
      const lines = (await rows.allInnerTexts()).map((line) => line.trim());
      // The same verdict note on three runs is one line with its count (lina-app#230); the cut note is longer than a whole
      // line may be and folds with the English one: no sentence of either is drawn (lina-app#236).
      check(lines.length === 2 && / · 검토를 마쳤고 병합해도 된다\. ×3$/.test(lines[0]) && / · 접힌 댓글 2건$/.test(lines[1]), "k-102's comments read " + JSON.stringify(lines));
      const text = await page.getByTestId("card-comments").innerText();
      check(!/[A-Za-z]|줄였다\. 표/.test(text), "raw record text in the card's comments: " + text.replace(/\s+/g, " "));
      return lines.join(" | ");
    });
    await step("a run outside any card opens on its own, with its timeline", async () => {
      // r6 is no row (lina-app#141): its page opens from its address, as from its notice.
      await openApp(page, "#/runs/r6");
      await page.getByTestId("screen-run").waitFor();
      const state = await page.locator(".detail-head .sub").first().innerText();
      check(/^대기 · 검토 필요 · \d+시간 전$/.test(state), "run state reads " + state);
      const block = page.getByTestId("screen-run").getByTestId("timeline-block");
      await block.waitFor();
      const head = (await block.locator(".timeline-head").innerText()).trim();
      // Its raw result line is left out, with no placeholder; the round keeps its head.
      const results = await block.getByTestId("timeline-result").count();
      const text = await page.getByTestId("timeline").innerText();
      check(/^(어제 )?\d\d:\d\d · 작업을 마쳤다$/.test(head) && results === 0 && !text.includes("가린 문장") && !/benchmark|3f2a1c9/.test(text), "the run's timeline reads " + head + " / results " + results + " / " + text.replace(/\s+/g, " "));
      return new URL(page.url()).hash + " " + state + "; " + head + "; no result line";
    });
    await step("a run's record never shows a model alias: the scene's models have no plain name, so no model line", async () => {
      // The scene's models are named only by ids (model-a, model-b): an alias, never drawn (lina-app#128). A model
      // with a plain name is read by that name; src/screens.test.tsx proves it on a scene that gives one.
      const noRevision = async () => check(!/\br\d+\b/.test(await page.locator("article.detail").innerText()), "the page shows a settings revision");
      for (const hash of ["#/runs/r1", "#/cards/k-101", "#/runs/r8", "#/runs/r6"]) {
        await openApp(page, hash);
        await page.getByTestId("timeline").waitFor();
        await openEarlier(page);
        const shown = await page.locator("article.detail").innerText();
        check(!/model-[a-z]/.test(shown), hash + " shows a model alias: " + shown.replace(/\s+/g, " ").slice(0, 160));
        check((await page.getByTestId("run-model").count()) === 0, hash + " draws a model line");
        await noRevision();
      }
      return "r1, k-101, r8, r6: no model alias, no model line";
    });
    await step("a card's worker run reads its card's name (its row's, the goal's title first) and a state word, never 코드 작업", async () => {
      await openApp(page, "#/runs/r1");
      await page.getByTestId("timeline").waitFor();
      const title = (await page.getByTestId("screen-run").locator(".detail-title").innerText()).trim();
      const state = (await page.getByTestId("run-state").innerText()).trim();
      check(title === "릴리스 노트 정리" && state === "진행 중", "r1 reads " + title + " / " + state);
      await openApp(page, "#/cards/k-104");
      await openEarlier(page);
      await page.getByTestId("worker-runs").waitFor();
      const lines = await page.getByTestId("worker-runs").getByRole("link").evaluateAll((items) => items.map((item) => item.getAttribute("aria-label")));
      // One line per run, its time and state word; the card's title is its head's, never repeated (lina-app#142).
      check(lines.length === 1 && /^(어제 )?\d\d:\d\d · 결과 누락$/.test(lines[0]), "k-104's run lines read " + JSON.stringify(lines));
      check(!(await page.locator("article.detail").innerText()).includes("코드 작업"), "k-104 reads 코드 작업");
      return title + " · " + state + "; k-104 " + lines.join(", ");
    });
    await step("a bot's comment is one line drawn whole, or folded: no list, lead-in, part or sentence of it alone (lina-app#236)", async () => {
      const rows = page.getByTestId("card-comments").getByTestId("history-row");
      await rows.first().waitFor();
      const lines = (await rows.allInnerTexts()).map((line) => line.trim().replace(/^(?:어제 )?\d\d:\d\d · /, ""));
      // Newest first: three 검토 통과 in a row are one line; a comment longer than a whole line and a log line fold; a long
      // amount and one time of day with its particle are facts; the hub's opening stamp is no word of the comment; two
      // sentences stand with the one they lean on; a list of two items within the limit is drawn whole, its marks as
      // written (lina-app#241); longer lists, a lead-in, parts and the digits-only hash fold.
      const expected = ["검토 통과 ×3", "접힌 댓글 2건", "영수증 화면은 12:50에 다시 올렸다.", "환불 한도는 12345678원으로 정했다.", "금액 줄을 오른쪽으로 붙였다.", "앞 판의 금액 줄이 두 칸 밀려 있었다. 그 줄은 뒤에서 바로잡음.", "접힌 댓글 4건", "차례: 2. 금액 칸을 누른다. 1. 목록을 연다.", "확인 차례: (1) 목록을 연다. ② 금액 칸을 누른다.", "접힌 댓글 5건"];
      check(JSON.stringify(lines) === JSON.stringify(expected), "k-104's comments read " + JSON.stringify(lines));
      return lines.join(" | ");
    });
    await step("rounds of one outcome in a row are one 기록 head with ×n at the newest time; a whole report line stays on its head (lina-app#236)", async () => {
      // &hub=round23: k-105's worker run r5 holds the hub's long card's record shape, ten rounds, most accepted with an
      // English report line, so their heads hold the outcome alone.
      await openApp(page, "#/cards/k-105", "&hub=round23");
      await openEarlier(page);
      const heads = page.getByTestId("timeline").locator(".timeline-head");
      await heads.first().waitFor();
      const lines = (await heads.allInnerTexts()).map((line) => line.trim().replace(/^(?:어제 )?\d\d:\d\d · /, ""));
      check(JSON.stringify(lines) === JSON.stringify(["검토를 통과했다 ×3", "작업이 중단됐다", "검토 통과 · 백업 기록 마지막 달을 다시 살폈다.", "작업이 중단됐다", "검토를 통과했다 ×4"]), "k-105's 기록 heads read " + JSON.stringify(lines));
      const text = await page.getByTestId("timeline").innerText();
      check(!/[A-Za-z]/.test(text), "raw record text in k-105's 기록: " + text.replace(/\s+/g, " "));
      return lines.join(" | ");
    });
    await step("a round's head says its verdict and after it only a short sentence of the round's own, never a bot's comment; bare rounds of one verdict are one ×n line across the boxed comments (lina-app#269)", async () => {
      // &hub=round25: k-470's seven verdict rounds, bots' comments on the card made as they ended, the record's own
      // comments between three bare rounds.
      await openApp(page, "#/cards/k-470", "&hub=round25");
      await openEarlier(page);
      const heads = page.getByTestId("timeline").locator(".timeline-head");
      await heads.first().waitFor();
      const lines = (await heads.allInnerTexts()).map((line) => line.trim().replace(/^(?:어제 )?\d\d:\d\d · /, ""));
      check(JSON.stringify(lines) === JSON.stringify(["검토 통과 · 가짜 보고 화면을 다시 읽고 고쳤다.", "검토를 통과했다", "검토를 통과하지 못했다", "검토를 통과했다 ×3", "검토를 통과하지 못했다"]), "k-470's 기록 heads read " + JSON.stringify(lines));
      const text = await page.getByTestId("timeline").innerText();
      check(!/[A-Za-z]/.test(text) && !["가짜 검사를 모두 통과했다.", "가짜 정리를 마쳤다.", "가짜 묶음을 다시 나눴다."].some((note) => text.includes(note)), "a comment or raw text in k-470's 기록: " + text.replace(/\s+/g, " "));
      return lines.join(" | ");
    });
    await step("on &hub=round26, a card's 기록 reads one line per step, time · what it did, each verdict a small mark beside its step; a card with no steps reads one closed 이전 기록 fold (G138, lina-app#269)", async () => {
      const read = async (hash) => {
        await openApp(page, hash, "&hub=round26");
        const lines = page.getByTestId("timeline").getByTestId("history-line");
        await lines.first().waitFor();
        return lines.evaluateAll((items) => items.map((item) => [(item.querySelector(".timeline-text")?.textContent ?? "").replace(/^(?:어제 )?\d\d:\d\d · /, ""), [...item.querySelectorAll("[data-testid=history-mark]")].map((mark) => mark.textContent)]));
      };
      const going = await read("#/cards/k-480");
      // A verdict mark reads its round's time before its word (dbb9a81, card-detail.md): `18:08 검토 통과`.
      const marks = going.map(([, mark]) => mark.map((each) => each.replace(/^(어제 )?\d\d:\d\d /, "")));
      check(JSON.stringify(going.map(([line]) => line)) === JSON.stringify(["가짜 안내 문구 셋을 고쳐 씀", "가짜 검사 넷을 돌려 모두 통과함", "가짜 안내 화면의 빈칸을 찾음"]) && JSON.stringify(marks) === JSON.stringify([[], ["검토 통과"], []]) && going[1][1].every((mark) => /^(어제 )?\d\d:\d\d 검토 통과$/.test(mark)), "k-480's 기록 reads " + JSON.stringify(going));
      const done = await read("#/cards/k-481");
      const doneMarks = done.map(([, mark]) => mark.map((each) => each.replace(/^(어제 )?\d\d:\d\d /, "")));
      // A rejected round's mark is 검토 지적, a word no card state or reason reads (W.mark, dbb9a81).
      check(JSON.stringify(doneMarks) === JSON.stringify([[], ["검토 통과"], [], ["검토 지적"], []]) && done.every(([, mark]) => mark.every((each) => /^(어제 )?\d\d:\d\d 검토 (통과|지적)$/.test(each))) && done.every(([text]) => !/검토|[A-Za-z]/.test(text) || text === "고친 묶음을 다시 검토받아 통과함" || text === "검토에서 받은 지적 둘을 고침"), "k-481's 기록 reads " + JSON.stringify(done));
      await openApp(page, "#/cards/k-482", "&hub=round26");
      const fold = page.getByTestId("earlier-records");
      await fold.waitFor();
      check(!(await fold.evaluate((element) => element.open)) && (await page.getByTestId("history-line").count()) === 0 && !(await page.getByTestId("timeline-block").first().isVisible()), "k-482's old record is not one closed fold");
      return going.length + " lines on k-480, " + done.length + " on k-481; k-482 one closed 이전 기록";
    });
    // Aside run7 (lina-app#273): a verdict mark that links its run is tapped where it is drawn. On a phone it is a 44x44
    // target (features/phone.md); at its middle and 11 px above and below, the point is that mark and no other line or
    // link, and a tap there opens the run that mark links (two rounds of one run link the same run); a point just
    // beside it is not that mark. No two links of the 기록 overlap. Wide, the mark stays its pill.
    await step("on &hub=round26, each verdict mark on k-480 and k-481 opens the run it links where it is tapped: 44x44 on a phone, at its middle and 11 px above and below, never under another link (lina-app#273)", async () => {
      const phone = page.viewportSize().width < 900;
      const read = [];
      for (const card of ["k-480", "k-481"]) {
        await openApp(page, "#/cards/" + card, "&hub=round26");
        const marks = page.getByTestId("timeline").locator("a[data-testid=history-mark]");
        await marks.first().waitFor();
        const count = await marks.count();
        check(count === (card === "k-480" ? 1 : 2), card + " links " + count + " verdict marks");
        const overlaps = await page.getByTestId("timeline").locator("a, summary, button").evaluateAll((items) => {
          const boxes = items.map((item) => [item.textContent.trim().slice(0, 20), item.getBoundingClientRect()]).filter(([, box]) => box.width && box.height);
          return boxes.flatMap(([a, p], i) => boxes.slice(i + 1).filter(([, q]) => p.left < q.right - 0.5 && q.left < p.right - 0.5 && p.top < q.bottom - 0.5 && q.top < p.bottom - 0.5).map(([b]) => a + " / " + b));
        });
        check(overlaps.length === 0, card + ": links of 기록 overlap: " + overlaps.join("; "));
        const hrefs = [];
        for (let index = 0; index < count; index += 1) {
          const mark = marks.nth(index);
          await mark.scrollIntoViewIfNeeded();
          const href = await mark.getAttribute("href");
          const box = await mark.boundingBox();
          if (phone) check(box.width >= 43.5 && box.height >= 43.5, card + " mark " + index + " is " + Math.round(box.width) + "x" + Math.round(box.height) + " on a phone");
          else check(box.height < 30, card + " mark " + index + " is " + Math.round(box.height) + " px tall at " + page.viewportSize().width + ", not its pill");
          const x = box.x + box.width / 2;
          const ys = phone ? [box.y + box.height / 2, box.y + box.height / 2 - 11, box.y + box.height / 2 + 11] : [box.y + box.height / 2];
          const hits = await page.evaluate(({ x, ys, href }) => ys.map((y) => document.elementFromPoint(x, y)?.closest("a")?.getAttribute("href") === href), { x, ys, href });
          check(hits.every(Boolean), card + " mark " + index + ": a point of it is another element: " + JSON.stringify(hits));
          const beside = await page.evaluate(({ x, y }) => document.elementFromPoint(x, y)?.closest("a[data-testid=history-mark]") ?? null, { x: box.x - 3, y: box.y + box.height / 2 });
          check(beside === null, card + " mark " + index + " takes a tap 3 px left of its box");
          await page.mouse.click(x, ys[ys.length - 1]);
          await page.waitForURL((url) => url.hash === href);
          await page.getByTestId("screen-run").waitFor();
          hrefs.push(href);
          await page.goBack();
          await marks.nth(index).waitFor();
        }
        read.push(card + " " + hrefs.join(" "));
      }
      return (phone ? "44x44, middle ±11 px; " : "pill; ") + read.join("; ");
    });
    // lina-app#241, &hub=round24: the hub's long card shapes, field by field, in made-up words. A folded line is a button
    // that opens what it holds, whole and as written, with its time and its author's name, without moving the detail's
    // scroll; 접기 closes it where it was. An ended round's said rows and report lines that do not stand whole fold the same
    // way, and a stop's reason is never cut: whole, three lines with 더 보기, or one folded line that opens.
    await step("a card's worker run with no record reads one 읽기 실패: 기록 line, opened from its card or by its address (lina-app#110)", async () => {
      const failed = async (from) => {
        await page.getByTestId("screen-run").getByTestId("timeline-error").first().waitFor();
        const lines = await page.getByTestId("screen-run").getByTestId("timeline-error").allInnerTexts();
        check(lines.length === 1 && lines[0].trim() === "읽기 실패: 기록", from + " reads " + JSON.stringify(lines));
      };
      await openApp(page, "#/cards/k-104");
      await openEarlier(page);
      await page.getByTestId("worker-runs").getByRole("link").first().click();
      await page.waitForURL(/#\/cards\/k-104\/runs\/1$/);
      await failed("k-104's run line");
      for (const card of ["k-103", "k-104", "k-105"]) {
        await openApp(page, `#/cards/${card}/runs/1`);
        await failed(`#/cards/${card}/runs/1`);
      }
      return "k-104 from its run line, k-103, k-104, k-105 by address: one 읽기 실패: 기록 line";
    });
    await step("a finished worker run of a running card reads its own end, not the card's state (lina-app#61)", async () => {
      await openApp(page, "#/cards/k-101/runs/1");
      await page.getByTestId("run-state").waitFor();
      const ended = (await page.getByTestId("run-state").innerText()).trim();
      check(ended === "완료", "r9 reads " + ended);
      await openApp(page, "#/cards/k-101/runs/3");
      await page.getByTestId("run-state").waitFor();
      const going = (await page.getByTestId("run-state").innerText()).trim();
      check(going === "진행 중", "r1 reads " + going);
      return "k-101 runs/1 " + ended + ", runs/3 " + going;
    });
    await step("on the hub's shape (&hub=round24), a folded comment line opens to each comment whole without moving the detail, and 접기 closes it where it was", async () => {
      await openApp(page, "#/cards/k-101", "&hub=round24");
      await openEarlier(page);
      const box = page.getByTestId("card-comments");
      await box.waitFor();
      const fold = box.getByRole("button", { name: /접힌 댓글 2건$/ });
      await fold.scrollIntoViewIfNeeded();
      const scroller = () => fold.evaluate((node) => {
        for (let at = node.parentElement; at; at = at.parentElement) if (at.scrollHeight > at.clientHeight && /auto|scroll/.test(getComputedStyle(at).overflowY)) return at.scrollTop;
        return document.scrollingElement.scrollTop;
      });
      const before = { top: await scroller(), y: (await fold.boundingBox()).y };
      check((await fold.getAttribute("aria-expanded")) === "false", "the fold is not a closed button");
      await fold.click();
      const opened = { top: await scroller(), y: (await fold.boundingBox()).y, expanded: await fold.getAttribute("aria-expanded") };
      check(opened.expanded === "true" && opened.top === before.top && Math.abs(opened.y - before.y) < 0.5, "opening moved the detail: " + JSON.stringify({ before, opened }));
      const held = box.getByTestId("fold-held");
      const texts = await held.getByTestId("held-text").allInnerTexts();
      const heads = await held.getByTestId("held-head").allInnerTexts();
      check(texts.length === 2 && texts[0].includes("결정할 것은 둘째 갈래를 먼저 할지이다.") && texts[1].includes("fake-app#124에 묶었다."), "the fold opens to " + JSON.stringify(texts));
      check(heads.every((head) => /^(어제 )?\d\d:\d\d · [^\s·]/.test(head.trim()) && !/ag-\d|lina-worker|dispatcher/.test(head)), "the opened heads read " + JSON.stringify(heads));
      check(!/받음|깨움/.test(await held.innerText()), "a machine notice is in the opened fold");
      await held.getByRole("button", { name: "접기" }).click();
      const closed = { y: (await fold.boundingBox()).y, expanded: await fold.getAttribute("aria-expanded"), focused: await fold.evaluate((node) => document.activeElement === node) };
      check(closed.expanded === "false" && closed.focused && Math.abs(closed.y - before.y) < 0.5 && (await box.getByTestId("fold-held").count()) === 0, "접기 did not close it where it was: " + JSON.stringify(closed));
      const lines = (await box.getByTestId("history-row").allInnerTexts()).map((line) => line.trim().replace(/^(?:어제 )?\d\d:\d\d · /, ""));
      check(lines.includes("진행 중 ×2") && lines.includes("가짜 검토를 마쳤고 병합해도 된다."), "k-101's comments read " + JSON.stringify(lines));
      return lines.length + " lines; opened 2 whole at scroll " + before.top + ", the line at y " + Math.round(before.y) + " before, open and after 접기";
    });
    await step("on &hub=round24, no 기록 line of an ended round is a fragment or joins events; its folds open to the rows and report lines as written", async () => {
      await openEarlier(page);
      const timeline = page.getByTestId("timeline");
      const said = (await timeline.locator("[data-kind=said]").allInnerTexts()).map((line) => line.trim().replace(/^(?:어제 )?\d\d:\d\d · /, ""));
      check(said.every((line) => !/ \/ |^[.~]|\|$|[A-Za-z]/.test(line)), "a said line is a fragment or joins events: " + JSON.stringify(said));
      const heads = (await timeline.locator(".timeline-head").allInnerTexts()).map((line) => line.trim());
      check(heads.every((head) => !/[A-Za-z]/.test(head)) && heads.some((head) => /검토 통과(?: ×\d+)? · 가짜 표를 다시 그렸다\.$/.test(head)), "the round heads read " + JSON.stringify(heads));
      const folds = timeline.getByRole("button", { name: /접힌 기록 \d+건$/ });
      for (const fold of await folds.all()) await fold.click();
      const opened = await timeline.getByTestId("held-text").allInnerTexts();
      check(opened.some((text) => text.startsWith("9 · 가짜 시작 / 22:08")) && opened.some((text) => text.startsWith(".5초 뒤")) && opened.includes("Fake review merged via fake#12."), "the opened 기록 folds hold " + JSON.stringify(opened));
      return said.length + " said lines, " + (await folds.count()) + " folds opened to " + opened.length + " rows";
    });
    await step("on &hub=round24, a stop's reason is never cut: whole, three lines with 더 보기, or one folded line that opens to all of it", async () => {
      await openApp(page, "#/cards/k-441", "&hub=round24");
      const whole = page.getByTestId("stop-reason");
      check((await text(whole)) === "가짜 첫 화면 시안 두 장을 올렸어요. 어느 쪽이 더 읽기 쉬운지 알려 주세요.", "k-441's reason reads " + (await whole.innerText()));
      check(!(await page.locator(".detail-head").innerText()).includes("이유 기록 없음"), "k-441 reads 이유 기록 없음");
      await openApp(page, "#/cards/k-442", "&hub=round24");
      const long = page.getByTestId("stop-reason");
      await long.waitFor();
      const clamp = await long.evaluate((node) => ({ height: node.clientHeight, full: node.scrollHeight, line: parseFloat(getComputedStyle(node).lineHeight) }));
      check(Math.round(clamp.height / clamp.line) === 3 && clamp.full > clamp.height, "k-442's reason is not three lines with more below: " + JSON.stringify(clamp));
      const more = page.locator(".detail-head").getByRole("button", { name: "더 보기" });
      await more.click();
      const all = await long.evaluate((node) => ({ height: node.clientHeight, full: node.scrollHeight }));
      check(all.height >= all.full && (await long.innerText()).includes("어느 쪽으로 갈지 정해 주세요."), "더 보기 did not open all of k-442's reason: " + JSON.stringify(all));
      await openApp(page, "#/cards/k-443", "&hub=round24");
      const fold = page.locator(".detail-head").getByRole("button", { name: "접힌 이유" });
      await fold.click();
      const reason = await page.locator(".detail-head").getByTestId("held-text").innerText();
      check(reason.startsWith("가짜 판 · 새 기기 · fake-mac") && reason.trim().endsWith("내일 아침에 바꿀지 정해 주세요."), "k-443's folded reason opens to " + reason.replace(/\s+/g, " "));
      return "k-441 whole; k-442 " + Math.round(clamp.height / clamp.line) + " lines then " + all.full + " px; k-443 folded, opened " + reason.split("\n").length + " lines";
    });
    await step("a finished run with no record lists its past events, time · one sentence", async () => {
      await openApp(page, "#/runs/r7");
      await page.getByTestId("timeline").waitFor();
      const lines = (await page.getByTestId("timeline").locator("li.timeline-row").allInnerTexts()).map((line) => line.trim());
      check(lines.length === 2 && /^(어제 )?\d\d:\d\d · 용어 표를 맨 앞으로 옮김$/.test(lines[0]) && /^(어제 )?\d\d:\d\d · 작업 시작$/.test(lines[1]), "r7's history reads " + JSON.stringify(lines));
      return lines.join(" | ");
    });
    await step("a running and a stopped card name their run history 기록; a planned card with nothing yet says so in one line", async () => {
      const heads = [];
      for (const [hash, testid] of [["#/cards/k-101", "timeline"], ["#/cards/k-103", "worker-runs"]]) {
        await openApp(page, hash, "&hub=round11");
        await openEarlier(page);
        await page.getByTestId(testid).waitFor();
        heads.push((await page.getByTestId("timeline").locator(".box-head").first().innerText()).trim());
      }
      check(heads.every((head) => head === "기록"), "the run history reads " + heads.join(" / "));
      await openApp(page, "#/cards/k-106", "&hub=round11");
      await page.getByTestId("screen-card").waitFor();
      const state = (await page.locator(".detail-head [data-testid=state]").first().innerText()).trim();
      const nothing = page.getByTestId("card-nothing");
      await nothing.waitFor({ timeout: 5_000 }).catch(() => check(false, "the planned card k-106 shows a blank detail"));
      check(state === "예정" && (await nothing.innerText()).trim() === "아직 기록 없음", "k-106 reads " + state + " / " + (await nothing.innerText()));
      return heads.join(" / ") + "; k-106 " + state + " · " + (await nothing.innerText()).trim();
    });
    // G138: a card's top line (its going round's head, 지금, its row's second line) is the core's now line of 40 letters or
    // fewer, else what its state says it waits for, else nothing: never a bot's comment. Each card's detail is kept as its
    // own screenshot beside the drive's evidence, and the drive says how long each top line is.
    const width = page.viewportSize().width;
    const shots = path.join(evidenceRoot, "card-detail");
    const shot = async (name) => {
      mkdirSync(shots, { recursive: true });
      const file = path.join(shots, "card-detail-" + name + "-" + width + ".png");
      await page.screenshot({ path: file, fullPage: true, animations: "disabled" });
      return path.relative(repo, file);
    };
    const botSaid = "가짜 묶음 셋을 나눠 맡겼다.";
    const topOf = async () => {
      await openEarlier(page);
      const head = page.getByTestId("timeline").locator(".timeline-head").first();
      await head.waitFor({ timeout: 10_000 });
      return (await head.innerText()).trim().replace(/^(어제 )?\d\d:\d\d · 진행 중(?: · )?/, "");
    };
    await step("on &hub=now, a going card's top line is its now line of 40 letters or fewer, else its wait for the owner's decision, else nothing; no bot comment, tool count or read-only line stands (G138)", async () => {
      await openApp(page, "#/cards/k-464", "&hub=now");
      const told = await topOf();
      const toldNow = await text(page.getByTestId("card-now").locator(".box-text"));
      check(told === "가짜 목록 셋을 차례로 맞추는 중" && toldNow === told && [...told].length <= 40, "k-464 reads " + told + " / " + toldNow);
      const toldShot = await shot("going-now");
      await openApp(page, "#/cards/k-465", "&hub=now");
      const asking = await topOf();
      check(asking === "결정 필요", "k-465 reads " + asking);
      await openApp(page, "#/cards/k-460", "&hub=now");
      const none = await topOf();
      const all = await page.getByTestId("screen-card").innerText();
      check(none === "" && (await page.getByTestId("card-now").count()) === 0, "k-460 has a top line: " + none);
      check(!all.split("댓글")[0].includes(botSaid) && !/도구 사용|읽기 전용|Assigned|받음/.test(all) && (await page.getByTestId("read-only").count()) === 0, "k-460 draws a bot sentence on top, a tool count, a read-only line or a notice");
      return "k-464 " + told + " (" + [...told].length + " letters) " + toldShot + "; k-465 " + asking + "; k-460 none " + (await shot("going-none"));
    });
    await step("on &hub=now, a waiting card whose now line is over 40 letters reads its state's wait; a feedback stop nobody asks the owner for reads 다른 일 대기 alone; a decision stop with nothing of why reads its words alone, never 이유 기록 없음 (G138)", async () => {
      await openApp(page, "#/cards/k-461", "&hub=now");
      const waits = await text(page.getByTestId("card-now").locator(".box-text"));
      check(waits === "검토를 기다리는 중" && [...waits].length <= 40, "k-461's 지금 reads " + waits);
      const waitingShot = await shot("waiting");
      await openApp(page, "#/cards/k-462", "&hub=now");
      const stopped = (await page.locator(".detail-head [data-testid=state]").first().innerText()).trim();
      check(stopped === "중단됨 · 다른 일 대기" && !/피드백 대기|이유 기록 없음|가짜 기기가/.test(await page.locator(".detail-head").innerText()) && (await page.getByTestId("card-now").count()) === 0, "k-462 reads " + stopped);
      const stoppedShot = await shot("stopped");
      await openApp(page, "#/cards/k-463", "&hub=now");
      const why = await text(page.getByTestId("stop-why"));
      const where = await text(page.getByTestId("answer-where"));
      const card = await page.getByTestId("screen-card").innerText();
      check(why === "결정 필요" && /^답할 곳 · \S+ 대화$/.test(where) && !/이유 기록 없음|읽기 전용/.test(card) && (await page.getByRole("textbox").count()) === 0, "k-463 reads " + why + " / " + where);
      return "k-461 " + waits + " (" + [...waits].length + " letters) " + waitingShot + "; k-462 " + stopped + " " + stoppedShot + "; k-463 " + why + " · " + where + " " + (await shot("read-only"));
    });
  },

  async status(page, step) {
    await step("open 상태 from its tab and read its machines line", async () => {
      await openApp(page, "#/");
      await page.getByTestId("tab-status").click();
      await settled(page);
      // A selected sidebar row draws its text white; read the colours with 설정 selected instead.
      if (page.viewportSize().width < 900) {
        // A phone says how many machines once, in the machines head; no second line above it (lina-app#152).
        await page.getByTestId("screen-status").waitFor();
        check((await page.getByTestId("device-line").count()) === 0, "a phone draws the machines line above the machines head");
        const head = (await page.getByTestId("section-machines").locator(".section-head").innerText()).trim();
        check(head === "작업 기기 4 · 정상 2 · 경고 1 · 꺼짐 1", "the machines head reads " + head);
        return head;
      }
      await page.getByTestId("nav-settings").getByRole("link").click();
      const line = (await page.getByTestId("device-line").innerText()).trim();
      check(line === "기기 4 · 정상 2 · 경고 1 · 꺼짐 1", "device line reads " + line);
      const colours = await page.getByTestId("device-line").evaluate((element) => [...element.querySelectorAll("span")].map((span) => span.textContent.trim() + "=" + getComputedStyle(span).color));
      check(colours.some((entry) => entry.endsWith("경고 1=rgb(255, 149, 0)")) && colours.some((entry) => entry.endsWith("꺼짐 1=rgb(255, 59, 48)")), "colours " + colours.join(", "));
      await page.getByTestId("device-line").click();
      await page.getByTestId("screen-status").waitFor();
      return line;
    });
    await step("read the machines", async () => {
      const names = await page.getByRole("list", { name: "기기", exact: true }).locator(".row-body").evaluateAll((rows) => rows.map((row) => row.getAttribute("aria-label")));
      check(names.length === 4, "expected 4 machines");
      const meters = "CPU (\\d+%|—) · 메모리 (\\d+%|—) · 디스크 (\\d+%|—) · 작업 (\\d+|—)/\\d+$";
      check(names.some((name) => new RegExp(" · 정상 · " + meters).test(name)), "no 정상 machine with its meters: " + names.join(" | "));
      check(names.some((name) => new RegExp(" · 경고 · 디스크 · " + meters).test(name)), "no 경고 machine with its reason word: " + names.join(" | "));
      // An unreachable node reads 연결 끊김 and nothing else: no readings, no load, no dashes (lina-app#144).
      check(names.some((name) => /^\S+ · 꺼짐 · 연결 끊김$/.test(name)), "no 꺼짐 machine reading 연결 끊김 alone: " + names.join(" | "));
      const head = (await page.getByTestId("section-machines").locator(".section-head").innerText()).trim();
      check(head === "작업 기기 4 · 정상 2 · 경고 1 · 꺼짐 1", "the machines head reads " + head);
      check(!(await page.getByTestId("section-machines").innerText()).includes("—"), "the machines panel still draws a dash");
      const colours = await page.getByRole("list", { name: "기기", exact: true }).locator(".machine-state").evaluateAll((words) => words.map((word) => word.textContent + "=" + getComputedStyle(word).color));
      check(colours.includes("경고=rgb(255, 149, 0)") && colours.includes("꺼짐=rgb(255, 59, 48)"), "state colours " + colours.join(", "));
      const bars = await page.getByRole("list", { name: "기기", exact: true }).locator(".mini-meter .meter").count();
      check(bars === 9, "expected 9 thin bars on the three machines that report, got " + bars);
      // Each bar has its percent beside it (lina-app#150).
      const values = await page.getByRole("list", { name: "기기", exact: true }).locator(".mini-meter .mini-value").allInnerTexts();
      check(values.length === 9 && values.every((value) => /^\d+%$/.test(value.trim())), "the bars read " + JSON.stringify(values));
      const loads = await page.getByRole("list", { name: "기기", exact: true }).locator(".trail").allInnerTexts();
      check(loads.every((text) => /^작업 (\d+|—)\/\d+$/.test(text)), "loads read " + loads.join(", "));
      return names.join(" | ");
    });
    await step("read the runners under each node", async () => {
      const rows = page.getByRole("list", { name: "기기", exact: true }).locator(".machine-row");
      check((await rows.count()) === 4, "expected 4 machine rows");
      check((await rows.last().getAttribute("data-role")) === "files", "the last row is " + (await rows.last().getAttribute("data-role")));
      const files = (await rows.last().getByTestId("runner-cell").innerText()).replace(/\s+/g, " ").trim();
      check(files.includes("2.0") && !/업데이트 필요|준비 필요|로그인 필요|연결 끊김|확인 중/.test(files), "the file node reads " + files);
      // Ready runners with the hub's other sign-in values (magpie, unknown) read their version and the mark.
      const ready = await page.getByRole("list", { name: "기기", exact: true }).getByTestId("runner-cell").filter({ has: page.getByRole("img", { name: "로그인됨" }) }).count();
      check(ready === 3, "expected 3 runners with the signed-in mark, got " + ready);
      // The runner row starts where the node's name starts, and a sign-in button stays on its runner's line.
      const edges = await rows.evaluateAll((items) =>
        items
          .filter((row) => row.querySelector(".runner-name"))
          .map((row) => {
            const name = row.querySelector(".title").getBoundingClientRect();
            const first = row.querySelector(".runner-name").getBoundingClientRect();
            return { name: Math.round(name.left), runner: Math.round(first.left) };
          }),
      );
      check(edges.length === 3, "expected runners under the 3 reachable nodes, got " + edges.length);
      check(edges.every((edge) => Math.abs(edge.name - edge.runner) <= 1), "name and first runner start at " + JSON.stringify(edges));
      const line = await page.getByTestId("runner-cell").filter({ has: page.getByRole("button", { name: "로그인", exact: true }) }).evaluate((cell) => {
        const name = cell.querySelector(".runner-name").getBoundingClientRect();
        const button = cell.querySelector("button").getBoundingClientRect();
        return Math.round(Math.abs(button.top + button.height / 2 - (name.top + name.height / 2)));
      });
      check(line <= 2, "the sign-in button sits " + line + " px off its runner's line");
      const down = await page.locator(".machine-row.is-down").getByTestId("runner-cell").count();
      check(down === 0, "the unreachable node still lists " + down + " runners");
      const grid = await page.getByRole("list", { name: "기기", exact: true }).innerText();
      check(grid.includes("업데이트 필요") && grid.includes("로그인 필요"), "the grid has no update or sign-in cell");
      check(/업데이트 필요\s*1\.2 → 1\.6/.test(grid), "the update cell does not show installed → fleet: " + grid.replace(/\s+/g, " "));
      check(!grid.includes("확인 중"), "a runner reads 확인 중");
      // A runner reads by the tool's name the hub serves for it, never one word for all (lina-app#152).
      const runnerNames = (await page.getByRole("list", { name: "기기", exact: true }).locator(".runner-name").allInnerTexts()).map((name) => name.trim());
      check(JSON.stringify(runnerNames) === JSON.stringify(["글결", "탐색", "글결", "탐색", "보관"]), "runner names " + JSON.stringify(runnerNames));
      return "update 1.2 → 1.6, sign-in; unreachable node without runners; file node " + files + "; edges " + JSON.stringify(edges);
    });
    // Phone checks run before 로그인 is pressed, and the viewport comes back to the drive width for the proof shot.
    // The push into this screen is still sliding for a moment; a press during it misses the button.
    if (page.viewportSize().width < 900) {
      await settled(page);
      const driveSize = page.viewportSize();
      await step("at 390 and 430, the sign-in button and the restart menu keep the hit area, type and press", async () => {
        const press = async (locator) => {
          await locator.scrollIntoViewIfNeeded();
          const box = await locator.boundingBox();
          check(box && box.width >= HIT - 0.5 && box.height >= HIT - 0.5, "hit area " + JSON.stringify(box));
          const rest = await locator.evaluate((element) => getComputedStyle(element).opacity);
          await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
          await page.mouse.down();
          const down = await locator.evaluate((element) => ({ opacity: getComputedStyle(element).opacity, running: element.getAnimations().length }));
          await page.mouse.move(1, 1);
          await page.mouse.up();
          check(down.opacity !== rest, "pressed opacity stays " + rest);
          check(down.running === 0, "the pressed state waits on a transition");
          return Math.round(box.width) + "x" + Math.round(box.height);
        };
        const at = async (width) => {
          await page.setViewportSize({ width, height: driveSize.height });
          const signBox = await press(page.getByRole("button", { name: "로그인", exact: true }));
          const restartBox = await press(page.getByRole("button", { name: /다시 시작$/ }).first());
          const fonts = await page.locator(".runner-name, .runner-detail").evaluateAll((items) => items.slice(0, 6).map((item) => ({ kind: item.className, size: parseFloat(getComputedStyle(item).fontSize) })));
          check(fonts.some((item) => item.kind.includes("runner-name") && item.size === 17), width + ": runner names " + JSON.stringify(fonts));
          check(fonts.filter((item) => item.kind.includes("runner-detail")).every((item) => item.size >= MIN_TEXT), width + ": runner details " + JSON.stringify(fonts));
          await page.getByRole("button", { name: /다시 시작$/ }).first().click();
          const dialog = page.getByRole("dialog", { name: "다시 시작" });
          await dialog.waitFor();
          await dialog.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
          const sheet = await dialog.evaluate((element) => {
            const rect = element.getBoundingClientRect();
            return { left: rect.left, right: rect.right, bottom: rect.bottom, width: innerWidth, height: innerHeight };
          });
          check(Math.abs(sheet.left) < 1 && Math.abs(sheet.right - sheet.width) < 1, width + ": the menu spans " + sheet.left + "-" + sheet.right + " of " + sheet.width);
          check(Math.abs(sheet.bottom - sheet.height) < 1, width + ": the menu ends at " + sheet.bottom + " of " + sheet.height);
          const menu = dialog.getByRole("button", { name: "작업 실행기", exact: true });
          const menuBox = await press(menu);
          await menu.click();
          const small = await dialog.locator(".settings-sheet-text").evaluate((element) => parseFloat(getComputedStyle(element).fontSize));
          const confirmSize = await dialog.getByRole("button", { name: "다시 시작", exact: true }).evaluate((element) => parseFloat(getComputedStyle(element).fontSize));
          check(small >= MIN_TEXT && confirmSize === 17, width + ": question " + small + "px, confirm " + confirmSize + "px");
          await page.keyboard.press("Escape");
          await dialog.waitFor({ state: "detached" });
          return width + " sign-in " + signBox + ", restart " + restartBox + ", menu " + menuBox;
        };
        const notes = [await at(driveSize.width)];
        if (driveSize.width !== 430) notes.push(await at(430));
        await page.setViewportSize(driveSize);
        return notes.join(" | ");
      });
    }
    await step("press 로그인 and see the signed-in mark", async () => {
      await settled(page);
      const cell = page.getByTestId("runner-cell").filter({ has: page.getByRole("button", { name: "로그인", exact: true }) });
      const handle = await cell.elementHandle();
      const pending = page.waitForFunction((element) => element.textContent.includes("로그인 중") && !element.querySelector("button"), handle, { timeout: 4000 });
      await cell.getByRole("button", { name: "로그인", exact: true }).click();
      await pending;
      await page.waitForFunction((element) => element.querySelector('[aria-label="로그인됨"]'), handle, { timeout: 4000 });
      check((await page.getByRole("button", { name: "로그인", exact: true }).count()) === 0, "the sign-in button stayed");
      return "로그인 중 with no button, then after the next read the signed-in mark";
    });
    await step("restart the worker from the row menu", async () => {
      const row = page.locator(".machine-row[data-role=work]").first();
      const name = (await row.locator(".title").first().innerText()).trim();
      // The control says what it restarts, and the unreachable node has none (lina-app#144).
      const button = row.getByRole("button", { name: name + " 서비스 다시 시작", exact: true });
      check((await button.innerText()).trim() === "서비스 다시 시작", "the restart control reads " + (await button.innerText()));
      check((await page.locator(".machine-row.is-down").getByRole("button").count()) === 0, "the unreachable node has a button");
      await button.click();
      // The sheet and its confirmation name the node, so a mis-tap is seen before anything restarts (lina-app#200).
      const dialog = page.getByRole("dialog", { name: name + " 다시 시작", exact: true });
      await dialog.waitFor();
      await dialog.getByRole("button", { name: "작업 실행기", exact: true }).click();
      const question = (await dialog.locator(".settings-sheet-text").innerText()).trim();
      check(question === name + "의 작업 실행기를 다시 시작합니다.", "the confirmation reads " + question);
      await dialog.getByRole("button", { name: "다시 시작", exact: true }).click();
      await dialog.waitFor({ state: "detached" });
      check((await page.getByTestId("write-error").count()) === 0, "the restart showed an error");
      return name + " restarted after " + JSON.stringify(question) + ", nothing new";
    });
    await step("read 내 기기", async () => {
      const list = page.getByRole("list", { name: "내 기기", exact: true });
      const count = await list.locator(".person-row").count();
      check(count === 2, "expected 2 person devices, got " + count);
      const text = (await list.innerText()).replace(/\s+/g, " ").trim();
      check(text.includes("연결됨") && text.includes("연결 끊김"), "states read " + text);
      check((await list.getByRole("button").count()) === 0, "내 기기 has a button");
      check(/\d+\.\d+/.test(text), "no tool version in " + text);
      // The unreachable Mac reads 연결 끊김 alone, and the head counts this block on its own (lina-app#144).
      const off = (await list.locator(".person-row").filter({ hasText: "연결 끊김" }).innerText()).replace(/\s+/g, " ").trim();
      check(/^\S+ 연결 끊김$/.test(off), "the unreachable Mac reads " + off);
      const head = (await page.getByTestId("section-person").locator(".section-head").innerText()).trim();
      check(head === "내 기기 2 · 연결됨 1 · 연결 끊김 1", "the 내 기기 head reads " + head);
      return head + "; " + text;
    });
    await step("read the quota: service rows, then the service OCX has no account for and OCX itself as rows", async () => {
      const list = page.getByRole("list", { name: "쿼터", exact: true });
      const names = await list.locator("summary").evaluateAll((rows) => rows.map((row) => row.getAttribute("aria-label")));
      check(names.length === 3, "expected 3 services, got " + names.length);
      check(names[0].startsWith("Claude · ") && names[1].startsWith("ChatGPT · ") && names[2].startsWith("가온셈 · "), "service names " + names.join(" | "));
      check(names.filter((name) => name.endsWith("주의")).length === 1, "expected one service with 주의");
      check(names.every((name) => /^\S+ · \d+%( · 시간당 \+\d+%)? · \d+(분|시간|일) 후 초기화( · 주의)?$/.test(name)), "quota lines " + names.join(" | "));
      const title = await list.locator(".rate").first().getAttribute("title");
      check(title === "최근 5시간 평균", "the rate's title is " + title);
      const warn = await list.locator("summary .warn-mark").evaluate((mark) => getComputedStyle(mark).color);
      check(warn === "rgb(255, 59, 48)", "주의 is drawn " + warn);
      check(!(await list.getByTestId("account").first().isVisible()), "accounts are not folded");
      // The last two rows of the same list, with the service rows' look: the service with no account, then OCX itself.
      const plain = await list.locator(":scope > li:not(.quota-row) .row-body").evaluateAll((rows) => rows.map((row) => row.getAttribute("aria-label")));
      check(JSON.stringify(plain) === JSON.stringify(["Cursor · 계정 없음", "모델 3개 켜짐 · 연결 끊김: 물레방아"]), "the quota list's last rows read " + JSON.stringify(plain));
      const insets = await list.evaluate((element) => {
        const box = (body) => {
          const rect = body.getBoundingClientRect();
          return [Math.round(rect.left), Math.round(rect.right), Math.round(rect.height)];
        };
        const service = box(element.querySelector(":scope > .quota-row .row-body"));
        return [...element.querySelectorAll(":scope > li:not(.quota-row) .row-body")].map((body) => {
          const [left, right, height] = box(body);
          return { left, right, height, service };
        });
      });
      for (const row of insets) check(row.left === row.service[0] && row.right === row.service[1], "a last row is inset " + row.left + "-" + row.right + " px, the service rows " + row.service[0] + "-" + row.service[1]);
      if (page.viewportSize().width < 900) for (const row of insets) check(row.height >= HIT, "a last row is " + row.height + " px tall on a phone");
      await list.locator("summary").first().click();
      const accounts = await list.getByTestId("account").evaluateAll((rows) => rows.filter((row) => row.checkVisibility()).map((row) => ({ name: row.getAttribute("aria-label"), bar: Boolean(row.querySelector(".meter")), word: row.querySelector(".sub .warn-mark")?.textContent ?? null, colour: row.querySelector(".sub .warn-mark") ? getComputedStyle(row.querySelector(".sub .warn-mark")).color : null })));
      // The service row's percent, never "left": one convention in the panel.
      check(accounts.length === 2 && /^계정 1 · \d+% · 시간당 \+\d+% · \d+(분|시간|일) 후 초기화(?: · 주의)?$/.test(accounts[0].name), "Claude's live account reads " + accounts[0].name);
      check(!accounts[0].name.includes("남음"), "the account still reads what is left: " + accounts[0].name);
      // OCX cannot read this one, so it says only that: no rate, no reset and no bar, in red.
      check(accounts[1].name === "계정 2 · 다시 로그인 필요" && accounts[1].word === "다시 로그인 필요" && accounts[1].colour === "rgb(255, 59, 48)" && !accounts[1].bar, "the account to sign in again reads " + JSON.stringify(accounts[1]));
      // A paused account keeps its reset, drops its rate and its bar stays only about the window.
      await list.locator("summary").nth(2).click();
      const paused = await list.getByTestId("account").evaluateAll((rows) => rows.filter((row) => row.checkVisibility()).map((row) => ({ name: row.getAttribute("aria-label"), rate: row.textContent.includes("시간당") })));
      const pausedRow = paused.find((row) => row.name.includes("일시 중지"));
      check(pausedRow && /^계정 \d · 일시 중지 · \d+(분|시간|일) 후 초기화$/.test(pausedRow.name) && !pausedRow.rate, "the paused account reads " + JSON.stringify(pausedRow));
      return names.join(" | ") + "; " + plain.join(" | ") + "; Claude: " + accounts.map((row) => row.name).join(" | ") + "; " + pausedRow.name;
    });
    await step("주의 follows the rule over the accounts that are not paused, resets read hours under a day and days over, no rate means no rate part", async () => {
      const rows = await page.getByRole("list", { name: "쿼터", exact: true }).locator(":scope > .quota-row").evaluateAll((items) => items.map((item) => ({ name: item.querySelector("summary .title").textContent, sub: item.querySelector("summary .sub").textContent, warn: Boolean(item.querySelector("summary .warn-mark")) })));
      const scene = await page.evaluate(() => ({ at: Date.now() / 1000, quota: window.__linaScene.quota.quota }));
      const main = (account) => account.windows.find((w) => w.key === account.mainWindow);
      for (const [index, service] of scene.quota.entries()) {
        const live = service.accounts.filter((account) => !account.paused && main(account));
        const reaches = live.some((account) => main(account).ratePerHour !== null && main(account).percent + (main(account).ratePerHour * (main(account).resetAt - scene.at)) / 3600 >= 100);
        check(reaches === rows[index].warn, rows[index].name + " shows 주의=" + rows[index].warn + " but its rate reaches 100% before reset=" + reaches);
        const reset = Math.min(...live.map((account) => main(account).resetAt)) - scene.at;
        const word = rows[index].sub.split(" · ").at(-1);
        check(reset < 86400 ? /^\d+시간 후 초기화$/.test(word) : /^\d+일 후 초기화$/.test(word), rows[index].name + " resets in " + Math.round(reset) + " s but reads " + word);
        check(!/ · {2}| · $|^ · | ·  · /.test(rows[index].sub) && rows[index].sub.split(" · ").every(Boolean), rows[index].name + " has a gap: " + rows[index].sub);
        if (service.ratePerHour === null) check(!rows[index].sub.includes("시간당"), rows[index].name + " has no rate but reads " + rows[index].sub);
      }
      return rows.map((row) => row.name + ": " + row.sub + (row.warn ? " · 주의" : "")).join(" | ");
    });
    await step("read usage for today, then switch to 7 days and 30 days", async () => {
      const panel = page.getByTestId("section-usage");
      const total = async () => (await panel.getByTestId("usage-total").innerText()).trim();
      const rows = async (name) => (await panel.getByRole("list", { name }).locator(".usage-row").allInnerTexts()).map((text) => text.trim());
      // 기기별 names the machines exactly as the 기기 panel above it does: one machine, one name on the screen.
      const machinesAbove = (await page.getByRole("list", { name: "기기", exact: true }).locator(".row-body .title").allInnerTexts()).map((text) => text.trim());
      check(JSON.stringify(await rows("기기별")) === JSON.stringify(["모래톱 · $2.05 · 토큰 7,000", "솔방울 · $1.01 · 토큰 3,800", "물레방아 · $0.36 · 토큰 1,680"]), "today's machines read " + JSON.stringify(await rows("기기별")));
      check((await rows("기기별")).every((row) => machinesAbove.includes(row.split(" · ")[0])), "기기별 names a machine the 기기 panel does not: " + machinesAbove.join(", "));
      check((await total()) === "$3.42 · 토큰 1.2만", "today's total reads " + (await total()));
      check(JSON.stringify(await rows("모델별")) === JSON.stringify(["haru · $1.85 · 토큰 6,200", "saeol · $1.12 · 토큰 4,200", "moru · $0.45 · 토큰 2,080"]), "today's models read " + JSON.stringify(await rows("모델별")));
      await panel.getByRole("button", { name: "7일" }).click();
      check((await panel.getByRole("button", { name: "7일" }).getAttribute("aria-pressed")) === "true", "7일 is not pressed");
      check((await total()) === "$18.40 · 토큰 8.6만", "7 days' total reads " + (await total()));
      check(JSON.stringify(await rows("기기별")) === JSON.stringify(["모래톱 · $11.20 · 토큰 4.9만", "솔방울 · $5.40 · 토큰 2.6만", "물레방아 · $1.80 · 토큰 1.1만"]), "7 days' machines read " + JSON.stringify(await rows("기기별")));
      await panel.getByRole("button", { name: "30일" }).click();
      check((await total()) === "$63.10 · 토큰 42만", "30 days' total reads " + (await total()));
      check(JSON.stringify(await rows("모델별")) === JSON.stringify(["haru · $34.20 · 토큰 19만", "saeol · $19.90 · 토큰 14.8만", "moru · $9.00 · 토큰 8.2만"]), "30 days' models read " + JSON.stringify(await rows("모델별")));
      await panel.getByRole("button", { name: "오늘" }).click();
      check((await total()) === "$3.42 · 토큰 1.2만", "today's total after switching back reads " + (await total()));
      // Phone rules (features/phone.md): each range control is a 44 pt tap target and no line is under 13 px.
      let phone = "";
      if (page.viewportSize().width < 900) {
        const heights = await panel.locator(".usage-range .choice").evaluateAll((buttons) => buttons.map((button) => button.getBoundingClientRect().height));
        check(heights.every((height) => height >= HIT), "range controls are " + heights.map(Math.round).join(", ") + " px tall on a phone");
        const sizes = await panel.locator(".usage-head, .usage-total, .usage-row .title").evaluateAll((items) => items.map((item) => parseFloat(getComputedStyle(item).fontSize)));
        check(sizes.every((size) => size >= MIN_TEXT), "usage text draws at " + sizes.join(", ") + " px on a phone");
        phone = "; controls " + Math.round(Math.min(...heights)) + " px, text " + Math.min(...sizes) + " px";
      }
      return "오늘 $3.42 · 토큰 1.2만; 7일 $18.40 · 토큰 8.6만; 30일 $63.10 · 토큰 42만" + phone;
    });
    await step("read the checks", async () => {
      const list = page.getByRole("list", { name: "점검" });
      const rows = await list.locator(".status-check-row").evaluateAll((items) =>
        items.map((item) => ({
          text: item.querySelector(".title").textContent,
          state: item.querySelector(".check-state").textContent,
          time: item.querySelector(".time").textContent,
          colour: getComputedStyle(item.querySelector(".check-state")).color,
          checkRow: item.classList.contains("check-row"),
          trail: item.querySelector(".trail").getBoundingClientRect().right,
        })),
      );
      check(rows.length === 2, "expected 2 open checks, got " + rows.length);
      check(rows[0]?.text === "백업 회선 · 응답 없음" && rows[0].state === "실패" && rows[0].time === "12분 전" && rows[0].colour === "rgb(255, 59, 48)", "first open check " + JSON.stringify(rows[0]));
      check(rows[1]?.text === "대기 봇 · 연결 끊김" && rows[1].state === "갱신 지연" && rows[1].time === "3시간 전" && rows[1].colour === "rgb(255, 149, 0)", "second open check " + JSON.stringify(rows[1]));
      for (const row of rows) check(!row.checkRow, row.text + " carries the to-do row's check-row class");
      // The same row layout as 기기: the trail (state word over time) ends at the row's right edge, not after the title.
      const machineEdge = await page.getByRole("list", { name: "기기", exact: true }).locator(".machine-row .trail").first().evaluate((item) => item.getBoundingClientRect().right);
      for (const row of rows) check(Math.abs(row.trail - machineEdge) <= 2, row.text + " has its trail at " + Math.round(row.trail) + " px, the 기기 rows' at " + Math.round(machineEdge) + " px");
      const folded = (await list.locator(".status-check-fold").innerText()).trim();
      check(folded === "정상 3", "the passing checks read " + folded);
      return rows.map((row) => row.text + " / " + row.state + " / " + row.time).join(" | ") + "; " + folded + "; trail " + Math.round(rows[0].trail) + " px, 기기 " + Math.round(machineEdge) + " px";
    });
    // 전원 (lina-app#82): read only, one card when the core serves the power section.
    const power = async () => {
      const card = page.getByTestId("section-power");
      return {
        head: (await card.getByTestId("power-head").innerText()).trim(),
        headColour: await card.getByTestId("power-head").evaluate((item) => getComputedStyle(item).color),
        stations: await card.getByTestId("power-station").evaluateAll((items) =>
          items.map((item) => ({ label: item.querySelector(".row-body").getAttribute("aria-label"), stale: item.classList.contains("is-stale"), opacity: Number(getComputedStyle(item.querySelector(".sub")).opacity) })),
        ),
        hub: await card.getByTestId("power-hub").evaluate((item) => ({ label: item.querySelector(".row-body").getAttribute("aria-label"), stale: item.classList.contains("is-stale") })),
        controls: await card.locator("button, input, select, textarea, a").count(),
      };
    };
    await step("read the power card", async () => {
      check((await page.getByTestId("section-power").count()) === 1, "expected one power card");
      const read = await power();
      check(read.head === "갱신 방금", "the card's head reads " + read.head);
      const labels = read.stations.map((station) => station.label);
      check(
        labels.join(" | ") === "큰 축전지 · 87% · 입력 0W · 출력 64W · 41°C · 배터리 사용 · 3시간 후 방전 | 작은 축전지 · 100% · 입력 12W · 출력 4W · 30°C · 완충 · 20분 전 | 보조 충전기 · 연결 끊김",
        "stations read " + labels.join(" | "),
      );
      check(read.stations.map((station) => station.stale).join() === "false,true,false", "stale rows " + JSON.stringify(read.stations));
      check(read.stations[1].opacity < 1 && read.stations[0].opacity === 1, "the stale row is not dimmed: " + JSON.stringify(read.stations));
      check(read.hub.label === "허브 · 벽 전원 끊김 · 배터리 95% · 핫스팟" && !read.hub.stale, "the hub line " + JSON.stringify(read.hub));
      const alerts = page.getByTestId("power-alerts");
      const alertLine = [(await alerts.innerText()).trim(), await alerts.evaluate((item) => getComputedStyle(item).color)];
      check(alertLine.join("=") === "경고: 정전 · 큰 축전지 온도=rgb(255, 59, 48)", "the alert line " + alertLine.join("="));
      check(read.controls === 0, "the power card has " + read.controls + " controls");
      let phone = "";
      if (page.viewportSize().width < 900) {
        const card = page.getByTestId("section-power");
        const sizes = await card.locator(".title, .sub, .trail, .power-head, .power-alerts").evaluateAll((items) => items.map((item) => parseFloat(getComputedStyle(item).fontSize)));
        check(sizes.every((size) => size >= MIN_TEXT), "power text draws at " + sizes.join(", ") + " px on a phone");
        const overflow = await card.evaluate((item) => [...item.querySelectorAll("*")].filter((child) => child.getBoundingClientRect().right > window.innerWidth + 1).length);
        check(overflow === 0, overflow + " parts of the power card run past the window");
        phone = "; text " + Math.min(...sizes) + " px, nothing past " + page.viewportSize().width + " px";
      }
      return read.head + "; " + labels.join(" | ") + "; " + read.hub.label + "; " + alertLine[0] + phone;
    });
    await step("a stopped watch dims every row with its age", async () => {
      await openApp(page, "#/status", "&power=stopped");
      const read = await power();
      check(read.head === "감시 끊김 · 25분 전" && read.headColour === "rgb(255, 149, 0)", "the head reads " + read.head + " in " + read.headColour);
      check(read.stations.every((station) => station.stale && station.opacity < 1), "rows not dimmed: " + JSON.stringify(read.stations));
      const labels = read.stations.map((station) => station.label);
      check(labels[0].startsWith("큰 축전지 · 87% · ") && labels[0].endsWith(" · 25분 전") && labels[1].endsWith(" · 45분 전") && labels[2].endsWith(" · 33분 전"), "stations read " + labels.join(" | "));
      check(read.hub.stale, "the hub line is not dimmed");
      return read.head + "; " + labels.join(" | ");
    });
    await step("no power section, no card", async () => {
      await openApp(page, "#/status", "&power=none");
      await page.getByTestId("screen-status").waitFor();
      const cards = await page.getByTestId("section-power").count();
      check(cards === 0, "expected no power card, got " + cards);
      check((await page.getByRole("list", { name: "기기", exact: true }).locator(".machine-row").count()) === 4, "the machines did not draw");
      // The screenshot after the last step is the default scene's.
      await openApp(page, "#/status");
      await page.getByTestId("section-power").waitFor();
      return "no card; machines 4";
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

    await step("open 설정 from its line right under the machines line", async () => {
      // 상태's sidebar on a wide window; on a phone 상태 opens on the machines with 설정 under them.
      await openApp(page, "#/status");
      if (wide) {
        const order = await page.getByTestId("sidebar").locator("li[data-testid^=nav-]").evaluateAll((items) => items.map((item) => item.dataset.testid));
        check(order.join(",") === "nav-status,nav-settings", "상태's sidebar is " + order.join(", "));
      }
      await page.getByTestId("nav-settings").getByRole("link").click();
      await settled(page);
      await page.getByTestId("screen-settings").waitFor();
      check((await title(page)) === "설정", "the screen is titled " + (await title(page)));
      return (wide ? "nav-status > nav-settings" : "설정 under the machines") + "; " + (await title(page));
    });
    await step("read the groups: warnings, 기본값, 실행기, 배정 규칙, 기기, 모델, 기록, and no revision drawn", async () => {
      const groups = await page.getByTestId("screen-settings").evaluate((element) => [...element.children].map((child) => child.dataset.testid).filter(Boolean));
      check(JSON.stringify(groups) === JSON.stringify(["settings-warnings", "settings-defaults", "settings-runners", "settings-rules", "settings-devices", "settings-models", "settings-history"]), "groups " + groups.join(", "));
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
      check(JSON.stringify(work) === JSON.stringify(["모래톱 / 입찰 2 · 지정 2", "솔방울 / 입찰 1 · 지정 1"]) && JSON.stringify(files) === JSON.stringify(["징검돌 / 지정 1"]), "machines " + JSON.stringify([work, files]));
      check(JSON.stringify(mine) === JSON.stringify(["나침반 / 상태만 봅니다"]), "my devices " + JSON.stringify(mine));
      check((await page.getByTestId("devices-mine").locator("a, button, [role=switch]").count()) === 0, "a person's device has a control");
      const models = (await page.getByTestId("settings-models").innerText()).replace(/\s+/g, " ");
      check(models.includes("켜진 모델 3개") && !models.includes("앱에서는 모델을 켜고 끌 수 없음"), "models " + models);
      const history = await page.getByTestId("history-row").locator(".title").allInnerTexts();
      check(history.length === 3 && / · 바깥 편집 · 모래톱 입찰 2 외 1개$/.test(history[0]) && / · 앱 · model-c 모델 model-c$/.test(history[1]) && / · CLI · 모래톱 추가 외 9개$/.test(history[2]) && history.every((line) => /^\d\d-\d\d \d\d:\d\d · /.test(line)), "history " + JSON.stringify(history));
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
      await picker.getByRole("radio", { name: names[0] }).click();
      check((await picker.getByRole("radio", { name: names[0] }).getAttribute("aria-checked")) === "true", "model-a is not checked");
      await until(async () => (await latest()).worker.runners.codex.model, (model) => model === "anthropic/model-a:medium", "codex's model in the settings copy");
      await toSettings();
      const runners = await until(() => rows("settings-runners"), (list) => list[1] === "model-a / 보통", "codex's row");
      return services.join(", ") + ": " + names.join(" | ") + "; chose model-a, codex reads " + runners[1];
    });
    await step("a stepper and a machine's switches save each change", async () => {
      await page.getByRole("link", { name: "모래톱 · 입찰 2 · 지정 2" }).click();
      await settled(page);
      const machine = page.getByTestId("setting-page");
      await machine.getByRole("button", { name: "동시 작업 (입찰) 늘리기" }).click();
      check((await machine.getByTestId("stepper-value").first().innerText()).trim() === "3", "the bid cap does not read 3");
      await until(async () => (await latest()).devices.workers["모래톱"].cap, (cap) => cap === 3, "모래톱's cap in the settings copy");
      await machine.getByRole("switch", { name: "빠른 기기" }).click();
      await until(async () => (await latest()).devices.workers["모래톱"].fast, (fast) => fast === undefined, "모래톱's 빠른 기기 in the settings copy");
      check((await machine.getByRole("switch", { name: "빠른 기기" }).getAttribute("aria-checked")) === "false", "빠른 기기 is still on");
      await toSettings();
      const work = await until(() => rows("devices-work"), (list) => list[0] === "모래톱 / 입찰 3 · 지정 2", "모래톱's row");
      return "cap 3, 빠른 기기 off; " + work[0];
    });
    await step("편집 moves and deletes a rule, 규칙 추가 adds one last; edit mode lasts until 완료", async () => {
      const edit = page.getByTestId("screen-settings").getByTestId("rules-edit");
      const editState = async () => [(await edit.innerText()).trim(), await edit.getAttribute("aria-pressed")].join(" ");
      check((await editState()) === "편집 false", "the rules' button reads " + (await editState()));
      await edit.click();
      check((await editState()) === "완료 true", "편집 did not turn into 완료: " + (await editState()));
      await page.getByRole("button", { name: "문서 → model-c 아래로" }).click();
      await until(rules, (list) => list[0] === "급함 · S → model-d" && list[1] === "문서 → model-c", "the rules after moving docs down");
      await page.getByRole("button", { name: "급함 · S → model-d 삭제" }).click();
      await until(rules, (list) => JSON.stringify(list) === JSON.stringify(["문서 → model-c", "그 외 → model-a"]), "the rules after deleting quick");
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
      const work = await until(() => rows("devices-work"), (list) => list[1] === "솔방울 / 입찰 2 · 지정 2", "솔방울's row after the other device's write");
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
      const work = await until(() => rows("devices-work"), (items) => items[1] === "솔방울 / 입찰 2 · 지정 2", "솔방울's row after the other device's write");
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
        [{ worker: { runners: { gem: null } } }, "실행기 삭제"],
      ]) {
        const written = await elsewhere(patch);
        check(written.ok, "the other device's write was refused: " + JSON.stringify(written));
        lines.push(await until(firstHistory, (row) => row.endsWith(" · 앱 · " + wanted), "the first history row after " + wanted));
      }
      const list = await rules();
      check(list[0] === "문서 → model-d", "the rules read " + JSON.stringify(list));
      const work = await rows("devices-work");
      check(work.some((row) => row.startsWith("build-a")) && !work.some((row) => row.startsWith("솔방울")), "기기 (작업) " + JSON.stringify(work));
      return lines.map((line) => line.replace(/^.* · 앱 · /, "")).join(", ") + "; rules " + list.join(", ") + "; " + (await rev());
    });
    await step("a device that may only read: every control disabled, one grey line, nothing sent", async () => {
      await openApp(page, "#/settings", "&settings=readonly");
      await page.getByTestId("screen-settings").waitFor();
      check((await page.getByTestId("read-only").count()) === 0, "the read-only sentence shows");
      const controls = await page.getByTestId("screen-settings").locator("button").evaluateAll((buttons) => buttons.map((button) => button.disabled));
      check(controls.length > 0 && controls.every(Boolean), (controls.length - controls.filter(Boolean).length) + " of " + controls.length + " buttons are enabled");
      check((await page.getByTestId("rollback").count()) === 0, "한 단계 되돌리기 shows on a device that may only read");
      const pickers = await page.getByTestId("settings-defaults").locator("[data-testid=row]").evaluateAll((items) => items.map((item) => item.querySelectorAll("a, .disclosure").length));
      check(pickers.every((count) => count === 0), "기본값 rows still open a picker: " + JSON.stringify(pickers));
      const look = await toggle("모래톱 켜기").evaluate((button) => [getComputedStyle(button).opacity, getComputedStyle(button).cursor, getComputedStyle(button.querySelector(".switch")).filter]);
      check(look[0] === "0.5" && look[1] === "not-allowed" && look[2].includes("grayscale"), "a disabled switch looks " + JSON.stringify(look));
      await toggle("모래톱 켜기").click({ force: true });
      check((await writes()).length === 0, "a write was sent: " + JSON.stringify(await writes()));
      // Opened by its address, a sub-page has no enabled control either: each disabled on its own, drawn grey.
      await openApp(page, "#/settings/rule-new", "&settings=readonly");
      const form = page.getByTestId("setting-page");
      await form.locator(".rows").first().waitFor();
      const open = await form.locator("button, input").evaluateAll((items) => items.filter((item) => !item.disabled).map((item) => item.getAttribute("aria-label") ?? item.textContent));
      check(open.length === 0, "새 규칙 has enabled controls: " + JSON.stringify(open));
      const label = await form.getByRole("textbox").evaluate((input) => [input.disabled, getComputedStyle(input).opacity]);
      check(label[0] === true && label[1] === "0.5", "라벨 is " + JSON.stringify(label));
      return controls.length + " buttons disabled (" + look.join(", ") + "); no read-only sentence, no rollback, 기본값 rows open nothing; 새 규칙 by address all disabled";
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
    const scene = (pick) => page.evaluate(pick);
    const toastGone = () => page.getByTestId("toast").waitFor({ state: "detached", timeout: 8_000 }).catch(() => check(false, "the toast stayed past five seconds"));
    const wide = page.viewportSize().width >= 900;
    const headCount = async (id) => Number((await page.getByTestId("head-" + id).locator("[data-testid=count]").innerText()).trim());
    await step("a ticked 내 할 일 row stays struck and checked for the toast, then leaves", async () => {
      await openApp(page, "#/inbox");
      const mine = page.getByRole("list", { name: "내 할 일" });
      await mine.getByRole("checkbox", { name: "공지 문구 확인 완료로 표시" }).click();
      await page.waitForFunction(() => window.__linaScene.itemDetails.T3.state === "done" && !window.__linaScene.board.inbox.mine.some((row) => row.id === "T3"), null, { timeout: 3_000 }).catch(() => check(false, "the record is not done"));
      const box = mine.getByRole("checkbox", { name: "공지 문구 확인 완료됨" });
      check((await box.count()) === 1, "the ticked row left the list before its toast ended");
      check((await box.getAttribute("aria-checked")) === "true", "the held row is not checked");
      const strike = await box.locator("xpath=..").locator(".title").evaluate((title) => getComputedStyle(title).textDecorationLine);
      check(strike === "line-through", "the held row is not struck through");
      check((await headCount("mine")) === 2, "내 할 일 counts " + (await headCount("mine")) + " while the row is shown");
      if (wide) check((await sidebarCount(page, "nav-inbox")) === "7", "the sidebar counts " + (await sidebarCount(page, "nav-inbox")));
      await toastGone();
      await mine.getByRole("checkbox", { name: /^공지 문구 확인/ }).waitFor({ state: "detached", timeout: 2_000 }).catch(() => check(false, "the row stayed after the toast"));
      check((await headCount("mine")) === 1, "내 할 일 counts " + (await headCount("mine")) + " after the row left");
      if (wide) check((await sidebarCount(page, "nav-inbox")) === "6", "the sidebar counts " + (await sidebarCount(page, "nav-inbox")) + " after the row left");
      return "held struck for the toast, then gone; 내 할 일 2 → 1";
    });
    await step("되돌리기 on a held row puts it back unchecked", async () => {
      await openApp(page, "#/inbox");
      const mine = page.getByRole("list", { name: "내 할 일" });
      await mine.getByRole("checkbox", { name: "저장소 접근 권한 주기 완료로 표시" }).click();
      await page.waitForFunction(() => window.__linaScene.itemDetails.T9.state === "done", null, { timeout: 3_000 }).catch(() => check(false, "the record is not done"));
      const undo = page.getByTestId("toast").getByRole("button", { name: "되돌리기" });
      const look = await undo.evaluate((button) => getComputedStyle(button).color + ", " + Math.round(button.getBoundingClientRect().height) + " px");
      if (!wide) check(Number(look.split(", ")[1].split(" ")[0]) >= 44, "the toast's 되돌리기 is " + look + " on a phone");
      await undo.click();
      await page.waitForFunction(() => window.__linaScene.itemDetails.T9.state === "planned", null, { timeout: 3_000 }).catch(() => check(false, "undo did not reopen the record"));
      await mine.getByRole("checkbox", { name: "저장소 접근 권한 주기 완료로 표시" }).waitFor({ timeout: 3_000 });
      check((await headCount("mine")) === 2, "내 할 일 counts " + (await headCount("mine")) + " after undo");
      return "back unchecked, 내 할 일 2; toast button " + look;
    });
    await step("a row hidden for its answer's toast is out of every count; undo puts it back", async () => {
      await openApp(page, "#/inbox");
      const list = page.getByRole("list", { name: "결정 필요" });
      await list.getByRole("link", { name: /배포를 금요일 오후에 할지 결정 필요/ }).click();
      const pick = page.getByRole("button", { name: "금요일 오후 · 추천" });
      await pick.waitFor({ timeout: 3_000 });
      await pick.click();
      const during = { decide: await headCount("decide"), rows: (await decisionNames(list)).length, sidebar: wide ? await sidebarCount(page, "nav-inbox") : "6" };
      check(during.decide === 3 && during.rows === 3 && during.sidebar === "6", "during the toast: " + JSON.stringify(during));
      await page.getByTestId("toast").getByRole("button", { name: "되돌리기" }).click();
      const after = { decide: await headCount("decide"), rows: (await decisionNames(list)).length, sidebar: wide ? await sidebarCount(page, "nav-inbox") : "7" };
      check(after.decide === 4 && after.rows === 4 && after.sidebar === "7", "after undo: " + JSON.stringify(after));
      return "during " + JSON.stringify(during) + ", after undo " + JSON.stringify(after);
    });
    await step("done, then 되돌리기 in the toast", async () => {
      await openApp(page, "#/goals/G2");
      const todos = page.locator(".detail").getByRole("list", { name: "할 일" });
      await todos.getByRole("checkbox", { name: "결제 실패 화면 검토 완료로 표시" }).click();
      const done = todos.getByRole("checkbox", { name: "결제 실패 화면 검토 완료됨" });
      await done.waitFor({ timeout: 1_000 });
      check((await done.getAttribute("aria-checked")) === "true", "the box is not checked");
      const strike = await done.locator("xpath=..").locator(".title").evaluate((title) => getComputedStyle(title).textDecorationLine);
      check(strike === "line-through", "the row is not struck through: " + strike);
      check((await page.getByTestId("toast").innerText()).startsWith("완료로 표시함"), "no 완료로 표시함 toast");
      await page.waitForFunction(() => window.__linaScene.itemDetails.T6.state === "done", null, { timeout: 3_000 }).catch(() => check(false, "the record is not done"));
      await page.getByTestId("toast").getByRole("button", { name: "되돌리기" }).click();
      await todos.getByRole("checkbox", { name: "결제 실패 화면 검토 완료로 표시" }).waitFor({ timeout: 3_000 });
      await page.waitForFunction(() => window.__linaScene.itemDetails.T6.state === "waiting", null, { timeout: 3_000 }).catch(() => check(false, "undo did not reopen the record"));
      return "struck, toast, record done; undo: record " + (await scene(() => window.__linaScene.itemDetails.T6.state));
    });
    await step("after the toast the to-do page offers 되돌리기", async () => {
      await openApp(page, "#/items/T3");
      const head = page.locator(".detail-head");
      await head.getByRole("checkbox", { name: "공지 문구 확인 완료로 표시" }).click();
      check((await head.getByRole("button", { name: "되돌리기" }).count()) === 0, "the page shows 되돌리기 beside the toast");
      await toastGone();
      const undo = head.getByRole("button", { name: "되돌리기" });
      await undo.waitFor({ timeout: 2_000 }).catch(() => check(false, "no 되돌리기 on the page after the toast"));
      const until = await scene(() => window.__linaScene.itemDetails.T3.ownerDone?.undoUntil - window.__linaScene.itemDetails.T3.ownerDone?.at);
      check(until === 600, "the undo window is " + until + " s");
      await undo.click();
      await head.getByRole("checkbox", { name: "공지 문구 확인 완료로 표시" }).waitFor({ timeout: 3_000 });
      const state = await scene(() => window.__linaScene.itemDetails.T3.state);
      check(state === "planned", "undo left the record " + state);
      return "되돌리기 after the toast; record " + state;
    });
    await step("a goal with open to-dos asks once, then one undo reopens all", async () => {
      await openApp(page, "#/goals/G1");
      const detail = page.locator(".detail");
      await detail.locator(".detail-head").getByRole("checkbox", { name: "릴리스 노트 정리 완료로 표시" }).click();
      const ask = (await page.getByTestId("with-open").innerText()).trim();
      check(ask.startsWith("열린 할 일 3개도 함께 완료할까요?"), "the question reads " + ask);
      check((await scene(() => window.__linaScene.itemDetails.G1.state)) === "in_progress", "asking already wrote");
      await buttonLook(page, page.getByRole("button", { name: "함께 완료" }));
      await buttonLook(page, page.getByRole("button", { name: "취소" }));
      await page.getByRole("button", { name: "함께 완료" }).click();
      await page.waitForFunction(() => ["G1", "T1", "T2", "T3"].every((id) => window.__linaScene.itemDetails[id].state === "done"), null, { timeout: 3_000 }).catch(() => check(false, "the goal and its to-dos are not all done"));
      const checked = await detail.getByRole("checkbox", { checked: true }).count();
      check(checked === 4, "checked boxes " + checked);
      await page.getByTestId("toast").getByRole("button", { name: "되돌리기" }).click();
      await page.waitForFunction(() => JSON.stringify(["G1", "T1", "T2", "T3"].map((id) => window.__linaScene.itemDetails[id].state)) === JSON.stringify(["in_progress", "in_progress", "waiting", "planned"]), null, { timeout: 3_000 }).catch(() => check(false, "undo did not reopen all"));
      return ask + " → 함께 완료 → 4 checked → 되돌리기 → all reopened";
    });
    await step("an answer with choices: the row leaves, and the answer goes after the toast", async () => {
      await openApp(page, "#/inbox");
      const list = page.getByRole("list", { name: "결정 필요" });
      await list.getByRole("link", { name: /배포를 금요일 오후에 할지 결정 필요/ }).click();
      const pick = page.getByRole("button", { name: "금요일 오후 · 추천" });
      await pick.waitFor({ timeout: 3_000 });
      await pick.click();
      check((await list.getByRole("link", { name: /배포를 금요일/ }).count()) === 0, "the row is still listed");
      check((await page.getByTestId("toast").innerText()).startsWith("답함"), "no 답함 toast");
      const early = await scene(() => window.__linaScene.itemDetails.T2.comments.filter((comment) => comment.kind === "answer").length);
      check(early === 0, "the answer was sent before the toast ended");
      await toastGone();
      await page.waitForFunction(() => window.__linaScene.itemDetails.T2.comments.some((comment) => comment.kind === "answer" && comment.text === "금요일 오후"), null, { timeout: 3_000 }).catch(() => check(false, "the answer did not reach the record"));
      check((await list.getByRole("link", { name: /배포를 금요일/ }).count()) === 0, "the row came back");
      return "row gone, answer 금요일 오후 recorded after the toast";
    });
    await step("a free-text answer and a card's question", async () => {
      await openApp(page, "#/inbox");
      const list = page.getByRole("list", { name: "결정 필요" });
      await list.getByRole("link", { name: /자주 쓰는 검색어 열 개 확인 필요/ }).click();
      // The decision opens in the frame (lina-app#142); its 보내기 is the answer's, not the comment box's.
      await page.getByRole("textbox", { name: "답 달기" }).fill("결제, 환불, 배송");
      await page.getByTestId("decision-answer").getByRole("button", { name: "보내기", exact: true }).click();
      await toastGone();
      // On a phone the frame is a sheet over the list: close it to reach the next row.
      if (!wide) await page.getByTestId("frame-close").click();
      await page.waitForFunction(() => window.__linaScene.itemDetails.T12.comments.some((comment) => comment.kind === "answer" && comment.text === "결제, 환불, 배송"), null, { timeout: 3_000 }).catch(() => check(false, "the free-text answer did not reach the record"));
      await list.getByRole("link", { name: /카드 번호를 앞 여섯 자리까지/ }).click();
      await page.getByRole("textbox", { name: "답 달기" }).fill("앞 네 자리만요");
      await page.getByTestId("decision-answer").getByRole("button", { name: "보내기", exact: true }).click();
      await toastGone();
      await page.waitForFunction(() => window.__linaScene.cardDetails["k-102"].comments.some((comment) => comment.body === "앞 네 자리만요") && window.__linaScene.inbox.questions.length === 0, null, { timeout: 3_000 }).catch(() => check(false, "the card answer did not reach the card"));
      const left = await decisionNames(list);
      check(left.length === 2, "decisions left " + left.join(" | "));
      return "T12 and the card answered; left: " + left.join(" | ");
    });
    await step("다시 시도 on a stopped card", async () => {
      await openApp(page, "#/running");
      await page.getByRole("button", { name: /다시 시도$/ }).click();
      const line = page.getByTestId("retry-requested");
      await line.waitFor({ timeout: 2_000 });
      const text = (await line.innerText()).trim();
      check(/^\S+에게 요청함$/.test(text), "the row reads " + text);
      // The board does not list a card's own runs (as the core), so the card's to-do is not known: the retry is a
      // comment on the card itself.
      await page.waitForFunction(() => window.__linaScene.cardDetails["k-103"].comments.some((comment) => comment.body === "다시 시도해 주세요."), null, { timeout: 3_000 }).catch(() => check(false, "the retry did not reach the card"));
      // The request stands past the toast while the card has not moved (lina-app#157): time itself is what is checked.
      await page.waitForTimeout(6_000);
      check(await line.isVisible(), "요청함 went while the card had not moved");
      check((await page.getByRole("button", { name: /다시 시도$/ }).count()) === 0, "다시 시도 came back while the request stands");
      return text + ", still after 6 s with no 다시 시도";
    });
  },

  async bell(page, step) {
    const bell = () => page.getByRole("button", { name: /^알림/ });
    const dialog = () => page.getByRole("dialog", { name: "알림" });
    await step("the badge is the unread count; the dialog dims read notices", async () => {
      await openApp(page, "#/inbox");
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
          for (const hash of ["#/", "#/talk", "#/status"]) {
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
      await openApp(page, "#/inbox");
      const line = await freshnessLine(page);
      check(line === "", "with the stream open the head reads " + JSON.stringify(line) + ", not nothing");
      const width = await page.getByTestId("freshness-line").evaluate((element) => element.getBoundingClientRect().width);
      check(width === 0, "the empty head word takes " + width + " px");
      return "no word, 0 px";
    });
    await step("a failed source reads 읽기 실패 and the rest still draws", async () => {
      await openApp(page, "#/inbox", "&error=quota");
      const failed = (await page.getByTestId("read-failed").innerText()).trim();
      check(failed === "읽기 실패: 쿼터", "failure reads " + failed);
      const rows = (await decisionNames(page.getByRole("list", { name: "결정 필요" }))).length;
      check(rows === 4, "the inbox drew " + rows + " decisions");
      return failed;
    });
  },

  async phone(page, step) {
    if (page.viewportSize().width >= 900) {
      await step("a wide window draws the split view, where the phone rules do not apply", async () => {
        await openApp(page, "#/inbox");
        check((await page.locator("[data-layout=wide]").count()) === 1, "no split view at " + page.viewportSize().width);
        check((await page.locator("[data-layout=phone]").count()) === 0, "the phone stack is drawn at " + page.viewportSize().width);
        return "split view";
      });
      await dividerSteps(page, step, page.viewportSize().width);
      return;
    }
    const screens = [
      ["home", "#/"],
      ["list 진행 중인 작업", "#/running"],
      ["goal detail", "#/goals/G2"],
      ["to-do detail", "#/items/T4"],
      ["card detail", "#/cards/k-101"],
      ["card with no checked lines", "#/cards/k-102"],
      ["worker run outside a card", "#/runs/r7"],
      ["card with folded comments", "#/cards/k-103"],
      ["완료 filtered to one agent", "#/done?agent=ag-1"],
      // A card whose 기록 marks link their runs (Aside run7: the marks were 102x20, lina-app#273).
      ["card with a verdict mark (&hub=round26)", "#/cards/k-480", "&hub=round26"],
      ["card with two verdict marks (&hub=round26)", "#/cards/k-481", "&hub=round26"],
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
        await openApp(page, "#/inbox");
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
        await openApp(page, "#/inbox");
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
      await openApp(page, "#/inbox", "&live=down", "연결 중");
      return phoneRules(page, "stream down @390");
    });
    await dividerSteps(page, step, 390);
    await focusSteps(page, step);
    await openApp(page, "#/inbox");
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
      check(new URL(page.url()).hash === "#/inbox", "the outside tap went through to " + new URL(page.url()).hash);
      return "closed by Escape and by a tap on the dimmed screen";
    });
    await step("a pressed row and a pressed button change at once; no tap flash, no zoom delay, no selection on rows", async () => {
      await openApp(page, "#/");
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
      // The first screen's rows are what a phone presses first (lina-app#124): its first running row.
      const first = page.getByRole("list", { name: "진행 중인 작업" }).getByRole("link").first();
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
      await page.getByTestId("talk").waitFor();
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
    if (wide) {
      await step("the split view shows the sidebar, list and detail side by side", async () => {
        await openApp(page, "#/running");
        await page.getByRole("list", { name: "진행 중인 작업" }).getByRole("link").first().click();
        await page.locator(".detail-pane .detail-title").waitFor();
        check(await page.getByRole("navigation", { name: "메뉴" }).isVisible(), "no sidebar");
        const selected = await page.locator(".list-pane [aria-current=page]").count();
        check(selected === 1, "no selected row");
        return new URL(page.url()).hash;
      });
      await step("browser back closes the detail and folds the pane; the chosen row stays highlighted", async () => {
        await page.goBack();
        await page.waitForFunction(() => location.hash === "#/running");
        check((await page.locator(".list-pane [aria-current=page]").count()) === 1, "the chosen row is no longer highlighted");
        check((await page.getByTestId("detail-pane").count()) === 0, "the empty detail pane is still drawn");
        const width = await page.locator(".list-pane").evaluate((pane) => pane.getBoundingClientRect().width);
        const room = await page.getByTestId("panes").evaluate((panes) => panes.getBoundingClientRect().width);
        check(width === room, "the list takes " + width + " of " + room + " px");
        return new URL(page.url()).hash + ", list " + width + " px wide";
      });
      return;
    }
    await step("the first screen is the lines under the pressed tab 작업, the menu one icon away in the bar", async () => {
      await openApp(page, "#/");
      check((await title(page)) === "작업", "the screen's heading is not 작업");
      // The pressed tab is the one title: no large title repeats it, and the bar leads with the menu's icon (lina-app#193).
      check((await page.locator(".large-title").count()) === 0, "a large title repeats the pressed tab");
      check((await page.getByTestId("tabs").locator("[aria-current=page]").innerText()).trim() === "작업", "the pressed tab is not 작업");
      const menu = page.locator(".navbar").getByRole("button", { name: "메뉴" });
      check((await menu.innerText()).trim() === "" && (await menu.locator("svg").count()) === 1, "메뉴 is not an icon");
      const first = page.getByRole("list", { name: "진행 중인 작업" }).getByRole("link").first();
      check(await first.isVisible(), "the first running row is not on the first screen");
      check((await page.getByTestId("sidebar").count()) === 0, "the menu is drawn on the first screen");
      const name = (await first.getAttribute("aria-label")) ?? "";
      return "작업; first row " + name;
    });
    await step("a row pushes the next screen; back names the screen it returns to; a card rises as a sheet over its list", async () => {
      await openMenu(page);
      await page.getByRole("link", { name: /^진행 중인 작업/ }).click();
      await page.waitForFunction(() => location.hash === "#/running");
      const back = (await page.getByTestId("back").innerText()).trim();
      check(back === "작업", "back reads " + back);
      await page.getByRole("list", { name: "진행 중인 작업" }).getByRole("link").first().click();
      await page.getByTestId("detail-frame").getByTestId("screen-card").waitFor();
      // The detail is the one frame, a sheet over the list (lina-app#142): the list keeps its title and its back.
      const frame = await page.getByTestId("detail-frame").getAttribute("data-frame");
      check(frame === "sheet", "the card opens in " + frame);
      // The work list has one name, 작업, on its header and on the back that returns to it (lina-app#148).
      check((await title(page)) === "작업", "the list under the sheet reads " + (await title(page)));
      const back2 = (await page.getByTestId("back").innerText()).trim();
      check(back2 === "작업", "back over the sheet reads " + back2);
      return "작업 → 진행 중인 작업 → card sheet";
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
      await page.waitForFunction(() => location.hash === "#/running", null, { timeout: 2000 }).catch(() => {});
      const hash = new URL(page.url()).hash;
      check(hash === "#/running", "a tap at y " + y + " landed on " + JSON.stringify(hit) + " and left " + hash);
      check((await page.getByTestId("detail-frame").count()) === 0, "the sheet is still drawn after the tap");
      // The card again, so browser back below returns to the list as before.
      await page.getByRole("list", { name: "진행 중인 작업" }).getByRole("link").first().click();
      await page.getByTestId("detail-frame").getByTestId("screen-card").waitFor();
      return "tap at y " + y + " (strip " + top + "-" + sheet.y + ") on " + JSON.stringify(hit) + " closed the sheet";
    });
    await step("the browser back button restores the screen and its scroll", async () => {
      await page.goBack();
      await page.waitForFunction(() => location.hash === "#/running");
      check((await title(page)) === "작업", "back did not restore the list");
      // A short window, so the home has something to scroll.
      await page.setViewportSize({ width: 390, height: 480 });
      await openApp(page, "#/");
      await page.evaluate(() => document.querySelector(".phone-main").scrollTo(0, 120));
      const before = await page.evaluate(() => document.querySelector(".phone-main").scrollTop);
      check(before === 120, "the home scrolled to " + before + ", not 120");
      // 완료 is in the menu sheet, over the home, so choosing it scrolls the home not at all.
      await openMenu(page);
      await page.getByRole("link", { name: /^완료/ }).click();
      await page.waitForFunction(() => location.hash === "#/done");
      await page.goBack();
      await page.waitForFunction(() => location.hash === "#/");
      const after = await page.evaluate(() => document.querySelector(".phone-main").scrollTop);
      check(after === before, "scroll " + after + " after back, " + before + " before");
      await page.setViewportSize({ width: 390, height: 844 });
      return "scroll kept at " + after;
    });
    await step("a push slides in from the right, a pop slides out, and back draws no frame without its scroll", async () => {
      await page.setViewportSize({ width: 390, height: 480 });
      await openApp(page, "#/");
      await page.evaluate(() => document.querySelector(".phone-main").scrollTo(0, 120));
      check((await page.evaluate(() => document.querySelector(".phone-main").scrollTop)) === 120, "the home does not scroll to 120");
      await page.evaluate(() => {
        window.__nav = [];
        window.__frames = [];
        new MutationObserver(() => window.__nav.push(document.documentElement.dataset.nav ?? "")).observe(document.documentElement, { attributes: true, attributeFilter: ["data-nav"] });
        const frame = () => {
          const main = document.querySelector(".phone-main");
          window.__frames.push({ hash: location.hash, title: document.querySelector("[data-testid=screen-title]")?.textContent ?? "", scroll: main ? main.scrollTop : -1, rows: main ? main.querySelectorAll("a").length : 0 });
          requestAnimationFrame(frame);
        };
        requestAnimationFrame(frame);
      });
      await openMenu(page);
      await page.getByRole("link", { name: /^완료/ }).click();
      await page.waitForFunction(() => location.hash === "#/done" && !document.documentElement.dataset.nav);
      await page.getByTestId("back").click();
      await page.waitForFunction(() => location.hash === "#/" && !document.documentElement.dataset.nav);
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      const { nav, frames } = await page.evaluate(() => ({ nav: window.__nav, frames: window.__frames }));
      check(nav.includes("push") && nav.includes("pop"), "the stack set " + JSON.stringify(nav) + ", not a push and a pop");
      const menu = frames.filter((frame, index) => frame.title === "작업" && frames.slice(0, index).some((seen) => seen.hash === "#/done"));
      check(menu.length > 0, "no frame of the home after back");
      const off = menu.filter((frame) => frame.scroll !== 120 || frame.rows === 0);
      check(off.length === 0, off.length + " frame(s) of the home after back without its scroll or rows: " + JSON.stringify(off[0]));
      await page.setViewportSize({ width: 390, height: 844 });
      return "directions " + nav.filter(Boolean).join(", ") + "; " + menu.length + " home frames after back, all at scroll 120";
    });
    await step("under reduced motion the screens swap at once", async () => {
      await page.emulateMedia({ reducedMotion: "reduce" });
      await openApp(page, "#/");
      await page.evaluate(() => {
        window.__nav = [];
        new MutationObserver(() => window.__nav.push(document.documentElement.dataset.nav ?? "")).observe(document.documentElement, { attributes: true, attributeFilter: ["data-nav"] });
      });
      await openMenu(page);
      await page.getByRole("link", { name: /^목표/ }).click();
      await page.waitForFunction(() => location.hash === "#/goals");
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
          await openMenu(touchPage);
          await touchPage.getByRole("link", { name: /^진행 중인 작업/ }).click();
          // A person swipes once the push has slid in.
          await touchPage.waitForFunction(() => location.hash === "#/running" && !document.documentElement.dataset.nav);
          await swipe(touchPage, { x: 6, y: 400 }, { x: 200, y: 410 });
          await touchPage.waitForFunction(() => location.hash === "#/", null, { timeout: 5_000 }).catch(() => null);
          results.push(["installed, edge to the right", new URL(touchPage.url()).hash, "#/"]);
          await touchPage.close();
        })();
        results.push(["installed, from the middle", await tryIt(app, "#/running", { x: 120, y: 400 }, { x: 320, y: 410 }), "#/running"]);
        results.push(["installed, mostly vertical", await tryIt(app, "#/running", { x: 6, y: 300 }, { x: 60, y: 600 }), "#/running"]);
        results.push(["installed, short", await tryIt(app, "#/running", { x: 6, y: 400 }, { x: 50, y: 400 }), "#/running"]);
        results.push(["installed, on the first screen", await tryIt(app, "#/", { x: 6, y: 400 }, { x: 200, y: 400 }), "#/"]);
        results.push(["browser tab, edge to the right", await tryIt(tab, "#/running", { x: 6, y: 400 }, { x: 200, y: 410 }), "#/running"]);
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
      await openApp(page, "#/running", "&live=down", "연결 중");
      await notch();
      const back = await page.getByTestId("back").evaluate((element) => element.getBoundingClientRect().top);
      const bar = await page.locator(".bottombar").evaluate((element) => {
        const line = element.querySelector("[data-testid=freshness]").getBoundingClientRect();
        return { viewport: innerHeight, lineBottom: line.bottom };
      });
      check(back >= 47, "the back control starts at " + back + " px, under a 47 px status bar");
      check(bar.lineBottom <= bar.viewport - 34, "the freshness line ends at " + bar.lineBottom + " px, under the home indicator");
      // All well: no strip at all (lina-app#187); the screen's own bottom padding keeps its end above the indicator.
      await openApp(page, "#/running");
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
      await openApp(page, "#/inbox");
      await markPage(page);
      const go = async (name) => {
        if (!wide && new URL(page.url()).hash !== "#/") {
          await page.getByTestId("back").click();
          await settled(page);
        }
        await openMenu(page);
        await page.getByRole("link", { name }).first().click();
        await settled(page);
      };
      await go(/^진행 중인 작업/);
      await go(/^목표/);
      await go(/^마감일/);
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
    await step("the agent's reply arrives through the stream, without a reload", async () => {
      await openApp(page, "#/items/T4");
      await markPage(page);
      const replies = await page.getByTestId("reply").count();
      const field = page.getByRole("textbox", { name: "댓글 달기" });
      await field.fill("폭도 봐 주세요");
      await page.getByTestId("comments").getByRole("button", { name: "보내기" }).click();
      const sent = Date.now();
      await page.waitForFunction((count) => document.querySelectorAll("[data-testid=reply]").length > count, replies, { timeout: 10_000 });
      check(await notReloaded(page), "the page reloaded");
      return "reply drawn " + ((Date.now() - sent) / 1000).toFixed(1) + " s after 보내기 (the agent answers after 5 s)";
    });
    await step("a drop the reconnect mends within the settle time never says 갱신 지연; the reconnect resumes from its cursor and draws what another device did meanwhile, the open row, the selection and the scroll kept", async () => {
      // Wide: a to-do is selected, its detail open beside the list. Phone: a short window, so the list scrolls.
      const size = page.viewportSize();
      if (!wide) await page.setViewportSize({ width: size.width, height: 480 });
      await openApp(page, wide ? "#/items/T3" : "#/inbox", "&live=drop");
      await recordFreshness(page);
      await markPage(page);
      // The decision opens in the frame (lina-app#142) and its row is the selected one.
      const row = page.getByRole("link", { name: /배포를 금요일 오후에 할지 결정 필요/ });
      await row.click();
      await page.getByTestId("detail-frame").getByTestId("decision").waitFor();
      check((await row.getAttribute("aria-current")) === "page", "the decision row is not the selected one");
      const kept = async () =>
        page.evaluate(() => ({
          selected: document.querySelector(".list-pane [aria-current=page]")?.textContent?.trim() ?? null,
          detail: document.querySelector(".detail-pane .detail-title")?.textContent?.trim() ?? null,
          scroll: document.querySelector(".phone-main")?.scrollTop ?? null,
        }));
      if (!wide) await page.evaluate(() => document.querySelector(".phone-main").scrollTo(0, 40));
      const before = await kept();
      if (wide) check(before.selected && before.detail, "no selected row with its detail: " + JSON.stringify(before));
      else check(before.scroll > 0, "the list did not scroll");
      check((await page.getByTestId("bell").getAttribute("aria-label")) === "알림 5", "the bell does not read 알림 5 before the drop");
      await page.getByRole("button", { name: "알림 4" }).waitFor({ timeout: 10_000 });
      const words = await page.evaluate(() => window.__linaWords);
      check(words.every((word) => word === ""), "the line showed a word during the drop: " + JSON.stringify(words));
      const { connections } = await stream(page);
      check(connections.length === 2, "the stream had " + connections.length + " connections");
      check(connections[1].since !== null && connections[1].first === "missed" && connections[1].missed === 1, "the reconnect was " + JSON.stringify(connections[1]));
      check((await row.getAttribute("aria-current")) === "page" && (await page.getByTestId("detail-frame").getByTestId("decision").count()) === 1, "the open decision closed");
      const after = await kept();
      check(JSON.stringify(after) === JSON.stringify(before), "the screen moved: " + JSON.stringify(before) + " -> " + JSON.stringify(after));
      check(await notReloaded(page), "the page reloaded");
      await page.setViewportSize(size);
      return "no word throughout " + JSON.stringify(words) + ", reconnect " + JSON.stringify(connections[1]) + ", 알림 5 → 알림 4, row open, kept " + JSON.stringify(after);
    });
    await step("a resync reads the snapshot once", async () => {
      await openApp(page, "#/inbox", "&live=resync");
      await markPage(page);
      const before = (await stream(page)).reads;
      await page.waitForFunction((count) => window.__linaStream.reads > count, before, { timeout: 5_000 });
      await page.waitForTimeout(1_500);
      const after = (await stream(page)).reads;
      const { connections } = await stream(page);
      // One refresh reads each of the 5 list routes once, and a detail only while a screen shows it (lina-app#100):
      // 수신함 shows none, so a resync reads exactly the 5 lists (lina-app#118, #172).
      const once = 5;
      check(after - before === once, "the resync read " + (after - before) + " route(s), one refresh is " + once);
      check(connections.length === 1, "the resync opened another connection");
      check(await notReloaded(page), "the page reloaded");
      return (after - before) + " reads (one refresh), still 1 connection";
    });
    await step("a core restarted with a new session token: the page reads the token once, resumes from its cursor and draws what it missed, without a reload or a stored token, and the line never shows a word", async () => {
      await openApp(page, "#/inbox", "&live=token");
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
      await openApp(page, "#/inbox", "&live=down", "연결 중");
      await recordFreshness(page);
      const rows = (await decisionNames(page.getByRole("list", { name: "결정 필요" }))).length;
      check(rows === 4, "the inbox drew " + rows + " decisions");
      await page.waitForTimeout(5_000);
      const { connections } = await stream(page);
      check(connections.length >= 2 && connections.length <= 5, connections.length + " tries in 5 s");
      check(connections.every((connection) => !connection.open), "a connection opened");
      const words = await page.evaluate(() => window.__linaWords);
      check(words.every((word) => word === "연결 중"), "the line left 연결 중 before the stream was ever open: " + JSON.stringify(words));
      return (await freshnessLine(page)) + ", " + connections.length + " tries in 5 s, 결정 필요 " + rows;
    });
  },

  "work-cards": async (page, step) => {
    const wide = page.viewportSize().width >= 900;
    const home = () => page.getByTestId("screen-running");
    const rowsOf = (label) => home().getByRole("list", { name: label, exact: true }).locator(":scope > li > a");
    await step("open the home: the first screen at both widths", async () => {
      await openApp(page, "#/");
      await home().waitFor();
      return (await title(page)) + " at " + new URL(page.url()).hash;
    });
    await step("the home order: one decisions line, review, running, the owner's to-dos (their first three), stopped, planned, then 완료", async () => {
      // The waiting card waits on review, so 대기 does not repeat it; r7 and r8 are worker runs, no row (lina-app#141).
      const lists = await home().locator("ul.rows").evaluateAll((all) => all.map((list) => list.getAttribute("aria-label")));
      check(JSON.stringify(lists) === JSON.stringify(["수신함", "검토 필요", "진행 중인 작업", "내 할 일", "중단됨", "예정", "완료"]), "the home lists " + JSON.stringify(lists));
      // Two to-dos: the head counts both and both rows read without a tap, with no fold (lina-app#152).
      const head = (await page.getByTestId("head-mine").innerText()).replace(/\s+/g, " ").trim();
      const own = { review: await rowsOf("검토 필요").count(), mine: await rowsOf("내 할 일").count(), folds: await home().locator(".more-row").count() };
      check(head === "내 할 일 2", "the 내 할 일 head reads " + head);
      check(own.review === 1 && own.mine === 2 && own.folds === 0, "the home's own groups hold " + JSON.stringify(own));
      const decisions = (await page.getByTestId("home-decisions").getByRole("link").getAttribute("aria-label")) ?? "";
      check(decisions === "결정 필요 4", "the decisions line reads " + decisions);
      const first = (await rowsOf("중단됨").first().getAttribute("aria-label")) ?? "";
      check(first.endsWith("중단됨 · 응답 없음"), "the first stopped card is " + first);
      const reason = (await rowsOf("중단됨").first().locator(".state").innerText()).trim();
      check(reason === "중단됨 · 응답 없음", "the stopped card's state reads " + reason);
      return lists.join(" → ") + "; " + decisions + "; first " + first;
    });
    await step("a queued run no machine can take reads 기기 없음, and one a machine can take reads 대기열 (lina-app#355)", async () => {
      const state = async (id) => (await home().locator(`a[href="#/cards/${id}"] [data-testid=state]`).innerText()).trim();
      const before = { none: await state("k-109"), queued: await state("k-110") };
      check(before.none === "기기 없음" && before.queued === "대기열", "the rows read " + JSON.stringify(before));
      await page.reload();
      await home().waitFor();
      const after = { none: await state("k-109"), queued: await state("k-110") };
      check(JSON.stringify(after) === JSON.stringify(before), "after reload " + JSON.stringify(after));
      await openApp(page, "#/cards/k-109");
      const head = (await page.locator("article.detail [data-testid=state]").innerText()).trim();
      check(head === "기기 없음", "the card reads " + head);
      return "k-109 " + before.none + ", k-110 " + before.queued + "; card " + head;
    });
    await step("every count equals its list", async () => {
      const found = [];
      for (const id of ["review", "active", "stopped", "finished"]) {
        const section = page.getByTestId("section-" + id);
        // The 중단됨 group's head is its one red number (lina-app#134).
        const shown = id === "stopped" ? 0 : Number((await section.getByTestId("count").innerText()).trim());
        const stopped = Number((await section.getByTestId("stopped-count").count()) ? (await section.getByTestId("stopped-count").innerText()).trim() : 0);
        const rows = await section.locator(":scope li[data-testid=row]").count();
        check(shown + stopped === rows, id + " says " + shown + (stopped ? " and red " + stopped : "") + " and lists " + rows);
        found.push(id + " " + rows);
      }
      const running = (await rowsOf("진행 중인 작업").count()) + (await rowsOf("중단됨").count());
      const nav = await sidebarCount(page, "nav-running");
      if (nav !== null) {
        const red = Number((await page.getByTestId("nav-running").getByTestId("nav-stopped").innerText()).trim());
        check(Number(nav) + red === running, "the sidebar says " + nav + " and red " + red + ", the list has " + running);
        const done = Number(await sidebarCount(page, "nav-done"));
        const finished = await cardsAndFold(page.getByTestId("section-finished"));
        check(done === finished, "완료 says " + done + ", the home's rows and fold stand for " + finished + " finished cards");
      }
      return found.join(", ") + "; running list " + running;
    });
    await step("with 40 more finished cards (&finished=many), 완료 lists the newest five and one fold counting the lines it opens; opened in place, no number moves (lina-app#237)", async () => {
      await openApp(page, "#/", "&finished=many");
      const group = page.getByTestId("section-finished");
      const hidden = await finishedFold(group);
      const head = Number((await group.getByTestId("head-finished").getByTestId("count").innerText()).trim());
      const fold = group.locator(".more-row:not([data-testid=fold-hide])");
      const shown = await group.locator("li[data-testid=row]").count();
      const nav = await sidebarCount(page, "nav-done");
      check(head === 41 && shown === 5 && shown + hidden === head && (nav === null || Number(nav) === head), "완료 says " + head + ", the sidebar " + nav + ", the rows " + shown + " and the fold " + hidden);
      check((await fold.getByRole("button").getAttribute("aria-expanded")) === "false", "the fold is not a closed button");
      // Measured against the list's own top: the click scrolls the fold into view, which moves every row on the screen alike.
      const offset = () => page.getByTestId("screen-running").evaluate((list) => Math.round(list.querySelector("[data-testid=section-finished] li[data-testid=row]").getBoundingClientRect().top - list.getBoundingClientRect().top));
      const first = await offset();
      await fold.getByRole("button").click();
      await fold.waitFor({ state: "detached" });
      const after = await group.locator("li[data-testid=row]").count();
      const again = Number((await group.getByTestId("head-finished").getByTestId("count").innerText()).trim());
      const moved = await offset();
      check(after === shown + hidden && again === head && (nav === null || Number(await sidebarCount(page, "nav-done")) === head), "opened, 완료 says " + again + " and lists " + after);
      check(first === moved, "the first finished row moved from " + first + " to " + moved + " px below the list's top");
      return "완료 " + head + ": " + shown + " + 외 " + hidden + "개, opened " + after + " rows";
    });
    await step("opened, 완료 ends in 완료 닫기, which folds it back to its five rows and 외 n개 at the scroll the list had when it was opened (lina-app#221)", async () => {
      await openApp(page, "#/", "&finished=many");
      const group = page.getByTestId("section-finished");
      const fold = group.locator(".more-row:not([data-testid=fold-hide])");
      await fold.scrollIntoViewIfNeeded();
      const opened = await listScroll(group);
      await fold.getByRole("button").click();
      const hide = group.getByRole("button", { name: "완료 닫기", exact: true });
      await hide.waitFor();
      check((await hide.getAttribute("aria-expanded")) === "true", "완료 닫기 is not an open fold's button");
      const rows = await group.locator("li[data-testid=row]").count();
      await hide.scrollIntoViewIfNeeded();
      const bottom = await listScroll(group);
      await hide.click();
      await fold.waitFor();
      const back = await listScroll(group);
      const after = { rows: await group.locator("li[data-testid=row]").count(), fold: (await fold.innerText()).trim(), head: (await group.getByTestId("head-finished").getByTestId("count").innerText()).trim() };
      check(rows === 41 && after.rows === 5 && after.fold === "외 36개" && after.head === "41", "opened " + rows + " rows; closed " + JSON.stringify(after));
      check(bottom > opened && back === opened, "the list was at " + opened + " px when opened, " + bottom + " px at 닫기, " + back + " px after");
      return "opened at " + opened + " px: " + rows + " rows, 닫기 at " + bottom + " px; closed: " + after.rows + " rows + " + after.fold + ", back at " + back + " px";
    });
    // The 완료 group as it reads now: its head, the sidebar's 완료 (null on a phone), its rows and the cards they and the fold stand for.
    const finishedNow = async (group) => ({ more: await finishedFold(group), head: Number((await group.getByTestId("head-finished").getByTestId("count").innerText()).trim()), nav: await sidebarCount(page, "nav-done"), rows: await group.locator("li[data-testid=row]").count(), all: await cardsAndFold(group) });
    await step("on the hub's shape (&hub=round18), 완료's head counts cards and its fold lines: 524 cards read 5 rows and 외 509개, then 514 rows standing for 524, with no 제목 없음 (lina-app#225, #237)", async () => {
      await openApp(page, "#/", "&hub=round18");
      const group = page.getByTestId("section-finished");
      const before = await finishedNow(group);
      check(before.head === 524 && before.rows === 5 && before.more === 509 && before.all === 524 && (before.nav === null || Number(before.nav) === 524), "before: " + JSON.stringify(before));
      await group.locator(".more-row").getByRole("button").click();
      await group.getByRole("button", { name: "완료 닫기", exact: true }).waitFor();
      const after = await finishedNow(group);
      const folds = (await group.locator("li[data-testid=row]").allInnerTexts()).map((text) => /(?:×|제목 없는 )(\d+)/.exec(text)?.[1]).filter(Boolean);
      const grey = await group.locator("li[data-testid=row] .title.is-kind").allInnerTexts();
      const untitled = await page.getByTestId("screen-running").getByText("제목 없음").count();
      check(after.head === 524 && after.rows === 514 && after.all === 524 && (after.nav === null || Number(after.nav) === 524), "opened: " + JSON.stringify(after));
      check(JSON.stringify(folds) === JSON.stringify(["4", "5", "2", "2", "2"]) && JSON.stringify(grey) === JSON.stringify(["제목 없는 2건"]) && untitled === 0, "folds " + JSON.stringify(folds) + ", grey " + JSON.stringify(grey) + ", 제목 없음 " + untitled);
      return "before " + before.head + " = " + before.rows + " rows + 외 " + before.more + "개 (sidebar " + (before.nav ?? "phone") + "); opened " + after.rows + " rows for " + after.all + " cards, head " + after.head + ", sidebar " + (after.nav ?? "phone") + ", folds ×" + folds.join(" ×");
    });
    // lina-app#225 (QA round 20, the real hub): the hub's 525 finished cards read 525 collapsed and 475 opened, a planned card
    // with a Latin goal title was in no list, and a waiting to-do past its due date read only its date.
    await step("on the hub's shape (&hub=round20), 완료's head counts cards and its fold the lines it opens: 46 cards read 5 rows and 외 n개, then 5 + n rows whose ×n add up to 46 with one grey 제목 없는 10건 (the six titled alike but for a hash outside a bracket are never cut, lina-app#231), the head and the sidebar 46 (lina-app#225)", async () => {
      await openApp(page, "#/", "&hub=round20");
      const group = page.getByTestId("section-finished");
      const before = await finishedNow(group);
      check(before.head === 46 && before.rows === 5 && before.all === 46 && (before.nav === null || Number(before.nav) === 46), "before: " + JSON.stringify(before));
      await group.locator(".more-row").getByRole("button").click();
      await group.getByRole("button", { name: "완료 닫기", exact: true }).waitFor();
      const after = await finishedNow(group);
      const grey = await group.locator("li[data-testid=row] .title.is-kind").allInnerTexts();
      const untitled = await page.getByTestId("screen-running").getByText("제목 없음").count();
      check(after.head === 46 && after.all === 46 && after.rows === before.rows + before.more && (after.nav === null || Number(after.nav) === 46), "opened: " + JSON.stringify(after));
      check(JSON.stringify(grey) === JSON.stringify(["제목 없는 10건"]) && untitled === 0, "grey " + JSON.stringify(grey) + ", 제목 없음 " + untitled);
      return "before " + before.head + " = " + before.rows + " rows + 외 " + before.more + "개 (sidebar " + (before.nav ?? "phone") + "); opened " + after.rows + " rows for " + after.all + " cards, head " + after.head + ", grey " + grey.join("");
    });
    // lina-app#231 (QA round 22, the real hub): finished titles read with a hole where a Latin word or a ref was cut.
    await step("on the hub's shape (&hub=round22), every finished line is a title as written (less a bracket of refs) or the grey line, which stands for the title with a hole shape; no hole is drawn (lina-app#231)", async () => {
      await openApp(page, "#/", "&hub=round22");
      const group = page.getByTestId("section-finished");
      await group.locator(".more-row").getByRole("button").click();
      await group.getByRole("button", { name: "완료 닫기", exact: true }).waitFor();
      const after = await finishedNow(group);
      const titles = await page.evaluate(() => window.__linaScene.cards.cards.filter((card) => card.state === "done").flatMap((card) => [card.title, card.goalTitle].filter(Boolean)));
      const cards = await page.evaluate(() => window.__linaScene.cards.cards.filter((card) => card.state === "done").length);
      // A line of one title over several cards says how many after it (lina-app#237).
      const drawn = (await group.locator("li[data-testid=row] .title:not(.is-kind)").allInnerTexts()).map((title) => title.trim().replace(/ ×\d+$/, ""));
      const grey = await group.locator("li[data-testid=row] .title.is-kind").allInnerTexts();
      const cut = drawn.filter((title) => !titles.some((each) => each === title || each.startsWith(title + " (")));
      const holes = drawn.filter((title) => /\(\s*\)|\(\d+\)|^[·,]|^(용|을|를)\s/.test(title));
      check(after.head === cards && after.all === cards, "opened: " + JSON.stringify(after) + " of " + cards + " cards");
      check(cut.length === 0 && holes.length === 0 && JSON.stringify(grey) === JSON.stringify(["제목 없는 1건"]), "cut " + JSON.stringify(cut) + ", holes " + JSON.stringify(holes) + ", grey " + JSON.stringify(grey));
      return after.rows + " lines for " + after.all + " cards: " + drawn.length + " titles as written, grey " + grey.join("");
    });
    await step("on the hub's shape served as the core (round 22, its newest finished cards listed last), 완료's first line opens the newest card on the first read, with the fold opened and closed, after a reload drawn from the kept copy and back from a detail (lina-app#231)", async () => {
      // Its own context with the service worker blocked: the app's worker passes reads past page.route.
      const context = await touchContext(page, { serviceWorkers: "block" });
      try {
        const own = await context.newPage();
        const { scene, tail } = await serveScene(own, { hubRound22: true });
        const newest = scene.cards.cards.filter((card) => card.state === "done").sort((a, b) => b.endedAt - a.endedAt)[0];
        const group = own.getByTestId("section-finished");
        const first = async () => (await group.locator("li[data-testid=row] a").first().getAttribute("href")) ?? "";
        await own.goto("/app/#/");
        await group.locator("li[data-testid=row]").first().waitFor({ timeout: 10_000 });
        const seen = { read: await first() };
        await group.locator(".more-row").getByRole("button").click();
        await group.getByRole("button", { name: "완료 닫기", exact: true }).click();
        await group.locator(".more-row:not([data-testid=fold-hide])").waitFor();
        seen.closed = await first();
        // The stream's next message: the copy is written from the cards last read, every finished one, and a reload draws
        // its first page before any read.
        tail("c2");
        await own.waitForFunction(() => Object.keys(localStorage).some((key) => (localStorage.getItem(key) ?? "").includes('"cursor":"c2"')));
        await own.reload();
        await group.locator("li[data-testid=row]").first().waitFor({ timeout: 10_000 });
        seen.reload = await first();
        await group.locator("li[data-testid=row] a").first().click();
        await own.getByTestId("detail-frame").waitFor();
        await own.evaluate(() => history.back());
        await own.getByTestId("detail-frame").waitFor({ state: "detached" });
        seen.back = await first();
        // A grey line opens its group's address, by its newest card (lina-app#244).
        const wants = ["#/cards/" + newest.id, "#/group/" + encodeURIComponent(newest.id)];
        const want = wants.find((each) => each === seen.read) ?? wants[0];
        check(Object.values(seen).every((at) => at === want), "the first line opens " + JSON.stringify(seen) + ", the newest is " + wants.join(" or "));
        return "first line " + want + " on the first read, closed, reloaded from the copy and back";
      } finally {
        await context.close();
      }
    });
    // lina-app#237 (QA round 23, the real hub): 5 lines + 외 160개 folded but 146 lines opened, eleven titles twice, and the
    // grey line wearing one agent and one card's time over nine agents' cards.
    await step("on the hub's shape (&hub=round23), 완료's fold counts the lines it opens, no title is twice, and the grey line names no one agent, says its newest time as such and opens as counts by agent (lina-app#237)", async () => {
      await openApp(page, "#/", "&hub=round23");
      const group = page.getByTestId("section-finished");
      const before = await finishedNow(group);
      await group.locator(".more-row:not([data-testid=fold-hide])").getByRole("button").click();
      await group.getByRole("button", { name: "완료 닫기", exact: true }).waitFor();
      const titles = (await group.locator("li[data-testid=row] .lines > .title").allInnerTexts()).map((title) => title.trim().replace(/ ×\d+$/, ""));
      const twice = titles.filter((title, index) => titles.indexOf(title) !== index);
      const cards = await page.evaluate(() => window.__linaScene.cards.cards.filter((card) => card.state === "done").length);
      check(before.head === cards && before.all === cards && titles.length === before.rows + before.more && twice.length === 0, "folded " + JSON.stringify(before) + "; opened " + titles.length + " lines, twice " + JSON.stringify(twice));
      const grey = group.locator("li[data-testid=row]").filter({ has: page.locator(".title.is-kind") });
      const marks = await grey.locator(".mark:not(.mark-none)").count();
      const sub = (await grey.getByTestId("row-sub").innerText()).trim();
      const time = (await grey.locator(".time").innerText()).replace(/^\s*·\s*/, "").trim();
      check(marks === 0 && sub === "에이전트 3명" && /^가장 최근 \d+분 전$/.test(time), "the grey line: marks " + marks + ", " + sub + ", " + time);
      await grey.getByRole("link").click();
      const box = page.getByTestId("fold-members");
      await box.waitFor();
      const agents = (await box.getByTestId("fold-agent").allInnerTexts()).map((line) => line.trim());
      const sum = agents.reduce((total, line) => total + Number(/(\d+)건$/.exec(line)?.[1] ?? 0), 0);
      const grouped = Number(/(\d+)/.exec((await grey.locator(".title").innerText()).trim())?.[1] ?? 0);
      check(agents.length === 3 && sum === grouped && (await box.getByTestId("fold-member").count()) === 0, "opened: " + JSON.stringify(agents) + " for " + grouped);
      await openApp(page, "#/running");
      return "folded " + before.rows + " + 외 " + before.more + "개, opened " + titles.length + " lines for " + cards + " cards, none twice; grey: " + sub + " · " + time + ", opened " + agents.join(" | ");
    });
    await step("on the hub's shape (&hub=round24), the grey line's detail speaks of the line: 제목 없는 n건, 완료 · 가장 최근 <time>, 에이전트 n명, never one card's 제목 없음, 소요 or 읽기 전용 (lina-app#242)", async () => {
      await openApp(page, "#/", "&hub=round24");
      const group = page.getByTestId("section-finished");
      await group.locator(".more-row:not([data-testid=fold-hide])").filter({ hasText: /^외 \d+개$/ }).waitFor();
      const grey = group.locator("li[data-testid=row]").filter({ has: page.locator(".title.is-kind") });
      const name = (await grey.locator(".title").innerText()).trim();
      const agents = (await grey.getByTestId("row-sub").innerText()).trim();
      await grey.getByRole("link").click();
      const head = page.getByTestId("group-head");
      await head.waitFor();
      const detail = page.locator("article.detail", { has: head });
      const title = (await detail.locator("h1").innerText()).trim();
      const state = (await head.innerText()).replace(/\s+/g, " ").trim();
      const who = (await detail.getByTestId("group-agents").innerText()).trim();
      const text = await detail.innerText();
      check(title === name && /^완료 · 가장 최근 \d+분 전$/.test(state) && who === agents && !/제목 없음|소요 |읽기 전용/.test(text), "head " + JSON.stringify([title, state, who]) + " for the line " + name + " · " + agents);
      await openApp(page, "#/running");
      return title + " / " + state + " / " + who;
    });
    await step("on the hub's shape (&hub=round24), rows of one goal read apart by their first line: three stopped and two planned cards under one goal each, the goal's title their second line, and a stopped one's head its own title over 목표 · <goal> (lina-app#242)", async () => {
      await openApp(page, "#/", "&hub=round24");
      const stopped = page.getByTestId("section-stopped");
      const more = stopped.locator(".more-row:not([data-testid=fold-hide])");
      if (await more.count()) await more.getByRole("button").click();
      const lines = async (group) => group.locator("li[data-testid=row]").evaluateAll((rows) => rows.map((row) => [row.querySelector(".lines > .title")?.textContent.trim() ?? "", row.querySelector("[data-testid=row-sub]")?.textContent.trim() ?? null]));
      const twice = (rows) => rows.map(([first]) => first).filter((first, index, all) => all.indexOf(first) !== index);
      const stoppedLines = await lines(stopped);
      const plannedLines = await lines(page.getByTestId("section-planned"));
      const underGoal = stoppedLines.filter(([, second]) => second === "가상 주문 확인 관문");
      const planned = plannedLines.filter(([first, second]) => first.startsWith("가상 원격 작업") || second === "가상 원격 작업 환경 시험");
      check(twice(stoppedLines).length === 0 && twice(plannedLines).length === 0 && underGoal.length === 3 && planned.length === 2 && new Set(planned.map(([first]) => first)).size === 2, "중단됨 twice " + JSON.stringify(twice(stoppedLines)) + ", under the goal " + underGoal.length + "; 예정 twice " + JSON.stringify(twice(plannedLines)) + ", " + JSON.stringify(planned));
      await stopped.locator("li[data-testid=row]").filter({ has: page.locator(".lines > .title", { hasText: new RegExp("^" + underGoal[0][0] + "$") }) }).getByRole("link").first().click();
      const goalLine = page.getByTestId("card-goal");
      await goalLine.waitFor();
      const head = (await page.locator("article.detail h1").innerText()).trim();
      const goal = (await goalLine.innerText()).trim();
      check(head === underGoal[0][0] && goal === "목표 · 가상 주문 확인 관문", "head " + head + " / " + goal);
      await openApp(page, "#/running");
      return "중단됨 " + stoppedLines.length + " rows, 예정 " + plannedLines.length + " rows, none twice; " + underGoal.map(([first]) => first).join(" | ") + "; head " + head + " / " + goal;
    });
    await step("on the hub's shape (&hub=round20), every planned card is a row of 예정, its head their number, the one with a Latin goal title named by it (lina-app#225)", async () => {
      await openApp(page, "#/", "&hub=round20");
      const group = page.getByTestId("section-planned");
      const rows = group.locator("li[data-testid=row]");
      const planned = await page.evaluate(() => window.__linaScene.cards.cards.filter((card) => card.state === "planned").length);
      const head = Number((await group.getByTestId("head-planned").getByTestId("count").innerText()).trim());
      const notion = rows.filter({ has: page.locator(".title", { hasText: /^Notion 문서 옮기기$/ }) });
      const sub = (await notion.count()) ? (await notion.getByTestId("row-sub").innerText()).trim() : null;
      check((await rows.count()) === planned && head === planned && sub === "Notion 페이지 목록을 새 폴더로 정리", "예정 " + head + ", " + (await rows.count()) + " rows of " + planned + " planned cards; the Latin goal's row reads " + sub);
      return "예정 " + head + " = " + planned + " planned cards, k-421 under its goal's title";
    });
    await step("on the hub's shape (&hub=round20), the owner's to-do waiting on feedback past its due date reads 지남 on its 내 할 일 row and 결정 필요 · 지남 on its head (lina-app#225)", async () => {
      await openApp(page, "#/", "&hub=round20");
      const mine = page.getByTestId("home-mine");
      const more = mine.locator(".more-row:not([data-testid=fold-hide])");
      if (await more.count()) await more.getByRole("button").click();
      const row = mine.locator("li[data-testid=row]").filter({ hasText: "저장소 접근 권한 주기" });
      const word = (await row.locator(".trail .kind-word").count()) ? (await row.locator(".trail .kind-word").innerText()).trim() : null;
      const label = (await row.getByRole("link").getAttribute("aria-label")) ?? "";
      const red = await row.locator(".due-date.is-overdue").count();
      check(word === "지남" && label.endsWith(" · 지남") && red === 1, "T9's row reads " + word + ", named " + label + ", red date " + red);
      await openApp(page, "#/items/T9", "&hub=round20");
      const state = page.locator(".detail-head [data-testid=state]").first();
      await state.waitFor();
      const head = (await state.innerText()).trim();
      check(head === "결정 필요 · 지남", "T9's head reads " + head);
      await openApp(page, "#/");
      return "row " + word + " over its red date; head " + head;
    });
    await step("one card per run: three rounds of one card stay one card, and no worker run is a row", async () => {
      const release = await home().getByRole("link", { name: /릴리스 노트 정리/ }).count();
      check(release === 1, "the three-round card shows " + release + " times");
      const runs = await home().locator('a[href^="#/runs/"]').evaluateAll((links) => links.map((link) => link.getAttribute("href")));
      check(runs.length === 0, "worker runs show as rows: " + runs.join(", "));
      return "1 card for 3 rounds; no run row";
    });
    await step("the now line comes from the checked line only, on a wide window", async () => {
      const raw = ["one-line summar", "editing", "card-form.tsx", "LINA-41", "guide-draft.md", "CHANGES.md"];
      const text = await home().innerText();
      const leaked = raw.filter((line) => text.includes(line));
      check(leaked.length === 0, "raw text on the home: " + leaked.join(", "));
      const now = await home().getByText("변경마다 한 줄 요약을 붙이는 중", { exact: true }).count();
      check(now === (wide ? 1 : 0), "the now line shows " + now + " times at " + page.viewportSize().width);
      return wide ? "now line from plain.now" : "no now line on a phone";
    });
    await step("a work card with no checked title: its row and its detail's head lead with its own title, its goal the line under it, its kind read from that title", async () => {
      const row = home().locator('li:has(> a[href="#/cards/k-102"])');
      const title = row.locator(".title");
      check((await title.innerText()).trim() === "위키: 결제 화면 문서 정리", "the card's row is named " + (await row.locator(".title").allInnerTexts()).join(""));
      check((await row.innerText()).includes("결제 화면 개편"), "the card's goal is not the line under its own title: " + (await row.innerText()).replace(/\s+/g, " "));
      check((await row.locator(".title.is-kind").count()) === 0, "the card's own title is drawn as a kind word");
      const icon = (await row.locator(".kind").getAttribute("data-kind"))?.trim();
      check(icon === "docs", "the card's kind is " + icon);
      const state = (await row.locator(".state").innerText()).trim();
      check(state === "진행 중", "its state line reads " + state);
      await row.getByRole("link").click();
      await settled(page);
      const detail = page.getByTestId("screen-card");
      await detail.waitFor();
      // The head reads the name of the row that was tapped: its own, for its goal's title is a 완료 line, and the goal is the
      // line under it (lina-app#153, #242).
      await detail.getByTestId("detail-loading").waitFor({ state: "detached", timeout: 10_000 }).catch(() => null);
      const head = (await detail.locator(".detail-title").innerText()).trim();
      check(head === "위키: 결제 화면 문서 정리", "the detail is named " + head);
      check((await detail.getByTestId("card-own-title").count()) === 0, "the detail draws its own title again under a head that reads it");
      const goal = (await detail.getByTestId("card-goal").innerText()).trim();
      check(goal.includes("결제 화면 개편"), "the detail's goal line reads " + goal);
      check((await detail.locator(".detail-title.is-kind").count()) === 0, "the detail draws a kind word in place of its title");
      const kind = (await detail.getByTestId("kind").innerText()).trim();
      check(kind === "문서", "the kind reads " + kind);
      check((await detail.getByTestId("card-now").locator(".box-text").innerText()).trim() === "결정 필요", "the detail's now line reads " + (await detail.getByTestId("card-now").innerText()));
      const text = await detail.innerText();
      check(!/payment|card-form|editing/.test(text), "raw text in the detail: " + text.slice(0, 120));
      return "row: 위키: 결제 화면 문서 정리 · " + state + "; detail: " + kind + ", " + head + ", now line 결정 필요";
    });
    await step("a card's detail: now, to-dos, then one round list (기록), each round's head the link to its worker run", async () => {
      await openApp(page, "#/cards/k-101");
      const detail = page.getByTestId("screen-card");
      await detail.getByTestId("timeline").waitFor();
      await openEarlier(page);
      const heads = await detail.locator(":scope > .box > .box-head").allInnerTexts();
      check(JSON.stringify(heads) === JSON.stringify(["지금", "할 일", "기록", "댓글"]), "the boxes read " + JSON.stringify(heads));
      const rounds = await detail.getByTestId("timeline-link").allInnerTexts();
      check(
        rounds.length === 3 && /^(어제 )?\d\d:\d\d · 진행 중 · 변경마다 한 줄 요약을 붙이는 중$/.test(rounds[0]) && /^(어제 )?\d\d:\d\d · 검토 필요 · 문서만 바뀐 변경을 따로 묶음$/.test(rounds[1]) && /^(어제 )?\d\d:\d\d · 완료 · 병합된 변경을 41개 모음$/.test(rounds[2]),
        "the rounds read " + JSON.stringify(rounds),
      );
      // Round 1's end is r9's own end (2시간 40분 전), so the head and the run agree.
      const end = await detail.getByTestId("timeline-link").nth(2).evaluate(() => {
        // The app's clock rule: the time alone today, 어제 before it when it was yesterday.
        const at = new Date((window.__linaScene.now - 2 * 3600 - 40 * 60) * 1000);
        const time = String(at.getHours()).padStart(2, "0") + ":" + String(at.getMinutes()).padStart(2, "0");
        return at.toDateString() === new Date(window.__linaScene.now * 1000).toDateString() ? time : "어제 " + time;
      });
      check(rounds[2] === end + " · 완료 · 병합된 변경을 41개 모음", "round 1 ends " + rounds[2] + ", its run at " + end);
      return heads.join(", ") + "; " + rounds.join(" | ");
    });
    await step("the running and stopped groups have their heading and one number each; finished cards say when they ended", async () => {
      await openApp(page, "#/running");
      const head = page.getByTestId("head-active");
      const words = (await head.locator("span").first().innerText()).trim();
      const grey = (await head.getByTestId("count").innerText()).trim();
      check(words === "진행 중" && grey === "2" && (await head.getByTestId("stopped-count").count()) === 0, "the 진행 중 group heads " + words + " " + grey);
      const stoppedHead = page.getByTestId("head-stopped");
      const red = (await stoppedHead.getByTestId("stopped-count").innerText()).trim();
      check((await stoppedHead.locator("span").first().innerText()).trim() === "중단됨" && red === "1" && (await stoppedHead.getByTestId("count").count()) === 0, "the 중단됨 group heads red " + red);
      const finished = await page.getByTestId("section-finished").locator(".sub:not(.row-sub)").allInnerTexts();
      check(finished.length > 0 && finished.every((line) => /^완료 · \d+(분|시간|일) 전$/.test(line)), "finished cards read " + finished.join(", "));
      return words + " " + grey + " / " + red + "; " + finished.join(", ");
    });
    await step("a comment with a path, a hash or the hub's own cut is no line of its own: it folds, never cut to what is left", async () => {
      await openApp(page, "#/cards/k-103");
      const rows = page.getByTestId("card-comments").getByTestId("history-row");
      await rows.first().waitFor();
      const lines = (await rows.allInnerTexts()).map((line) => line.trim());
      check(lines.length === 2 && lines.every((line) => /^(어제 )?\d\d:\d\d · \S[^\n]*$/.test(line)), "the comments read " + JSON.stringify(lines));
      check(/ · 접힌 댓글 2건$/.test(lines[0]) && / · 오류 문구 초안을 공유했어요\.$/.test(lines[1]), "the comments read " + JSON.stringify(lines));
      const text = await page.getByTestId("screen-card").innerText();
      check(!/errors\.json|3f2a1c9|키 12개를 바꿈|카드사별로/.test(text), "raw text or a cut sentence in the card");
      return lines.join(" | ");
    });
    await step("a round with no start on record is one dim line when it holds content; an end alone shows nothing", async () => {
      await openEarlier(page);
      const heads = await page.getByTestId("round").locator(".round-head").allInnerTexts();
      check(heads.length === 2 && /^(어제 )?\d\d:\d\d · 중단됨$/.test(heads[0]) && heads[1] === "시작 기록 없음", "the rounds read " + JSON.stringify(heads));
      const weight = await page.getByTestId("round").nth(1).locator(".round-head").evaluate((head) => getComputedStyle(head).fontWeight);
      check(weight === "400", "the no-start line has weight " + weight);
      const line = (await page.getByTestId("round").nth(1).getByTestId("round-line").innerText()).trim();
      check(line === "오류 문구 초안을 남김", "the no-start round's line reads " + line);
      const head = await page.locator(".detail-head .sub").first().evaluate((sub) => ({ state: getComputedStyle(sub.querySelector(".state")).color, time: getComputedStyle(sub.querySelector(".time")).color, grey: getComputedStyle(document.querySelector(".detail-head [data-testid=card-goal]")).color }));
      check(head.state === "rgb(255, 59, 48)" && head.time === head.grey, "the stopped head reads state " + head.state + ", time " + head.time);
      return heads.join(" | ") + "; " + line + "; head state red, time grey";
    });
    await step("완료's agent filter is the address and survives a reload; each count is its list; latest activity agrees", async () => {
      await openApp(page, "#/done");
      // The filter lines up with the rows below it.
      const edges = await page.getByTestId("screen-done").evaluate((screen) => ({ filter: screen.querySelector("[data-testid=done-filter]").getBoundingClientRect().left, row: screen.querySelector("li.row .lines").getBoundingClientRect().left, list: screen.getBoundingClientRect().left }));
      check(edges.filter - edges.list >= 12, "the filter starts " + (edges.filter - edges.list) + " px from the pane's edge");
      const choice = page.getByTestId("done-filter").getByRole("button").nth(1);
      const name = (await choice.getAttribute("aria-label")) ?? "";
      await choice.click();
      await page.waitForFunction(() => location.hash.startsWith("#/done?agent="));
      const hash = new URL(page.url()).hash;
      await page.reload();
      await freshnessReads(page, "");
      check(new URL(page.url()).hash === hash, "the reload lost the filter: " + new URL(page.url()).hash);
      const pressed = (await page.getByTestId("done-filter").locator('[aria-pressed="true"]').getAttribute("aria-label")) ?? "";
      check(pressed === name, "after the reload the filter is " + pressed + ", not " + name);
      const rows = await page.getByTestId("screen-done").getByRole("list", { name: "완료", exact: true }).locator(":scope > li").count();
      check(name.endsWith(" " + rows), "the choice " + name + " lists " + rows);
      const doneLatest = (await page.getByTestId("done-latest").innerText()).trim();
      const agent = new URLSearchParams(hash.split("?")[1]).get("agent");
      await openApp(page, "#/agents/" + agent);
      const agentLatest = (await page.getByTestId("agent-latest").innerText()).trim();
      check(doneLatest === agentLatest, "완료 says " + doneLatest + ", the agent screen " + agentLatest);
      const stored = await page.evaluate(() => Object.keys(localStorage).length + Object.keys(sessionStorage).length);
      check(stored === 0, "the page keeps " + stored + " keys in web storage");
      return hash + ": " + name + "; " + doneLatest;
    });
    await step("a running card's to-dos: a thin bar and the count on a wide window, in the detail only on a phone", async () => {
      await openApp(page, "#/running");
      const bars = await page.getByTestId("screen-running").getByTestId("progress").evaluateAll((items) => items.map((item) => item.getAttribute("aria-label")));
      check(JSON.stringify(bars) === JSON.stringify(wide ? ["할 일 1/3", "할 일 0/1"] : []), "the home's bars read " + JSON.stringify(bars));
      await openApp(page, "#/cards/k-101");
      const head = (await page.locator(".detail-head [data-testid=progress] .progress-count").innerText()).trim();
      check(head === "할 일 1/3", "the detail head's bar reads " + head);
      return (wide ? bars.join(", ") : "no bar on the phone home") + "; detail " + head;
    });
    await step("the run's own timeline: rounds newest first, each head time · outcome · result, the going one what the card does now; sentences bright, no tool count beside it, raw text left out", async () => {
      await openApp(page, "#/cards/k-101");
      const timeline = page.getByTestId("timeline");
      await timeline.waitFor();
      await openEarlier(page);
      const heads = await page.locator(".detail > .box > .box-head").allInnerTexts();
      check(heads.slice(-2).join(",") === "기록,댓글", "the timeline is not between the boxes and the comments: " + heads.join(", "));
      const blocks = timeline.getByTestId("timeline-block");
      const outcomes = await blocks.evaluateAll((items) => items.map((item) => item.getAttribute("data-outcome")));
      // The comments between rounds are the card's own, read in its 댓글 box: the record heads no block 댓글 with them (lina-app#171).
      check(JSON.stringify(outcomes) === JSON.stringify(["going", "rejected", "ended"]), "the blocks read " + JSON.stringify(outcomes));
      const titles = await timeline.locator(".timeline-head").allInnerTexts();
      check(/^(어제 )?\d\d:\d\d · 진행 중 · 변경마다 한 줄 요약을 붙이는 중$/.test(titles[0]) && /^(어제 )?\d\d:\d\d · 검토 필요 · 문서만 바뀐 변경을 따로 묶음$/.test(titles[1]) && /^(어제 )?\d\d:\d\d · 완료 · 병합된 변경을 41개 모음$/.test(titles[2]) && !titles.some((title) => title.includes("라운드")) && !titles.some((title) => title.includes(" –") || title.startsWith("–")), "the heads read " + JSON.stringify(titles));
      const rows = await blocks.first().locator(".timeline-row").evaluateAll((items) =>
        items.map((item) => ({ kind: item.getAttribute("data-kind"), text: item.textContent.trim(), colour: getComputedStyle(item).color })),
      );
      const label = await page.locator(".detail-title").evaluate((title) => getComputedStyle(title).color);
      // Each row is one event, time · one sentence (lina-app#128).
      const said = rows.map((row) => row.text.replace(/^(어제 )?\d\d:\d\d · /, "")).join(" | ");
      check(rows.every((row) => /^(어제 )?\d\d:\d\d · \S/.test(row.text)) && said === "요약을 표로 옮기는 중 ×3 | 변경마다 한 줄 요약을 붙이는 중", "the going round reads " + rows.map((row) => row.text).join(" | "));
      // Its raw English line folds into the timeline's one dim 접힌 기록 line, after the last block, which opens to it (lina-app#241).
      const folds = await timeline.locator(".timeline-row").evaluateAll((items) => items.map((item) => item.getAttribute("data-kind")));
      const foldText = (await timeline.locator("[data-kind=folded]").innerText()).trim();
      check(folds.filter((kind) => kind === "folded").length === 1 && folds.at(-1) === "folded" && /^(어제 )?\d\d:\d\d · 접힌 기록 1건$/.test(foldText.replace(/\s+/g, " ")), "the one folded line is not last: " + JSON.stringify(folds) + " " + foldText);
      check(rows.every((row) => row.colour === label), "sentence colours " + JSON.stringify(rows.map((row) => row.colour)) + ", label " + label);
      const noStart = (await blocks.nth(2).getByTestId("timeline-no-start").innerText()).trim();
      check(noStart === "시작 기록 없음", "the start-unknown round reads " + noStart);
      const text = await timeline.innerText();
      check(!/Running|npm|packages|run 3|3f2a1c9/.test(text) && !text.includes("가린 문장"), "raw text or a placeholder in the timeline: " + text.slice(0, 160));
      return outcomes.join(" → ") + "; " + titles.join(" | ");
    });
    await step("a worker run a card started opens from its round's head by keyboard, with its timeline, though the board does not list it", async () => {
      await page.getByTestId("timeline-link").first().focus();
      await page.keyboard.press("Enter");
      await settled(page);
      await page.getByTestId("screen-run").waitFor();
      await page.getByTestId("screen-run").getByTestId("timeline").waitFor();
      const title = (await page.locator(".detail-title").first().innerText()).trim();
      check(title === "릴리스 노트 정리", "the run page is named " + title);
      return new URL(page.url()).hash + " " + title;
    });
    await step("a stopped writer: no 요약 중단됨 beside the freshness line; 상태 · 점검 holds it as one row", async () => {
      await openApp(page, "#/running", "&writer=stopped");
      const header = (await page.getByTestId("freshness").innerText()).trim();
      check(!header.includes("요약 중단됨") && (await page.getByTestId("summaries-stopped").count()) === 0, "the header reads " + JSON.stringify(header));
      const row = page.getByTestId("screen-running").locator('li:has(> a[href="#/cards/k-102"])');
      check((await row.locator(".title").innerText()).trim() === "위키: 결제 화면 문서 정리", "the card with no checked lines does not lead with its own title: " + (await row.locator(".title").innerText()));
      if (!wide) await phoneRules(page, "summaries stopped @390");
      await openApp(page, "#/status", "&writer=stopped");
      const rows = await page.getByRole("list", { name: "점검", exact: true }).getByTestId("summaries-check").allInnerTexts();
      check(rows.length === 1 && rows[0].trim() === "요약 중단됨", "점검 reads " + JSON.stringify(rows));
      return "header " + JSON.stringify(header) + ", 점검 " + JSON.stringify(rows);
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
    const open = async (options = {}, hash = "#/inbox", query = "") => {
      const context = await full.newContext({ baseURL: origin, viewport, deviceScaleFactor: 1, ...options });
      const tab = await context.newPage();
      await openApp(tab, hash, query);
      return { context, tab };
    };
    const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
    try {
      await step("push off in the core: one line, no switch", async () => {
        const { context, tab } = await open({}, "#/inbox", "&push=off");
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
          await openApp(tab, "#/inbox");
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
        const { context, tab } = await open({ permissions: ["notifications"] }, "#/due");
        await tab.reload();
        await tab.waitForFunction(async () => Boolean((await navigator.serviceWorker.getRegistration())?.active), null, { timeout: 15_000 });
        const worker = context.serviceWorkers()[0] ?? (await context.waitForEvent("serviceworker"));
        const watched = await watchWorker(worker);
        const routes = [];
        for (const [kind, target, hash] of [["ask", "T2", "#/inbox"], ["reply", "T4", "#/items/T4"], ["blocked", "k-101", "#/cards/k-101"]]) {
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
        const { context, tab } = await open({ permissions: ["notifications"] }, "#/due");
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
        await tab.waitForFunction(() => location.hash === "#/items/T4", null, { timeout: 5_000 }).catch(() => check(false, "the reply opened " + new URL(tab.url()).hash));
        // The read mark's close settled in the worker before the next show (its read would delete a pending one).
        await watched.until(before + 1).catch((error) => check(false, "the reply's read mark sent no close: " + error.message));
        let seen = await closes();
        check(seen.length === 1 && JSON.stringify(seen[0].tags) === JSON.stringify(["reply:T4:n1"]), "the reply's read mark closed " + JSON.stringify(seen));
        for (const [kind, target, tag, hash] of [
          ["ask", "T2", "ask:T2:1", "#/inbox"],
          ["blocked", "k-101", "blocked:k-101", "#/cards/k-101"],
          ["question", "k-102", "question:k-102:7", "#/cards/k-102"],
        ]) {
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
      await openApp(page, "#/inbox", "&push=off");
      const seen = await readRow(page);
      check(seen.state === "off", "the row is " + JSON.stringify(seen));
      return "row " + seen.state + "; state shots in " + path.relative(repo, shots);
    });
  },

  "talk-tab": async (page, step) => {
    const wide = page.viewportSize().width >= 900;
    const box = () => page.getByTestId("agent-talk");
    const agentsList = page.getByRole("list", { name: "에이전트", exact: true });
    await step("open the full app without a hash: 대화 is current and the conversation list is visible", async () => {
      await openApp(page, "");
      const current = await text(page.getByTestId("tabs").locator("[aria-current=page]"));
      check(current === "대화", "the current tab is " + current);
      await agentsList.getByRole("link").first().waitFor({ state: "visible" });
      return `${new URL(page.url()).search}; current ${current}; ${await agentsList.getByRole("link").count()} agents`;
    });
    await step("open an agent: the right column stays closed", async () => {
      await openApp(page, "", "&todos=delegated");
      await agentsList.locator('a[href="#/talk/ag-4"]').click();
      await box().waitFor({ state: "visible" });
      check((await page.getByTestId("agent-card").count()) === 0, "the work panel is beside the chat");
      check((await page.getByTestId("card-pane").count()) === 0, "a detail column is open with no detail");
      return "ag-4, no work panel";
    });
    await step("open 대화 from the tabs: the agents, no window on all of them", async () => {
      // The tabs show on each tab's first screen on a phone, and on every screen on a wide window.
      await openApp(page, wide ? "#/inbox" : "#/");
      await page.getByTestId("tab-talk").click();
      await settled(page);
      await page.waitForFunction(() => location.hash === "#/talk");
      const current = await page.getByTestId("tabs").locator("[aria-current=page]").innerText();
      check(current.trim() === "대화", "the current tab is " + current);
      const agents = await page.locator(wide ? "[data-testid^=nav-talk-]" : "[data-testid^=talk-agent-]").count();
      check(agents === 3, "the agents listed: " + agents);
      if (wide) check((await text(page.getByTestId("pick-agent"))) === "에이전트를 고르면 대화가 열림", "the middle does not ask to choose an agent");
      // The pressed tab names the screen: no title beside it in the toolbar, no large title over it (lina-app#193).
      check((await page.locator(".toolbar-name, .large-title").count()) === 0, "a title repeats the pressed tab 대화");
      // Each row: the first line of its last message. A row with none draws no second line (lina-app#143).
      const row = (index) => page.getByTestId((wide ? "nav-talk-" : "talk-agent-") + index);
      await row(0).getByTestId("talk-preview").waitFor({ timeout: 5_000 });
      const first = await text(row(0).getByTestId("talk-preview"));
      check(first === "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.", "the first row reads " + first);
      check((await row(1).getByTestId("talk-preview").count()) === 0, "a row with no message draws a second line");
      const previews = [first, ""];
      // A row is the name, a dot when that agent waits, and one line. No count sits on the name (lina-app#339).
      const rows = page.locator(wide ? "[data-testid^=nav-talk-]" : "[data-testid^=talk-agent-]");
      const waits = [];
      const widths = [];
      for (let index = 0; index < agents; index += 1) {
        const one = rows.nth(index);
        check((await one.locator(".count").count()) === 0, "row " + index + " shows a bare number");
        check((await one.getByTestId("talk-running").count()) === 0 && (await one.getByTestId("talk-stopped").count()) === 0, "row " + index + " shows a count");
        const name = await one.locator("a").getAttribute("aria-label");
        const shown = (await one.getByTestId("talk-name-line").locator(".one-line").innerText()).trim();
        check(name === shown && !/진행 중|중단됨/.test(name), "row " + index + " is named " + name);
        const waiting = (await one.getByTestId("talk-wait").count()) === 1;
        check(waiting, "row " + index + " has no wait mark");
        waits.push(shown);
        const preview = one.getByTestId("talk-preview");
        if (await preview.count()) widths.push(Math.round((await preview.boundingBox()).width));
      }
      check(widths.length > 0 && Math.max(...widths) - Math.min(...widths) <= 1, "the last messages' widths differ: " + JSON.stringify(widths));
      // The sidebar carries no build string (lina-app#207).
      if (wide) check(!(await page.getByTestId("sidebar").innerText()).includes(packageVersion()), "the sidebar shows the build string");
      return agents + " agents; " + previews.join(" / ") + "; " + waits.join(", ");
    });
    await step("choose the first agent: its earlier turns, its mark and name once in the bar, no help line, no work panel", async () => {
      await page.locator(wide ? "[data-testid=nav-talk-0] a" : "[data-testid=talk-agent-0] a").click();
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
      // An empty field says nothing beside 보내기: the owner took 글 입력 대기 out of the chat (lina-app#200).
      check((await box().getByTestId("send-why").count()) === 0, "the line by 보내기 is drawn on an empty field");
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
    await step("a goal opened in 대화 stands beside the window, and back returns to it", async () => {
      const talk = new URL(page.url()).hash.split("?")[0];
      await openApp(page, talk + "?goal=G1");
      await page.locator("article.detail .detail-title").filter({ hasText: "릴리스 노트 정리" }).waitFor({ timeout: 5_000 });
      const hash = new URL(page.url()).hash;
      check(hash === talk + "?goal=G1", "the goal opened at " + hash);
      if (wide) check((await page.getByTestId("tabs").locator("[aria-current=page]").innerText()).trim() === "대화", "the current tab left 대화");
      await page.getByTestId("back").click();
      await settled(page);
      await box().waitFor({ timeout: 5_000 });
      check(new URL(page.url()).hash === talk, "back went to " + new URL(page.url()).hash);
      return hash + " -> " + talk;
    });
    if (!wide) {
      await step("phone: the field and 보내기 are 44 px tall, back is an icon named 대화, and the head stays in the bar while the window scrolls", async () => {
        const heights = await box().locator(".agent-talk-form textarea, .agent-talk-form button").evaluateAll((items) => items.map((item) => Math.round(item.getBoundingClientRect().height)));
        check(heights.every((height) => height >= 44), "heights " + heights.join(", "));
        const back = page.getByTestId("back");
        check((await text(back)) === "" && (await back.getAttribute("aria-label")) === "대화", "back reads " + JSON.stringify(await text(back)) + " named " + (await back.getAttribute("aria-label")));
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
        const context = await touchContext(page, { serviceWorkers: "block" });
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
      const context = await touchContext(page, { serviceWorkers: "block" });
      try {
        const own = await context.newPage();
        let answer = "picture";
        const picture = '<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="#7c4dff"/></svg>';
        await own.route("**/api/lina/agents/*/avatar", (route) =>
          answer === "picture" && route.request().url().includes("/agents/ag-1/") ? route.fulfill({ status: 200, contentType: "image/svg+xml", body: picture }) : route.fulfill({ status: 404, contentType: "application/json", body: '{"error":"not_found"}' }),
        );
        const mark = own.locator(wide ? ".toolbar" : ".navbar").locator(".talk-head > .mark");
        await openApp(own, "#/talk/ag-1");
        await own.waitForFunction(() => document.querySelector(".talk-head > .mark img")?.naturalWidth > 0, null, { timeout: 5_000 });
        const shown = await mark.boundingBox();
        answer = "missing";
        await openApp(own, "#/talk/ag-1");
        await mark.waitFor();
        await own.waitForFunction(() => !document.querySelector(".talk-head > .mark img"), null, { timeout: 5_000 });
        const fallback = await mark.boundingBox();
        const letter = await text(mark);
        check(letter.length === 1, "the fallback circle reads " + JSON.stringify(letter));
        check(Math.round(shown.width) === Math.round(fallback.width) && Math.round(shown.height) === Math.round(fallback.height), "the mark changed size: " + JSON.stringify([shown, fallback]));
        await openApp(own, "#/talk/ag-2");
        await mark.waitFor();
        check((await mark.locator("img").count()) === 0, "an agent with no picture asked for one");
        return "picture " + Math.round(shown.width) + " px, fallback " + JSON.stringify(letter) + " " + Math.round(fallback.width) + " px";
      } finally {
        await context.close();
      }
    });
    await step("the chat pins the to-dos that agent waits on from the person", async () => {
      await openApp(page, "#/talk/ag-1");
      const bar = page.getByTestId("pinned-bar");
      await bar.waitFor();
      const summary = await text(bar.locator("summary"));
      check(summary.includes("할 일 2") && !summary.includes("배포를 금요일 오후에 할지 결정 필요"), "folded bar reads " + summary);
      check(!summary.includes("저장소 접근 권한 주기"), "another agent's to-do is in the bar: " + summary);
      await bar.locator("summary").click();
      const rows = await bar.locator("li button").allInnerTexts();
      check(rows.includes("배포를 금요일 오후에 할지 결정 필요") && rows.includes("공지 문구 확인") && !rows.some((row) => row.includes("저장소 접근 권한 주기")), "open bar reads " + JSON.stringify(rows));
      return summary;
    });
    // lina-app#213: every text on the first screens of the three tabs, against what it is drawn on, from computed styles.
    await step("every text on the three tabs' first screens reaches 4.5:1 (3:1 large), light and dark", async () => {
      const seen = [];
      for (const colorScheme of ["light", "dark"]) {
        await page.emulateMedia({ colorScheme });
        for (const [hash, drawn] of [["#/talk", "talk-preview"], ["#/", "row"], ["#/status", "row"]]) {
          await openApp(page, hash);
          await page.getByTestId(drawn).first().waitFor();
          const nodes = await page.evaluate(readTextLayers);
          const failing = failingPairs(nodes).filter((pair) => !OPEN_CONTRAST.has(`${pair.text} on ${pair.surface}`));
          check(nodes.length > 10 && failing.length === 0, `${colorScheme} ${hash}, ${nodes.length} texts: ` + failing.map((pair) => `${pair.where} ${pair.text} on ${pair.surface} ${pair.ratio}:1 < ${pair.needs}:1`).join("; "));
          seen.push(`${colorScheme} ${hash} ${nodes.length}`);
        }
      }
      await page.emulateMedia({ colorScheme: "light" });
      return seen.join(", ") + " texts, none under but the open pairs";
    });
    // lina-app#231 (QA round 22, the real hub): a goal's row showed a dial at 14/16 while its page's head read 대기, and
    // its done condition with a hole while its page showed it with an issue number.
    await step("on the hub's shape (&hub=round22), a goal's row reads its page head's state line (G6: 14/16, 대기 · 16일 전; G1 진행 중) and the done condition its page draws, by one rule, with no issue reference (lina-app#231)", async () => {
      const goalRow = async (id) => {
        await openApp(page, "#/agents/ag-1", "&hub=round22");
        const row = page.getByTestId("screen-agent").locator("[data-testid=row]").filter({ has: page.locator(`a[href="#/goals/${id}"]`) });
        await row.waitFor({ timeout: 5_000 });
        return row.evaluate((element) => ({
          state: element.querySelector("[data-testid=goal-state]")?.textContent ?? null,
          condition: element.querySelector(".sub.wrap-line")?.textContent ?? null,
          progress: element.querySelector("a")?.getAttribute("aria-label") ?? "",
        }));
      };
      const seen = {};
      for (const id of ["G6", "G1"]) {
        const row = await goalRow(id);
        await openApp(page, "#/talk/ag-1?goal=" + id, "&hub=round22");
        const detail = page.getByTestId("screen-goal");
        await detail.waitFor({ timeout: 5_000 });
        const page_ = await detail.evaluate((element) => ({
          head: element.querySelector(".detail-head [data-testid=state]")?.closest(".sub")?.textContent ?? null,
          condition: [...element.querySelectorAll(".box")].find((box) => box.querySelector(".box-head")?.textContent === "왜")?.querySelector(".box-text")?.textContent ?? null,
          refs: /#\d/.test(element.textContent ?? ""),
        }));
        seen[id] = { row, page: page_ };
        check(row.state === page_.head && row.condition === page_.condition && !page_.refs, id + ": " + JSON.stringify(seen[id]));
      }
      check(seen.G6.row.progress.includes("14/16") && seen.G6.page.head === "대기 · 16일 전" && /^진행 중 · /.test(seen.G1.page.head ?? ""), "G6 " + JSON.stringify(seen.G6) + ", G1 " + JSON.stringify(seen.G1));
      return Object.entries(seen).map(([id, look]) => id + " row " + look.row.state + " " + (look.row.progress ?? "") + " = head " + look.page.head + ", condition " + JSON.stringify(look.row.condition)).join("; ");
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
      check(look.width === Math.min(460, look.column) && look.border === "1px solid" && look.radius === "14px", `the card is ${look.width} px in a ${look.column} px column, ${look.border}, ${look.radius}`);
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
      check(JSON.stringify(asks.text) === JSON.stringify(["가족만*", "친구까지", "링크 받은 사람 모두"]) && asks.radius === "12px" && asks.textGap === 10 && asks.onePerLine, "the text tiles read " + JSON.stringify(asks));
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
    await step("tap a goal's title: its detail opens", async () => {
      await card("G7").getByRole("button", { name: "가족 사진첩 정리" }).click();
      await page.waitForFunction(() => location.hash === "#/items/G7");
      await page.goBack();
      await card("G9").waitFor();
      return "#/items/G7";
    });
    await step("tap the done goal's file strip: its detail opens (the file view is lina-app#40's)", async () => {
      await card("G9").getByRole("button", { name: "이사 체크리스트.pdf" }).click();
      await page.waitForFunction(() => location.hash === "#/items/G9");
      await page.goBack();
      await card("G9").waitFor();
      return "#/items/G9";
    });
    await step("read and tap the report row: document mark, conclusion, the agent's action; it opens the report", async () => {
      const report = page.getByTestId("agent-talk").locator(".talk-card").getByTestId("report-card");
      const look = await report.evaluate((element) => ({ tag: element.tagName, title: element.querySelector(".item-card-title").innerText.trim(), status: element.querySelector(".item-card-status").innerText.replace(/\s+/g, " ").trim(), mark: Math.round(element.querySelector(".item-card-mark").getBoundingClientRect().width), face: element.querySelector(".item-card-status").firstElementChild.classList.contains("mark") }));
      check(look.tag === "A" && look.title === "차트, 흐름도, 확인 기록까지" && look.status.endsWith("읽어만 보시면 돼요.") && look.face && look.mark === 26, "the report row reads " + JSON.stringify(look));
      await report.click();
      await page.waitForFunction(() => location.hash === "#/reports/rep_5e1f0a7c2b90");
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
    const viewer = () => (wide ? page.getByTestId("report-inspector") : page.getByTestId("detail-frame"));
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
        const edge = await page.getByTestId("report-resize").boundingBox();
        const before = Number(await page.getByTestId("report-resize").getAttribute("aria-valuenow"));
        await page.mouse.move(edge.x + 4, edge.y + 200);
        await page.mouse.down();
        await page.mouse.move(edge.x - 160, edge.y + 200, { steps: 8 });
        await page.mouse.up();
        const after = Number(await page.getByTestId("report-resize").getAttribute("aria-valuenow"));
        check(after > before + 100, "the width went " + before + " -> " + after);
        // Past its widest (lina-app#274): it stops where the chat keeps 360 px inside its line, and says so.
        await page.mouse.move(edge.x - 160, edge.y + 200);
        await page.mouse.down();
        await page.mouse.move(edge.x - 900, edge.y + 200, { steps: 8 });
        await page.mouse.up();
        const separator = await page.getByTestId("report-resize").evaluate((element) => ({ now: Number(element.getAttribute("aria-valuenow")), max: Number(element.getAttribute("aria-valuemax")), min: Number(element.getAttribute("aria-valuemin")) }));
        const [chat, drawn] = await Promise.all([page.getByTestId("agent-talk").boundingBox(), viewer().boundingBox()]);
        check(separator.max >= separator.min && separator.now === separator.max && Math.abs(drawn.width - separator.max) < 0.5 && chat.width >= 360, "at its widest " + JSON.stringify(separator) + ", inspector " + drawn.width + " px, chat " + chat.width + " px");
        // Back to where the first drag left it, so the steps after read the width they always have.
        const widestEdge = await page.getByTestId("report-resize").boundingBox();
        await page.mouse.move(widestEdge.x + 4, edge.y + 200);
        await page.mouse.down();
        await page.mouse.move(edge.x - 160, edge.y + 200, { steps: 8 });
        await page.mouse.up();
        const restored = Number(await page.getByTestId("report-resize").getAttribute("aria-valuenow"));
        check(Math.abs(restored - after) <= 1, "back from its widest the width is " + restored + ", not " + after);
        // A window narrowed under it: the inspector gives way so the chat keeps its 360 px, and takes its width back after.
        const size = page.viewportSize();
        await page.setViewportSize({ width: 1100, height: size.height });
        await page.waitForFunction((width) => Number(document.querySelector("[data-testid=report-resize]").getAttribute("aria-valuenow")) < width, restored);
        const narrowed = await page.getByTestId("report-resize").evaluate((element) => ({ now: Number(element.getAttribute("aria-valuenow")), max: Number(element.getAttribute("aria-valuemax")) }));
        const narrowChat = await page.getByTestId("agent-talk").boundingBox();
        check(narrowed.now === narrowed.max && narrowChat.width >= 360, "at 1100 " + JSON.stringify(narrowed) + ", chat " + narrowChat.width + " px");
        // Too narrow for the chat's 360 px, its line and the inspector's 320 px (lina-app#274): at 920 the report alone is
        // the narrow screen's sheet over a window that stays wide; 닫기 leaves the chat and the kept width as they were; at
        // 921 the inspector stands again at its narrowest.
        const frame = page.getByTestId("detail-frame");
        const asSheet = async (at) => {
          await frame.waitFor();
          await frame.evaluate((element) => Promise.all(element.getAnimations().map((animation) => animation.finished)));
          const look = await page.evaluate(() => ({ frame: document.querySelector("[data-testid=detail-frame]")?.getAttribute("data-frame"), height: document.querySelector("[data-testid=detail-frame]")?.getAttribute("data-height"), inspector: Boolean(document.querySelector("[data-testid=report-inspector]")), wide: Boolean(document.querySelector("[data-layout=wide]")), overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth }));
          check(look.frame === "sheet" && look.height === "half" && !look.inspector && look.wide && look.overflow === 0, "at " + at + " " + JSON.stringify(look));
          return look;
        };
        await page.setViewportSize({ width: 920, height: size.height });
        await asSheet(920);
        await frame.getByTestId("frame-close").click();
        await frame.waitFor({ state: "detached" });
        const stored = await page.evaluate(() => localStorage.getItem("lina.report.width"));
        check(new URL(page.url()).hash === "#/talk/ag-1" && stored === String(restored), "closed at 920: " + page.url() + ", kept " + stored);
        await page.getByTestId("report-card").first().click();
        await asSheet(920);
        await page.setViewportSize({ width: 921, height: size.height });
        await page.getByTestId("report-inspector").waitFor();
        const narrowest = await page.getByTestId("report-resize").evaluate((element) => Number(element.getAttribute("aria-valuenow")));
        const chat921 = await page.getByTestId("agent-talk").boundingBox();
        check(narrowest === 320 && chat921.width >= 360 && (await frame.count()) === 0, "at 921 the inspector is " + narrowest + " px, chat " + chat921.width + " px");
        await page.setViewportSize(size);
        await page.waitForFunction((width) => Number(document.querySelector("[data-testid=report-resize]").getAttribute("aria-valuenow")) === width, restored);
        return before + " -> " + after + " px; widest " + separator.max + " px, chat " + chat.width + " px; back to " + restored + "; at 1100 " + narrowed.now + " px, chat " + narrowChat.width + " px; at 920 the sheet, closed and reopened; at 921 the inspector at " + narrowest + " px, chat " + chat921.width + " px";
      }
      const bar = await page.getByTestId("report-sheet-bar").boundingBox();
      await page.mouse.move(bar.x + 40, bar.y + bar.height / 2);
      await page.mouse.down();
      await page.mouse.move(bar.x + 40, bar.y - 250, { steps: 8 });
      await page.mouse.up();
      await page.waitForFunction(() => document.querySelector("[data-testid=detail-frame]")?.getAttribute("data-height") === "full");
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
      await page.waitForFunction(([selector, old]) => document.querySelector(selector)?.getAttribute("src") !== old, [(wide ? "[data-testid=report-inspector]" : "[data-testid=detail-frame]") + " .report-body img", before], { timeout: 10_000 });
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
      await page.getByTestId("report-resize").focus();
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
