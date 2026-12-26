/**
 * Verifies session-folder write isolation for external commands when OS scratch confinement is absent:
 * normal completion, interruption (abort/SIGKILL), lingering background writers, subsequent-turn
 * readability, existing user files, and multi-session isolation.
 */
import { afterEach, beforeEach, describe, expect, spyOn, test, vi } from "bun:test";
import * as nodeFs from "node:fs";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { ArtifactManager } from "../../packages/coding-agent/src/session/artifacts";
import { isOsScratchConfined, lockSessionTree, SessionFolderGuard, unlockSessionTree } from "../session-guard";

const RAW = "RAW-SECRET-1144";
const MASKED = "MASKED-SECRET-1144";

let root: string;
let engineHome: string;
let projectDir: string;
let scratchDir: string;

beforeEach(async () => {
	root = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "lina-session-guard-")));
	engineHome = path.join(root, "engine-home");
	projectDir = path.join(root, "project");
	scratchDir = path.join(root, "scratch");
	await Promise.all([
		fs.mkdir(path.join(engineHome, "sessions"), { recursive: true }),
		fs.mkdir(projectDir, { recursive: true }),
		fs.mkdir(scratchDir, { recursive: true }),
	]);
});

afterEach(async () => {
	vi.restoreAllMocks();
	await unlockSessionTree(engineHome);
	await fs.rm(root, { recursive: true, force: true, maxRetries: 3 });
});

async function runShell(
	command: string,
	cwd = projectDir,
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
	const proc = Bun.spawn(["/bin/sh", "-c", command], {
		cwd,
		env: { PATH: process.env.PATH ?? "/usr/bin:/bin", TMPDIR: scratchDir },
		stdout: "pipe",
		stderr: "pipe",
	});
	const [exitCode, stdout, stderr] = await Promise.all([
		proc.exited,
		new Response(proc.stdout).text(),
		new Response(proc.stderr).text(),
	]);
	return { exitCode, stdout, stderr };
}

async function listFiles(dir: string): Promise<string[]> {
	const entries = await fs.readdir(dir, { recursive: true, withFileTypes: true }).catch(() => []);
	return entries
		.filter(entry => entry.isFile())
		.map(entry => path.relative(dir, path.join(entry.parentPath, entry.name)))
		.sort();
}

describe("isOsScratchConfined", () => {
	test("is true only on Linux when both Landlock fd and write root are present", () => {
		expect(isOsScratchConfined("linux", { LINA_LANDLOCK_FD: "7", LINA_WRITE_ROOT: "/tmp/s" })).toBe(true);
		expect(isOsScratchConfined("linux", { LINA_WRITE_ROOT: "/tmp/s" })).toBe(false);
		expect(isOsScratchConfined("linux", {})).toBe(false);
		expect(isOsScratchConfined("darwin", { LINA_LANDLOCK_FD: "7", LINA_WRITE_ROOT: "/tmp/s" })).toBe(false);
	});
});

