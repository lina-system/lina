// `node scripts/desktop-direct.ts <apps dir> [task id...]`: runs the real-app desktop tasks on `LinuxDesktop` directly,
// without the host. Each task gets a fresh desktop; after `close()` the script proves nothing of it remains.
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import type { AccessibleNode } from "../src/desktop.ts";
import type { Driver } from "./desktop-tasks.ts";
import { person, settle, tasks } from "./desktop-tasks.ts";
import { linuxDesktop } from "../src/linux/desktop.ts";
import { leftovers } from "./desktop-leftovers.ts";

const [appsDir, ...only] = process.argv.slice(2);
if (!appsDir) throw new Error("usage: desktop-direct.ts <apps dir> [task id...]");
const launch = linuxDesktop(path.resolve(appsDir));
let failed = 0;

for (const task of tasks.filter((t) => only.length === 0 || only.includes(t.id))) {
  const runDir = await fs.mkdtemp(path.join(os.tmpdir(), "desktop-direct-run-"));
  const seed = Number(process.env.SEED ?? 1);
  await task.prepare(runDir, seed);
  const desktop = await launch({ runDir, apps: task.apps });
  const folderBefore = (desktop as unknown as { folder: string }).folder;
  let note = "";
  try {
    const driver: Driver = {
      tree: () => desktop.tree(),
      doAction: (node, action) => desktop.doAction(node, action),
      focus: (w) => desktop.focus(w),
      key: (c) => desktop.key(c),
      type: (t) => desktop.type(t),
      click: (x, y) => desktop.click(x, y),
      handOff: async () => {
        await person(desktop.view!, (await fs.readFile(path.join(runDir, "passphrase"), "utf8")).trim());
        return { returned: true };
      },
    };
    note = await task.run(driver, runDir);
  } catch (e) {
    note = `ERROR ${(e as Error).stack}`;
  }
  const verdict = await settle(() => task.check(runDir, seed));
  if (!verdict.ok || note.startsWith("ERROR")) {
    const lines: string[] = [];
    const walk = (n: AccessibleNode, depth: number) => {
      lines.push(`${"  ".repeat(depth)}${n.role} ${JSON.stringify(n.name)} [${n.states.join(",")}] {${n.actions.join(",")}} ${JSON.stringify(n.bounds)}${n.text ? ` text=${JSON.stringify(n.text.slice(0, 60))}` : ""}`);
      n.children.forEach((c) => walk(c, depth + 1));
    };
    (await desktop.tree().catch(() => [])).forEach((n) => walk(n, 0));
    note += `\n${lines.slice(0, 150).join("\n")}`;
    for (const c of (desktop as unknown as { children: { name: string; stderr: string }[] }).children) note += `\n[stderr of ${c.name}] ${c.stderr.slice(-500)}`;
  }
  await desktop.close();
  await desktop.close();
  const left = await leftovers(folderBefore);
  const ok = verdict.ok && !note.startsWith("ERROR") && left.length === 0;
  if (!ok) failed++;
  console.log(`${ok ? "PASS" : "FAIL"} ${task.id} (${note.split("\n")[0]})`);
  for (const line of verdict.evidence) console.log(`    ${line}`);
  if (!verdict.ok || note.startsWith("ERROR")) console.log(note);
  console.log(`    cleanup: ${left.length === 0 ? "no process of the desktop remains, private folder gone" : left.join("; ")}`);
  await fs.rm(runDir, { recursive: true, force: true });
}
process.exit(failed === 0 ? 0 : 1);
