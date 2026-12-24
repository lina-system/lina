import preact from "@preact/preset-vite";
import { defineConfig } from "vitest/config";
import { readCommit, readVersion } from "../scripts/version.ts";

export default defineConfig({
  plugins: [preact()],
  define: {
    __APP_VERSION__: JSON.stringify(readVersion()),
    __APP_COMMIT__: JSON.stringify(readCommit()),
    __LINA_WORK_ONLY__: JSON.stringify(process.env.VITE_LINA_MODE === "work"),
  },
  test: {
    environment: "./web/src/test/environment.ts",
    include: ["web/src/**/*.test.ts", "web/src/**/*.test.tsx", "client/src/**/*.test.ts", "glasses/src/**/*.test.ts", "scripts/**/*.test.ts"],
    setupFiles: ["web/src/test-setup.ts"],
  },
});
