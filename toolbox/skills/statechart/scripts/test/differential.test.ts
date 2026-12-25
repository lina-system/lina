import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import fc from "fast-check";
import { childTestEnv, spawnBounded, statechartEnv, tlcTimeoutMs, writeHangingJava } from "./tlc.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const skip = !process.env.TLA2TOOLS && "set TLA2TOOLS to the path of tla2tools.jar to run TLC";

const PROTOTYPE_KEYS = ["constructor", "__proto__", "toString", "valueOf", "hasOwnProperty"];
const NAMES = [
  ...PROTOTYPE_KEYS,
  "x",
  "y",
  "phase",
  "mode",
  "Go",
  "Stop",
  "Undo",
  "Tick",
  "Reset",
  "Flip",
  "Ok",
  "Safe",
  "Bound",
  "Live",
  "NoJump",
  "red",
  "green",
  "blue",
  "idle",
  "busy",
  "done",
];
const LABELS = ["a b", ...PROTOTYPE_KEYS, "Lease held, write pending", "Ünï ✓"];
const STEPS = ["you press play", ...PROTOTYPE_KEYS, "the connect fails [while offline]"];
const GROUPS = ["paying", "a b", ...PROTOTYPE_KEYS];
const COLORS = ["blue", "orange", "purple", "yellow"];

const INT = fc.integer({ min: -3, max: 3 }).map(String);
const STRING = fc.constantFrom(
  String.raw`""`,
  String.raw`"a b"`,
  String.raw`"say \"hi\""`,
  String.raw`"back\\slash"`,
  String.raw`"tab\tstop"`,
  String.raw`"two\nlines"`,
  String.raw`"__proto__"`,
);
const values = (value: fc.Arbitrary<string>, maxLength = 4) =>
  fc.uniqueArray(value, { minLength: 1, maxLength });
const tuple = (items: string[]) => `<<${items.join(", ")}>>`;

type Domain = string[] | { modelValues: number };
const DOMAIN: fc.Arbitrary<Domain> = fc.oneof(
  values(INT),
  values(STRING),
  values(fc.constantFrom("TRUE", "FALSE"), 2),
  fc.integer({ min: 1, max: 4 }).map((modelValues) => ({ modelValues })),
  values(fc.tuple(INT, STRING).map(([i, s]) => `[constructor |-> ${i}, __proto__ |-> ${s}]`)),
  values(
    fc
      .uniqueArray(fc.tuple(INT, STRING), { maxLength: 2 })
      .map((ps) => `{${ps.map(tuple).join(", ")}}`),
  ),
  values(fc.array(INT, { maxLength: 2 }).map(tuple)),
);

const ATOM = fc.record({ v: fc.nat(2), i: fc.nat(3), not: fc.boolean() });
type Atom = { v: number; i: number; not: boolean };

const MODEL = fc.record({
  module: fc.constantFrom("Model", "prototype"),
  names: fc.shuffledSubarray(NAMES, { minLength: NAMES.length }),
  vars: fc.array(
    fc.record({ domain: DOMAIN, init: fc.array(fc.nat(3), { minLength: 1, maxLength: 2 }) }),
    { minLength: 1, maxLength: 3 },
  ),
  actions: fc.array(
    fc.record({
      guard: fc.array(ATOM, { maxLength: 2 }),
      set: fc.array(
        fc.record({ v: fc.nat(2), to: fc.array(fc.nat(3), { minLength: 1, maxLength: 2 }) }),
        { minLength: 1, maxLength: 2 },
      ),
    }),
    { minLength: 1, maxLength: 6 },
  ),
  invariants: fc.array(fc.array(ATOM, { minLength: 1, maxLength: 2 }), { maxLength: 2 }),
  deadlock: fc.boolean(),
  initNext: fc.boolean(),
  constraint: fc.option(ATOM, { freq: 2 }),
  actionConstraint: fc.option(fc.record({ v: fc.nat(2), from: fc.nat(3), to: fc.nat(3) }), {
    freq: 2,
  }),
  property: fc.option(
    fc.record({
      form: fc.nat(3),
      atoms: fc.tuple(ATOM, ATOM),
      fairness: fc.option(fc.record({ strong: fc.boolean(), on: fc.option(fc.nat(5)) })),
    }),
  ),
  view: fc.option(
    fc.record({
      form: fc.constantFrom("string", "parents", "regions"),
      labels: fc.uniqueArray(fc.constantFrom(...LABELS), { minLength: 1, maxLength: 4 }),
      regions: fc.uniqueArray(fc.constantFrom("Session", ...LABELS), {
        minLength: 1,
        maxLength: 3,
      }),
      steps: fc.option(fc.array(fc.option(fc.constantFrom(...STEPS)), { maxLength: 6 })),
      title: fc.option(fc.constantFrom("A b c", "constructor")),
      groups: fc.option(fc.uniqueArray(fc.constantFrom(...GROUPS), { minLength: 1, maxLength: 3 })),
    }),
  ),
});
type Model = typeof MODEL extends fc.Arbitrary<infer M> ? M : never;
type Case = {
  module: string;
  tla: string;
  view?: string;
  base: string[];
  invariants: string[];
  deadlock: boolean;
  property?: string;
};

