import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { PINNED_FLAGS } from "../run.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const jar = process.env.TLA2TOOLS;
export const skip = !jar && "set TLA2TOOLS to the path of tla2tools.jar to run TLC";

const RULES = /^(INVARIANTS?|PROPERTY|PROPERTIES|CHECK_DEADLOCK)$/;

const exitClass = (status: number | null) =>
  status === 0 ? 0 : status === 11 || status === 12 || status === 13 ? 1 : 2;

const stepsIn = (text: string) =>
  Math.max((text.match(/^State \d+: (?!Stuttering$)/gm)?.length ?? 0) - 1, 0) +
  (text.match(/^Back to state \d+: </gm)?.length ?? 0);

function properties(cfg: string) {
  const names: string[] = [];
  let section = "";
  for (const line of cfg.split("\n")) {
    section = line.match(/^[A-Z_]+/)?.[0] ?? section;
    if (/^PROPERT(Y|IES)$/.test(section))
      for (const word of line.trim().split(/\s+/)) if (word && word !== section) names.push(word);
  }
  return names;
}

const DEFAULT_TLC_TIMEOUT_MS = 120_000;
export const tlcTimeoutMs = () => {
  const raw = Number(process.env.STATECHART_TEST_TLC_TIMEOUT_MS);
  return Number.isFinite(raw) && raw > 0 ? raw : DEFAULT_TLC_TIMEOUT_MS;
};
const timeoutError = (testName: string, phase: string, limitMs: number, output: string) =>
  `${testName}: ${phase} timed out after ${limitMs} ms.${output.trim() ? `\nTLC output so far:\n${output.trim()}` : ""}`;
const TIMEOUT_TEXT = /timed out after \d+ ms/;
export const statechartEnv = (
  extra: NodeJS.ProcessEnv = {},
  timeoutMs = tlcTimeoutMs(),
): NodeJS.ProcessEnv => ({
  ...process.env,
  STATECHART_TLC_TIMEOUT_MS: String(timeoutMs),
  ...extra,
});
export function childTestEnv(extra: NodeJS.ProcessEnv = {}): NodeJS.ProcessEnv {
  const { NODE_TEST_CONTEXT: _ctx, ...rest } = process.env;
  return { ...rest, ...extra };
}
export function checkTimeout(
  r: { error?: Error | undefined; stdout?: string | null; stderr?: string | null },
  testName: string,
  phase: string,
  timeoutMs = tlcTimeoutMs(),
): void {
  const out = `${r.stdout ?? ""}${r.stderr ?? ""}`;
  if ((r.error && "code" in r.error && r.error.code === "ETIMEDOUT") || TIMEOUT_TEXT.test(out))
    assert.fail(timeoutError(testName, phase, timeoutMs, out));
}
export async function withTlcTimeout<T>(
  testName: string,
  phase: string,
  fn: () => Promise<T>,
  timeoutMs = tlcTimeoutMs(),
): Promise<T> {
  const saved = process.env.STATECHART_TLC_TIMEOUT_MS;
  process.env.STATECHART_TLC_TIMEOUT_MS = String(timeoutMs);
  try {
    return await fn();
  } catch (error) {
    if (error instanceof Error && TIMEOUT_TEXT.test(error.message) && !error.message.startsWith(`${testName}:`))
      assert.fail(timeoutError(testName, phase, timeoutMs, error.message));
    throw error;
  } finally {
    if (saved === undefined) delete process.env.STATECHART_TLC_TIMEOUT_MS;
    else process.env.STATECHART_TLC_TIMEOUT_MS = saved;
  }
}
export function spawnBounded(
  command: string,
  args: string[],
  {
    cwd,
    env = process.env,
    testName,
    phase,
    timeoutMs = tlcTimeoutMs(),
    limitMs = timeoutMs,
    signal,
  }: {
    cwd?: string;
    env?: NodeJS.ProcessEnv;
    testName: string;
    phase: string;
    timeoutMs?: number;
    limitMs?: number;
    signal?: AbortSignal;
  },
): Promise<{ status: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { cwd, stdio: ["ignore", "pipe", "pipe"], env });
    const stdout: Buffer[] = [];
    const stderr: Buffer[] = [];
    let settled = false;
    let timedOut = false;
    let stopping = false;
    let killTimer: NodeJS.Timeout | undefined;
    let settleTimer: NodeJS.Timeout | undefined;
    const output = () => ({
      stdout: Buffer.concat(stdout).toString(),
      stderr: Buffer.concat(stderr).toString(),
    });
    const finish = (fn: () => void) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      clearTimeout(killTimer);
      clearTimeout(settleTimer);
      signal?.removeEventListener("abort", onAbort);
      fn();
    };
    const rejectTimeout = () => {
      const { stdout: o, stderr: e } = output();
      finish(() =>
        reject(new assert.AssertionError({ message: timeoutError(testName, phase, limitMs, `${o}${e}`) })),
      );
    };
    const stopChild = (settle: () => void) => {
      if (stopping) return;
      stopping = true;
      clearTimeout(timer);
      child.kill("SIGTERM");
      killTimer = setTimeout(() => {
        if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
        settleTimer = setTimeout(settle, 1_000);
        settleTimer.unref?.();
      }, 500);
      killTimer.unref?.();
    };
    const onAbort = () =>
      stopChild(() => {
        const { stdout: o, stderr: e } = output();
        finish(() => resolve({ status: null, stdout: o, stderr: e }));
      });
    const timer = setTimeout(() => {
      timedOut = true;
      stopChild(rejectTimeout);
    }, timeoutMs);
    timer.unref?.();
    child.stdout.on("data", (b: Buffer) => stdout.push(b));
    child.stderr.on("data", (b: Buffer) => stderr.push(b));
    child.on("error", (error) => finish(() => reject(error)));
    child.on("close", (status) => {
      if (timedOut) {
        rejectTimeout();
        return;
      }
      const { stdout: o, stderr: e } = output();
      finish(() => {
        if (!signal?.aborted && TIMEOUT_TEXT.test(`${o}${e}`))
          reject(
            new assert.AssertionError({
              message: timeoutError(testName, phase, limitMs, `${o}${e}`),
            }),
          );
        else resolve({ status, stdout: o, stderr: e });
      });
    });
    if (signal) {
      if (signal.aborted) onAbort();
      else signal.addEventListener("abort", onAbort, { once: true });
    }
  });
}

