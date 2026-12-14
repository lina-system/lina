// `node scripts/desktop-real.ts <apps dir> [task id...]`: starts the host daemon from this tree with
// `--desktop-apps <apps dir>`, serves a small control server, and runs the five real-app desktop tasks through the
// host's HTTP API, one run per task. Every check reads the state files of the apps, never what the host says.
// After each release it proves that no process of the desktop remains and that its private folder is gone.
import { type ChildProcess, spawn } from "node:child_process";
import * as fs from "node:fs/promises";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import type { AccessibleNode } from "../src/desktop.ts";
import { leftovers } from "./desktop-leftovers.ts";
import { type Driver, person, settle, tasks } from "./desktop-tasks.ts";

const [appsDir, ...only] = process.argv.slice(2);
if (!appsDir) throw new Error("usage: desktop-real.ts <apps dir> [task id...]");
const root = path.join(import.meta.dirname, "..");

const daemon: ChildProcess = spawn("node", ["src/main.ts", "--port", "0", "--desktop-apps", path.resolve(appsDir)], { cwd: root, stdio: ["ignore", "pipe", "inherit"] });
const stopped = new Promise<void>((resolve) => daemon.once("exit", () => resolve()));
const hostUrl = await (async () => {
  let seen = "";
  for await (const chunk of daemon.stdout!) {
    seen += chunk;
    const m = /listening on (http:\/\/\S+)/.exec(seen);
    if (m) return m[1]!;
  }
  throw new Error("the browser host exited before it listened");
})();
daemon.stdout!.resume();

interface Current {
  runDir: string;
  id: string;
  /** What the host answered to a desktop call sent while the person held the desktop. */
  refusal: { status: number; error: string } | null;
}
let current: Current | null = null;

const post = async (url: string, body: unknown): Promise<{ status: number; body: any }> => {
  const response = await fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  return { status: response.status, body: await response.json() };
};

// The control server stands in for the parts of LINA outside the host: the page a run opens, and the person.
const control = http.createServer((req, res) => {
  const chunks: Buffer[] = [];
  req.on("data", (c: Buffer) => chunks.push(c));
  req.on("end", async () => {
    const reply = (status: number, body: unknown, type = "application/json") => {
      res.writeHead(status, { "content-type": type });
      res.end(typeof body === "string" ? body : JSON.stringify(body));
    };
    try {
      if (req.method === "GET") return reply(200, "<!doctype html><title>Desktop task</title><p>This task runs on the desktop.</p>", "text/html");
      if (req.url === "/handoff" && current) {
        const { desktop } = JSON.parse(Buffer.concat(chunks).toString("utf8")) as { desktop?: { display: string; xauthority: string } };
        if (!desktop) return reply(400, { error: "the host sent no desktop view" });
        // While the person holds the desktop the host must refuse the agent's input.
        const refused = await post(`${hostUrl}/v1/runs/${current.id}/call`, { action: "desktop_key", key: "ctrl+e" });
        current.refusal = { status: refused.status, error: String(refused.body.error ?? "") };
        await person(desktop, (await fs.readFile(path.join(current.runDir, "passphrase"), "utf8")).trim());
        return reply(200, { returned: true });
      }
      reply(404, { error: "not found" });
    } catch (error) {
      reply(500, { error: (error as Error).message });
    }
  });
});
await new Promise<void>((resolve) => control.listen(0, "127.0.0.1", resolve));
const controlPort = (control.address() as { port: number }).port;

const start = (id: string, runDir: string, desktopApps?: string[]) => ({
  id,
  start: {
    url: `http://127.0.0.1:${controlPort}/`,
    origins: { a: `http://127.0.0.1:${controlPort}`, b: `http://localhost:${controlPort}` },
    control: `http://127.0.0.1:${controlPort}`,
    runDir,
    ...(desktopApps ? { desktop: { apps: desktopApps } } : {}),
  },
});

/** Pids whose command line is the desktop programs of any desktop, from /proc. */
async function desktopProcesses(): Promise<string[]> {
  const found: string[] = [];
  for (const entry of await fs.readdir("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    try {
      const comm = (await fs.readFile(`/proc/${entry}/comm`, "utf8")).trim();
      const stat = await fs.readFile(`/proc/${entry}/stat`, "utf8");
      if (stat.slice(stat.lastIndexOf(")") + 2)[0] !== "Z" && /^(Xvfb|openbox|dbus-daemon|dbus-run-session|at-spi-bus-laun|at-spi2-registr)$/.test(comm)) found.push(`${entry} ${comm}`);
    } catch {
      // Exited while read.
    }
  }
  return found;
}

