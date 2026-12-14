import assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { test } from "node:test";
import { linuxDesktop, xdotoolCombo } from "../src/linux/desktop.ts";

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
