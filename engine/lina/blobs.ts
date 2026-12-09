import * as fs from "node:fs";
import * as path from "node:path";

/** Whether a process with this id runs. A process of another user counts as running. */
function runs(pid: number): boolean {
	try {
		process.kill(pid, 0);
		return true;
	} catch (error) {
		return (error as NodeJS.ErrnoException).code === "EPERM";
	}
}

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
		if (/^\d+$/.test(name) && !runs(Number(name))) fs.rmSync(path.join(root, name), { recursive: true, force: true });
	}
	const own = path.join(root, String(process.pid));
	fs.mkdirSync(own, { recursive: true });
	process.env.LINA_ENGINE_BLOBS_DIR = own;
	process.on("exit", () => fs.rmSync(own, { recursive: true, force: true }));
}
