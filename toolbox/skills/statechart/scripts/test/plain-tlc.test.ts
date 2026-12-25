import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { agrees, skip, spawnBounded, writeHangingJava } from "./tlc.ts";

const here = path.dirname(fileURLToPath(import.meta.url));

const late = [
  "---- MODULE Late ----",
  "EXTENDS Naturals, TLC",
  "CONSTANT Mode",
  "VARIABLES x",
  "f == [i \\in 0..2 |-> 0]",
  "Init == x = 0",
  "Grow == x < 5 /\\ x' = x + 1",
  'Bad == x = 3 /\\ \\/ Mode = "assert" /\\ Assert(FALSE, "late error") /\\ x\' = 0',
  '                \\/ Mode = "div" /\\ x\' = 1 \\div 0',
  "Next == Grow \\/ Bad",
  "Small == x < 1",
  "Below == x < 2",
  "InDomain == f[x] = 0",
  "====",
];
const lateCfg = (mode: string, rules: string) =>
  `CONSTANT Mode = "${mode}"\nINIT Init\nNEXT Next\nINVARIANTS ${rules}\n`;

test(
  "a rule that breaks before another rule fails to evaluate breaks in either order",
  { skip },
  (t) => {
    const first = agrees("Late", { Late: late }, lateCfg("none", "Below InDomain"), t.name);
    const last = agrees("Late", { Late: late }, lateCfg("none", "InDomain Below"), t.name);
    assert.equal(first.status, 1);
    assert.deepEqual(first.breaks, new Map([["Below", 2]]));
    assert.deepEqual(first.holds, []);
    assert.deepEqual(first.unchecked, ["InDomain", "NoDeadlock"]);
    assert.deepEqual(last, first);
  },
);

test("a rule that breaks before a step fails to evaluate breaks", { skip }, (t) => {
  for (const mode of ["div", "assert"]) {
    const v = agrees("Late", { Late: late }, lateCfg(mode, "Small"), t.name);
    assert.equal(v.status, 1);
    assert.deepEqual(v.breaks, new Map([["Small", 1]]));
    assert.deepEqual(v.unchecked, ["NoDeadlock"]);
  }
});

const warnPath = (next: string) => [
  "---- MODULE WarnPath ----",
  "EXTENDS Naturals",
  "VARIABLES x",
  "f == [i \\in 0..1 |-> i]",
  "Init == x = 0",
  "One == x < 3 /\\ x' = x + 1",
  "Two == x < 3 /\\ x' = x + 2",
  `Next == ${next}`,
  "Zero == f[x] = 0",
  "====",
];

test("a rule that breaks before it fails to evaluate breaks", { skip }, (t) => {
  const v = agrees(
    "WarnPath",
    { WarnPath: warnPath("One \\/ Two") },
    "INIT Init\nNEXT Next\nINVARIANT Zero\n",
    t.name,
  );
  assert.equal(v.status, 1);
  assert.equal(v.breaks.get("Zero"), 1);
});

test("a rule that fails to evaluate before TLC reaches a break exits 2", { skip }, (t) => {
  for (const deadlock of ["", "CHECK_DEADLOCK FALSE\n"]) {
    const v = agrees(
      "WarnPath",
      { WarnPath: warnPath("Two \\/ One") },
      `INIT Init\nNEXT Next\nINVARIANT Zero\n${deadlock}`,
      t.name,
    );
    assert.equal(v.status, 2);
    assert.deepEqual(v.holds, []);
  }
});

test("a rule that no verdict run checks stays not checked under a SYMMETRY", { skip }, (t) => {
  const v = agrees(
    "Hide",
    {
      Hide: [
        "---- MODULE Hide ----",
        "EXTENDS Naturals, TLC",
        "CONSTANTS a, b, S",
        "VARIABLES x, n",
        "Perms == Permutations(S)",
        "Init == x \\in S /\\ n = 0",
        "Next == n < 4 /\\ n' = n + 1 /\\ UNCHANGED x",
        "Early == n # 1",
        "Bad == x = a",
        'Boom == n < 3 \\/ Assert(FALSE, "boom")',
        "====",
      ],
    },
    "CONSTANTS a = a b = b S = {a, b}\nSYMMETRY Perms\nINIT Init\nNEXT Next\nINVARIANTS Early Boom Bad\n",
    t.name,
  );
  assert.equal(v.status, 1);
  assert.deepEqual(v.breaks, new Map([["Early", 1]]));
  assert.deepEqual(v.holds, []);
  assert.deepEqual(v.unchecked, ["Bad", "Boom", "NoDeadlock"]);
});

