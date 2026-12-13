import { isBunTestRuntime } from "@lina-engine/utils/env";

process.stdout.write(JSON.stringify(isBunTestRuntime()));
