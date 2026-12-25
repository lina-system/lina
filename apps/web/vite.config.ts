import { existsSync, readFileSync, writeFileSync } from "node:fs";
import type { IncomingMessage, ServerResponse } from "node:http";
import path from "node:path";
import preact from "@preact/preset-vite";
import { defineConfig, type Connect, type Plugin } from "vite";
import { fileURLToPath } from "node:url";
import { WORK_ONLY_NAME } from "../client/src/work-name.ts";
import { stampManifest } from "../scripts/stamp-manifest.ts";
import { readBuildVersion, readCommit } from "../scripts/version.ts";

const WEB_ROOT = path.dirname(fileURLToPath(import.meta.url));
const OUT = path.resolve(WEB_ROOT, "../dist");
const version = readBuildVersion();

// The core serves the build under /app/ on its own origin (lina-system/lina#168).
export const BASE = "/app/";

const WORK_ONLY = process.env.VITE_LINA_MODE === "work";

// The built app and the core share one origin, the core under /api/lina. For local runs and browser QA the dev and
// preview servers pass /api/lina on to a local core: LINA_CORE_URL, else this default.
const CORE = process.env.LINA_CORE_URL || "http://localhost:8642";
const PROXY = { "/api/lina": { target: CORE, changeOrigin: true, ws: true } };
const APP_NAME = WORK_ONLY ? WORK_ONLY_NAME : "LINA";
const PERSON_AVATAR = readFileSync(new URL("./src/fixtures/person.png", import.meta.url));

/** The synthetic preview has no core. Serve the fixture picture only for a synthetic page, before the proxy. */
function syntheticAvatar(middlewares: Connect.Server): void {
  middlewares.use((req: IncomingMessage, res: ServerResponse, next: () => void) => {
    const url = req.url?.split("?")[0];
    const referer = req.headers.referer;
    const fromSynthetic = (Array.isArray(referer) ? referer.join(" ") : (referer ?? "")).includes("source=synthetic");
    if (req.method !== "GET" || url !== "/api/lina/person/avatar" || !fromSynthetic) {
      next();
      return;
    }
    res.setHeader("Content-Type", "image/png");
    res.end(PERSON_AVATAR);
  });
}

/** Stamps the work-only install name into index.html and the web manifest. The default build leaves both as "LINA". */
function linaModePlugin(): Plugin {
  let outDir = OUT;
  return {
    name: "lina-mode",
    configResolved(config) {
      outDir = path.resolve(config.root, config.build.outDir);
    },
    transformIndexHtml(html) {
      if (!WORK_ONLY) return html;
      return html.replaceAll("<title>LINA</title>", `<title>${APP_NAME}</title>`).replaceAll('apple-mobile-web-app-title" content="LINA"', `apple-mobile-web-app-title" content="${APP_NAME}"`);
    },
    configureServer(server) {
      if (!WORK_ONLY) return;
      server.middlewares.use((req, res, next) => {
        if (!req.url?.includes("manifest.webmanifest")) {
          next();
          return;
        }
        const body = stampManifest(readFileSync(path.join(WEB_ROOT, "public/manifest.webmanifest"), "utf8"), APP_NAME);
        res.setHeader("Content-Type", "application/manifest+json");
        res.end(body);
      });
    },
    closeBundle() {
      if (!WORK_ONLY) return;
      const file = path.join(outDir, "manifest.webmanifest");
      if (!existsSync(file)) return;
      writeFileSync(file, stampManifest(readFileSync(file, "utf8"), APP_NAME));
    },
  };
}

export default defineConfig({
  root: WEB_ROOT,
  base: BASE,
  build: { outDir: OUT, emptyOutDir: true },
  plugins: [
    preact(),
    linaModePlugin(),
    {
      name: "synthetic-person-avatar",
      configureServer(server) {
        syntheticAvatar(server.middlewares);
      },
      configurePreviewServer(server) {
        syntheticAvatar(server.middlewares);
      },
    },
  ],
  server: { proxy: PROXY },
  preview: { proxy: PROXY },
  define: {
    __APP_VERSION__: JSON.stringify(version),
    __APP_COMMIT__: JSON.stringify(readCommit()),
    __LINA_WORK_ONLY__: JSON.stringify(WORK_ONLY),
  },
});
