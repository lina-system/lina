// Scroll bench for the chat's floating layer (lina#669): two builds of the app, A (before) and C (after), each scrolled
// for 20 s under the composer and the docked approval card in headless Chromium and WebKit, at 1440x900 and 390x844.
//
//   node scripts/scroll-bench.mjs --a <dist of A> --c <dist of C> [--runs 5] [--seconds 20] [--engines chromium,webkit] [--gpu hardware|software] [--out <dir>]
//
// Per run it records the frames the page drew (requestAnimationFrame) and the work behind them:
// - Chromium: a performance trace. Main thread is the busy time of the page's renderer main thread; GPU is the busy time
//   of the GPU process's main and display compositor threads (headless Chromium draws on the GPU process, so this is the
//   time spent producing frames there, not time measured on the graphics chip).
//   Chromium draws on the machine's GPU through ANGLE (Metal on a Mac); `--gpu software` leaves it on SwiftShader, a GPU
//   emulated on the CPU, which headless Chromium uses by default.
// - WebKit: Playwright cannot trace WebKit, so main thread is the CPU time of WebKit's web content process and GPU the CPU
//   time of its GPU process, read from the operating system before and after the run.
// A long frame is a frame interval of more than 1.5 vsyncs at 60 Hz (25 ms): a frame that took longer than 16.7 ms and
// missed its vsync. The table gives the median of the runs, C against A, the spread of main-thread time across runs, and
// whether C is within the bar of lina#669: long frames within A's count +10%, and at most 2 ms of GPU time per frame added
// over A on the real GPU. Headless WebKit draws no backdrop blur, so its numbers are a limit of the measurement, not a pass.
import { execFileSync } from "node:child_process";
import { createReadStream, existsSync, mkdirSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { extname, join, normalize, resolve } from "node:path";
import { chromium, webkit } from "@playwright/test";

const arg = (name, fallback) => { const i = process.argv.indexOf(`--${name}`); return i > 0 ? process.argv[i + 1] : fallback; };
const DISTS = { A: arg("a"), C: arg("c") };
const RUNS = Number(arg("runs", "5")), SECONDS = Number(arg("seconds", "20")), OUT = resolve(arg("out", "scroll-bench"));
if (!DISTS.A || !DISTS.C) throw new Error("usage: scroll-bench.mjs --a <dist> --c <dist> [--runs n] [--seconds s] [--out dir]");
const SIZES = [{ name: "1440x900", width: 1440, height: 900 }, { name: "390x844", width: 390, height: 844 }];
const ENGINES = Object.fromEntries(Object.entries({ chromium, webkit }).filter(([name]) => arg("engines", "chromium,webkit").split(",").includes(name)));
const VSYNC = 1000 / 60, LONG = 1.5 * VSYNC, BAND_PX = 4000, SPEED_PX = 1600;
const GPU = arg("gpu", "hardware");
const LAUNCH = { chromium: GPU === "hardware" ? ["--use-angle=metal", "--enable-gpu", "--ignore-gpu-blocklist"] : [], webkit: [] };
const BAR = { long: 1.1, gpuAddedMs: 2 };
const TYPES = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".json": "application/json", ".svg": "image/svg+xml", ".png": "image/png", ".webmanifest": "application/manifest+json", ".woff2": "font/woff2", ".mjs": "text/javascript", ".wasm": "application/wasm" };

/** Serves a built app at /app/, as the hub does. */
function serve(dist) {
  const root = resolve(dist);
  const server = createServer((req, res) => {
    const path = decodeURIComponent(new URL(req.url, "http://x").pathname).replace(/^\/app\/?/, "");
    let file = normalize(join(root, path));
    if (!file.startsWith(root) || !existsSync(file) || statSync(file).isDirectory()) file = join(root, "index.html");
    res.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream" });
    createReadStream(file).pipe(res);
  });
  return new Promise((ok) => server.listen(0, "127.0.0.1", () => ok({ server, url: `http://127.0.0.1:${server.address().port}/app/` })));
}

/**
 * CPU seconds of each web content and GPU process of Playwright's WebKit, by pid. They run as services of the system
 * (their parent is launchd), so they are found by the path of Playwright's WebKit build, not as children of the browser.
 */
