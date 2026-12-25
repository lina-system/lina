import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { agrees, skip, spawnBounded } from "./tlc.ts";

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

const runAgreesWithFakeJava = (fakeJavaSource: string, testName: string, module = "Login") => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-hang-"));
  try {
    const fakeJava = path.join(dir, "fake-java.mjs");
    fs.writeFileSync(fakeJava, `#!/usr/bin/env node\n${fakeJavaSource}\n`);
    fs.chmodSync(fakeJava, 0o755);
    const corpusDir = path.join(here, "corpus", "Login");
    const files = { Login: fs.readFileSync(path.join(corpusDir, "Login.tla"), "utf8").trimEnd().split("\n") };
    const cfg = fs.readFileSync(path.join(corpusDir, "Login.cfg"), "utf8");
    const tlcUrl = pathToFileURL(path.join(here, "tlc.ts")).href;
    const driver = `import { agrees } from ${JSON.stringify(tlcUrl)};
agrees(${JSON.stringify(module)}, ${JSON.stringify(files)}, ${JSON.stringify(cfg)}, ${JSON.stringify(testName)});`;
    return spawnSync(process.execPath, ["--input-type=module", "-e", driver], {
      encoding: "utf8",
      timeout: 15_000,
      env: {
        ...process.env,
        JAVA: fakeJava,
        TLA2TOOLS: path.join(dir, "fake.jar"),
        STATECHART_TEST_TLC_TIMEOUT_MS: "400",
        STATECHART_REPLAY: corpusDir,
      },
    });
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
};

test("a hung TLC run inside statechart fails with the test name and TLC output so far", (t) => {
  const r = runAgreesWithFakeJava(
    `process.stdout.write("TLC progress: 42 states found\\n");
process.stderr.write("hung-step-stderr\\n");
setInterval(() => {}, 10_000);`,
    t.name,
  );
  assert.notEqual(r.status, 0);
  const combined = `${r.stdout}${r.stderr}`;
  assert.match(combined, new RegExp(t.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  assert.match(combined, /timed out after 400 ms/);
  assert.match(combined, /TLC progress: 42 states found/);
  assert.match(combined, /hung-step-stderr/);
});

test("a hung plain TLC comparison run fails with the test name and TLC output so far", (t) => {
  const replayJava = path.join(here, "java.ts");
  const r = runAgreesWithFakeJava(
    `import { spawnSync } from "node:child_process";
const args = process.argv.slice(2);
if (args.includes("tla2sany.xml.XMLExporter") || args.includes("-tool")) {
  const out = spawnSync(process.execPath, [${JSON.stringify(replayJava)}, ...args], { stdio: "inherit" });
  process.exit(out.status ?? 1);
}
process.stdout.write("Plain TLC progress: 7 states found\\n");
process.stderr.write("hung-plain-stderr\\n");
setInterval(() => {}, 10_000);`,
    t.name,
  );
  assert.notEqual(r.status, 0);
  const combined = `${r.stdout}${r.stderr}`;
  assert.match(combined, new RegExp(t.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  assert.match(combined, /plain TLC run \(Login\) timed out after 400 ms/);
  assert.match(combined, /Plain TLC progress: 7 states found/);
  assert.match(combined, /hung-plain-stderr/);
});

test("spawnBounded kills a child that ignores SIGTERM before rejecting on timeout", async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-sigkill-"));
  const pidFile = path.join(dir, "child.pid");
  const script = `import fs from "node:fs";
process.on("SIGTERM", () => process.stdout.write("saw-sigterm\\n"));
fs.writeFileSync(${JSON.stringify(pidFile)}, String(process.pid));
process.stdout.write("ready\\n");
setInterval(() => {}, 10_000);`;
  const escapedName = t.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  try {
    await assert.rejects(
      spawnBounded(process.execPath, ["--input-type=module", "-e", script], {
        testName: t.name,
        phase: "ignore-sigterm",
        timeoutMs: 300,
      }),
      (error: Error) => {
        assert.match(error.message, new RegExp(escapedName));
        assert.match(error.message, /ignore-sigterm timed out after 300 ms/);
        assert.match(error.message, /ready/);
        assert.match(error.message, /saw-sigterm/);
        return true;
      },
    );
    const pid = Number(fs.readFileSync(pidFile, "utf8"));
    assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
  } finally {
    if (fs.existsSync(pidFile)) {
      const pid = Number(fs.readFileSync(pidFile, "utf8"));
      if (Number.isInteger(pid) && pid > 0) {
        try {
          process.kill(pid, "SIGKILL");
        } catch {}
      }
    }
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
