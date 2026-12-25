// @vitest-environment node
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { build, loadConfigFromFile, type Plugin } from "vite";
import { afterEach, expect, test, vi } from "vitest";

const made: string[] = [];
afterEach(() => { vi.unstubAllEnvs(); for (const folder of made.splice(0)) rmSync(folder, { recursive: true }); });

// The output folder is named from the web root, as `build:work` names it, and not from where the command runs.
test.each([["work", "LINA 작업"], ["", "LINA"]])("a build in mode %j writes the name %s into the page and the manifest", async (mode, name) => {
  vi.stubEnv("VITE_LINA_MODE", mode);
  const loaded = await loadConfigFromFile({ command: "build", mode: "production" }, "web/vite.config.ts");
  const plugin = (loaded!.config.plugins!.flat() as Plugin[]).find((each) => each?.name === "lina-mode")!;
  const folder = mkdtempSync(join(tmpdir(), "lina-work-build-")), root = join(folder, "web");
  made.push(folder);
  mkdirSync(join(root, "public"), { recursive: true });
  cpSync("web/public/manifest.webmanifest", join(root, "public/manifest.webmanifest"));
  writeFileSync(join(root, "index.html"), readFileSync("web/index.html", "utf8").replace(/<script type="module".*<\/script>/, ""));
  await build({ configFile: false, logLevel: "silent", root, plugins: [plugin], build: { outDir: "../out", emptyOutDir: true } });
  const html = readFileSync(join(folder, "out/index.html"), "utf8"), manifest = JSON.parse(readFileSync(join(folder, "out/manifest.webmanifest"), "utf8")) as { name: string; short_name: string };
  expect([/<title>(.*)<\/title>/.exec(html)?.[1], /apple-mobile-web-app-title" content="(.*?)"/.exec(html)?.[1], manifest.name, manifest.short_name]).toEqual([name, name, name, name]);
});
