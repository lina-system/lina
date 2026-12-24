// `npm run suite [-- --shuffle s1 --seed other --out report.json]`: runs the groups the host serves through the task
// suite's `lina-host-tools` target, which starts this tree's daemon for each task. Extra arguments go to the suite's
// command line. Exits with the suite's exit code.
import { spawn } from "node:child_process";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const GROUPS = ["structure", "act", "tabs", "visual", "signin", "handoff", "files", "http", "recovery", "desktop"];
const extra = process.argv.slice(2);

const args = ["../../tests/browser/src/cli.ts", "--target", "lina-host-tools", ...GROUPS.flatMap((g) => ["--group", g]), ...extra];
let scratch: string | null = null;
if (!extra.includes("--out")) {
  scratch = await fs.mkdtemp(path.join(os.tmpdir(), "lina-browser-suite-"));
  args.push("--out", path.join(scratch, "report.json"));
}
args.push("--", "node", "src/main.ts");
const code = await new Promise<number>((resolve) => spawn("node", args, { cwd: root, stdio: "inherit" }).once("exit", (c) => resolve(c ?? 2)));
if (scratch) await fs.rm(scratch, { recursive: true, force: true });
process.exit(code);
