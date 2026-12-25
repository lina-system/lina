import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig, type Plugin } from "vite";
import { readBuildVersion, readCommit } from "../scripts/version.ts";

// The glasses client (lina-app#297): its own entry, packaged for the maker's phone app and served from there, not by the
// core. The core's origin is a build-time value kept outside the repository, LINA_GLASSES_CORE; without it the build
// keeps the manifest's placeholder.
const GLASSES_DIR = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.join(GLASSES_DIR, "src");
const OUT = path.resolve(GLASSES_DIR, "..", "dist-glasses");
const manifest = JSON.parse(readFileSync(path.join(ROOT, "app.json"), "utf8"));
const network = manifest.permissions.find((permission: { name: string }) => permission.name === "network");
const CORE: string = process.env.LINA_GLASSES_CORE || network.whitelist[0];

/** Writes the manifest beside the build with the core's origin as the one domain the client may reach. */
function glassesManifest(): Plugin {
  return {
    name: "glasses-manifest",
    generateBundle() {
      network.whitelist = [CORE];
      this.emitFile({ type: "asset", fileName: "app.json", source: `${JSON.stringify(manifest, null, 2)}\n` });
    },
  };
}

export default defineConfig(({ command }) => ({
  root: ROOT,
  base: "./",
  plugins: [glassesManifest()],
  build: { outDir: OUT, emptyOutDir: true, target: "es2022" },
  define: {
    __APP_VERSION__: JSON.stringify(readBuildVersion()),
    __APP_COMMIT__: JSON.stringify(readCommit()),
    __LINA_WORK_ONLY__: "false",
    __LINA_GLASSES_CORE__: JSON.stringify(CORE),
    // Only the development server has the input check (lina#82); `import.meta.env.DEV` would follow NODE_ENV into a build.
    __LINA_GLASSES_INPUT_CHECK__: JSON.stringify(command === "serve"),
  },
}));
