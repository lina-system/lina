// The Linux shared desktop of one run: Xvfb, a window manager, a D-Bus session bus with AT-SPI2, and XTEST input.
//
// Every process of a desktop runs in a process group of its own and carries the desktop's private runtime folder in
// its environment, so `close()` can stop the groups and then sweep up anything that left its group.
import { type ChildProcess, execFile, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { StringDecoder } from "node:string_decoder";
import type { AccessibleNode, DesktopBackend, LaunchDesktop } from "../desktop.ts";

const BRIDGE = path.join(import.meta.dirname, "atspi-bridge.py");
const READY_MS = 30_000;
const STOP_MS = 3_000;
const POLL_MS = 100;
const SCREEN = "1280x800x24";

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** Launches desktops whose apps are the executables in `appsDir`, each named by its file name. */
export function linuxDesktop(appsDir: string): LaunchDesktop {
  return ({ runDir, apps }) => LinuxDesktop.start(appsDir, runDir, apps);
}

/** Splits a byte stream into UTF-8 lines. A character that a pipe cut between two chunks is decoded whole. */
export class Lines {
  readonly #decoder = new StringDecoder("utf8");
  #rest = "";

  /** The lines that the chunk completed, without their newline. */
  push(chunk: Buffer): string[] {
    const lines = (this.#rest + this.#decoder.write(chunk)).split("\n");
    this.#rest = lines.pop()!;
    return lines;
  }
}

interface Child {
  name: string;
  process: ChildProcess;
  /** Process group id: the child leads its own group. */
  pgid: number;
  exited: Promise<void>;
  stderr: string;
}

/** Starts a process as the leader of its own group. Resolves once it runs, so every `Child` has a real group id; a
 * program that cannot start rejects with the reason. */
async function spawnGroup(name: string, command: string, args: string[], env: NodeJS.ProcessEnv, stdio: ("pipe" | "ignore")[]): Promise<Child> {
  const process = spawn(command, args, { env, detached: true, stdio: [stdio[0] ?? "ignore", stdio[1] ?? "ignore", "pipe", ...stdio.slice(3)] });
  const exited = new Promise<void>((resolve) => process.once("close", () => resolve()));
  await new Promise<void>((resolve, reject) => {
    process.once("spawn", resolve);
    process.once("error", (e) => reject(new Error(`${name} could not start: ${e.message}`)));
  });
  const child: Child = { name, process, pgid: process.pid!, exited, stderr: "" };
  process.stderr?.on("data", (chunk: Buffer) => (child.stderr = (child.stderr + chunk).slice(-2000)));
  process.on("error", (e) => (child.stderr += `\n${e.message}`));
  return child;
}

// A group id of 0 or less would name the host's own process group (`kill(-0)`), so it is never signalled.
const groupAlive = (pgid: number): boolean => {
  if (pgid <= 0) return false;
  try {
    process.kill(-pgid, 0);
    return true;
  } catch {
    return false;
  }
};

function signalGroup(pgid: number, signal: NodeJS.Signals): void {
  if (pgid <= 0) return;
  try {
    process.kill(-pgid, signal);
  } catch {
    // The group is already gone.
  }
}

/** Pids whose process group is `pgid`, from /proc. */
async function pidsInGroup(pgid: number): Promise<number[]> {
  const pids: number[] = [];
  for (const entry of await fs.readdir("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    try {
      const stat = await fs.readFile(`/proc/${entry}/stat`, "utf8");
      // The command name sits in parentheses and may hold spaces; the fields after it start with the state.
      const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
      if (Number(fields[2]) === pgid) pids.push(Number(entry));
    } catch {
      // The process exited while it was read.
    }
  }
  return pids;
}

/** Processes that still hold the desktop's folder in their environment, wherever they moved to. */
async function pidsOfFolder(folder: string): Promise<number[]> {
  const pids: number[] = [];
  for (const entry of await fs.readdir("/proc")) {
    if (!/^\d+$/.test(entry) || Number(entry) === process.pid) continue;
    try {
      const env = await fs.readFile(`/proc/${entry}/environ`, "utf8");
      if (env.split("\0").includes(`XDG_RUNTIME_DIR=${folder}`)) pids.push(Number(entry));
    } catch {
      // Not ours to read, or gone.
    }
  }
  return pids;
}

function run(command: string, args: string[], env: NodeJS.ProcessEnv, timeout = 10_000): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile(command, args, { env, timeout, encoding: "utf8" }, (error, stdout, stderr) => {
      if (error) reject(new Error(`${command} ${args.join(" ")} failed: ${(stderr || error.message).trim()}`));
      else resolve(stdout);
    });
  });
}

