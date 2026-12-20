import * as fs from "node:fs";
import * as path from "node:path";
import { isPidAlive } from "@lina-agent-runtime/utils";

/**
 * The session code keeps an image of a session in a file named by its hash. Every engine of a home folder runs at the
 * same time, and one image sent in two conversations is one file, so no process can remove a file for the others.
 * Each process gets a folder of its own, `<home>/blobs/<pid>`, and removes it as it exits. The core kills an engine
 * it ends in a hurry, so the next engine to start removes the folders of the processes that no longer run.
 */
export function useOwnBlobsDir(home: string): void {
	const root = path.join(home, "blobs");
	fs.mkdirSync(root, { recursive: true });
	for (const name of fs.readdirSync(root)) {
		if (/^\d+$/.test(name) && !isPidAlive(Number(name))) fs.rmSync(path.join(root, name), { recursive: true, force: true });
	}
	const own = path.join(root, String(process.pid));
	fs.mkdirSync(own, { recursive: true });
	process.env.LINA_AGENT_RUNTIME_BLOBS_DIR = own;
	process.on("exit", () => fs.rmSync(own, { recursive: true, force: true }));
}
