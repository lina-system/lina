import { defineConfig } from "vitest/config";
import { readCommit, readVersion } from "../scripts/version.ts";

// The glasses client against the maker's simulator (src/glasses/lens.sim.ts); `npm test` does not run it.
export default defineConfig({
  define: {
    __APP_VERSION__: JSON.stringify(readVersion()),
    __APP_COMMIT__: JSON.stringify(readCommit()),
    __LINA_WORK_ONLY__: "false",
  },
  test: {
    environment: "node",
    include: ["glasses/src/*.sim.ts"],
  },
});
