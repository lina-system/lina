import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import path from "node:path";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
// The core's own schema files, in the same checkout. Each one generates its own TypeScript module under
// src/api/, which is committed: CI regenerates them and fails when they differ.
const API_DIR = path.resolve(root, "..", "docs", "api");
export const SCHEMAS = [
  { source: path.join(API_DIR, "board-client.yaml"), output: path.join(root, "src", "api", "board.generated.ts") },
  { source: path.join(API_DIR, "work-client.yaml"), output: path.join(root, "src", "api", "work.generated.ts") },
  { source: path.join(API_DIR, "talk-client.yaml"), output: path.join(root, "src", "api", "talk.generated.ts") },
  { source: path.join(API_DIR, "push-client.yaml"), output: path.join(root, "src", "api", "push.generated.ts") },
  { source: path.join(API_DIR, "settings-client.yaml"), output: path.join(root, "src", "api", "settings.generated.ts") },
  { source: path.join(API_DIR, "approval-client.yaml"), output: path.join(root, "src", "api", "approval.generated.ts") },
  { source: path.join(API_DIR, "desk-client.yaml"), output: path.join(root, "src", "api", "desk.generated.ts") },
];

const cli = path.join(root, "node_modules", "openapi-typescript", "bin", "cli.js");

for (const { source, output } of SCHEMAS) {
  const result = spawnSync(
    process.execPath,
    [cli, source, "--output", output, "--alphabetize", "--empty-objects-unknown"],
    { cwd: root, stdio: "inherit" },
  );
  if (result.status !== 0) process.exit(result.status ?? 1);
}
