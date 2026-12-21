import { Buffer } from "node:buffer";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { inspect } from "node:util";
import { checkView } from "./frontends.ts";
import { checkLeanView } from "./lean/frontends.ts";
import { compileLean } from "./lean/pipeline.ts";
import { extractFacts } from "./lean/run.ts";
import { compile } from "./pipeline.ts";
import { check, messageOf } from "./run.ts";

const [mode, stage, ...rest] = process.argv.slice(2);
const loadView = async (file: string | undefined) => (file ? await import(pathToFileURL(path.resolve(file)).href) : {});
try {
  const draft = path.join(stage, "draft");
  let exit: number, outputs: Iterable<[string, string | Iterable<string | Uint8Array>]>;
  if (mode === "lean") {
    const [leanFile, theorem, tacticsFlag, viewFile] = rest;
    const view = checkLeanView(await loadView(viewFile), inspect);
    const compiled = compileLean(await extractFacts({ file: leanFile, theorem }), { view, tactics: tacticsFlag === "1" });
    exit = compiled.exit; outputs = compiled.files;
  } else {
    const [specFile, configFile, viewFile] = rest;
    const view = checkView(await loadView(viewFile), inspect);
    const compiled = compile(await check(specFile, configFile), view);
    exit = compiled.exit; outputs = compiled.files;
  }
  fs.mkdirSync(draft);
  for (const [name, content] of outputs) {
    const fd = fs.openSync(path.join(draft, name), "wx");
    try {
      if (typeof content === "string") fs.writeSync(fd, Buffer.from(content));
      else for (const part of content) fs.writeSync(fd, typeof part === "string" ? Buffer.from(part) : part);
      fs.writeSync(fd, "\n");
    } finally { fs.closeSync(fd); }
  }
  fs.renameSync(draft, path.join(stage, "done"));
  process.exit(exit);
} catch (error) { console.error(messageOf(error)); process.exit(2); }