/** The private folder of the running desktop, read from the Xvfb command line (`-auth <folder>/Xauthority`). */
async function desktopFolder(): Promise<string | null> {
  for (const entry of await fs.readdir("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    const cmdline = await fs.readFile(`/proc/${entry}/cmdline`, "utf8").catch(() => "");
    const m = /^Xvfb\0.*-auth\0([^\0]+)\/Xauthority\0/s.exec(cmdline);
    if (m) return m[1]!;
  }
  return null;
}

const driverFor = (id: string): Driver => {
  const call = async (body: Record<string, unknown>) => {
    const { status, body: result } = await post(`${hostUrl}/v1/runs/${id}/call`, body);
    if (status !== 200) throw new Error(`${String(body.action)} answered ${status}: ${String(result.error)}`);
    return result as { text: string; value?: any };
  };
  return {
    tree: async () => (await call({ action: "desktop_tree" })).value as AccessibleNode[],
    doAction: async (node, action) => void (await call({ action: "desktop_do", node, do: action })),
    focus: async (window) => void (await call({ action: "desktop_focus", window })),
    key: async (key) => void (await call({ action: "desktop_key", key })),
    type: async (text) => void (await call({ action: "desktop_type", text })),
    click: async (x, y) => void (await call({ action: "desktop_click", x, y })),
    handOff: async (reason) => ({ returned: ((await call({ action: "hand_off", reason })).value as { returned: boolean }).returned }),
  };
};

let failed = 0;
let runs = 0;
const report = (ok: boolean, line: string, details: string[] = []) => {
  if (!ok) failed++;
  console.log(`${ok ? "PASS" : "FAIL"} ${line}`);
  for (const d of details) console.log(`    ${d}`);
};

try {
  // A browser-only run starts no desktop.
  const plainDir = await fs.mkdtemp(path.join(os.tmpdir(), "desktop-real-plain-"));
  const plain = start("browser-only", plainDir);
  await post(`${hostUrl}/v1/runs`, plain);
  await post(`${hostUrl}/v1/runs/browser-only/call`, { action: "tabs" });
  const during = await desktopProcesses();
  await post(`${hostUrl}/v1/runs/browser-only/end`, {});
  await post(`${hostUrl}/v1/release`, { id: "browser-only" });
  await fs.rm(plainDir, { recursive: true, force: true });
  report(during.length === 0, "browser-only run starts no desktop", [during.length === 0 ? "no Xvfb, window manager or bus while the run was open" : `running: ${during.join(", ")}`]);

  const selected = tasks.filter((t) => only.length === 0 || only.includes(t.id));
  for (const task of Array.from({ length: Number(process.env.REPEAT ?? 1) }, () => selected).flat()) {
    const runDir = await fs.mkdtemp(path.join(os.tmpdir(), "desktop-real-run-"));
    const id = `real-${task.id}-${++runs}`;
    const seed = Number(process.env.SEED ?? 1);
    current = { runDir, id, refusal: null };
    let note = "";
    let folder: string | null = null;
    try {
      await task.prepare(runDir, seed);
      const created = await post(`${hostUrl}/v1/runs`, start(id, runDir, task.apps));
      if (created.status !== 201) throw new Error(`the host refused the run: ${created.status} ${JSON.stringify(created.body)}`);
      note = await task.run(driverFor(id), runDir);
    } catch (e) {
      note = `ERROR ${(e as Error).stack}`;
    }
    const verdict = await settle(() => task.check(runDir, seed));
    folder = await desktopFolder();
    await post(`${hostUrl}/v1/runs/${id}/end`, {});
    await post(`${hostUrl}/v1/release`, { id });
    const left = folder ? await leftovers(folder) : ["no desktop folder was found while the run was open"];
    const stray = await desktopProcesses();
    const extra: string[] = [];
    let ok = verdict.ok && !note.startsWith("ERROR") && left.length === 0 && stray.length === 0;
    if (task.id === "handoff-then-one-input") {
      const refusal = current.refusal;
      const refused = refusal?.status === 422;
      extra.push(`host answer to desktop_key while the person held the desktop: ${refusal ? `${refusal.status} ${refusal.error}` : "none"}`);
      ok &&= refused;
    }
    report(ok, `${task.id} (${note.split("\n")[0]})`, [
      ...verdict.evidence,
      ...extra,
      `cleanup after release: ${left.length === 0 && stray.length === 0 ? "no process of the desktop remains, private folder gone" : [...left, ...stray].join("; ")}`,
      ...(note.startsWith("ERROR") ? [note] : []),
    ]);
    current = null;
    await fs.rm(runDir, { recursive: true, force: true });
  }
} finally {
  daemon.kill("SIGTERM");
  await stopped;
  control.close();
}
process.exit(failed === 0 ? 0 : 1);
