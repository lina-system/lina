// One command runs the suite against a target and writes the report as JSON:
//
//   node src/cli.ts --target fixture-reference --out result.json [--seed s] [--group g]... [--task id]... [--shuffle n]
//   node src/cli.ts --target lina-host --out result.json -- <command that starts the browser host>
//   node src/cli.ts --target lina-host-tools --out result.json --group structure -- node ../../services/browser/src/main.ts
//   node src/cli.ts --target manual --timeout 600 --out ~/scores/other-browser.json
//   node src/cli.ts --list
//
// Exit code 0 when every selected task passed, 1 when any failed, 2 on bad arguments.

import * as fs from "node:fs/promises";
import { parseArgs } from "node:util";
import { GROUPS, type GroupKey, type Target } from "./model.ts";
import { Rng } from "./rng.ts";
import { runSuite } from "./runner.ts";
import { FreshHost } from "./targets/fresh-host.ts";
import { LinaHost } from "./targets/lina-host.ts";
import { LinaHostTools } from "./targets/lina-host-tools.ts";
import { Manual } from "./targets/manual.ts";
import { FixtureReference } from "./targets/reference.ts";
import { SUITE } from "./tasks/index.ts";

const fresh = (name: string, through: (url: string) => Target) => (command: string[]) => {
  if (command.length === 0) throw new Error(`--target ${name} needs the command that starts the host after --`);
  return new FreshHost(name, command, through);
};

const TARGETS: Record<string, (command: string[]) => Target> = {
  "fixture-reference": () => new FixtureReference(),
  "lina-host": fresh("lina-host", (url) => new LinaHost(url)),
  "lina-host-tools": fresh("lina-host-tools", (url) => new LinaHostTools(url)),
  manual: () => new Manual(),
};

async function main(): Promise<number> {
  const { values, positionals: command } = parseArgs({
    allowPositionals: true,
    options: {
      target: { type: "string", default: "fixture-reference" },
      out: { type: "string" },
      seed: { type: "string", default: "lina-browser-suite" },
      group: { type: "string", multiple: true },
      task: { type: "string", multiple: true },
      shuffle: { type: "string" },
      timeout: { type: "string" },
      list: { type: "boolean", default: false },
    },
  });
  if (values.list) {
    for (const task of SUITE) console.log(`${GROUPS[task.group].number}\t${task.id}\t${task.title}`);
    return 0;
  }
  const make = TARGETS[values.target];
  if (!make) throw new Error(`unknown target ${values.target}; one of ${Object.keys(TARGETS).join(", ")}`);
  if (!values.out) throw new Error("--out <file> is required");
  for (const g of values.group ?? []) if (!(g in GROUPS)) throw new Error(`unknown group ${g}; one of ${Object.keys(GROUPS).join(", ")}`);
  const groups = new Set((values.group ?? []) as GroupKey[]);
  const ids = new Set(values.task ?? []);
  for (const id of ids) if (!SUITE.some((t) => t.id === id)) throw new Error(`unknown task ${id}`);
  let tasks = SUITE.filter((t) => (groups.size === 0 || groups.has(t.group)) && (ids.size === 0 || ids.has(t.id)));
  if (values.shuffle !== undefined) tasks = new Rng(values.shuffle, "order").shuffle(tasks);

  const timeoutMs = values.timeout === undefined ? undefined : Number(values.timeout) * 1000;
  if (timeoutMs !== undefined && !(timeoutMs > 0)) throw new Error("--timeout takes a number of seconds");
  const report = await runSuite(tasks, make(command), {
    seed: values.seed,
    timeoutMs,
    onResult: (r) => {
      const tokens = r.modelTokens ? `${r.modelTokens.input} in, ${r.modelTokens.output} out tokens` : "no model";
      const unverified = r.unverified.length ? `; unverified: ${r.unverified.join(", ")}` : "";
      console.error(`${r.status === "pass" ? "PASS" : "FAIL"} ${r.id} (${r.wallMs} ms, ${r.steps} steps, ${tokens})${r.reason ? `: ${r.reason}` : ""}${unverified}`);
    },
  });
  await fs.writeFile(values.out, `${JSON.stringify(report, null, 2)}\n`);
  for (const g of report.groups) {
    console.log(`${g.status.toUpperCase()} ${g.number}. ${g.title}: ${g.passed}/${g.tasks}${g.gapIssues.length ? ` (gap: ${g.gapIssues.map((i) => `#${i}`).join(", ")})` : ""}`);
  }
  console.log(`${report.total.status.toUpperCase()} total: ${report.total.passed}/${report.total.tasks} in ${report.wallMs} ms, report ${values.out}`);
  return report.total.status === "pass" ? 0 : 1;
}

main().then(
  (code) => process.exit(code),
  (error: unknown) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(2);
  },
);
