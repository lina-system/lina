import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { plainText } from "../backends.ts";
import { readMessages } from "../frontends.ts";
import { childTestEnv, spawnBounded, statechartEnv, tlcTimeoutMs } from "./tlc.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const corpus = path.join(here, "corpus");
const skip = !process.env.TLA2TOOLS && "set TLA2TOOLS to the path of tla2tools.jar to run TLC";
const read = (file: string) => fs.readFileSync(file, "utf8");
const maybe = (file: string) => (fs.existsSync(file) ? read(file) : "");
const plain = (text: string) => [...plainText(readMessages(text))].join("");

const steady = (text: string) =>
  text
    .replace(/"chart-[0-9a-f]{32}"/g, '"chart"')
    .replace(/\bfp \d+ and seed -?\d+/g, "fp _ and seed _")
    .replace(/\[pid: \d+\]/g, "[pid: _]")
    .replace(/\d{4}-\d\d-\d\d \d\d:\d\d:\d\d/g, "_")
    .replace(/ \([\d,]+ d?s\/min\)/g, "")
    .replace(/ in (?:\d+d \d\dh|\d\dh \d\dmin|\d\dmin \d\ds|\d\ds) at /g, " in _ at ");

test(
  "each corpus spec's TLC output reads as plain TLC prints it at -workers 1",
  { skip, concurrency: 4 },
  async (t) => {
    const specs = process.env.STATECHART_TEST_TLC_SPEC
      ? [process.env.STATECHART_TEST_TLC_SPEC]
      : fs.readdirSync(corpus);
    await Promise.all(
      specs.map((name) =>
        t.test(name, async () => {
          const dir = path.join(corpus, name);
          const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-plain-"));
          const [tool, twin, out] = ["tool", "plain", "out"].map((f) => path.join(tmp, f));
          fs.mkdirSync(tool);
          fs.mkdirSync(twin);
          const timeoutMs = tlcTimeoutMs();
          const view = path.join(dir, "view.mjs");
          const r = await spawnBounded(
            process.execPath,
            [
              path.join(here, "../statechart.ts"),
              path.join(dir, `${name}.tla`),
              ...(fs.existsSync(view) ? ["--view", view] : []),
              "--out",
              out,
            ],
            {
              env: statechartEnv(
                {
                  JAVA: path.join(here, "java.ts"),
                  STATECHART_JAVA: process.env.JAVA ?? "java",
                  STATECHART_RECORD: tool,
                  STATECHART_PLAIN: twin,
                  STATECHART_JAVA_TIMEOUT_MS: String(timeoutMs),
                },
                timeoutMs * 3,
              ),
              testName: `${t.name} (${name})`,
              phase: `statechart (${name})`,
              timeoutMs: timeoutMs * 20,
              limitMs: timeoutMs,
            },
          );
          assert.equal(r.stderr, "");
          const runs = fs.readdirSync(twin).filter((f) => f.endsWith(".out"));
          assert.ok(runs.includes("ChartRun.out"), "the drawing run has a plain twin");
          for (const run of runs) {
            const exit = run.replace(/\.out$/, ".exit");
            assert.equal(maybe(path.join(tool, exit)), maybe(path.join(twin, exit)), exit);
            assert.equal(
              steady(plain(read(path.join(tool, run)))),
              steady(read(path.join(twin, run))),
              run,
            );
          }
          assert.equal(
            steady(read(path.join(out, "tlc.out"))),
            steady(`${read(path.join(twin, "verdict-1.out"))}\n`),
          );
          const verdicts = new Set<string>();
          for (const run of runs)
            if (run.startsWith("verdict-")) verdicts.add(steady(`${read(path.join(twin, run))}\n`));
          for (const f of fs.readdirSync(out))
            if (/^tlc-\w+\.out$/.test(f))
              assert.ok(verdicts.has(steady(read(path.join(out, f)))), f);
        }),
      ),
    );
  },
);

test("a hung TLC run inside tlc-out.test.ts fails with the test name and TLC output so far", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-tlc-out-hang-"));
  try {
    const fakeJava = path.join(dir, "fake-java.mjs");
    fs.writeFileSync(
      fakeJava,
      `#!/usr/bin/env node
process.stdout.write("TLC progress: 42 states found\\n");
process.stderr.write("hung-step-stderr\\n");
setInterval(() => {}, 10_000);\n`,
    );
    fs.chmodSync(fakeJava, 0o755);
    const jar = path.join(dir, "fake.jar");
    fs.writeFileSync(jar, "");
    const r = spawnSync(
      process.execPath,
      [
        "--disable-warning=ExperimentalWarning",
        "--test",
        "--test-name-pattern=^each corpus spec|^Login$",
        fileURLToPath(import.meta.url),
      ],
      {
        encoding: "utf8",
        timeout: 15_000,
        env: childTestEnv({
          JAVA: fakeJava,
          TLA2TOOLS: jar,
          STATECHART_TEST_TLC_TIMEOUT_MS: "400",
          STATECHART_TEST_TLC_SPEC: "Login",
        }),
      },
    );
    assert.notEqual(r.status, 0);
    const combined = `${r.stdout}${r.stderr}`;
    assert.match(combined, /Login/);
    assert.match(combined, /timed out after 400 ms/);
    assert.match(combined, /TLC progress: 42 states found/);
    assert.match(combined, /hung-step-stderr/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