test("a deadlock breaks whatever shape the SPECIFICATION has", { skip }, (t) => {
  const live = agrees(
    "Live",
    {
      Live: [
        "---- MODULE Live ----",
        "EXTENDS Naturals",
        "VARIABLE x",
        "Init == x = 0",
        "Next == x < 2 /\\ x' = x + 1",
        "Spec == Init /\\ [][Next]_x",
        "LiveSpec == Spec /\\ WF_x(Next)",
        "TypeOK == x \\in 0..2",
        "====",
      ],
    },
    "SPECIFICATION LiveSpec\nINVARIANT TypeOK\n",
    t.name,
  );
  assert.deepEqual(live.breaks, new Map([["NoDeadlock", 2]]));
  assert.deepEqual(live.holds, ["TypeOK"]);
  for (const next of ["[][Next \\/ Tick]_vars", "[][\\E i \\in 1..2 : Step(i)]_vars"]) {
    const v = agrees(
      "Shape",
      {
        Shape: [
          "---- MODULE Shape ----",
          "EXTENDS Naturals",
          "VARIABLES x, t",
          "vars == <<x, t>>",
          "Init == x = 0 /\\ t = 0",
          "Step(i) == x < 2 /\\ x' = x + i /\\ UNCHANGED t",
          "Next == Step(1)",
          "Tick == t < 1 /\\ t' = 1 /\\ UNCHANGED x",
          `Spec == Init /\\ ${next}`,
          "====",
        ],
      },
      "SPECIFICATION Spec\n",
      t.name,
    );
    assert.equal(v.status, 1);
    assert.ok(v.breaks.has("NoDeadlock"));
  }
});

test("a SPECIFICATION from an INSTANCE checks deadlock and finds none", { skip }, (t) => {
  const v = agrees(
    "Outer",
    {
      Inner: [
        "---- MODULE Inner ----",
        "EXTENDS Naturals",
        "VARIABLE x",
        "Spec == x = 0 /\\ [][x' = (x + 1) % 3]_x",
        "====",
      ],
      Outer: [
        "---- MODULE Outer ----",
        "VARIABLE x",
        "I == INSTANCE Inner",
        "Spec == I!Spec",
        "====",
      ],
    },
    "SPECIFICATION Spec\n",
    t.name,
  );
  assert.equal(v.status, 0);
  assert.deepEqual(v.holds, ["NoDeadlock"]);
});

test("a state at a CONSTRAINT bound is no deadlock", { skip }, (t) => {
  const v = agrees(
    "Bound",
    {
      Bound: [
        "---- MODULE Bound ----",
        "EXTENDS Naturals",
        "VARIABLE x",
        "Init == x = 0",
        "Next == x' = x + 1",
        "Small == x < 3",
        "====",
      ],
    },
    "INIT Init\nNEXT Next\nCONSTRAINT Small\n",
    t.name,
  );
  assert.equal(v.status, 0);
  assert.deepEqual(v.holds, ["NoDeadlock"]);
  assert.doesNotMatch(v.chart, /^ {2}class s\d+ breaks$/m);
});

test(
  "a model with no initial state passes as it does in TLC, and the report says why",
  { skip },
  (t) => {
    const v = agrees(
      "NoInit",
      {
        NoInit: [
          "---- MODULE NoInit ----",
          "EXTENDS Naturals",
          "VARIABLE x",
          "Init == x = 0 /\\ x > 0",
          "Next == x' = x + 1",
          "Small == x < 3",
          "====",
        ],
      },
      "INIT Init\nNEXT Next\nINVARIANT Small\n",
      t.name,
    );
    assert.equal(v.status, 0);
    assert.deepEqual(v.holds, ["NoDeadlock", "Small"]);
    assert.match(
      v.report,
      /^TLC found no state that satisfies Init, so no state can break a rule\.$/m,
    );
  },
);

test(
  "a run after a break stops at the state bound and leaves its rules not checked",
  { skip },
  (t) => {
    const v = agrees(
      "Cycle",
      {
        Cycle: [
          "---- MODULE Cycle ----",
          "EXTENDS Naturals",
          "VARIABLE x",
          "Next == x' = (x + 1) % 100005",
          "Spec == x = 0 /\\ [][Next]_x /\\ WF_x(Next)",
          "Early == x # 3",
          "Back == []<>(x = 0)",
          "====",
        ],
      },
      "SPECIFICATION Spec\nINVARIANT Early\nPROPERTY Back\n",
      t.name,
    );
    assert.equal(v.status, 1);
    assert.deepEqual(v.breaks, new Map([["Early", 3]]));
    assert.deepEqual(v.holds, []);
    assert.deepEqual(v.unchecked, ["Back", "NoDeadlock"]);
    assert.match(
      v.report,
      /^After the first break, each TLC run stops at 100,000 distinct states\./m,
    );
  },
);