const configOf = (c: Case) => {
  const cfg = [...c.base];
  if (c.invariants.length) cfg.push(`INVARIANTS ${c.invariants.join(" ")}`);
  if (!c.deadlock) cfg.push("CHECK_DEADLOCK FALSE");
  if (c.property) cfg.push(`PROPERTY ${c.property}`);
  return `${cfg.join("\n")}\n`;
};

function caseOf(m: Model): Case {
  let next = 0;
  const name = () => m.names[next++];
  const vars = m.vars.map(name);
  const domains = m.vars.map(({ domain }) =>
    Array.isArray(domain) ? domain : Array.from({ length: domain.modelValues }, name),
  );
  const modelValues = m.vars.flatMap(({ domain }, k) => (Array.isArray(domain) ? [] : domains[k]));
  const value = (v: number, i: number) =>
    domains[v % vars.length][i % domains[v % vars.length].length];
  const atom = ({ v, i, not }: Atom) =>
    `${vars[v % vars.length]} ${not ? "#" : "="} ${value(v, i)}`;
  const set = (v: number, is: number[]) =>
    `{${[...new Set(is.map((i) => value(v, i)))].join(", ")}}`;
  const defs = [`vars == <<${vars.join(", ")}>>`];
  defs.push(`Init == ${vars.map((x, k) => `${x} \\in ${set(k, m.vars[k].init)}`).join(" /\\ ")}`);
  const actions = m.actions.map((a) => {
    const changed = new Map<number, number[]>();
    for (const s of a.set)
      if (!changed.has(s.v % vars.length)) changed.set(s.v % vars.length, s.to);
    const parts = a.guard.map(atom);
    for (const [k, to] of changed) parts.push(`${vars[k]}' \\in ${set(k, to)}`);
    const kept = vars.filter((_, k) => !changed.has(k));
    if (kept.length) parts.push(`UNCHANGED <<${kept.join(", ")}>>`);
    const action = name();
    defs.push(`${action} == ${parts.join(" /\\ ")}`);
    return action;
  });
  defs.push(`Next == ${actions.join(" \\/ ")}`);
  const base = modelValues.length
    ? [`CONSTANTS ${modelValues.map((c) => `${c} = ${c}`).join(" ")}`]
    : [];
  const p = m.property;
  const f = p?.fairness;
  const fair = f
    ? ` /\\ ${f.strong ? "SF" : "WF"}_vars(${f.on === null ? "Next" : actions[f.on % actions.length]})`
    : "";
  defs.push(`Spec == Init /\\ [][Next]_vars${fair}`);
  base.push(m.initNext && !p ? "INIT Init\nNEXT Next" : "SPECIFICATION Spec");
  const invariants = m.invariants.map((atoms) => {
    const rule = name();
    defs.push(`${rule} == ~(${atoms.map(atom).join(" /\\ ")})`);
    return rule;
  });
  if (m.constraint) {
    const bound = name();
    defs.push(`${bound} == ~(${atom(m.constraint)})`);
    base.push(`CONSTRAINT ${bound}`);
  }
  if (m.actionConstraint) {
    const { v, from, to } = m.actionConstraint;
    const x = vars[v % vars.length];
    const bound = name();
    defs.push(`${bound} == ~(${x} = ${value(v, from)} /\\ ${x}' = ${value(v, to)})`);
    base.push(`ACTION_CONSTRAINT ${bound}`);
  }
  let property: string | undefined;
  if (p) {
    const [a, b] = p.atoms.map(atom);
    property = name();
    defs.push(
      `${property} == ${[`<>(${a})`, `[]<>(${a})`, `(${a}) ~> (${b})`, `[](${a})`][p.form]}`,
    );
  }
  const tla = [
    `---- MODULE ${m.module} ----`,
    "EXTENDS Integers",
    ...(modelValues.length ? [`CONSTANTS ${modelValues.join(", ")}`] : []),
    `VARIABLES ${vars.join(", ")}`,
    ...defs,
    "====",
    "",
  ].join("\n");
  return {
    module: m.module,
    tla,
    view: m.view ? viewOf(m.view, vars, actions) : undefined,
    base,
    invariants,
    deadlock: m.deadlock,
    property,
  };
}

