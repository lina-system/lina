import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
// The core's own schema files, in the same checkout. Each one generates its own TypeScript module under
// client/src/api/, which is committed: CI regenerates them and fails when they differ.
const API_DIR = path.resolve(root, "..", "contracts", "openapi");
export const SCHEMAS = [
  { source: path.join(API_DIR, "talk.yaml"), output: path.join(root, "client", "src", "api", "talk.generated.ts") },
  { source: path.join(API_DIR, "goals.yaml"), output: path.join(root, "client", "src", "api", "goals.generated.ts") },
  { source: path.join(API_DIR, "world.yaml"), output: path.join(root, "client", "src", "api", "world.generated.ts") },
  { source: path.join(API_DIR, "permissions.yaml"), output: path.join(root, "client", "src", "api", "permissions.generated.ts") },
  { source: path.join(API_DIR, "memory.yaml"), output: path.join(root, "client", "src", "api", "memory.generated.ts") },
  { source: path.join(API_DIR, "channels.yaml"), output: path.join(root, "client", "src", "api", "channels.generated.ts") },
  { source: path.join(API_DIR, "platform.yaml"), output: path.join(root, "client", "src", "api", "platform.generated.ts") },
  { source: path.join(API_DIR, "capture.yaml"), output: path.join(root, "client", "src", "api", "capture.generated.ts") },
];

// openapi-typescript builds its output with TypeScript 5's compiler API, which TypeScript 7 does not have, so it is
// installed with its own TypeScript 5 in scripts/api-types (lina#1993).
const cli = path.join(path.dirname(createRequire(path.join(root, "scripts", "api-types", "package.json")).resolve("openapi-typescript/package.json")), "bin", "cli.js");

for (const { source, output } of SCHEMAS) {
  const result = spawnSync(
    process.execPath,
    [cli, source, "--output", output, "--alphabetize", "--empty-objects-unknown"],
    { cwd: root, stdio: "inherit" },
  );
  if (result.status !== 0) process.exit(result.status ?? 1);
}
