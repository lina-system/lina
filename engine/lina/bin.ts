#!/usr/bin/env bun
// Strip macOS malloc-stack-logging vars before any subprocess spawn.
try {
	delete process.env.MallocStackLogging;
	delete process.env.MallocStackLoggingNoCompact;
} catch {}

import { VERSION } from "@lina-engine/utils/dirs";
import * as postmortem from "@lina-engine/utils/postmortem";
import { name } from "../package.json" with { type: "json" };

async function runBin(argv: string[]): Promise<void> {
	const command = argv[0];
	if (command === "--version" || command === "-v") {
		process.stdout.write(`${name}/${VERSION}\n`);
		return;
	}
	if (command === "lina") {
		const { runLinaEngine } = await import("./entry");
		await runLinaEngine();
		return;
	}
	process.stderr.write(`Error: unknown command: ${command ?? "(none)"}. Expected "lina" or "--version".\n`);
	process.exitCode = 1;
}

if (import.meta.main) {
	postmortem.installProcessHandlers();
	postmortem.registerStdioDisconnectHandling();
	const entry = runBin(process.argv.slice(2));
	postmortem.reportUnsettledEntry(entry, () => null);
	entry.catch(error => {
		postmortem.fatal(error);
	});
}
