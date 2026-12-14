// What remains of a closed desktop: processes that hold its private folder, the usual desktop programs, and the folder.
import * as fs from "node:fs/promises";

const PROGRAMS = /^(Xvfb|openbox|dbus-daemon|dbus-run-session|at-spi-bus-laun|at-spi2-registr|xdotool)$/;

export async function leftovers(folder: string): Promise<string[]> {
  const found: string[] = [];
  for (const entry of await fs.readdir("/proc")) {
    if (!/^\d+$/.test(entry) || Number(entry) === process.pid) continue;
    try {
      const comm = (await fs.readFile(`/proc/${entry}/comm`, "utf8")).trim();
      const cmdline = (await fs.readFile(`/proc/${entry}/cmdline`, "utf8")).replaceAll("\0", " ");
      const env = (await fs.readFile(`/proc/${entry}/environ`, "utf8").catch(() => "")).split("\0");
      const stat = await fs.readFile(`/proc/${entry}/stat`, "utf8");
      if (stat.slice(stat.lastIndexOf(")") + 2)[0] === "Z") continue;
      if (env.includes(`XDG_RUNTIME_DIR=${folder}`) || cmdline.includes(folder) || PROGRAMS.test(comm) || /atspi-bridge/.test(cmdline)) found.push(`${entry} ${comm}`);
    } catch {
      // Exited while read.
    }
  }
  const folderLeft = await fs.stat(folder).then(() => true, () => false);
  return folderLeft ? [...found, `folder ${folder} still exists`] : found;
}