function viewOf(v: NonNullable<Model["view"]>, vars: string[], actions: string[]) {
  const json = JSON.stringify;
  const state = {
    string: `pick(VARS.map((n) => v[n]), 0)`,
    parents: `[pick(v[VARS[0]], 1), pick(VARS.map((n) => v[n]), 2)]`,
    regions: `Object.fromEntries(${json(v.regions)}.map((r, k) => [r, pick(v[VARS[k % VARS.length]], k)]))`,
  }[v.form];
  const lines = [
    `const VARS = ${json(vars)};`,
    `const LABELS = ${json(v.labels)};`,
    "const pick = (value, salt, from = LABELS) => {",
    "  let h = salt;",
    '  for (const c of JSON.stringify(value) ?? "") h = (h * 31 + c.codePointAt(0)) >>> 0;',
    "  return from[h % from.length];",
    "};",
    `export const state = (v) => ${state};`,
  ];
  const { steps } = v;
  if (steps) {
    const labels = actions.map((a, k) => [a, k < steps.length ? steps[k] : a]);
    lines.push(
      `const STEPS = new Map(${json(labels)});`,
      "export const step = (action) => STEPS.get(action);",
    );
  }
  if (v.title) lines.push(`export const title = ${json(v.title)};`);
  if (v.groups) {
    const colors = v.groups.map((g, k) => [g, COLORS[k]]);
    const groups = json(v.groups).replace(
      /[<>\u2028\u2029]/g,
      (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`,
    );
    lines.push(
      `export const colors = Object.fromEntries(${json(colors)});`,
      `export const group = (v) => pick(v[VARS[0]], 3, ${groups});`,
    );
  }
  return `${lines.join("\n")}\n`;
}

type Run = { status: number | null; stdout: string; stderr: string };

const plainTlc = (
  dir: string,
  c: Case,
  name: string,
  lines: string[],
  testName: string,
  signal: AbortSignal,
  running: Promise<unknown>[],
) => {
  fs.writeFileSync(path.join(dir, `${name}.cfg`), `${[...c.base, ...lines].join("\n")}\n`);
  fs.mkdirSync(path.join(dir, `tmp-${name}`));
  const run = spawnBounded(
    process.env.JAVA || "java",
    [
      `-Djava.io.tmpdir=${path.join(dir, `tmp-${name}`)}`,
      "-cp",
      String(process.env.TLA2TOOLS),
      "tlc2.TLC",
      "-tool",
      "-workers",
      "1",
      "-config",
      `${name}.cfg`,
      "-metadir",
      path.join(dir, `meta-${name}`),
      c.module,
    ],
    {
      cwd: dir,
      env: { ...process.env, LC_ALL: "C.UTF-8" },
      testName,
      phase: `plain TLC run (${c.module}/${name})`,
      timeoutMs: tlcTimeoutMs(),
      signal,
    },
  );
  running.push(run);
  return run;
};

type Claim = { breaks: boolean; steps?: number };

const claimOf = (r: Run, breaks: number[], traced: boolean): Claim => {
  if (r.status === 0) return { breaks: false };
  if (r.status === null || !breaks.includes(r.status))
    throw new Error(`plain TLC exited ${r.status}:\n${r.stdout}${r.stderr}`);
  if (!traced) return { breaks: true };
  const states = r.stdout.split("@!@!@STARTMSG 2217:").length - 1;
  return { breaks: true, steps: Math.max(states, 1) - 1 };
};

async function plainAnswers(
  dir: string,
  c: Case,
  testName: string,
  signal: AbortSignal,
  running: Promise<unknown>[],
) {
  const rules = new Map<string, Promise<Claim>>();
  for (const name of c.invariants)
    rules.set(
      name,
      plainTlc(
        dir,
        c,
        `inv-${name}`,
        [`INVARIANT ${name}`, "CHECK_DEADLOCK FALSE"],
        testName,
        signal,
        running,
      ).then((r) => claimOf(r, [12], true)),
    );
  if (c.deadlock)
    rules.set(
      "NoDeadlock",
      plainTlc(dir, c, "deadlock", [], testName, signal, running).then((r) =>
        claimOf(r, [11], true),
      ),
    );
  if (c.property)
    rules.set(
      c.property,
      plainTlc(
        dir,
        c,
        "property",
        [`PROPERTY ${c.property}`, "CHECK_DEADLOCK FALSE"],
        testName,
        signal,
        running,
      ).then((r) => claimOf(r, [12, 13], false)),
    );
  const states = plainTlc(
    dir,
    c,
    "states",
    ["CHECK_DEADLOCK FALSE"],
    testName,
    signal,
    running,
  ).then(
    (r) => {
      const found = /([\d,]+) distinct states found/.exec(r.stdout);
      if (r.status !== 0 || !found)
        throw new Error(`plain TLC exited ${r.status}:\n${r.stdout}${r.stderr}`);
      return Number(found[1].replaceAll(",", ""));
    },
  );
  const entries = [...rules.entries()];
  const [resolved, count] = await Promise.all([
    Promise.all(entries.map(([, claim]) => claim)),
    states,
  ]);
  const answers = new Map<string, Claim>();
  entries.forEach(([name], i) => answers.set(name, resolved[i]));
  const broke = [...answers.values()].some((a) => a.breaks);
  return { status: broke ? 1 : 0, states: count, rules: answers };
}

function compilerAnswers(r: Run, c: Case) {
  const lines = r.stdout.split("\n");
  const rules = new Map<string, Claim>();
  for (const [i, line] of lines.entries()) {
    const broken = /^## (\S+) breaks$/.exec(line);
    if (broken) {
      const shortest = /^The shortest path has (\d+) steps?:$/.exec(lines[i + 1]);
      rules.set(
        broken[1],
        broken[1] === c.property
          ? { breaks: true }
          : { breaks: true, steps: Number(shortest?.[1]) },
      );
    }
    if (line === "## Rules that hold")
      for (const name of lines[i + 1].split(", ")) rules.set(name, { breaks: false });
  }
  const states = /^TLC reached (\d+) states/m.exec(r.stdout);
  return { status: r.status, states: states ? Number(states[1]) : r.stderr, rules };
}

async function answer(c: Case, testName: string) {
  const timeoutMs = tlcTimeoutMs();
  const stop = new AbortController();
  const running: Promise<unknown>[] = [];
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-differential-"));
  try {
    fs.writeFileSync(path.join(dir, `${c.module}.tla`), c.tla);
    fs.writeFileSync(path.join(dir, `${c.module}.cfg`), configOf(c));
    if (c.view !== undefined) fs.writeFileSync(path.join(dir, "view.mjs"), c.view);
    const compile = (view: string[]) => {
      const run = spawnBounded(
        process.execPath,
        [path.join(here, "../statechart.ts"), `${c.module}.tla`, ...view, "--out", "out"],
        {
          cwd: dir,
          env: statechartEnv({ LC_ALL: "C.UTF-8" }, timeoutMs),
          testName,
          phase: `statechart (${c.module})`,
          timeoutMs: timeoutMs * 4,
          limitMs: timeoutMs,
          signal: stop.signal,
        },
      );
      running.push(run);
      return run;
    };
    const [viewed, plain] = await Promise.all([
      compile(c.view === undefined ? [] : ["--view", "view.mjs"]),
      plainAnswers(dir, c, testName, stop.signal, running),
    ]);
    const refused =
      c.view !== undefined &&
      viewed.status === 2 &&
      /^(The view's |The chart draws the step )/.test(viewed.stderr);
    const compiled = refused ? await compile([]) : viewed;
    assert.deepEqual(compilerAnswers(compiled, c), plain);
    return compiled.stdout;
  } finally {
    stop.abort();
    await Promise.allSettled(running);
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test(
  "the compiler answers each rule as plain TLC does for generated models",
  { skip },
  async (t) => {
    await fc.assert(
      fc.asyncProperty(MODEL.map(caseOf), async (c) => {
        await answer(c, t.name);
      }),
      {
        numRuns: Number(process.env.STATECHART_DIFFERENTIAL_RUNS ?? 20),
        seed: process.env.STATECHART_DIFFERENTIAL_SEED
          ? Number(process.env.STATECHART_DIFFERENTIAL_SEED)
          : undefined,
        includeErrorInReport: true,
      },
    );
  },
);

const moduleText = (name: string, ...lines: string[]) =>
  [`---- MODULE ${name} ----`, ...lines, "====", ""].join("\n");

const counting = (print: string) =>
  moduleText(
    "Count",
    "EXTENDS Naturals, TLC",
    "VARIABLE x",
    "Init == x = 0",
    `Next == x < 2 /\\ x' = x + 1 /\\ PrintT(${print})`,
    "Spec == Init /\\ [][Next]_x",
    "Ok == x <= 2",
  );

for (const [what, c, says] of [
  [
    "a string and a model value with one name are two states, and the path to the string has no steps",
    {
      module: "Collide",
      tla: moduleText(
        "Collide",
        "CONSTANT A",
        "VARIABLE x",
        'Init == x = "A"',
        String.raw`ToModel == x = "A" /\ x' = A`,
        String.raw`Back == x = A /\ x' = "A"`,
        "Next == ToModel \\/ Back",
        "Spec == Init /\\ [][Next]_x",
        'NotString == x # "A"',
      ),
      base: ["CONSTANT A = A", "SPECIFICATION Spec"],
      invariants: ["NotString"],
      deadlock: true,
    },
    ['The shortest path has 0 steps:\n0. "A"\n'],
  ],
  [
    "a state that holds an interval reads, and equals the set that TLC builds for it",
    {
      module: "Interval",
      tla: moduleText(
        "Interval",
        "EXTENDS FiniteSets, Naturals",
        "VARIABLE x",
        "Init == x = 1..3",
        String.raw`Next == x' = IF x = 1..3 THEN 1..4 ELSE x \ {4}`,
        "Spec == Init /\\ [][Next]_x",
        "Small == Cardinality(x) < 4",
      ),
      base: ["SPECIFICATION Spec"],
      invariants: ["Small"],
      deadlock: true,
    },
    ["0. 1..3\n1. Next: 1..4\n"],
  ],
  [
    "a string with quotes, backslashes, newlines, and tabs prints escaped on one path line",
    {
      module: "Odd",
      tla: moduleText(
        "Odd",
        "EXTENDS Naturals, Sequences",
        "VARIABLES s, i",
        String.raw`Words == <<"plain", "a\"b", "back\\slash", "line\nbreak", "tab\tstop", "x\n/\\ i = 99", "end\\">>`,
        "Init == i = 1 /\\ s = Words[1]",
        "Next == i < Len(Words) /\\ i' = i + 1 /\\ s' = Words[i + 1]",
        "Spec == Init /\\ [][Next]_<<s, i>>",
        "NotLast == i < Len(Words)",
      ),
      base: ["SPECIFICATION Spec"],
      invariants: ["NotLast"],
      deadlock: false,
    },
    [
      [
        String.raw`0. i=1 s="plain"`,
        String.raw`1. Next: i=2 s="a\"b"`,
        String.raw`2. Next: i=3 s="back\\slash"`,
        String.raw`3. Next: i=4 s="line\nbreak"`,
        String.raw`4. Next: i=5 s="tab\tstop"`,
        String.raw`5. Next: i=6 s="x\n/\\ i = 99"`,
        String.raw`6. Next: i=7 s="end\\"`,
        "",
      ].join("\n"),
    ],
  ],
  [
    "a variable and a record field named __proto__ reach the view as their own fields",
    {
      module: "Proto",
      tla: moduleText(
        "Proto",
        "VARIABLES __proto__, r",
        'Init == __proto__ = 0 /\\ r = [__proto__ |-> "a"]',
        String.raw`Next == __proto__ = 0 /\ __proto__' = 1 /\ r' = [__proto__ |-> "b"]`,
        "Spec == Init /\\ [][Next]_<<__proto__, r>>",
        "First == __proto__ = 0",
      ),
      view: "export const state = (v) => JSON.stringify(v);\n",
      base: ["SPECIFICATION Spec"],
      invariants: ["First"],
      deadlock: false,
    },
    [
      [
        String.raw`0. {"__proto__":0,"r":{"__proto__":"a"}}`,
        String.raw`1. Next: {"__proto__":1,"r":{"__proto__":"b"}}`,
        "",
      ].join("\n"),
    ],
  ],
  [
    "a spec that prints a line in the shape of a mark breaks no rule",
    {
      module: "Count",
      tla: counting('<<"chart", <<x + 1>>, {"Ok"}>>'),
      base: ["SPECIFICATION Spec"],
      invariants: ["Ok"],
      deadlock: true,
    },
    ["## NoDeadlock breaks\nThe shortest path has 2 steps:"],
  ],
  [
    "a spec that prints a line in the shape of a bad mark is not an error",
    {
      module: "Count",
      tla: counting('<<"chart", 1>>'),
      base: ["SPECIFICATION Spec"],
      invariants: ["Ok"],
      deadlock: false,
    },
    ["## Rules that hold\nOk\n"],
  ],
  [
    "a spec that prints a mark for a rule the config does not have is not an error",
    {
      module: "Count",
      tla: counting('<<"chart", <<x + 1>>, {"Nope"}>>'),
      base: ["SPECIFICATION Spec"],
      invariants: ["Ok"],
      deadlock: false,
    },
    ["## Rules that hold\nOk\n"],
  ],
] satisfies [string, Case, string[]][])
  test(`${what}, as plain TLC answers`, { skip }, async (t) => {
    const report = await answer(c, t.name);
    for (const said of says) assert.ok(report.includes(said), `${said}\nis not in\n${report}`);
  });

test("answer() waits for all started children to settle before removing dir and reports the first error", async (t) => {
  const savedJava = process.env.JAVA;
  const savedJar = process.env.TLA2TOOLS;
  const savedTimeout = process.env.STATECHART_TEST_TLC_TIMEOUT_MS;
  const outerDir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-diff-settle-"));
  const siblingPidFile = path.join(outerDir, "sibling.pid");
  const siblingTmpFile = path.join(outerDir, "sibling.pid.tmp");
  const compilePidFile = path.join(outerDir, "compile.pid");
  const compileTmpFile = path.join(outerDir, "compile.pid.tmp");
  const raceFile = path.join(outerDir, "race.txt");
  const jar = path.join(outerDir, "fake.jar");
  const waitAndFail = path.join(outerDir, "wait-and-fail.mjs");
  const fakeJava = path.join(outerDir, "fake-java.sh");
  const sh = (s: string) => `'${s.replaceAll("'", "'\\''")}'`;
  fs.writeFileSync(jar, "");
  fs.writeFileSync(
    waitAndFail,
    `import fs from "node:fs";
const dir = ${JSON.stringify(outerDir)};
const pidFile = ${JSON.stringify(siblingPidFile)};
let done = false;
let watcher;
const finish = (code, msg) => {
  if (done) return;
  done = true;
  clearTimeout(timer);
  watcher?.close();
  if (msg) process.stderr.write(msg);
  process.exit(code);
};
const check = () => {
  if (fs.existsSync(pidFile)) finish(1, "first-failure-sentinel\\n");
};
const timer = setTimeout(() => finish(2, "timed out waiting for sibling pid\\n"), 10_000);
watcher = fs.watch(dir, () => check());
watcher.on("error", (err) => finish(2, String(err) + "\\n"));
check();
`,
  );
  fs.writeFileSync(
    fakeJava,
    `#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    inv-NotString.cfg)
      trap '' TERM
      printf '%s\\n' "$$" > ${sh(siblingTmpFile)}
      mv ${sh(siblingTmpFile)} ${sh(siblingPidFile)}
      while :; do
        if ! : > "$PWD/write-check" 2>/dev/null; then
          printf 'dir-gone\\n' > ${sh(raceFile)}
          exec sleep 60
        fi
      done
      ;;
    states.cfg)
      exec ${sh(process.execPath)} ${sh(waitAndFail)}
      ;;
  esac
done
printf '%s\\n' "$$" > ${sh(compileTmpFile)}
mv ${sh(compileTmpFile)} ${sh(compilePidFile)}
exec sleep 60
`,
  );
  fs.chmodSync(fakeJava, 0o755);
  const c: Case = {
    module: "Collide",
    tla: moduleText(
      "Collide",
      "CONSTANT A",
      "VARIABLE x",
      'Init == x = "A"',
      String.raw`ToModel == x = "A" /\ x' = A`,
      String.raw`Back == x = A /\ x' = "A"`,
      "Next == ToModel \\/ Back",
      "Spec == Init /\\ [][Next]_x",
      'NotString == x # "A"',
    ),
    base: ["CONSTANT A = A", "SPECIFICATION Spec"],
    invariants: ["NotString"],
    deadlock: false,
  };
  process.env.JAVA = fakeJava;
  process.env.TLA2TOOLS = jar;
  delete process.env.STATECHART_TEST_TLC_TIMEOUT_MS;
  try {
    await assert.rejects(() => answer(c, t.name), /first-failure-sentinel/);
    assert.equal(
      fs.existsSync(raceFile),
      false,
      "sibling saw dir removed while still writing",
    );
    const siblingPid = Number(fs.readFileSync(siblingPidFile, "utf8").trim());
    assert.throws(() => process.kill(siblingPid, 0), { code: "ESRCH" });
    if (fs.existsSync(compilePidFile)) {
      const compilePid = Number(fs.readFileSync(compilePidFile, "utf8").trim());
      assert.throws(() => process.kill(compilePid, 0), { code: "ESRCH" });
    }
  } finally {
    if (savedJava === undefined) delete process.env.JAVA;
    else process.env.JAVA = savedJava;
    if (savedJar === undefined) delete process.env.TLA2TOOLS;
    else process.env.TLA2TOOLS = savedJar;
    if (savedTimeout === undefined) delete process.env.STATECHART_TEST_TLC_TIMEOUT_MS;
    else process.env.STATECHART_TEST_TLC_TIMEOUT_MS = savedTimeout;
    for (const f of [siblingPidFile, compilePidFile]) {
      if (fs.existsSync(f)) {
        const pid = Number(fs.readFileSync(f, "utf8").trim());
        if (Number.isInteger(pid) && pid > 0) {
          try {
            process.kill(pid, "SIGKILL");
          } catch {}
        }
      }
    }
    fs.rmSync(outerDir, { recursive: true, force: true });
  }
});

test("a hung TLC run inside differential.test.ts fails with the test name and TLC output so far", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "statechart-diff-hang-"));
  try {
    const fakeJava = writeHangingJava(dir);
    const jar = path.join(dir, "fake.jar");
    fs.writeFileSync(jar, "");
    const r = spawnSync(
      process.execPath,
      [
        "--disable-warning=ExperimentalWarning",
        "--test",
        "--test-name-pattern=^a string and a model value",
        fileURLToPath(import.meta.url),
      ],
      {
        encoding: "utf8",
        timeout: 15_000,
        env: childTestEnv({
          JAVA: fakeJava,
          TLA2TOOLS: jar,
          STATECHART_TEST_TLC_TIMEOUT_MS: "400",
        }),
      },
    );
    assert.notEqual(r.status, 0);
    const combined = `${r.stdout}${r.stderr}`;
    assert.match(combined, /a string and a model value with one name are two states/);
    assert.match(combined, /timed out after 400 ms/);
    assert.match(combined, /TLC progress: 42 states found/);
    assert.match(combined, /hung-step-stderr/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