export function writeHangingJava(
  dir: string,
  stdout = "TLC progress: 42 states found\n",
  stderr = "hung-step-stderr\n",
): string {
  const file = path.join(dir, "fake-java.sh");
  const sh = (s: string) => `'${s.replaceAll("'", "'\\''")}'`;
  fs.writeFileSync(
    file,
    `#!/bin/sh\ntrap '' TERM\nprintf '%s' ${sh(stdout)}\nprintf '%s' ${sh(stderr)} >&2\nexec sleep 60\n`,
  );
  fs.chmodSync(file, 0o755);
  return file;
}

function tlc(dir: string, module: string, cfg: string, testName: string, timeoutMs: number) {
  const run = `alone-${fs.readdirSync(dir).length}`;
  const file = path.join(dir, `${run}.cfg`);
  fs.writeFileSync(file, cfg);
  const tmp = path.join(dir, `${run}-tmp`);
  fs.mkdirSync(tmp);
  const r = spawnSync(
    process.env.JAVA ?? "java",
    [
      `-Djava.io.tmpdir=${tmp}`,
      "-cp",
      jar ?? "",
      "tlc2.TLC",
      ...PINNED_FLAGS,
      "-config",
      file,
      "-metadir",
      path.join(dir, `${run}-meta`),
      module,
    ],
    { cwd: dir, encoding: "utf8", timeout: timeoutMs, killSignal: "SIGKILL" },
  );
  checkTimeout(r, testName, `plain TLC run (${module})`, timeoutMs);
  const out = (r.stdout ?? "") + (r.stderr ?? "");
  const temporal = properties(cfg);
  const broke =
    out.match(/^Error: (?:Invariant|Action property|Property) (\S+) is violated/m)?.[1] ??
    (/^Error: Deadlock reached\./m.test(out) ? "NoDeadlock" : undefined) ??
    (/^Error: Temporal properties were violated\./m.test(out) && temporal.length === 1
      ? temporal[0]
      : undefined);
  return { status: r.status, out, broke, steps: stepsIn(out) };
}

