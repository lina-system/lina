import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { removeWithRetries } from "@lina-agent-runtime/utils";

const tempDirs: string[] = [];

/** A fresh temp directory (real path), removed by `cleanupTempDirs`. */
export async function tempDir(prefix = "omp-t38-"): Promise<string> {
	const dir = await fs.realpath(await fs.mkdtemp(path.resolve(os.tmpdir(), prefix)));
	tempDirs.push(dir);
	return dir;
}

/** Registers an extra path for `cleanupTempDirs`. */
export function trackTempPath(dir: string): string {
	tempDirs.push(dir);
	return dir;
}

export async function cleanupTempDirs(): Promise<void> {
	await Promise.all(tempDirs.splice(0).map(dir => removeWithRetries(dir)));
}

/** Runs git isolated from the developer's global config; returns stdout. */
export async function git(
	cwd: string,
	args: readonly string[],
	extraEnv: Record<string, string> = {},
): Promise<string> {
	const env = {
		...process.env,
		HOME: cwd,
		GIT_CONFIG_GLOBAL: "/dev/null",
		GIT_CONFIG_SYSTEM: "/dev/null",
		...extraEnv,
	};
	const proc = Bun.spawn(["git", "-C", cwd, ...args], { env, stdout: "pipe", stderr: "pipe" });
	const [out, err, code] = await Promise.all([
		new Response(proc.stdout).text(),
		new Response(proc.stderr).text(),
		proc.exited,
	]);
	if (code !== 0) throw new Error(`git ${args.join(" ")} failed (${code}): ${err}`);
	return out;
}

/** `git init` on branch main with a test identity, no signing, and no CRLF conversion. */
export async function initRepo(root: string): Promise<void> {
	await git(root, ["init", "-q", "-b", "main"]);
	for (const [name, value] of [
		["user.email", "test@example.com"],
		["user.name", "Test"],
		["commit.gpgSign", "false"],
		["core.autocrlf", "false"],
	]) {
		await git(root, ["config", name, value]);
	}
}

/** Writes `files` under `root`, stages everything, and commits. */
export async function commitFiles(
	root: string,
	files: Record<string, string | Uint8Array>,
	message = "seed",
): Promise<void> {
	for (const file in files) await Bun.write(path.join(root, file), files[file]);
	await git(root, ["add", "."]);
	await git(root, ["commit", "-qm", message]);
}