/** The X authority file for a cookie that matches every display: family wildcard, no address, no number. */
function authority(cookie: Buffer): Buffer {
  const name = Buffer.from("MIT-MAGIC-COOKIE-1");
  const u16 = (n: number) => Buffer.from([n >> 8, n & 0xff]);
  return Buffer.concat([u16(0xffff), u16(0), u16(0), u16(name.length), name, u16(cookie.length), cookie]);
}

const MODIFIERS = new Set(["ctrl", "alt", "shift", "super"]);
const KEYS: Record<string, string> = {
  enter: "Return",
  return: "Return",
  esc: "Escape",
  escape: "Escape",
  tab: "Tab",
  space: "space",
  backspace: "BackSpace",
  delete: "Delete",
  insert: "Insert",
  up: "Up",
  down: "Down",
  left: "Left",
  right: "Right",
  home: "Home",
  end: "End",
  pageup: "Prior",
  pagedown: "Next",
};

/** `ctrl+shift+p` as xdotool names it: modifiers, then one key. */
export function xdotoolCombo(combo: string): string {
  const parts = combo.split("+");
  const key = parts.pop() ?? "";
  if (!/^(\w+|[^\s\w+-])$/u.test(key) || parts.some((m) => !MODIFIERS.has(m))) throw new Error(`not a key combination: ${JSON.stringify(combo)}; use lowercase ctrl, alt, shift, super and one key joined with +`);
  const keysym = KEYS[key] ?? (/^f\d{1,2}$/.test(key) ? key.toUpperCase() : key);
  return [...parts, keysym].join("+");
}

/** The keysym of a character that has no key: the Unicode range of keysyms. */
const keysymOf = (ch: string) => `U${ch.codePointAt(0)!.toString(16).toUpperCase()}`;

interface Window {
  id: string;
  pid: number;
  name: string;
}

interface BridgeReply {
  id: number;
  ok?: unknown;
  error?: string;
}

interface ReadyApp {
  name: string;
  pid: number;
  windows: { id: string; name: string; named: boolean }[];
}

class LinuxDesktop implements DesktopBackend {
  readonly view: { display: string; xauthority: string };
  readonly #children: Child[] = [];
  readonly #appGroups = new Map<string, number>();
  readonly #pending = new Map<number, { resolve: (v: unknown) => void; reject: (e: Error) => void }>();
  #bridge: Child | null = null;
  readonly #bridgeLines = new Lines();
  #nextRequest = 1;
  #windows = new Map<string, Window>();
  #closing: Promise<void> | null = null;
  /** Characters bound to spare keycodes, least recently used first. Null until the keyboard map is read. */
  #bound: Map<string, number> | null = null;
  #free: number[] = [];

  readonly #folder: string;
  readonly #env: NodeJS.ProcessEnv;

  private constructor(folder: string, env: NodeJS.ProcessEnv, display: string) {
    this.#folder = folder;
    this.#env = env;
    this.view = { display, xauthority: path.join(folder, "Xauthority") };
  }