function alone(cfg: string, rule: string) {
  const lines: string[] = [];
  let section = "";
  for (const line of cfg.split("\n")) {
    section = line.match(/^[A-Z_]+/)?.[0] ?? section;
    if (!RULES.test(section)) lines.push(line);
  }
  if (rule !== "NoDeadlock")
    lines.push(
      `${properties(cfg).includes(rule) ? "PROPERTY" : "INVARIANT"} ${rule}`,
      "CHECK_DEADLOCK FALSE",
    );
  return `${lines.join("\n")}\n`;
}

export type Verdict = {
  status: number | null;
  breaks: Map<string, number>;
  holds: string[];
  unchecked: string[];
  chart: string;
  report: string;
};

export function agrees(
  module: string,
  files: { [name: string]: string[] },
  cfg: string,
  testName = module,
  plainTimeoutMs?: number,
): Verdict {
  const timeoutMs = tlcTimeoutMs();
  const plainLimit = plainTimeoutMs ?? timeoutMs;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-plain-"));
  try {
    for (const [name, lines] of Object.entries(files))
      fs.writeFileSync(path.join(dir, `${name}.tla`), `${lines.join("\n")}\n`);
    fs.writeFileSync(path.join(dir, `${module}.cfg`), cfg);
    const out = path.join(dir, "out");
    const cli = spawnSync(
      process.execPath,
      [path.join(here, "../statechart.ts"), path.join(dir, `${module}.tla`), "--out", out],
      {
        encoding: "utf8",
        timeout: timeoutMs * 4,
        env: statechartEnv({}, timeoutMs),
      },
    );
    checkTimeout(cli, testName, `statechart (${module})`, timeoutMs);
    const plain = tlc(dir, module, cfg, testName, plainLimit);
    const report = fs.existsSync(out) ? fs.readFileSync(path.join(out, "report.md"), "utf8") : "";
    const shown = `${cli.stderr}${report}`;
    assert.equal(
      cli.status,
      exitClass(plain.status),
      `TLC says:\n${plain.out}\nThe command says:\n${shown}`,
    );
    assert.doesNotMatch(shown, /Chart\w*Mark/);
    if (cli.status !== 2) assert.equal(cli.stderr, "");
    if (!report) assert.match(cli.stderr, /TLC could not check/);
    if (cli.status === 2) {
      const error = plain.out.match(/^Error: .*$/m)?.[0];
      assert.ok(
        error && shown.includes(error),
        `TLC says:\n${plain.out}\nThe command says:\n${shown}`,
      );
    }

    const breaks = new Map<string, number>();
    const bounded = new Set<string>();
    for (const [, rule, body] of report.matchAll(/^## (\S+) breaks\n(.*)$/gm)) {
      const said = body.match(/has (\d+) steps?:/)?.[1];
      const file = body.match(/ is in (tlc-\S+\.out)\./)?.[1];
      if (!file) {
        breaks.set(rule, Number(said));
        continue;
      }
      const text = fs.readFileSync(path.join(out, file), "utf8");
      if (said) assert.equal(Number(said), stepsIn(text), rule);
      if (/^Semantic processing of module ChartBound$/m.test(text)) bounded.add(rule);
      breaks.set(rule, stepsIn(text));
    }
    const list = (title: string) =>
      report
        .match(new RegExp(`^## ${title}\\n(.*)$`, "m"))?.[1]
        .split(", ")
        .sort() ?? [];
    const holds = list("Rules that hold");
    const unchecked = list("Rules not checked");
    const chartFile = path.join(out, "chart.mmd");
    const chart = fs.existsSync(chartFile) ? fs.readFileSync(chartFile, "utf8") : "";
    if (plain.broke) assert.equal(breaks.get(plain.broke), plain.steps, shown);
    for (const rule of holds) {
      const r = tlc(dir, module, alone(cfg, rule), testName, plainLimit);
      assert.equal(r.status, 0, `${rule} holds in the report, but TLC says:\n${r.out}`);
    }
    for (const [rule, steps] of breaks) {
      const r = tlc(dir, module, alone(cfg, rule), testName, plainLimit);
      assert.equal(r.broke, rule, `${rule} breaks in the report, but TLC says:\n${r.out}`);
      if (!bounded.has(rule)) assert.equal(steps, r.steps, rule);
    }
    return { status: cli.status, breaks, holds, unchecked, chart, report };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}
