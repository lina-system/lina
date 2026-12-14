import assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { test } from "node:test";
import { Lines, linuxDesktop, xdotoolCombo } from "../src/linux/desktop.ts";

test("a desktop app that is not an executable in the apps folder is refused before anything starts", async () => {
  const apps = await fs.mkdtemp(path.join(os.tmpdir(), "apps-"));
  await fs.writeFile(path.join(apps, "plain"), "#!/bin/sh\n", { mode: 0o644 });
  const before = (await fs.readdir(os.tmpdir())).filter((f) => f.startsWith("lina-desktop-"));
  try {
    for (const name of ["missing", "plain", "../etc/passwd", ".."]) {
      await assert.rejects(linuxDesktop(apps)({ runDir: apps, apps: [name] }), /desktop app/);
    }
    assert.deepEqual((await fs.readdir(os.tmpdir())).filter((f) => f.startsWith("lina-desktop-")), before);
  } finally {
    await fs.rm(apps, { recursive: true, force: true });
  }
});

test("a key combination names lowercase modifiers and one key, and nothing else reaches xdotool", () => {
  assert.equal(xdotoolCombo("ctrl+shift+p"), "ctrl+shift+p");
  assert.equal(xdotoolCombo("ctrl+enter"), "ctrl+Return");
  assert.equal(xdotoolCombo("f5"), "F5");
  for (const bad of ["Ctrl+S", "ctrl+", "", "ctrl+s+x", "--version"]) assert.throws(() => xdotoolCombo(bad), /key combination/);
});

test("a bridge reply whose Hangul a pipe cut between two chunks is read whole", () => {
  const reply = Buffer.from('{"id":1,"ok":"\ud55c\uae00"}\n{"id":2,', "utf8");
  const cut = reply.indexOf(Buffer.from("\ud55c", "utf8")) + 1;
  const lines = new Lines();
  assert.deepEqual(lines.push(reply.subarray(0, cut)), []);
  assert.deepEqual(lines.push(reply.subarray(cut)).map((l) => JSON.parse(l)), [{ id: 1, ok: "\ud55c\uae00" }]);
  assert.deepEqual(lines.push(Buffer.from('"ok":null}\n')), ['{"id":2,"ok":null}']);
});

test("a desktop program that cannot start fails the launch, and the host and its process group live on", { skip: process.platform !== "linux" && "needs Linux" }, async () => {
  // The fake Xvfb is the only program on PATH, so the window manager cannot start.
  const fixtures = path.join(import.meta.dirname, "fixtures", "fake-desktop");
  const before = (await fs.readdir(os.tmpdir())).filter((f) => f.startsWith("lina-desktop-"));
  const saved = process.env.PATH;
  process.env.PATH = fixtures;
  try {
    await assert.rejects(linuxDesktop(fixtures)({ runDir: fixtures, apps: ["idle"] }), /openbox could not start/);
  } finally {
    process.env.PATH = saved;
  }
  assert.deepEqual((await fs.readdir(os.tmpdir())).filter((f) => f.startsWith("lina-desktop-")), before);
});