  static async start(appsDir: string, runDir: string, apps: string[]): Promise<LinuxDesktop> {
    const executables = await Promise.all(apps.map((app) => appPath(appsDir, app)));
    const { folder, xauthority } = await displayFolder();
    const home = path.join(folder, "home");
    await fs.mkdir(home, { mode: 0o700 });

    const base: NodeJS.ProcessEnv = {
      PATH: process.env.PATH,
      LANG: "C.UTF-8",
      XDG_RUNTIME_DIR: folder,
      HOME: home,
      XDG_CONFIG_HOME: path.join(home, ".config"),
      XDG_CACHE_HOME: path.join(home, ".cache"),
      XDG_DATA_HOME: path.join(home, ".local", "share"),
      XAUTHORITY: xauthority,
      DESKTOP_RUN_DIR: runDir,
      QT_LINUX_ACCESSIBILITY_ALWAYS_ON: "1",
      ACCESSIBILITY_ENABLED: "1",
      GTK_A11Y: "atspi",
      NO_AT_BRIDGE: "0",
    };
    let desktop: LinuxDesktop | null = null;
    try {
      const display = await startXvfb(base);
      desktop = new LinuxDesktop(folder, { ...base, DISPLAY: display.display }, display.display);
      desktop.#children.push(display.child);
      await desktop.#boot(executables);
      return desktop;
    } catch (error) {
      if (desktop) await desktop.close();
      else {
        await fs.rm(folder, { recursive: true, force: true });
      }
      throw error;
    }
  }