const runAgreesWithFakeJava = (
  makeFakeJava: (dir: string) => string,
  testName: string,
  limits: { timeoutMs?: number; plainTimeoutMs?: number },
  module = "Login",
) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-hang-"));
  try {
    const fakeJava = makeFakeJava(dir);
    const corpusDir = path.join(here, "corpus", "Login");
    const files = { Login: fs.readFileSync(path.join(corpusDir, "Login.tla"), "utf8").trimEnd().split("\n") };
    const cfg = fs.readFileSync(path.join(corpusDir, "Login.cfg"), "utf8");
    const tlcUrl = pathToFileURL(path.join(here, "tlc.ts")).href;
    const agreesCall =
      limits.plainTimeoutMs === undefined
        ? `agrees(${JSON.stringify(module)}, ${JSON.stringify(files)}, ${JSON.stringify(cfg)}, ${JSON.stringify(testName)})`
        : `agrees(${JSON.stringify(module)}, ${JSON.stringify(files)}, ${JSON.stringify(cfg)}, ${JSON.stringify(testName)}, ${JSON.stringify(limits.plainTimeoutMs)})`;
    const driver = `import { agrees } from ${JSON.stringify(tlcUrl)};\n${agreesCall};`;
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      JAVA: fakeJava,
      TLA2TOOLS: path.join(dir, "fake.jar"),
      STATECHART_REPLAY: corpusDir,
    };
    if (limits.timeoutMs !== undefined) env.STATECHART_TEST_TLC_TIMEOUT_MS = String(limits.timeoutMs);
    else delete env.STATECHART_TEST_TLC_TIMEOUT_MS;
    return spawnSync(process.execPath, ["--input-type=module", "-e", driver], {
      encoding: "utf8",
      timeout: 15_000,
      env,
    });
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
};