describe("external command writes without OS sandboxing", () => {
	test("normal completion: direct shell and external program writes into the session folder are denied", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-1");
		const localDir = path.join(sessionFolder, "local");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });

		// Seed an earlier masked artifact as a prior engine write would.
		await guard.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			await Bun.write(path.join(localDir, "0.log"), `${MASKED} earlier\n`);
		});

		const lease = await guard.enterCommand();
		try {
			const createAttempt = await runShell(`printf '${RAW}\\n' > '${localDir}/direct.txt'`);
			expect(createAttempt.exitCode).not.toBe(0);

			const overwriteAttempt = await runShell(`printf '${RAW}\\n' >> '${localDir}/0.log'`);
			expect(overwriteAttempt.exitCode).not.toBe(0);

			const nestedAttempt = await runShell(
				`mkdir -p '${sessionFolder}/sub' && echo '${RAW}' > '${sessionFolder}/sub/out.txt'`,
			);
			expect(nestedAttempt.exitCode).not.toBe(0);

			// Reading previously saved masked files still works while the guard is active.
			const readAttempt = await runShell(`cat '${localDir}/0.log'`);
			expect(readAttempt.exitCode).toBe(0);
		} finally {
			lease.release();
		}

		expect(await listFiles(sessionFolder)).toEqual(["local/0.log"]);
		expect(await Bun.file(path.join(localDir, "0.log")).text()).toBe(`${MASKED} earlier\n`);
		await guard.close();
	});

	test("normal completion: background child spawned by a command cannot write after the command exits", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-bg");
		const localDir = path.join(sessionFolder, "local");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });

		await guard.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			await Bun.write(path.join(localDir, "earlier.md"), MASKED);
		});

		const lease = await guard.enterCommand();
		try {
			const result = await runShell(
				`(sleep 0.15; printf '${RAW}\\n' > '${localDir}/late.md') >/dev/null 2>&1 & echo started`,
			);
			expect(result.exitCode).toBe(0);
		} finally {
			lease.release();
		}

		// Wait past the background child's sleep while the engine is still alive (before close).
		await Bun.sleep(350);
		expect(await listFiles(sessionFolder)).toEqual(["local/earlier.md"]);
		expect(await Bun.file(path.join(localDir, "earlier.md")).text()).toBe(MASKED);
		await guard.close();
	});

	test("interruption: killed command and abruptly stopped engine leave no unmasked file, and a later turn can still read and write", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-int");
		const localDir = path.join(sessionFolder, "local");
		const turn1 = new SessionFolderGuard(sessionFolder, { osConfined: false });

		// Turn 1 saves a masked file via the engine's own masked write path.
		await turn1.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			await Bun.write(path.join(localDir, "0.log"), `${MASKED} turn-1\n`);
		});

		// Turn 1 runs an external command that repeatedly tries to write RAW into the session folder
		// and gets SIGKILLed mid-run (and turn1.close() is never called, simulating an abrupt engine kill).
		const lease = await turn1.enterCommand();
		const proc = Bun.spawn(
			[
				"/bin/sh",
				"-c",
				`while true; do printf '${RAW}\\n' > '${localDir}/interrupted.txt' 2>/dev/null; sleep 0.02; done`,
			],
			{ cwd: projectDir, stdout: "pipe", stderr: "pipe" },
		);
		await Bun.sleep(120);
		proc.kill("SIGKILL");
		await proc.exited;
		lease.release();
		// Intentionally do NOT call turn1.close(): simulates SIGKILL of the engine process.

		// Zero unmasked files were written during the interrupted command.
		expect(await listFiles(sessionFolder)).toEqual(["local/0.log"]);
		expect(await Bun.file(path.join(localDir, "0.log")).text()).toBe(`${MASKED} turn-1\n`);

		// Turn 2 opens the same session folder: earlier masked files remain readable, and new masked writes succeed.
		const turn2 = new SessionFolderGuard(sessionFolder, { osConfined: false });
		expect(await Bun.file(path.join(localDir, "0.log")).text()).toBe(`${MASKED} turn-1\n`);
		await turn2.withWrite(async () => {
			await Bun.write(path.join(localDir, "1.log"), `${MASKED} turn-2\n`);
		});
		expect(await listFiles(sessionFolder)).toEqual(["local/0.log", "local/1.log"]);
		expect(await Bun.file(path.join(localDir, "1.log")).text()).toBe(`${MASKED} turn-2\n`);
		await turn2.close();
	});

	test("preserves existing user files outside the session folder and normal access rules", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-user");
		const userFile = path.join(projectDir, "notes.txt");
		const scratchFile = path.join(scratchDir, "work.txt");
		await Bun.write(userFile, "original user content\n");

		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const lease = await guard.enterCommand();
		try {
			const res = await runShell(
				`printf 'updated\\n' >> '${userFile}' && printf 'scratch-ok\\n' > '${scratchFile}'`,
			);
			expect(res.exitCode).toBe(0);
		} finally {
			lease.release();
		}

		expect(await Bun.file(userFile).text()).toBe("original user content\nupdated\n");
		expect(await Bun.file(scratchFile).text()).toBe("scratch-ok\n");
		// An empty session folder created solely for locking is cleaned up on close.
		await guard.close();
		expect(await fs.readdir(path.join(engineHome, "sessions"))).toEqual([]);
	});

	test("preserves session isolation across concurrent sessions on one engine home", async () => {
		const folderA = path.join(engineHome, "sessions", "conversation-a");
		const folderB = path.join(engineHome, "sessions", "conversation-b");
		const guardA = new SessionFolderGuard(folderA, { osConfined: false });
		const guardB = new SessionFolderGuard(folderB, { osConfined: false });

		// Session A locks its own folder during a command; session B can still perform its own masked writes.
		const leaseA = await guardA.enterCommand();
		try {
			await guardB.withWrite(async () => {
				await fs.mkdir(path.join(folderB, "local"), { recursive: true });
				await Bun.write(path.join(folderB, "local", "b.md"), "ONLY-IN-B");
			});
			// Session A's command cannot write into A's locked folder nor into B's locked folder.
			const writeToA = await runShell(`echo '${RAW}' > '${folderA}/leak.txt'`);
			const writeToB = await runShell(`echo '${RAW}' > '${folderB}/local/leak.txt'`);
			expect(writeToA.exitCode).not.toBe(0);
			expect(writeToB.exitCode).not.toBe(0);
		} finally {
			leaseA.release();
		}

		expect(await listFiles(folderA)).toEqual([]);
		expect(await listFiles(folderB)).toEqual(["local/b.md"]);
		expect(await Bun.file(path.join(folderB, "local", "b.md")).text()).toBe("ONLY-IN-B");

		await guardA.close();
		await guardB.close();
	});

	test("serializes concurrent engine masked writes with running commands without deadlock", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-serial");
		const localDir = path.join(sessionFolder, "local");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const events: string[] = [];

		const lease = await guard.enterCommand();
		events.push("cmd-start");

		const writePromise = guard.withWrite(async () => {
			events.push("write-start");
			await fs.mkdir(localDir, { recursive: true });
			await Bun.write(path.join(localDir, "note.md"), MASKED);
			events.push("write-end");
		});

		await Bun.sleep(40);
		expect(events).toEqual(["cmd-start"]);

		events.push("cmd-end");
		lease.release();
		await writePromise;

		expect(events).toEqual(["cmd-start", "cmd-end", "write-start", "write-end"]);
		expect(await Bun.file(path.join(localDir, "note.md")).text()).toBe(MASKED);
		await guard.close();
	});

	test("allows masked writes inside a mounted tool-command callback without deadlock and re-locks before shell resumes", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-callback");
		const localDir = path.join(sessionFolder, "local");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });

		const lease = await guard.enterCommand();
		try {
			// Direct shell write before the mounted tool callback is denied.
			const before = await runShell(`printf '${RAW}\\n' > '${sessionFolder}/before.txt'`);
			expect(before.exitCode).not.toBe(0);

			// Host-side masked write inside the mounted tool callback succeeds without deadlocking on its own lease.
			await lease.runCallback(async () => {
				await guard.withWrite(async () => {
					await fs.mkdir(localDir, { recursive: true });
					await Bun.write(path.join(localDir, "from-mcp.txt"), `${MASKED} callback\n`);
				});
			});

			// Folder is locked again before the shell resumes; a direct shell write after the callback is still denied.
			const after = await runShell(`printf '${RAW}\\n' > '${localDir}/after.txt'`);
			expect(after.exitCode).not.toBe(0);
		} finally {
			lease.release();
		}

		expect(await listFiles(sessionFolder)).toEqual(["local/from-mcp.txt"]);
		expect(await Bun.file(path.join(localDir, "from-mcp.txt")).text()).toBe(`${MASKED} callback\n`);
		await guard.close();
	});

	test("serializes callback masked writes against another unpaused command while allowing concurrent paused callbacks", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-callback-concurrent");
		const localDir = path.join(sessionFolder, "local");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const events: string[] = [];

		const lease1 = await guard.enterCommand();
		const lease2 = await guard.enterCommand();

		// lease1 enters a tool callback while lease2 is still running unpaused: write waits for lease2.
		const callback1 = lease1.runCallback(async () => {
			await guard.withWrite(async () => {
				events.push("cb1-write");
				await fs.mkdir(localDir, { recursive: true });
				await Bun.write(path.join(localDir, "cb1.txt"), MASKED);
			});
		});

		await Bun.sleep(40);
		expect(events).toEqual([]);

		// Once lease2 also enters a paused tool callback, both callbacks can complete masked writes without deadlock.
		const callback2 = lease2.runCallback(async () => {
			await guard.withWrite(async () => {
				events.push("cb2-write");
				await fs.mkdir(localDir, { recursive: true });
				await Bun.write(path.join(localDir, "cb2.txt"), MASKED);
			});
		});

		await Promise.all([callback1, callback2]);
		// After both callbacks return, the folder is locked again while both leases remain held.
		const directAttempt = await runShell(`printf '${RAW}\\n' > '${localDir}/leak.txt'`);
		expect(directAttempt.exitCode).not.toBe(0);

		lease1.release();
		lease2.release();

		expect(events.sort()).toEqual(["cb1-write", "cb2-write"]);
		expect(await listFiles(sessionFolder)).toEqual(["local/cb1.txt", "local/cb2.txt"]);
		await guard.close();
	});

	test("guards a session folder addressed through a symlinked parent directory", async () => {
		const linkedHome = path.join(root, "engine-link");
		await fs.symlink(engineHome, linkedHome);
		const linkedFolder = path.join(linkedHome, "sessions", "conversation-symlink");
		const realFolder = path.join(engineHome, "sessions", "conversation-symlink");
		const guard = new SessionFolderGuard(linkedFolder, { osConfined: false });

		await guard.withWrite(async () => {
			await fs.mkdir(path.join(linkedFolder, "local"), { recursive: true });
			await Bun.write(path.join(linkedFolder, "local", "seed.md"), MASKED);
		});

		const lease = await guard.enterCommand();
		try {
			const viaLink = await runShell(`printf '${RAW}\\n' > '${linkedFolder}/local/leak-link.txt'`);
			const viaReal = await runShell(`printf '${RAW}\\n' > '${realFolder}/local/leak-real.txt'`);
			expect(viaLink.exitCode).not.toBe(0);
			expect(viaReal.exitCode).not.toBe(0);
		} finally {
			lease.release();
		}

		await guard.withWrite(async () => {
			await Bun.write(path.join(realFolder, "local", "after.md"), `${MASKED} after`);
		});
		expect(await listFiles(realFolder)).toEqual(["local/after.md", "local/seed.md"]);
		await guard.close();
	});

	test("preserves owner execute bit on executable scripts while locked and restores 0700 on unlock", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-exec-bit");
		const localDir = path.join(sessionFolder, "local");
		const scriptPath = path.join(localDir, "helper.sh");
		const notePath = path.join(localDir, "note.txt");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });

		await guard.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			await Bun.write(scriptPath, "#!/bin/sh\necho runnable-script\n");
			await fs.chmod(scriptPath, 0o700);
			await Bun.write(notePath, MASKED);
			await fs.chmod(notePath, 0o600);
		});

		const lockedScriptMode = (await fs.lstat(scriptPath)).mode & 0o777;
		const lockedNoteMode = (await fs.lstat(notePath)).mode & 0o777;
		expect(lockedScriptMode).toBe(0o500);
		expect(lockedNoteMode).toBe(0o400);

		const lease = await guard.enterCommand();
		try {
			const execResult = await runShell(`'${scriptPath}'`);
			expect(execResult.exitCode).toBe(0);
			expect(execResult.stdout.trim()).toBe("runnable-script");

			const overwriteResult = await runShell(`printf '${RAW}\\n' >> '${scriptPath}'`);
			expect(overwriteResult.exitCode).not.toBe(0);
		} finally {
			lease.release();
		}

		await guard.close();
		const unlockedScriptMode = (await fs.lstat(scriptPath)).mode & 0o777;
		const unlockedNoteMode = (await fs.lstat(notePath)).mode & 0o777;
		expect(unlockedScriptMode).toBe(0o700);
		expect(unlockedNoteMode).toBe(0o600);
	});

	test("aborts enterCommand promptly while a masked write is active without leaking a lease", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-abort-wait");
		const localDir = path.join(sessionFolder, "local");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });

		const writeStarted = Promise.withResolvers<void>();
		const releaseWrite = Promise.withResolvers<void>();

		const activeWrite = guard.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			writeStarted.resolve();
			await releaseWrite.promise;
			await Bun.write(path.join(localDir, "note.txt"), MASKED);
		});
		await writeStarted.promise;

		const controller = new AbortController();
		const pendingCommand = guard.enterCommand(controller.signal);
		controller.abort("cancelled");
		await expect(pendingCommand).rejects.toThrow("cancelled");

		// Pre-aborted signal rejects immediately without acquiring a lease.
		await expect(guard.enterCommand(controller.signal)).rejects.toThrow("cancelled");

		// Release the write and verify another masked write and a later command both proceed without deadlock.
		releaseWrite.resolve();
		await activeWrite;

		await guard.withWrite(async () => {
			await Bun.write(path.join(localDir, "second.txt"), `${MASKED} 2`);
		});

		const lease = await guard.enterCommand();
		try {
			const directAttempt = await runShell(`printf '${RAW}\\n' > '${localDir}/leak.txt'`);
			expect(directAttempt.exitCode).not.toBe(0);
		} finally {
			lease.release();
		}

		expect(await listFiles(sessionFolder)).toEqual(["local/note.txt", "local/second.txt"]);
		await guard.close();
	});

	test("re-locks, removes staged temp files, preserves modes, and releases the lease after a failed write", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-failed-write");
		const localDir = path.join(sessionFolder, "local");
		const existingPath = path.join(localDir, "0.log");
		const scriptPath = path.join(localDir, "helper.sh");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const artifacts = new ArtifactManager(
			localDir,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn => guard.withWrite(fn),
		);

		await guard.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			await Bun.write(existingPath, `${MASKED} original\n`);
			await fs.chmod(existingPath, 0o600);
			await Bun.write(scriptPath, "#!/bin/sh\necho ok\n");
			await fs.chmod(scriptPath, 0o700);
		});

		await expect(
			guard.withWrite(async () => {
				throw new Error("boom-direct");
			}),
		).rejects.toThrow("boom-direct");

		expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(localDir)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(existingPath)).mode & 0o777).toBe(0o400);
		expect((await fs.lstat(scriptPath)).mode & 0o777).toBe(0o500);

		spyOn(nodeFs.promises, "rename").mockRejectedValueOnce(new Error("ENOSPC"));
		await expect(artifacts.save(`${MASKED} failed-artifact`)).rejects.toThrow("ENOSPC");

		expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(localDir)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(existingPath)).mode & 0o777).toBe(0o400);
		expect((await fs.lstat(scriptPath)).mode & 0o777).toBe(0o500);
		expect(await Bun.file(existingPath).text()).toBe(`${MASKED} original\n`);
		expect((await fs.readdir(localDir)).filter(name => name.includes(".tmp-"))).toEqual([]);

		// Lease was released: a command enters promptly and cannot write, and a later save succeeds.
		const lease = await guard.enterCommand();
		try {
			const writeAttempt = await runShell(`printf '${RAW}\\n' >> '${existingPath}'`);
			expect(writeAttempt.exitCode).not.toBe(0);
		} finally {
			lease.release();
		}

		const id = await artifacts.save(`${MASKED} recovered\n`);
		expect(id).toBeDefined();
		expect(await Bun.file(path.join(localDir, `${id}.log`)).text()).toBe(`${MASKED} recovered\n`);
		expect((await fs.lstat(path.join(localDir, `${id}.log`))).mode & 0o777).toBe(0o400);
		await guard.close();
		expect((await fs.lstat(scriptPath)).mode & 0o777).toBe(0o700);
		expect((await fs.lstat(existingPath)).mode & 0o777).toBe(0o600);
	});

	test("waits to enter a queued command until an active write finishes and locks newly created files", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-queued-cmd");
		const localDir = path.join(sessionFolder, "local");
		const newSubdir = path.join(localDir, "nested");
		const newFile = path.join(newSubdir, "created.log");
		const newScript = path.join(newSubdir, "run.sh");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const artifacts = new ArtifactManager(
			localDir,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn => guard.withWrite(fn),
		);
		const events: string[] = [];

		const writeStarted = Promise.withResolvers<void>();
		const allowWriteFinish = Promise.withResolvers<void>();

		const activeWrite = guard.withWrite(async () => {
			events.push("write-start");
			await fs.mkdir(newSubdir, { recursive: true });
			await Bun.write(newFile, `${MASKED} created\n`);
			await fs.chmod(newFile, 0o600);
			await Bun.write(newScript, "#!/bin/sh\necho created-script\n");
			await fs.chmod(newScript, 0o700);
			writeStarted.resolve();
			await allowWriteFinish.promise;
			events.push("write-end");
		});
		await writeStarted.promise;

		const queuedLease = guard.enterCommand().then(lease => {
			events.push("cmd-acquired");
			return lease;
		});

		await Bun.sleep(40);
		expect(events).toEqual(["write-start"]);

		allowWriteFinish.resolve();
		await activeWrite;
		const lease = await queuedLease;
		try {
			expect(events).toEqual(["write-start", "write-end", "cmd-acquired"]);
			expect((await fs.lstat(newSubdir)).mode & 0o777).toBe(0o500);
			expect((await fs.lstat(newFile)).mode & 0o777).toBe(0o400);
			expect((await fs.lstat(newScript)).mode & 0o777).toBe(0o500);

			const overwrite = await runShell(`printf '${RAW}\\n' >> '${newFile}'`);
			const sibling = await runShell(`printf '${RAW}\\n' > '${newSubdir}/leak.txt'`);
			const readCreated = await runShell(`cat '${newFile}'`);
			const execCreated = await runShell(`'${newScript}'`);
			expect(overwrite.exitCode).not.toBe(0);
			expect(sibling.exitCode).not.toBe(0);
			expect(readCreated.exitCode).toBe(0);
			expect(readCreated.stdout).toBe(`${MASKED} created\n`);
			expect(execCreated.exitCode).toBe(0);
			expect(execCreated.stdout.trim()).toBe("created-script");
		} finally {
			lease.release();
		}

		// A newly saved artifact is locked to 0400 immediately on return.
		const savedId = await artifacts.save(`${MASKED} artifact\n`);
		expect(savedId).toBeDefined();
		const savedPath = path.join(localDir, `${savedId}.log`);
		expect((await fs.lstat(savedPath)).mode & 0o777).toBe(0o400);
		expect(await Bun.file(savedPath).text()).toBe(`${MASKED} artifact\n`);

		await guard.close();
		expect((await fs.lstat(newSubdir)).mode & 0o777).toBe(0o700);
		expect((await fs.lstat(newFile)).mode & 0o777).toBe(0o600);
		expect((await fs.lstat(newScript)).mode & 0o777).toBe(0o700);
		expect((await fs.lstat(savedPath)).mode & 0o777).toBe(0o600);
	});

	test("is a no-op when OS scratch confinement is already active", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-landlock");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: true });
		expect(guard.enabled).toBe(false);
		const lease = await guard.enterCommand();
		await lease.runCallback(async () => {});
		lease.release();
		// Does not create or chmod the session folder when Landlock handles confinement.
		expect(await fs.readdir(path.join(engineHome, "sessions"))).toEqual([]);
		await guard.close();
	});

	test("falls back to lstat and descends into DT_UNKNOWN directories during lock and unlock", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-dt-unknown");
		const dtDir = path.join(sessionFolder, "dt-dir");
		const innerFile = path.join(dtDir, "inner.txt");
		await fs.mkdir(dtDir, { recursive: true });
		await Bun.write(innerFile, MASKED);
		await fs.chmod(dtDir, 0o700);
		await fs.chmod(innerFile, 0o600);

		const realReaddir = nodeFs.promises.readdir.bind(nodeFs.promises);
		const spy = spyOn(nodeFs.promises, "readdir").mockImplementation((async (
			dir: nodeFs.PathLike,
			opts?: { encoding?: BufferEncoding | "buffer" | null; withFileTypes?: boolean; recursive?: boolean },
		) => {
			if (opts?.withFileTypes) {
				const result = await realReaddir(dir, { ...opts, withFileTypes: true });
				if (path.resolve(String(dir)) !== path.resolve(sessionFolder)) return result;
				return [
					{
						name: "dt-dir",
						parentPath: String(dir),
						path: String(dir),
						isDirectory: () => false,
						isFile: () => false,
						isSymbolicLink: () => false,
					} as unknown as nodeFs.Dirent,
				];
			}
			return realReaddir(dir, opts as Parameters<typeof realReaddir>[1]);
		}) as typeof nodeFs.promises.readdir);
		try {
			await lockSessionTree(sessionFolder);
			expect((await fs.lstat(dtDir)).mode & 0o777).toBe(0o500);
			expect((await fs.lstat(innerFile)).mode & 0o777).toBe(0o400);

			await unlockSessionTree(sessionFolder);
			expect((await fs.lstat(dtDir)).mode & 0o777).toBe(0o700);
			expect((await fs.lstat(innerFile)).mode & 0o777).toBe(0o600);
		} finally {
			spy.mockRestore();
		}
	});

	test("re-locks the entire tree on a targeted write after a command made files writable and released", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-post-cmd-relock");
		const localDir = path.join(sessionFolder, "local");
		const nestedDir = path.join(sessionFolder, "nested");
		const existingFile = path.join(nestedDir, "done.txt");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const artifacts = new ArtifactManager(
			localDir,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn => guard.withWrite(fn),
		);

		await guard.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			await fs.mkdir(nestedDir, { recursive: true });
			await Bun.write(existingFile, MASKED);
		});

		const lease = await guard.enterCommand();
		try {
			await fs.chmod(sessionFolder, 0o700);
			await fs.chmod(nestedDir, 0o700);
			await fs.chmod(existingFile, 0o600);
		} finally {
			lease.release();
		}

		await artifacts.save(`${MASKED} after-command\n`);
		expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(nestedDir)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(existingFile)).mode & 0o777).toBe(0o400);
		await guard.close();
	});

	test("re-locks the entire tree on a targeted write after post-release loosening of permissions", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-post-release-loosen");
		const localDir = path.join(sessionFolder, "local");
		const nestedDir = path.join(sessionFolder, "nested");
		const existingFile = path.join(nestedDir, "done.txt");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const artifacts = new ArtifactManager(
			localDir,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn => guard.withWrite(fn),
		);

		await guard.withWrite(async () => {
			await fs.mkdir(localDir, { recursive: true });
			await fs.mkdir(nestedDir, { recursive: true });
			await Bun.write(existingFile, MASKED);
		});

		const lease = await guard.enterCommand();
		lease.release();

		// Simulate a lingering child or post-release action loosening permissions after the lease ends.
		await fs.chmod(sessionFolder, 0o700);
		await fs.chmod(nestedDir, 0o700);
		await fs.chmod(existingFile, 0o600);

		await artifacts.save(`${MASKED} after-loosen\n`);
		expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(nestedDir)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(existingFile)).mode & 0o777).toBe(0o400);
		await guard.close();
	});

	test("locks the whole tree and wakes waiting enterCommand when an overlapping write unlock fails after the first write ends", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-overlap-unlock-fail");
		const dirA = path.join(sessionFolder, "local-a");
		const dirB = path.join(sessionFolder, "local-b");
		const existingFile = path.join(dirA, "seed.txt");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const artifactsA = new ArtifactManager(
			dirA,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn => guard.withWrite(fn),
		);
		const artifactsB = new ArtifactManager(
			dirB,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn => guard.withWrite(fn),
		);

		await guard.withWrite(async () => {
			await fs.mkdir(dirA, { recursive: true });
			await fs.mkdir(dirB, { recursive: true });
			await Bun.write(existingFile, MASKED);
			await fs.chmod(existingFile, 0o600);
		});

		const realChmod = fs.chmod.bind(fs);
		let failDirBUnlock = false;
		let chmodSawDirB = false;
		const unlockStarted = Promise.withResolvers<void>();
		const allowUnlockFail = Promise.withResolvers<void>();
		const chmodSpy = spyOn(fs, "chmod").mockImplementation(async (target, mode) => {
			if (failDirBUnlock && path.resolve(String(target)) === path.resolve(dirB) && Number(mode) === 0o700) {
				failDirBUnlock = false;
				chmodSawDirB = true;
				unlockStarted.resolve();
				await allowUnlockFail.promise;
				throw new Error("injected-unlock-failure");
			}
			return realChmod(target, mode);
		});

		const realWithWrite = guard.withWrite.bind(guard);
		const w1Entered = Promise.withResolvers<void>();
		const allowW1End = Promise.withResolvers<void>();
		const artifactsAHeld = new ArtifactManager(
			dirA,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn =>
				realWithWrite(async () => {
					w1Entered.resolve();
					await allowW1End.promise;
					return fn();
				}),
		);

		const w1 = artifactsAHeld.save(`${MASKED} from-a\n`);
		await w1Entered.promise;

		failDirBUnlock = true;
		const w2 = artifactsB.save(`${MASKED} from-b\n`);
		const w2Outcome = w2.then(
			() => ({ ok: true as const }),
			error => ({ ok: false as const, error }),
		);

		const startedOrSettled = await Promise.race([
			unlockStarted.promise.then(() => "unlock-started" as const),
			w2Outcome.then(() => "w2-settled" as const),
		]);

		let enteredDuringFail = false;
		const pendingCmd = guard.enterCommand().then(async lease => {
			const modes = {
				root: (await fs.lstat(sessionFolder)).mode & 0o777,
				dirA: (await fs.lstat(dirA)).mode & 0o777,
				dirB: (await fs.lstat(dirB)).mode & 0o777,
				existing: (await fs.lstat(existingFile)).mode & 0o777,
			};
			enteredDuringFail = true;
			return { lease, modes };
		});

		// Let the first write end while the overlapping write's unlock is still pending (or after it settled).
		allowW1End.resolve();
		await w1;
		if (startedOrSettled === "unlock-started") {
			await Promise.resolve();
			expect(enteredDuringFail).toBe(false);
			allowUnlockFail.resolve();
		}

		const w2Res = await w2Outcome;
		if (chmodSawDirB) expect(w2Res.ok).toBe(false);
		// Right when the last write exits (even via unlock failure), the entire tree must already be locked.
		expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(dirA)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(dirB)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(existingFile)).mode & 0o777).toBe(0o400);

		const { lease, modes } = await pendingCmd;
		try {
			expect(enteredDuringFail).toBe(true);
			expect(modes).toEqual({ root: 0o500, dirA: 0o500, dirB: 0o500, existing: 0o400 });
		} finally {
			lease.release();
		}
		chmodSpy.mockRestore();
		await guard.close();
	});

	test.each([
		{ name: "a new file", isTarget: (target: string) => target.endsWith(".log"), locked: 0o400 },
		{ name: "its folder", isTarget: (target: string) => target.endsWith("local-a"), locked: 0o500 },
	])("locks $name before a command starts when its first lock failed and another folder was written since", async ({
		isTarget,
		locked,
	}) => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-lock-fails-once");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const [dirA, dirB] = ["local-a", "local-b"].map(name => path.join(sessionFolder, name)) as [string, string];
		const [first, second] = [dirA, dirB].map(
			dir =>
				new ArtifactManager(
					dir,
					sessionFolder,
					undefined,
					async texts => [...texts],
					fn => guard.withWrite(fn),
				),
		) as [ArtifactManager, ArtifactManager];
		await guard.withWrite(async () => {
			await fs.mkdir(dirA, { recursive: true });
			await fs.mkdir(dirB, { recursive: true });
		});

		const realChmod = fs.chmod.bind(fs);
		let failed: string | undefined;
		spyOn(fs, "chmod").mockImplementation(async (target, mode) => {
			if (failed === undefined && Number(mode) === locked && isTarget(String(target))) {
				failed = String(target);
				throw new Error("injected-lock-failure");
			}
			return realChmod(target, mode);
		});

		await expect(first.save(`${MASKED} first\n`)).rejects.toThrow("injected-lock-failure");
		await second.save(`${MASKED} second\n`);

		const lease = await guard.enterCommand();
		try {
			expect((await fs.lstat(failed!)).mode & 0o777).toBe(locked);
			const write = await runShell(`for f in '${dirA}'/*; do printf '${RAW}' >> "$f"; done; printf '${RAW}' > '${dirA}/leak'`);
			expect(write.exitCode).not.toBe(0);
			for (const name of await fs.readdir(dirA)) {
				expect(await Bun.file(path.join(dirA, name)).text()).not.toContain(RAW);
			}
		} finally {
			lease.release();
		}
		await guard.close();
	});

	test.each(["a lock that failed", "an unhinted write", "a targeted write"])(
		"makes and locks the session folder before a command when it was gone at the end of %s",
		async kind => {
			const sessionFolder = path.join(engineHome, "sessions", "conversation-folder-gone");
			const dir = path.join(sessionFolder, "local");
			const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
			const remove = async () => {
				await unlockSessionTree(sessionFolder);
				await fs.rm(sessionFolder, { recursive: true, force: true });
			};
			let removeInWrite = kind === "a targeted write";
			const artifacts = new ArtifactManager(
				dir,
				sessionFolder,
				undefined,
				async texts => [...texts],
				fn =>
					guard.withWrite(async () => {
						const result = await fn();
						if (removeInWrite) await remove();
						return result;
					}),
			);
			await guard.withWrite(async () => {
				await fs.mkdir(dir, { recursive: true });
			});

			if (kind === "a lock that failed") {
				const realChmod = fs.chmod.bind(fs);
				let fail = true;
				spyOn(fs, "chmod").mockImplementation(async (target, mode) => {
					if (fail && Number(mode) === 0o400) {
						fail = false;
						throw new Error("injected-lock-failure");
					}
					return realChmod(target, mode);
				});
				await expect(artifacts.save(`${MASKED} first\n`)).rejects.toThrow("injected-lock-failure");
				await remove();
				await guard.withWrite(async () => {});
			} else if (kind === "an unhinted write") {
				await guard.withWrite(remove);
			} else {
				await artifacts.save(`${MASKED} first\n`);
				removeInWrite = false;
			}
			expect(await fs.exists(sessionFolder)).toBe(false);

			const lease = await guard.enterCommand();
			try {
				expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
				const write = await runShell(`mkdir -p '${sessionFolder}'; printf '${RAW}' > '${sessionFolder}/leak'`);
				expect(write.exitCode).not.toBe(0);
				expect(await fs.readdir(sessionFolder)).toEqual([]);
			} finally {
				lease.release();
			}
			await guard.close();
		},
	);

	test("re-locks the whole tree before waking enterCommand when the first write fails mid-unlock", async () => {
		const sessionFolder = path.join(engineHome, "sessions", "conversation-first-unlock-fail");
		const localDir = path.join(sessionFolder, "local");
		const subDir = path.join(localDir, "sub");
		const existingFile = path.join(subDir, "seed.txt");
		const guard = new SessionFolderGuard(sessionFolder, { osConfined: false });
		const artifacts = new ArtifactManager(
			subDir,
			sessionFolder,
			undefined,
			async texts => [...texts],
			fn => guard.withWrite(fn),
		);

		await guard.withWrite(async () => {
			await fs.mkdir(subDir, { recursive: true });
			await Bun.write(existingFile, MASKED);
			await fs.chmod(existingFile, 0o600);
		});

		const realChmod = fs.chmod.bind(fs);
		let failSubUnlock = true;
		const chmodSpy = spyOn(fs, "chmod").mockImplementation(async (target, mode) => {
			if (failSubUnlock && path.resolve(String(target)) === path.resolve(subDir) && Number(mode) === 0o700) {
				failSubUnlock = false;
				throw new Error("injected-partial-unlock-failure");
			}
			return realChmod(target, mode);
		});

		// Unhinted write unlocks sessionFolder and localDir before throwing on subDir.
		await expect(guard.withWrite(async () => {})).rejects.toThrow("injected-partial-unlock-failure");
		expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(localDir)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(subDir)).mode & 0o777).toBe(0o500);
		expect((await fs.lstat(existingFile)).mode & 0o777).toBe(0o400);

		const lease = await guard.enterCommand();
		try {
			expect((await fs.lstat(sessionFolder)).mode & 0o777).toBe(0o500);
			expect((await fs.lstat(localDir)).mode & 0o777).toBe(0o500);
			expect((await fs.lstat(subDir)).mode & 0o777).toBe(0o500);
			expect((await fs.lstat(existingFile)).mode & 0o777).toBe(0o400);
		} finally {
			lease.release();
		}
		// Keep artifacts exercised only as a clean targeted save after recovery.
		await artifacts.save(`${MASKED} after-recovery\n`);
		chmodSpy.mockRestore();
		await guard.close();
	});
});