  async #boot(executables: { name: string; file: string }[]): Promise<void> {
    const deadline = Date.now() + READY_MS;
    const wm = await spawnGroup("openbox", "openbox", ["--sm-disable"], this.#env, ["ignore", "ignore"]);
    this.#children.push(wm);
    await this.#until(deadline, async () => ((await this.#rootProperty("_NET_SUPPORTING_WM_CHECK")) ? null : "the window manager is not up"));

    const bridge = await spawnGroup("atspi bridge", "dbus-run-session", ["--", "python3", BRIDGE], this.#env, ["pipe", "ignore", "pipe", "pipe"]);
    this.#bridge = bridge;
    this.#children.push(bridge);
    // Activated services share the bridge's stdout and print on it, so replies travel on fd 3.
    (bridge.process.stdio[3] as NodeJS.ReadableStream).on("data", (chunk: Buffer | string) => this.#onBridge(Buffer.from(chunk)));
    bridge.process.once("close", () => this.#failPending(new Error(`the AT-SPI bridge exited: ${bridge.stderr.trim()}`)));
    await this.#until(deadline, async () => (this.#busAddress ? null : "the session bus is not up"), () => bridge.stderr.trim());

    const appEnv = { ...this.#env, DBUS_SESSION_BUS_ADDRESS: this.#busAddress ?? "" };
    for (const { name, file } of executables) {
      const app = await spawnGroup(name, file, [], appEnv, ["ignore", "ignore"]);
      this.#children.push(app);
      this.#appGroups.set(name, app.pgid);
      await this.#until(deadline, () => this.#appMissing([name]), () => app.stderr.trim());
    }
    await this.#until(deadline, async () => {
      const missing = await this.#appMissing([...this.#appGroups.keys()]);
      if (missing) return missing;
      return (await this.#rootProperty("_NET_ACTIVE_WINDOW")) ? null : "no window has the input focus";
    });
  }

  #busAddress: string | null = null;

  #onBridge(chunk: Buffer): void {
    for (const line of this.#bridgeLines.push(chunk)) {
      const message = JSON.parse(line) as BridgeReply & { hello?: string };
      if (message.hello !== undefined) {
        this.#busAddress = message.hello;
        continue;
      }
      const waiter = this.#pending.get(message.id);
      if (!waiter) continue;
      this.#pending.delete(message.id);
      if (message.error !== undefined) waiter.reject(new Error(message.error));
      else waiter.resolve(message.ok);
    }
  }

  #failPending(error: Error): void {
    for (const waiter of this.#pending.values()) waiter.reject(error);
    this.#pending.clear();
  }

  #ask<T>(request: Record<string, unknown>): Promise<T> {
    const stdin = this.#bridge?.process.stdin;
    if (!stdin || this.#closing) return Promise.reject(new Error("the desktop is closed"));
    const id = this.#nextRequest++;
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id);
        reject(new Error(`the AT-SPI bridge did not answer ${String(request.op)} in 30s`));
      }, 30_000);
      this.#pending.set(id, {
        resolve: (v) => (clearTimeout(timer), resolve(v as T)),
        reject: (e) => (clearTimeout(timer), reject(e)),
      });
      stdin.write(`${JSON.stringify({ id, ...request })}\n`);
    });
  }

  /** Polls `missing` until it returns null; fails with what was still missing at the deadline. */
  async #until(deadline: number, missing: () => Promise<string | null>, detail: () => string = () => ""): Promise<void> {
    let last: string | null = "never checked";
    while (Date.now() < deadline) {
      try {
        last = await missing();
      } catch (e) {
        last = (e as Error).message;
      }
      if (last === null) return;
      for (const child of this.#children) {
        if (child.process.exitCode !== null && child.process.exitCode !== 0) throw new Error(`${child.name} exited with code ${child.process.exitCode}: ${child.stderr.trim()}`);
      }
      await sleep(POLL_MS);
    }
    const more = detail();
    throw new Error(`the desktop was not ready in ${READY_MS / 1000}s: ${last}${more ? ` (${more})` : ""}`);
  }

  /** Names the first app without a window that has a named control, or null when every one has. */
  async #appMissing(names: string[]): Promise<string | null> {
    await run("xdpyinfo", [], this.#env, 5_000);
    const ready = await this.#ask<ReadyApp[]>({ op: "ready" });
    for (const name of names) {
      const pgid = this.#appGroups.get(name);
      const pids = pgid === undefined ? [] : await pidsInGroup(pgid);
      const app = ready.find((a) => pids.includes(a.pid));
      if (!app) return `${name} is not in the accessibility tree`;
      if (!app.windows.some((w) => w.named)) return `${name} has no window with a named control`;
    }
    return null;
  }

  #x(args: string[]): Promise<string> {
    return run("xdotool", args, this.#env);
  }

  async #rootProperty(name: string): Promise<string | null> {
    const out = await run("xprop", ["-root", name], this.#env, 5_000);
    const id = /# (0x[0-9a-f]+)/i.exec(out)?.[1];
    return id && Number(id) !== 0 ? id : null;
  }

  /** The X window of a top-level accessible: same process, same title. */
  async #xWindowOf(window: Window): Promise<string | null> {
    let ids: string[];
    try {
      ids = (await this.#x(["search", "--pid", String(window.pid), "--name", ".*"])).split("\n").filter(Boolean);
    } catch {
      return null;
    }
    for (const id of ids) {
      const name = (await this.#x(["getwindowname", id]).catch(() => "")).trimEnd();
      if (name === window.name) return `0x${Number(id).toString(16)}`;
    }
    return null;
  }

  async tree(): Promise<AccessibleNode[]> {
    const nodes = await this.#ask<(AccessibleNode & { pid: number })[]>({ op: "tree" });
    this.#windows = new Map(nodes.map((n) => [n.id, { id: n.id, pid: n.pid, name: n.name }]));
    const stackText = await run("xprop", ["-root", "_NET_CLIENT_LIST_STACKING"], this.#env, 5_000);
    const stack = [...stackText.matchAll(/0x[0-9a-f]+/gi)].map((m) => Number(m[0])).reverse();
    const active = await this.#rootProperty("_NET_ACTIVE_WINDOW");
    const placed = await Promise.all(
      nodes.map(async (node) => {
        const x = await this.#xWindowOf({ id: node.id, pid: node.pid, name: node.name });
        const { pid: _pid, ...rest } = node;
        const states = rest.states.filter((s) => s !== "active");
        if (x !== null ? Number(x) === Number(active) : node.states.includes("active")) states.push("active");
        return { node: { ...rest, states }, rank: x === null ? Infinity : stack.indexOf(Number(x)) };
      }),
    );
    const order = (r: number) => (r < 0 ? Infinity : r);
    return placed.sort((a, b) => order(a.rank) - order(b.rank)).map((p) => p.node);
  }

  async doAction(id: string, action: string): Promise<void> {
    await this.#ask({ op: "do", node: id, action });
  }

  async setText(id: string, text: string): Promise<void> {
    await this.#ask({ op: "set_text", node: id, text });
  }

  async focus(windowId: string): Promise<void> {
    let window = this.#windows.get(windowId);
    if (!window) {
      await this.tree();
      window = this.#windows.get(windowId);
    }
    if (!window) throw new Error(`no window ${windowId} on the desktop: read the tree again`);
    const x = await this.#xWindowOf(window);
    if (x === null) throw new Error(`the window manager has no window titled ${JSON.stringify(window.name)} for ${windowId}`);
    await this.#x(["windowactivate", "--sync", String(Number(x))]);
  }

  async key(combo: string): Promise<void> {
    await this.#x(["key", "--delay", "20", "--", xdotoolCombo(combo)]);
  }

  async type(text: string): Promise<void> {
    // ASCII has keys in the keyboard map. Any other character gets a spare keycode that stays bound to it, and is
    // sent by keysym: nothing is bound and reverted around a key press, so no application reads a stale map.
    for (const run of text.match(/[\x00-\x7f]+|[^\x00-\x7f]+/gu) ?? []) {
      if (/^[\x00-\x7f]/u.test(run)) {
        await this.#x(["type", "--delay", "25", "--", run]);
        continue;
      }
      const chars = [...run];
      const spares = await this.#spareKeycodes();
      // A run longer than the spare keycodes recycles the least recently used ones, so bind in pieces of that size.
      for (let i = 0; i < chars.length; i += spares.length || 1) {
        const piece = chars.slice(i, i + (spares.length || 1));
        await this.#bind(piece);
        await this.#x(["key", "--delay", "25", "--", ...piece.map(keysymOf)]);
      }
    }
  }

  /** Keycodes that carry no symbol in the keyboard map the desktop started with. Read once. */
  async #spareKeycodes(): Promise<number[]> {
    if (!this.#bound) {
      const map = await run("xmodmap", ["-pke"], this.#env, 5_000);
      this.#free = [...map.matchAll(/^keycode\s+(\d+)\s+=\s*$/gm)].map((m) => Number(m[1]));
      if (this.#free.length === 0) throw new Error("the keyboard map has no spare keycode for typing");
      this.#bound = new Map();
    }
    return this.#free;
  }

  /** Binds each character not yet bound to a spare keycode, recycling the least recently used when none is left.
   * Characters of `piece` are marked used, so one piece never evicts its own. */
  async #bind(piece: string[]): Promise<void> {
    const bound = this.#bound!;
    const edits: string[] = [];
    for (const ch of piece) {
      const keycode = bound.get(ch);
      if (keycode !== undefined) {
        bound.delete(ch);
        bound.set(ch, keycode);
        continue;
      }
      const used = new Set(bound.values());
      let target = this.#free.find((k) => !used.has(k));
      if (target === undefined) {
        const victim = [...bound.keys()].find((c) => !piece.includes(c))!;
        target = bound.get(victim)!;
        bound.delete(victim);
      }
      bound.set(ch, target);
      const sym = `0x${(0x1000000 + ch.codePointAt(0)!).toString(16)}`;
      edits.push("-e", `keycode ${target} = ${sym} ${sym}`);
    }
    if (edits.length > 0) await run("xmodmap", edits, this.#env, 5_000);
  }

  async click(x: number, y: number): Promise<void> {
    if (!Number.isInteger(x) || !Number.isInteger(y)) throw new Error("click needs whole screen coordinates");
    await this.#x(["mousemove", "--sync", String(x), String(y), "sleep", "0.1", "click", "1"]);
  }

  close(): Promise<void> {
    this.#closing ??= this.#stop();
    return this.#closing;
  }

  async #stop(): Promise<void> {
    this.#failPending(new Error("the desktop is closed"));
    this.#bridge?.process.stdin?.end();
    const groups = [...this.#children].reverse();
    for (const child of groups) signalGroup(child.pgid, "SIGTERM");
    const deadline = Date.now() + STOP_MS;
    while (Date.now() < deadline && groups.some((c) => groupAlive(c.pgid))) await sleep(POLL_MS);
    for (const child of groups) signalGroup(child.pgid, "SIGKILL");
    // Activated services such as the accessibility bus can leave their group; the folder in their environment finds them.
    for (let round = 0; round < 20; round++) {
      const stray = await pidsOfFolder(this.#folder);
      if (stray.length === 0) break;
      for (const pid of stray) {
        try {
          process.kill(pid, "SIGKILL");
        } catch {
          // Gone already.
        }
      }
      await sleep(POLL_MS);
    }
    await Promise.all(groups.map((c) => c.exited));
    await fs.rm(this.#folder, { recursive: true, force: true });
  }
}

async function appPath(appsDir: string, name: string): Promise<{ name: string; file: string }> {
  if (name !== path.basename(name) || name === "" || name === "." || name === "..") throw new Error(`desktop app ${JSON.stringify(name)} is not a file name`);
  const file = path.join(appsDir, name);
  try {
    await fs.access(file, fs.constants.X_OK);
    if (!(await fs.stat(file)).isFile()) throw new Error("not a file");
  } catch {
    throw new Error(`desktop app ${JSON.stringify(name)} is not an executable in the apps folder`);
  }
  return { name, file };
}

/** A private folder that holds the authority file of one display. */
async function displayFolder(): Promise<{ folder: string; xauthority: string }> {
  const folder = await fs.mkdtemp(path.join(os.tmpdir(), "lina-desktop-"));
  await fs.chmod(folder, 0o700);
  const xauthority = path.join(folder, "Xauthority");
  await fs.writeFile(xauthority, authority(randomBytes(16)), { mode: 0o600 });
  return { folder, xauthority };
}

/** A display with nothing on it yet. A window put there is on no person's screen, so it cannot take the keyboard focus
 * or come in front of their windows. */
export async function startDisplay(): Promise<{ env: { DISPLAY: string; XAUTHORITY: string }; close(): Promise<void> }> {
  const { folder, xauthority } = await displayFolder();
  const removed = () => fs.rm(folder, { recursive: true, force: true });
  try {
    const { display, child } = await startXvfb({ PATH: process.env.PATH, XAUTHORITY: xauthority });
    return {
      env: { DISPLAY: display, XAUTHORITY: xauthority },
      close: async () => {
        signalGroup(child.pgid, "SIGTERM");
        await child.exited;
        await removed();
      },
    };
  } catch (error) {
    await removed();
    throw error;
  }
}

async function startXvfb(env: NodeJS.ProcessEnv): Promise<{ display: string; child: Child }> {
  const child = await spawnGroup("Xvfb", "Xvfb", ["-displayfd", "3", "-nolisten", "tcp", "-nolisten", "local", "-auth", String(env.XAUTHORITY), "-screen", "0", SCREEN, "-noreset"], env, ["ignore", "ignore", "pipe", "pipe"]);
  const fd = child.process.stdio[3] as NodeJS.ReadableStream;
  const line = await new Promise<string>((resolve, reject) => {
    let seen = "";
    fd.on("data", (chunk) => {
      seen += chunk;
      if (seen.includes("\n")) resolve(seen.trim());
    });
    child.process.once("close", () => reject(new Error(`Xvfb exited before it chose a display: ${child.stderr.trim()}`)));
  });
  return { display: `:${line}`, child };
}
