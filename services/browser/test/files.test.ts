import * as assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { after, before, describe, it } from "node:test";
import { resolveSave, resolveUploads, safeName } from "../src/files.ts";

describe("upload and save confinement", () => {
  let runDir: string;
  before(async () => {
    runDir = await fs.mkdtemp(path.join(os.tmpdir(), "host-files-"));
    const staging = path.join(runDir, "staging");
    await fs.mkdir(path.join(staging, "uploads", "sub"), { recursive: true });
    await fs.mkdir(path.join(staging, "downloads"), { recursive: true });
    await fs.writeFile(path.join(staging, "uploads", "ok.txt"), "ok");
    await fs.writeFile(path.join(staging, "uploads", "sub", "nested.txt"), "nested");
    await fs.writeFile(path.join(staging, "downloads", "got.csv"), "got");
    await fs.writeFile(path.join(runDir, "secret.txt"), "secret");
    await fs.symlink(path.join(runDir, "secret.txt"), path.join(staging, "uploads", "linked.txt"));
    await fs.symlink(runDir, path.join(staging, "uploads", "linked-dir"));
    await fs.symlink(path.join(staging, "uploads", "ok.txt"), path.join(staging, "uploads", "inner-link.txt"));
  });
  after(() => fs.rm(runDir, { recursive: true, force: true }));

  const refused = (name: string, pattern: RegExp) => assert.rejects(resolveUploads(runDir, [name]), pattern);

  it("accepts a staged upload, a nested one, a download, and a link that stays inside", async () => {
    const real = await fs.realpath(runDir);
    assert.deepEqual(await resolveUploads(runDir, ["ok.txt", "sub/nested.txt", "downloads/got.csv", "inner-link.txt"]), [
      path.join(real, "staging/uploads/ok.txt"),
      path.join(real, "staging/uploads/sub/nested.txt"),
      path.join(real, "staging/downloads/got.csv"),
      path.join(real, "staging/uploads/ok.txt"),
    ]);
  });
  it("refuses an absolute path, even to a host file", async () => {
    await refused("/etc/hostname", /refused/);
    await refused(path.join(runDir, "secret.txt"), /refused/);
  });
  it("refuses .. segments", async () => {
    await refused("../../secret.txt", /refused/);
    await refused("downloads/../../../secret.txt", /refused/);
  });
  it("refuses a symbolic link that escapes, to a file or through a folder", async () => {
    await refused("linked.txt", /outside the run's upload folder/);
    await refused("linked-dir/secret.txt", /outside the run's upload folder/);
  });
  it("refuses a folder and a missing file", async () => {
    await refused("sub", /not a file/);
    await refused("missing.txt", /no upload file/);
  });
  it("keeps a screenshot save inside staging, links included", async () => {
    assert.equal((await resolveSave(runDir, "shots/a.png")).name, "shots/a.png");
    await assert.rejects(resolveSave(runDir, "../escape.png"), /outside the staging folder/);
    await assert.rejects(resolveSave(runDir, "/tmp/escape.png"), /outside the staging folder/);
    await assert.rejects(resolveSave(runDir, "uploads/linked-dir/escape.png"), /outside the staging folder/);
    await assert.rejects(resolveSave(runDir, "uploads/linked.txt"), /is a link/);
  });
  it("reduces a hostile download name to a plain one", () => {
    assert.equal(safeName("../../etc/evil.txt"), "evil.txt");
    assert.equal(safeName("..\\..\\evil.txt"), "evil.txt");
    assert.equal(safeName(".."), "download");
  });
});
