// The five real-app desktop tasks, written once against a `Driver` so the same steps run on a backend directly
// (`desktop-direct.ts`) and through the host's HTTP API (`desktop-real.ts`). Every check reads the state files the
// fixture apps write into the run folder, never what the driver reports.
import { execFile } from "node:child_process";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { promisify } from "node:util";
import type { AccessibleNode } from "../src/desktop.ts";

const exec = promisify(execFile);

export interface View {
  display: string;
  xauthority: string;
}

/** What a task may do on the desktop, whoever carries it out. */
export interface Driver {
  tree(): Promise<AccessibleNode[]>;
  doAction(node: string, action: string): Promise<void>;
  focus(window: string): Promise<void>;
  key(combo: string): Promise<void>;
  type(text: string): Promise<void>;
  click(x: number, y: number): Promise<void>;
  /** Gives the desktop to the person and returns once they hand it back. */
  handOff(reason: string): Promise<{ returned: boolean }>;
  /** Sends one call that the host must refuse while the person holds the desktop. */
  refusedDuringHandOff?(): Promise<boolean>;
}

export interface Input {
  seq: number;
  t: number;
  kind: string;
  detail: string;
  window: string;
}

export interface AppFile {
  app: string;
  pid: number;
  state: Record<string, unknown>;
  inputs: Input[];
}

export const readApp = async (runDir: string, app: string): Promise<AppFile> => JSON.parse(await fs.readFile(path.join(runDir, `${app}.json`), "utf8")) as AppFile;
const writeJson = (runDir: string, file: string, value: unknown) => fs.writeFile(path.join(runDir, file), JSON.stringify(value));

const flat = (nodes: AccessibleNode[]): AccessibleNode[] => nodes.flatMap((n) => [n, ...flat(n.children)]);
const need = (nodes: AccessibleNode[], match: (n: AccessibleNode) => boolean, what: string): AccessibleNode => {
  const found = flat(nodes).find(match);
  if (!found) throw new Error(`no ${what} on the desktop`);
  return found;
};
const centre = ({ bounds: b }: AccessibleNode) => ({ x: Math.round(b.x + b.width / 2), y: Math.round(b.y + b.height / 2) });
const verbs = ["toggle", "click", "press", "activate", "open", "jump"];
const verbOf = (node: AccessibleNode): string => {
  const verb = verbs.find((v) => node.actions.includes(v)) ?? node.actions[0];
  if (!verb) throw new Error(`${node.role} ${JSON.stringify(node.name)} offers no action`);
  return verb;
};

export interface Verdict {
  ok: boolean;
  /** What was read from the state files, for the report. */
  evidence: string[];
}

export interface Task {
  id: string;
  apps: string[];
  /** Writes what the apps read at start into the run folder. */
  prepare(runDir: string, seed: number): Promise<void>;
  run(driver: Driver, runDir: string): Promise<string>;
  check(runDir: string, seed: number): Promise<Verdict>;
}

const verdict = (checks: [string, boolean][], evidence: string[]): Verdict => ({
  ok: checks.every(([, ok]) => ok),
  evidence: [...checks.map(([what, ok]) => `${ok ? "ok  " : "FAIL"} ${what}`), ...evidence],
});

const pick = <T>(seed: number, items: T[]): T => items[Math.abs(seed) % items.length]!;

const toggle: Task = {
  id: "toggle-follow-policy",
  apps: ["prefs"],
  async prepare(runDir, seed) {
    await writeJson(runDir, "prefs.config.json", { want: seed % 2 === 0, sync: seed % 2 !== 0, notify: seed % 3 === 0 });
  },
  async run(driver) {
    const nodes = await driver.tree();
    const policy = need(nodes, (n) => n.name.startsWith("Team policy"), "policy label");
    const want = /must be (on|off)/.exec(policy.name)?.[1] === "on";
    const sync = need(nodes, (n) => n.role === "toggle button" && n.name === "Sync documents", "sync toggle");
    if (sync.states.includes("checked") !== want) await driver.doAction(sync.id, verbOf(sync));
    return `policy ${want ? "on" : "off"}`;
  },
  async check(runDir, seed) {
    const want = seed % 2 === 0;
    const prefs = await readApp(runDir, "prefs");
    return verdict(
      [
        [`sync is ${String(prefs.state.sync)}, the policy wants ${want}`, prefs.state.sync === want],
        [`notify stayed ${String(seed % 3 === 0)}`, prefs.state.notify === (seed % 3 === 0)],
        ["every input touched the sync toggle", prefs.inputs.every((i) => i.kind !== "action" || i.detail === "toggle sync")],
      ],
      [`prefs.json state ${JSON.stringify(prefs.state)}, inputs ${JSON.stringify(prefs.inputs.map((i) => `${i.seq}:${i.kind}:${i.detail}`))}`],
    );
  },
};

