import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export function ensureDependenciesInstalled(): void {
  const dir = import.meta.dir;
  const pkg = JSON.parse(readFileSync(join(dir, "package.json"), "utf8")) as { dependencies?: Record<string, string> };
  if (!pkg.dependencies || Object.keys(pkg.dependencies).length === 0) return;
  if (existsSync(join(dir, "node_modules"))) return;
  const args = existsSync(join(dir, "bun.lock")) ? ["install", "--frozen-lockfile"] : ["install"];
  const result = Bun.spawnSync([process.execPath, ...args], { cwd: dir });
  if (result.exitCode !== 0) throw new Error(`bun ${args.join(" ")} exited ${result.exitCode}`);
}
