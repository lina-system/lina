import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { afterAll, expect, test } from "vitest";
import { SyntheticSource } from "../data/synthetic-source";

// The glasses client in the maker's simulator, headless (lina-app#297): the built client served on the synthetic scene,
// the simulator's lens captured over its automation port and read back with OCR. Needs `npm run build:glasses`, a
// display (xvfb-run in CI), WebKitGTK and tesseract with its Korean data.
const PREVIEW = 4320;
const AUTOMATION = 9898;
const CAPTURE = "captures/glasses-lens.png";

const started: ChildProcess[] = [];
function start(command: string, args: string[]): void {
  const child = spawn(command, args, { stdio: "ignore", detached: true });
  started.push(child);
}

afterAll(() => {
  for (const child of started) if (child.pid) process.kill(-child.pid, "SIGTERM");
});

const plain = (text: string) => text.replace(/[^\p{L}\p{N}]/gu, "");

async function lens(): Promise<Buffer | null> {
  try {
    const response = await fetch(`http://127.0.0.1:${AUTOMATION}/api/screenshot/glasses`);
    return response.ok ? Buffer.from(await response.arrayBuffer()) : null;
  } catch {
    return null;
  }
}

function read(png: Buffer): string {
  mkdirSync("captures", { recursive: true });
  writeFileSync(CAPTURE, png);
  const ocr = spawnSync("tesseract", [CAPTURE, "stdout", "-l", "kor"], { encoding: "utf8" });
  if (ocr.status !== 0) throw new Error(ocr.stderr);
  return ocr.stdout;
}

test("the lens shows the front agent's last message", { timeout: 90_000 }, async () => {
  const synthetic = new SyntheticSource();
  const agents = await synthetic.read("agents");
  if (agents.kind !== "data") throw new Error("the synthetic scene lists no agents");
  const history = await synthetic.agentTalkHistory(agents.data.agents[0].id);
  if (history.kind !== "data") throw new Error("the synthetic scene has no history");
  const last = history.data.messages.at(-1);
  expect(last?.role).toBe("assistant");
  const expected = plain(last?.content ?? "");
  expect(expected).not.toBe("");

  start("node_modules/.bin/vite", ["preview", "-c", "vite.glasses.config.ts", "--host", "127.0.0.1", "--port", String(PREVIEW), "--strictPort"]);
  start("node_modules/.bin/evenhub-simulator", [`http://127.0.0.1:${PREVIEW}/?source=synthetic`, "--automation-port", String(AUTOMATION)]);

  let seen = "";
  const until = Date.now() + 60_000;
  while (Date.now() < until) {
    const png = await lens();
    if (png) {
      seen = read(png);
      if (plain(seen).includes(expected)) break;
    }
    await new Promise((resolve) => setTimeout(resolve, 1_000));
  }
  expect(plain(seen)).toContain(expected);
});