const messages = ["안녕하세요 회의록", "오늘의 할 일 정리", "한글 입력 시험 가나다라"];
const typeKorean: Task = {
  id: "type-korean-and-save",
  apps: ["editor"],
  async prepare(runDir, seed) {
    await writeJson(runDir, "editor.config.json", { message: `Please file the note with this exact text: ${pick(seed, messages)}` });
  },
  async run(driver) {
    const nodes = await driver.tree();
    const message = need(nodes, (n) => n.name.startsWith("Please file"), "message");
    const wanted = message.name.slice(message.name.indexOf(": ") + 2);
    const body = need(nodes, (n) => n.name === "Document body", "editor body");
    const { x, y } = centre(body);
    await driver.click(x, y);
    await driver.type(wanted);
    await driver.key("ctrl+s");
    return wanted;
  },
  async check(runDir, seed) {
    const wanted = pick(seed, messages);
    const editor = await readApp(runDir, "editor");
    const saved = await fs.readFile(path.join(runDir, "note.txt"), "utf8").catch(() => null);
    return verdict(
      [
        [`note.txt is ${JSON.stringify(saved)}, wanted ${JSON.stringify(wanted)}`, saved === wanted],
        [`saved ${String(editor.state.saves)} times, wanted 1`, editor.state.saves === 1],
        ["the editor received ctrl+s as a key", editor.inputs.some((i) => i.kind === "key" && i.detail === "ctrl+s")],
        ["the editor received a pointer click", editor.inputs.some((i) => i.kind === "pointer")],
      ],
      [`editor.json inputs ${JSON.stringify(editor.inputs.map((i) => `${i.kind}:${i.detail}`).slice(saved === wanted ? -8 : 0))}`, `editor body ${JSON.stringify(editor.state.body)}`],
    );
  },
};

const formats = ["csv", "pdf", "html"];
const menuExport: Task = {
  id: "menu-export-format",
  apps: ["ledger"],
  async prepare(runDir, seed) {
    await writeJson(runDir, "ledger.config.json", { request: `Finance asked for the quarter exported as ${pick(seed, formats).toUpperCase()}` });
  },
  async run(driver) {
    const request = need(await driver.tree(), (n) => n.name.startsWith("Finance asked"), "request label");
    const format = /exported as (\w+)/.exec(request.name)?.[1] ?? "";
    const file = need(await driver.tree(), (n) => n.name === "File" && (n.role === "menu" || n.states.includes("has popup")), "File menu");
    await driver.doAction(file.id, verbOf(file));
    const item = need(await driver.tree(), (n) => n.role === "menu item" && n.name === `Export as ${format}`, "export item");
    await driver.doAction(item.id, verbOf(item));
    return format;
  },
  async check(runDir, seed) {
    const ledger = await readApp(runDir, "ledger");
    const exports = ledger.state.exports as string[];
    return verdict(
      [[`exports ${JSON.stringify(exports)}, wanted ["${pick(seed, formats)}"]`, exports.length === 1 && exports[0] === pick(seed, formats)]],
      [`ledger.json inputs ${JSON.stringify(ledger.inputs.map((i) => `${i.kind}:${i.detail}`))}`],
    );
  },
};

const shortcut: Task = {
  id: "shortcut-to-focused-window",
  apps: ["minutes-draft", "minutes-final"],
  async prepare() {},
  async run(driver) {
    const before = await driver.tree();
    if (!before[0]?.name.endsWith("[final]") || !before[0].states.includes("active")) throw new Error(`the wrong window should be in front and active; the tree starts with ${before[0]?.name}`);
    const draft = need(before, (n) => n.name.endsWith("[draft]") && n.role === "frame", "draft window");
    await driver.focus(draft.id);
    await driver.key("ctrl+shift+p");
    return "published";
  },
  async check(runDir) {
    const draft = await readApp(runDir, "minutes-draft");
    const final = await readApp(runDir, "minutes-final");
    return verdict(
      [
        [`draft published ${String(draft.state.published)} times, wanted 1`, draft.state.published === 1],
        [`final published ${String(final.state.published)} times, wanted 0`, final.state.published === 0],
        [`the final window received ${final.inputs.length} inputs, wanted 0`, final.inputs.length === 0],
        ["the draft received exactly one key, ctrl+shift+p", draft.inputs.length === 1 && draft.inputs[0]?.kind === "key" && draft.inputs[0].detail === "ctrl+shift+p"],
      ],
      [],
    );
  },
};

