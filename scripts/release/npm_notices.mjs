#!/usr/bin/env node
// npm_notices.mjs APP_DIR: prints the licences of the npm packages the app build can bundle, read after `npm ci`:
// every package of APP_DIR/package-lock.json that is not a dev dependency, with its declared licence and the text of
// each licence or notice file it ships. Fails when a package has neither a declared licence nor such a file.
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

const app = path.resolve(process.argv[2] ?? "apps");
const lock = JSON.parse(readFileSync(path.join(app, "package-lock.json"), "utf8"));
const NOTICE_FILE = /^(licen[cs]e|copying|notice)(\.|-|$)/i;

const blocks = [];
const missing = [];
for (const [where, entry] of Object.entries(lock.packages)) {
  if (where === "" || entry.dev || entry.link) continue;
  const name = where.slice(where.lastIndexOf("node_modules/") + "node_modules/".length);
  const folder = path.join(app, where);
  let files;
  try {
    files = readdirSync(folder).filter((file) => NOTICE_FILE.test(file)).sort();
  } catch {
    // An optional package for another platform is not installed here, so it is not in this build.
    if (entry.optional) continue;
    throw new Error(`${where} is in the lockfile but not installed: run npm ci first`);
  }
  if (!entry.license && files.length === 0) {
    missing.push(`${name} ${entry.version}`);
    continue;
  }
  const texts = files.map((file) => `--- ${file}\n\n${readFileSync(path.join(folder, file), "utf8").trim()}\n`);
  blocks.push(`${name} ${entry.version} (${entry.license ?? "licence in its own file"})\n\n${texts.join("\n") || "No licence file in the package.\n"}`);
}

if (missing.length) {
  console.error(`no declared licence and no licence file: ${missing.join(", ")}`);
  process.exit(1);
}
const rule = "-".repeat(78);
process.stdout.write(
  `NPM PACKAGE LICENSES\n====================\n\nThe npm packages the LINA app's build can include, from apps/package-lock.json, without dev dependencies.\n\n${blocks.map((block) => `${rule}\n${block}`).join("\n")}`,
);