test("a hung TLC run inside statechart fails with the test name and TLC output so far", (t) => {
  const r = runAgreesWithFakeJava((dir) => writeHangingJava(dir), t.name, { timeoutMs: 400 });
  assert.notEqual(r.status, 0);
  const combined = `${r.stdout}${r.stderr}`;
  assert.match(combined, new RegExp(t.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  assert.match(combined, /timed out after 400 ms/);
  assert.match(combined, /TLC progress: 42 states found/);
  assert.match(combined, /hung-step-stderr/);
});

test("a hung plain TLC comparison run fails with the test name and TLC output so far", (t) => {
  const replayJava = path.join(here, "java.ts");
  const sh = (s: string) => `'${s.replaceAll("'", "'\\''")}'`;
  const r = runAgreesWithFakeJava(
    (dir) => {
      const hanging = writeHangingJava(
        dir,
        "Plain TLC progress: 7 states found\n",
        "hung-plain-stderr\n",
      );
      const wrapper = path.join(dir, "fake-java-plain.sh");
      fs.writeFileSync(
        wrapper,
        `#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    tla2sany.xml.XMLExporter|-tool) exec ${sh(process.execPath)} ${sh(replayJava)} "$@" ;;
  esac
done
exec ${sh(hanging)}
`,
      );
      fs.chmodSync(wrapper, 0o755);
      return wrapper;
    },
    t.name,
    { plainTimeoutMs: 400 },
  );
  assert.notEqual(r.status, 0);
  const combined = `${r.stdout}${r.stderr}`;
  assert.match(combined, new RegExp(t.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  assert.match(combined, /plain TLC run \(Login\) timed out after 400 ms/);
  assert.match(combined, /Plain TLC progress: 7 states found/);
  assert.match(combined, /hung-plain-stderr/);
});

const waitForFile = (dir: string, file: string, limitMs: number): Promise<void> =>
  new Promise((resolve, reject) => {
    let done = false;
    let watcher: fs.FSWatcher | undefined;
    const finish = (error?: Error) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      watcher?.close();
      if (error) reject(error);
      else resolve();
    };
    const check = () => {
      if (fs.existsSync(file)) finish();
    };
    const timer = setTimeout(
      () => finish(new Error(`timed out after ${limitMs} ms waiting for ${path.basename(file)}`)),
      limitMs,
    );
    try {
      watcher = fs.watch(dir, () => check());
      watcher.on("error", (error) => finish(error));
      check();
    } catch (error) {
      finish(error instanceof Error ? error : new Error(String(error)));
    }
  });

test("spawnBounded kills a child that ignores SIGTERM before settling on abort", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-sigkill-"));
  const pidFile = path.join(dir, "child.pid");
  const tmpFile = path.join(dir, "child.pid.tmp");
  const script = `import fs from "node:fs";
process.on("SIGTERM", () => {});
fs.writeFileSync(${JSON.stringify(tmpFile)}, String(process.pid));
fs.renameSync(${JSON.stringify(tmpFile)}, ${JSON.stringify(pidFile)});
setInterval(() => {}, 10_000);`;
  const controller = new AbortController();
  const run = spawnBounded(process.execPath, ["--input-type=module", "-e", script], {
    testName: t.name,
    phase: "ignore-sigterm",
    timeoutMs: 15_000,
    signal: controller.signal,
  });
  let pid: number | undefined;
  try {
    await waitForFile(dir, pidFile, 10_000);
    pid = Number(fs.readFileSync(pidFile, "utf8"));
    controller.abort();
    const result = await run;
    assert.equal(result.status, null);
    assert.throws(() => process.kill(pid!, 0), { code: "ESRCH" });
  } finally {
    controller.abort();
    await run.catch(() => {});
    const target =
      pid ?? (fs.existsSync(pidFile) ? Number(fs.readFileSync(pidFile, "utf8")) : undefined);
    if (target !== undefined && Number.isInteger(target) && target > 0) {
      try {
        process.kill(target, "SIGKILL");
      } catch {}
    }
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("test/java.ts kills a SIGTERM-ignoring child at its timeout and leaves no process behind", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-java-sigkill-"));
  const recDir = path.join(dir, "rec");
  fs.mkdirSync(recDir);
  const pidFile = path.join(dir, "child.pid");
  const tmpFile = path.join(dir, "child.pid.tmp");
  const fakeJava = path.join(dir, "fake-java.sh");
  const sh = (s: string) => `'${s.replaceAll("'", "'\\''")}'`;
  fs.writeFileSync(
    fakeJava,
    `#!/bin/sh
trap '' TERM
printf '%s\\n' "$$" > ${sh(tmpFile)}
mv ${sh(tmpFile)} ${sh(pidFile)}
printf 'TLC progress: 42 states found\\n'
printf 'hung-step-stderr\\n' >&2
exec sleep 60
`,
  );
  fs.chmodSync(fakeJava, 0o755);
  try {
    const r = spawnSync(process.execPath, [path.join(here, "java.ts"), "-config", "Login.cfg"], {
      encoding: "utf8",
      timeout: 5_000,
      env: {
        ...process.env,
        STATECHART_RECORD: recDir,
        STATECHART_JAVA: fakeJava,
        STATECHART_JAVA_TIMEOUT_MS: "400",
      },
    });
    assert.equal(r.status, 124);
    assert.match(r.stderr, /timed out after 400 ms/);
    const combined = `${r.stdout}${r.stderr}`;
    assert.match(combined, /TLC progress: 42 states found/);
    assert.match(combined, /hung-step-stderr/);
    const pid = Number(fs.readFileSync(pidFile, "utf8").trim());
    assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
  } finally {
    if (fs.existsSync(pidFile)) {
      const pid = Number(fs.readFileSync(pidFile, "utf8").trim());
      if (Number.isInteger(pid) && pid > 0) {
        try {
          process.kill(pid, "SIGKILL");
        } catch {}
      }
    }
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("spawnBounded stops the child and settles when given an already-aborted signal", async (t) => {
  const marker = `statechart-preaborted-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const findPids = () => {
    const ps = spawnSync("ps", ["-ww", "-eo", "pid=,args="], { encoding: "utf8" });
    assert.equal(ps.status, 0, ps.stderr || "ps failed");
    const pids: number[] = [];
    for (const line of ps.stdout.split("\n")) {
      const m = line.match(/^\s*(\d+)\s+(.*)$/);
      if (!m) continue;
      const pid = Number(m[1]);
      if (pid !== process.pid && m[2].includes(marker)) pids.push(pid);
    }
    return pids;
  };
  const controller = new AbortController();
  controller.abort();
  try {
    const result = await spawnBounded(
      process.execPath,
      ["-e", "setInterval(() => {}, 10_000)", "--", marker],
      {
        testName: t.name,
        phase: "pre-aborted",
        timeoutMs: 15_000,
        signal: controller.signal,
      },
    );
    assert.equal(result.status, null);
    assert.deepEqual(findPids(), []);
  } finally {
    for (const pid of findPids()) {
      try {
        process.kill(pid, "SIGKILL");
      } catch {}
    }
  }
});