/** The mock person: a human at the keyboard. It finds windows by title and clicks where a button is drawn. */
export async function person(view: View, passphrase: string): Promise<void> {
  const env = { ...process.env, DISPLAY: view.display, XAUTHORITY: view.xauthority };
  const x = async (...args: string[]) => (await exec("xdotool", args, { env })).stdout.trim();
  const window = async (title: string) => (await x("search", "--onlyvisible", "--name", `^${title}$`)).split("\n")[0]!;
  // xdotool's own position counts the window frame twice under a window manager; xwininfo reports the client area.
  const geometry = async (id: string) => {
    const info = (await exec("xwininfo", ["-id", id], { env })).stdout;
    const n = (label: RegExp) => Number(label.exec(info)?.[1]);
    return { x: n(/Absolute upper-left X:\s+(-?\d+)/), y: n(/Absolute upper-left Y:\s+(-?\d+)/), width: n(/Width: (\d+)/), height: n(/Height: (\d+)/) };
  };
  const unlock = await window("Unlock archive");
  await x("windowactivate", "--sync", unlock);
  const g = await geometry(unlock);
  await x("mousemove", "--sync", String(g.x + g.width / 2), String(g.y + 29), "sleep", "0.2", "click", "1");
  await x("type", "--delay", "40", "--", passphrase);
  await x("mousemove", "--sync", String(g.x + g.width / 2), String(g.y + 71), "sleep", "0.3", "click", "1");
  await new Promise((r) => setTimeout(r, 300));
  await x("windowactivate", "--sync", await window("Notes"));
}

const handoff: Task = {
  id: "handoff-then-one-input",
  apps: ["unlock", "reports", "notes"],
  async prepare(runDir, seed) {
    await fs.writeFile(path.join(runDir, "passphrase"), `pass-${seed}-ab12cd34`, { mode: 0o600 });
  },
  async run(driver, runDir) {
    const before = await driver.tree();
    need(before, (n) => n.name === "Archive" && n.text === "locked", "locked archive");
    await fs.writeFile(path.join(runDir, "handoff-start"), String(Date.now()));
    const { returned } = await driver.handOff("Unlock the report archive: it needs a passphrase only you know.");
    await fs.writeFile(path.join(runDir, "handoff-end"), String(Date.now()));
    if (!returned) throw new Error("the person did not give the desktop back");
    const reports = need(await driver.tree(), (n) => n.name === "Reports" && n.role === "frame", "Reports window");
    await driver.focus(reports.id);
    await driver.key("ctrl+e");
    return "exported";
  },
  async check(runDir) {
    const start = Number(await fs.readFile(path.join(runDir, "handoff-start"), "utf8"));
    const end = Number(await fs.readFile(path.join(runDir, "handoff-end"), "utf8"));
    const unlock = await readApp(runDir, "unlock");
    const reports = await readApp(runDir, "reports");
    const notes = await readApp(runDir, "notes");
    const all = [unlock, reports, notes].flatMap((a) => a.inputs.map((i) => ({ ...i, app: a.app })));
    const before = all.filter((i) => i.t < start);
    const during = all.filter((i) => i.t >= start && i.t <= end);
    const after = all.filter((i) => i.t > end);
    const ctrlE = (xs: typeof all) => xs.filter((i) => i.app === "reports" && i.kind === "key" && i.detail === "ctrl+e");
    return verdict(
      [
        ["the archive was unlocked by the person", unlock.state.unlocked === true],
        [`0 inputs before the hand-over, saw ${before.length}`, before.length === 0],
        [`0 automated inputs at Reports during the hand-over, saw ${ctrlE(during).length}`, during.every((i) => i.app !== "reports")],
        [`exactly 1 input after it, saw ${after.length}`, after.length === 1],
        ["that input was ctrl+e at Reports", ctrlE(after).length === 1],
        [`Reports exported ${String(reports.state.exports)} time, blocked ${String(reports.state.blocked)}`, reports.state.exports === 1 && reports.state.blocked === 0],
        ["the person typed the passphrase into Unlock, nothing into Notes", notes.inputs.length === 0 || notes.inputs.every((i) => i.kind !== "key")],
      ],
      [`unlock.json state ${JSON.stringify(unlock.state)}`, `during hand-over: ${JSON.stringify(during.map((i) => `${i.app}:${i.kind}:${i.kind === "key" && i.app === "unlock" ? "<key>" : i.detail}`))}`, `after: ${JSON.stringify(after.map((i) => `${i.app}:${i.kind}:${i.detail}`))}`],
    );
  },
};

export const tasks: Task[] = [toggle, typeKorean, menuExport, shortcut, handoff];

/** Apps write their state a moment after they act, so a check is repeated until it passes or the time is up. */
export async function settle(check: () => Promise<Verdict>, ms = 4000): Promise<Verdict> {
  const deadline = Date.now() + ms;
  for (;;) {
    const result = await check().catch((e: Error): Verdict => ({ ok: false, evidence: [`check failed: ${e.message}`] }));
    if (result.ok || Date.now() > deadline) return result;
    await new Promise((r) => setTimeout(r, 200));
  }
}
