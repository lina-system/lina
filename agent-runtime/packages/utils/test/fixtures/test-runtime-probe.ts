import { isBunTestRuntime } from "@lina-agent-runtime/utils/env";

process.stdout.write(JSON.stringify(isBunTestRuntime()));
