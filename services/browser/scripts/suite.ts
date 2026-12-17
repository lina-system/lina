// `npm run suite [-- --shuffle s1 --seed other --out report.json]`: starts the daemon on a free port, runs the
// groups the host serves through the suite's `lina-host-tools` target, and stops the daemon. Extra arguments go to
// the suite's command line. Exits with the suite's exit code.
import { type ChildProcess, spawn } from "node:child_process";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, "..");
const GROUPS = ["structure", "act", "tabs", "visual", "signin", "handoff", "files", "http", "recovery", "desktop"];
const extra = process.argv.slice(2);

const daemon = spawn("node", ["src/main.ts", "--port", "0"], { cwd: root, stdio: ["ignore", "pipe", "inherit"] });
const stopped = new Promise<number | null>((resolve) => daemon.once("exit", resolve));

async function listening(child: ChildProcess): Promise<string> {
  let seen = "";
  for await (const chunk of child.stdout!) {
    seen += chunk;
    const m = /listening on (http:\/\/\S+)/.exec(seen);
    if (m) return m[1]!;
  }
  throw new Error("the browser host exited before it listened");
}

let code = 2;
try {
  const url = await listening(daemon);
  const args = ["../../tests/browser/src/cli.ts", "--target", "lina-host-tools", "--host", url, ...GROUPS.flatMap((g) => ["--group", g]), ...extra];
  let scratch: string | null = null;
  if (!extra.includes("--out")) {
    scratch = await fs.mkdtemp(path.join(os.tmpdir(), "lina-browser-suite-"));
    args.push("--out", path.join(scratch, "report.json"));
  }
  code = await new Promise<number>((resolve) => spawn("node", args, { cwd: root, stdio: "inherit" }).once("exit", (c) => resolve(c ?? 2)));
  if (scratch) await fs.rm(scratch, { recursive: true, force: true });
} finally {
  daemon.kill("SIGTERM");
  await stopped;
}
process.exit(code);