function webkitCpu() {
  const kinds = new Map();
  for (const line of execFileSync("ps", ["-A", "-o", "pid=,time=,comm="], { encoding: "utf8" }).trim().split("\n")) {
    const [pid, time, ...comm] = line.trim().split(/\s+/), name = comm.join(" ");
    const kind = /ms-playwright\/webkit-.*WebKit\.WebContent/.test(name) ? "main" : /ms-playwright\/webkit-.*WebKit\.GPU/.test(name) ? "gpu" : null;
    if (kind) kinds.set(pid, { kind, seconds: time.split(":").map(Number).reduce((sum, part) => sum * 60 + part, 0) });
  }
  return kinds;
}
/** CPU ms each kind of process spent between two readings, over the processes alive at both. */
function spent(before, after) {
  const out = { main: 0, gpu: 0 };
  for (const [pid, now] of after) { const was = before.get(pid); if (was) out[now.kind] += (now.seconds - was.seconds) * 1000; }
  return out;
}

/** Busy time, in ms, of the threads matching `thread` inside [from, to] (trace microseconds): the union of their top-level tasks. */
function busy(events, threads, from, to) {
  let total = 0;
  for (const key of threads) {
    const spans = events.filter((e) => e.ph === "X" && `${e.pid}:${e.tid}` === key && (e.cat ?? "").split(",").includes("toplevel"))
      .map((e) => [Math.max(e.ts, from), Math.min(e.ts + (e.dur ?? 0), to)]).filter(([a, b]) => b > a).sort((x, y) => x[0] - y[0]);
    let end = -Infinity;
    for (const [a, b] of spans) { if (a >= end) { total += b - a; end = b; } else if (b > end) { total += b - end; end = b; } }
  }
  return total / 1000;
}

function fromTrace(buffer) {
  const events = JSON.parse(buffer.toString()).traceEvents;
  const stamp = (message) => events.find((e) => e.name === "TimeStamp" && e.args?.data?.message === message);
  const [start, end] = [stamp("bench-start"), stamp("bench-end")];
  if (!start || !end) throw new Error("the trace holds no bench marks");
  const names = new Map(events.filter((e) => e.ph === "M" && e.name === "thread_name").map((e) => [`${e.pid}:${e.tid}`, e.args.name]));
  const processes = new Map(events.filter((e) => e.ph === "M" && e.name === "process_name").map((e) => [e.pid, e.args.name]));
  const main = [...names].filter(([key, name]) => name === "CrRendererMain" && key.startsWith(`${start.pid}:`)).map(([key]) => key);
  const gpu = [...names].filter(([key, name]) => /^(CrGpuMain|VizCompositorThread)$/.test(name) && /GPU/i.test(processes.get(Number(key.split(":")[0])) ?? "")).map(([key]) => key);
  return { main: busy(events, main, start.ts, end.ts), gpu: busy(events, gpu, start.ts, end.ts), gpuThreads: gpu.length };
}

