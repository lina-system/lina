// @vitest-environment node
import path from "node:path";
import { build, type Rolldown } from "vite";
import { expect, test } from "vitest";

test("a build carries the lens and nothing of the input check, whatever NODE_ENV says (lina#82)", { timeout: 60_000 }, async () => {
  expect(process.env.NODE_ENV).not.toBe("production");
  const { output } = (await build({ configFile: path.resolve(import.meta.dirname, "../vite.glasses.config.ts"), logLevel: "silent", build: { write: false } })) as Rolldown.RolldownOutput;
  const modules = output.flatMap((file) => (file.type === "chunk" ? file.moduleIds : [])).map((id) => path.basename(id));
  expect(modules).toContain("lens.ts");
  expect(modules).not.toContain("input.ts");
});