/** In the page: holds the window at the end, then scrolls a band above the end up and down at a steady speed. */
async function scroll(page, seconds, marks) {
  return page.evaluate(([seconds, band, speed, marks]) => new Promise((done) => {
    const el = document.querySelector(document.querySelector(".stack") ? ".phone-main" : ".agent-talk-turns");
    const max = el.scrollHeight - el.clientHeight, reach = Math.min(band, max), period = (2 * reach) / speed;
    const times = [];
    if (marks) console.timeStamp("bench-start");
    let t0 = null;
    const step = (t) => {
      t0 ??= t; times.push(t);
      const s = (t - t0) / 1000;
      if (s >= seconds) { if (marks) console.timeStamp("bench-end"); done({ times, reach }); return; }
      const phase = (s % period) / period, out = phase < 0.5 ? phase * 2 : 2 - phase * 2;
      el.scrollTop = max - reach * out;
      requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  }), [seconds, BAND_PX, SPEED_PX, marks]);
}

async function run(engine, server, size, url) {
  const context = await server.browser.newContext({ viewport: { width: size.width, height: size.height }, deviceScaleFactor: 2, serviceWorkers: "block", colorScheme: "light" });
  const page = await context.newPage();
  await page.goto(`${url}?source=synthetic&chat=long#/talk/ag-1`);
  await page.locator(".item-card.is-docked").waitFor();
  await page.evaluate(() => Promise.all(document.getAnimations().filter((a) => a.effect?.getComputedTiming().endTime !== Infinity).map((a) => a.finished)));
  await scroll(page, 2, false);
  let measured;
  if (engine === "chromium") {
    await server.browser.startTracing(page, { categories: ["toplevel", "devtools.timeline", "disabled-by-default-devtools.timeline", "gpu", "viz"] });
    const drawn = await scroll(page, SECONDS, true);
    measured = { ...drawn, ...fromTrace(await server.browser.stopTracing()) };
  } else {
    const before = webkitCpu();
    const drawn = await scroll(page, SECONDS, false);
    measured = { ...drawn, ...spent(before, webkitCpu()) };
  }
  await context.close();
  const gaps = measured.times.slice(1).map((t, i) => t - measured.times[i]);
  const frames = measured.times.length;
  return { frames, long: gaps.filter((g) => g > LONG).length, worst: Math.max(...gaps), mainPerFrame: measured.main / frames, gpuPerFrame: measured.gpu / frames, reach: measured.reach };
}

const median = (xs) => { const s = [...xs].sort((a, b) => a - b), m = s.length >> 1; return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2; };

async function main() {
  mkdirSync(OUT, { recursive: true });
  const served = { A: await serve(DISTS.A), C: await serve(DISTS.C) };
  const rows = [], log = [];
  for (const engine of Object.keys(ENGINES)) {
    const launched = await ENGINES[engine].launchServer({ headless: true, args: LAUNCH[engine] });
    const server = { browser: await ENGINES[engine].connect(launched.wsEndpoint()) };
    for (const size of SIZES) {
      const runs = { A: [], C: [] };
      // A and C alternate, so a slow minute of the machine falls on both.
      for (let i = 0; i < RUNS; i += 1) for (const v of i % 2 ? ["C", "A"] : ["A", "C"]) {
        const r = await run(engine, server, size, served[v].url);
        runs[v].push(r); log.push({ engine, size: size.name, variant: v, run: i, ...r });
        console.log(`${engine} ${size.name} ${v} #${i}: ${r.frames} frames, ${r.long} long, main ${r.mainPerFrame.toFixed(2)} ms/frame, gpu ${r.gpuPerFrame.toFixed(2)} ms/frame`);
      }
      const med = (v, key) => median(runs[v].map((r) => r[key]));
      const row = { engine, size: size.name };
      for (const key of ["frames", "long", "mainPerFrame", "gpuPerFrame"]) row[key] = { A: med("A", key), C: med("C", key) };
      row.mainSpread = Object.fromEntries(["A", "C"].map((v) => [v, [Math.min(...runs[v].map((r) => r.mainPerFrame)), Math.max(...runs[v].map((r) => r.mainPerFrame))]]));
      row.pass = engine === "webkit" ? null : { long: row.long.C <= row.long.A * BAR.long, gpu: row.gpuPerFrame.C - row.gpuPerFrame.A <= BAR.gpuAddedMs && GPU === "hardware" };
      rows.push(row);
    }
    await server.browser.close(); await launched.close();
  }
  for (const { server } of Object.values(served)) server.close();
  writeFileSync(join(OUT, "runs.json"), JSON.stringify(log, null, 2));
  writeFileSync(join(OUT, "summary.json"), JSON.stringify(rows, null, 2));
  const f = (x) => x.toFixed(2), range = ([lo, hi]) => `${f(lo)} to ${f(hi)}`;
  const verdict = (r) => (!r.pass ? "not measured: no blur drawn" : r.pass.long && r.pass.gpu ? "yes" : `no (${Object.entries(r.pass).filter(([, ok]) => !ok).map(([k]) => k).join(", ")})`);
  const table = [
    `Median of ${RUNS} runs of ${SECONDS} s each. Long frames: intervals over 25 ms (a missed vsync at 60 Hz). Chromium: main thread and GPU process busy time from a trace, ${GPU === "hardware" ? "drawing on the GPU of the machine" : "drawing on SwiftShader (a GPU emulated on the CPU)"}. WebKit: CPU time of the web content and GPU processes; headless WebKit draws no backdrop blur. Bar: long frames within A +10%, GPU added by C at most 2 ms per frame.`,
    "",
    "| Engine | Size | Frames A / C | Long frames A / C | Main ms/frame A / C (runs A; runs C) | GPU ms/frame A / C (added) | Within the bar |",
    "| --- | --- | --- | --- | --- | --- | --- |",
    ...rows.map((r) => `| ${r.engine} | ${r.size} | ${r.frames.A} / ${r.frames.C} | ${r.long.A} / ${r.long.C} | ${f(r.mainPerFrame.A)} / ${f(r.mainPerFrame.C)} (${range(r.mainSpread.A)}; ${range(r.mainSpread.C)}) | ${f(r.gpuPerFrame.A)} / ${f(r.gpuPerFrame.C)} (${r.gpuPerFrame.C >= r.gpuPerFrame.A ? "+" : ""}${f(r.gpuPerFrame.C - r.gpuPerFrame.A)}) | ${verdict(r)} |`),
  ].join("\n");
  writeFileSync(join(OUT, "table.md"), `${table}\n`);
  console.log(`\n${table}`);
}

await main();
