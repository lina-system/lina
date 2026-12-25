import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import {
	getCustomSessionFilesDir,
	getSessionsDir,
	getTerminalSessionsDir,
	getWorktreesDir,
	hashPath,
	relativePathWithinNormalizedRoot,
	resolveEquivalentPath,
	stripWindowsExtendedLengthPrefix,
} from "@lina-agent-runtime/utils/dirs";
import { isEnoent } from "@lina-agent-runtime/utils/fs-error";
import * as logger from "@lina-agent-runtime/utils/logger";
import type { Settings } from "../config/settings";
import { getTerminalId } from "../utils/ttyid";
import { worktreeFamily } from "../worktree/worktrees";
import type { SessionStorage } from "./session-storage";

const migratedSessionRoots = new Set<string>();
const migratingSessionRoots = new Map<string, Promise<void>>();
const CWDSTAT_PREFIX = "cwdstat ";
const WORKTREE_NAME_PROBE = "{worktree}";

// Shared generator keeps sync and async SessionManager factories running identical migrations.
type DirectoryScan<T = void> = Generator<string, T, string[]>;

function runDirectoryScanSync<T>(scan: DirectoryScan<T>): T {
	let step = scan.next();
	while (!step.done) {
		try {
			step = scan.next(fs.readdirSync(step.value));
		} catch (error) {
			step = scan.throw(error);
		}
	}
	return step.value;
}

async function runDirectoryScan<T>(scan: DirectoryScan<T>): Promise<T> {
	let step = scan.next();
	while (!step.done) {
		try {
			step = scan.next(await fs.promises.readdir(step.value));
		} catch (error) {
			step = scan.throw(error);
		}
	}
	return step.value;
}

function* migrateSessionDirPath(oldPath: string, newPath: string): DirectoryScan {
	const existing = fs.statSync(newPath, { throwIfNoEntry: false });
	if (existing?.isDirectory()) {
		let files: string[];
		try {
			files = yield oldPath;
		} catch (error) {
			if (isEnoent(error) && !fs.existsSync(oldPath)) return;
			throw error;
		}
		if (!fs.existsSync(oldPath)) return;
		for (const file of files) {
			const src = path.join(oldPath, file);
			const dst = path.join(newPath, file);
			if (fs.existsSync(dst)) {
				if (fs.existsSync(src)) {
					logger.warn("Session directory migration collision; preserving legacy entry", { src, dst });
				}
				continue;
			}
			fs.renameSync(src, dst);
		}
		fs.rmdirSync(oldPath);
		return;
	}
	if (existing) fs.rmSync(newPath, { recursive: true, force: true });
	fs.renameSync(oldPath, newPath);
}

function encodeLegacyAbsoluteDir(cwd: string): string {
	// Windows forbids `?`: strip extended-length prefix before encoding.
	const resolved = path.resolve(stripWindowsExtendedLengthPrefix(cwd));
	return `--${resolved.replace(/^[/\\]/, "").replace(/[/\\:]/g, "-")}--`;
}

function encodeRelativeDir(prefix: string, relative: string): string {
	const encoded = relative.replace(/[/\\:]/g, "-");
	return encoded ? (prefix.endsWith("-") ? `${prefix}${encoded}` : `${prefix}-${encoded}`) : prefix;
}

function encodeHashedDir(canonicalCwd: string, scope: "home" | "tmp" | "abs"): string {
	const readable = path
		.basename(canonicalCwd)
		.replace(/[^a-zA-Z0-9._-]+/g, "-")
		.replace(/^-+|-+$/g, "")
		.slice(-80);
	const digest = Bun.SHA256.hash(canonicalCwd.replaceAll("\\", "/"), "hex");
	return `${scope}-${readable || "project"}-${digest}`;
}

function isRelativeWithin(relative: string): boolean {
	return relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative));
}

interface DefaultSessionDirNames {
	encodedDirName: string;
	hashedDirName: string;
	shadowedHomeDirName?: string;
	shadowedHomeHashedDirName?: string;
	resolvedCwd: string;
}

function getDefaultSessionDirName(cwd: string): DefaultSessionDirNames {
	const resolvedCwd = path.resolve(stripWindowsExtendedLengthPrefix(cwd));
	const canonicalCwd = resolveEquivalentPath(resolvedCwd);
	const homeRel = path.relative(resolveEquivalentPath(os.homedir()), canonicalCwd);
	const tempRel = path.relative(resolveEquivalentPath(os.tmpdir()), canonicalCwd);
	const inHome = isRelativeWithin(homeRel);
	// Check temp root first because on Windows `%TEMP%` sits inside `%USERPROFILE%`.
	if (isRelativeWithin(tempRel)) {
		return {
			encodedDirName: encodeRelativeDir("-tmp", tempRel),
			hashedDirName: encodeHashedDir(canonicalCwd, "tmp"),
			shadowedHomeDirName: inHome ? encodeRelativeDir("-", homeRel) : undefined,
			shadowedHomeHashedDirName: inHome ? encodeHashedDir(canonicalCwd, "home") : undefined,
			resolvedCwd,
		};
	}
	if (inHome) {
		return {
			encodedDirName: encodeRelativeDir("-", homeRel),
			hashedDirName: encodeHashedDir(canonicalCwd, "home"),
			resolvedCwd,
		};
	}
	return {
		encodedDirName: encodeLegacyAbsoluteDir(canonicalCwd),
		hashedDirName: encodeHashedDir(canonicalCwd, "abs"),
		resolvedCwd,
	};
}

function* migrateHomeSessionDirs(sessionsRoot: string): DirectoryScan {
	if (migratedSessionRoots.has(sessionsRoot)) return;
	const homeEncoded = os
		.homedir()
		.replace(/^[/\\]/, "")
		.replace(/[/\\:]/g, "-");
	const oldPrefix = `--${homeEncoded}-`;
	const oldExact = `--${homeEncoded}--`;
	let entries: string[];
	try {
		entries = yield sessionsRoot;
	} catch {
		migratedSessionRoots.add(sessionsRoot);
		return;
	}
	for (const entry of entries) {
		const remainder =
			entry === oldExact
				? ""
				: entry.startsWith(oldPrefix) && entry.endsWith("--")
					? entry.slice(oldPrefix.length, -2)
					: undefined;
		if (remainder === undefined) continue;
		if (migratedSessionRoots.has(sessionsRoot)) return;
		const oldPath = path.join(sessionsRoot, entry);
		const newPath = path.join(sessionsRoot, remainder ? `-${remainder}` : "-");
		try {
			yield* migrateSessionDirPath(oldPath, newPath);
		} catch (error) {
			logger.warn("Failed to migrate legacy home session directory", { oldPath, newPath, error: String(error) });
		}
	}
	migratedSessionRoots.add(sessionsRoot);
}

function* migrateNamedSessionDir(
	legacyName: string,
	sessionDir: string,
	sessionsRoot: string,
	kind = "legacy",
): DirectoryScan {
	const legacyDir = path.join(sessionsRoot, legacyName);
	if (legacyDir === sessionDir || !fs.existsSync(legacyDir)) return;
	try {
		yield* migrateSessionDirPath(legacyDir, sessionDir);
	} catch (error) {
		logger.warn(`Failed to migrate ${kind} session directory`, {
			oldPath: legacyDir,
			newPath: sessionDir,
			error: String(error),
		});
	}
}

function* prepareProjectSessionDir(
	names: DefaultSessionDirNames,
	storage: SessionStorage,
	sessionsRoot: string,
	requestedRoot: string,
): DirectoryScan<string> {
	let sessionDir = path.join(sessionsRoot, names.encodedDirName);
	yield* migrateNamedSessionDir(encodeLegacyAbsoluteDir(names.resolvedCwd), sessionDir, sessionsRoot);
	if (names.shadowedHomeDirName) yield* migrateNamedSessionDir(names.shadowedHomeDirName, sessionDir, sessionsRoot);
	if (names.shadowedHomeHashedDirName)
		yield* migrateNamedSessionDir(names.shadowedHomeHashedDirName, sessionDir, sessionsRoot);
	yield* migrateNamedSessionDir(names.hashedDirName, sessionDir, sessionsRoot, "hashed");
	if (requestedRoot !== sessionsRoot && path.resolve(requestedRoot) === sessionsRoot) {
		sessionDir = path.join(requestedRoot, names.encodedDirName);
	}
	storage.ensureDirSync(sessionDir);
	return sessionDir;
}

export function resolveManagedSessionRoot(sessionDir: string, cwd: string): string | undefined {
	const currentDirName = path.basename(sessionDir);
	const { encodedDirName } = getDefaultSessionDirName(cwd);
	if (currentDirName !== encodedDirName && currentDirName !== encodeLegacyAbsoluteDir(cwd)) return undefined;
	return path.dirname(sessionDir);
}

/**
 * Default session directory for `cwd` without creating directories or running
 * legacy migrations, so read-only lookups never mutate the sessions root.
 */
export function sessionDirForCwd(cwd: string, sessionsRoot: string = getSessionsDir()): string {
	return path.join(sessionsRoot, getDefaultSessionDirName(cwd).encodedDirName);
}

export async function worktreeSessionDirs(
	cwd: string,
	sessionDir: string,
	options: { settings?: Settings; stranded?: boolean } = {},
): Promise<string[]> {
	const sessionsRoot = resolveManagedSessionRoot(sessionDir, cwd);
	if (!sessionsRoot) return [];
	try {
		const family = await worktreeFamily(cwd, options.settings);
		if (!family) return [];
		const dirs = new Set(managedWorktreeSessionDirs(family.primary, family.prefix, sessionsRoot));
		for (const location of family.locations) {
			const dir = sessionDirForCwd(path.resolve(location.root, family.prefix), sessionsRoot);
			if (options.stranded && location.offline) dirs.delete(dir);
			else dirs.add(dir);
		}
		dirs.delete(path.resolve(sessionDir));
		return [...dirs];
	} catch (error) {
		logger.debug("Worktree session directory lookup failed", { cwd, error: String(error) });
		return [];
	}
}

function managedWorktreeSessionDirs(primaryRoot: string, prefix: string, sessionsRoot: string): string[] {
	// Match against canonical base so live worktree dirs match, and accept both
	// raw and resolved root hashes because macOS `/tmp` vs `/private/tmp` differ.
	const probe = path.join(resolveEquivalentPath(getWorktreesDir()), WORKTREE_NAME_PROBE, prefix);
	const [head, tail] = path.basename(sessionDirForCwd(probe, sessionsRoot)).split(WORKTREE_NAME_PROBE);
	if (tail === undefined) return [];
	const hashes = new Set([hashPath(primaryRoot), hashPath(resolveEquivalentPath(primaryRoot))]);
	const name = new RegExp(`^[\\w.-]+-(?:${[...hashes].join("|")})(?:-\\d+)?$`);
	let entries: string[];
	try {
		entries = fs.readdirSync(sessionsRoot);
	} catch {
		return [];
	}
	const dirs: string[] = [];
	for (const entry of entries) {
		if (entry.length <= head.length + tail.length || !entry.startsWith(head) || !entry.endsWith(tail)) continue;
		if (name.test(entry.slice(head.length, entry.length - tail.length))) dirs.push(path.join(sessionsRoot, entry));
	}
	return dirs;
}

export function computeDefaultSessionDir(
	cwd: string,
	storage: SessionStorage,
	sessionsRoot: string = getSessionsDir(),
): string {
	const names = getDefaultSessionDirName(cwd);
	const root = path.isAbsolute(sessionsRoot) ? sessionsRoot : path.resolve(sessionsRoot);
	if (!migratedSessionRoots.has(root)) runDirectoryScanSync(migrateHomeSessionDirs(root));
	return runDirectoryScanSync(prepareProjectSessionDir(names, storage, root, sessionsRoot));
}

export async function computeDefaultSessionDirAsync(
	cwd: string,
	storage: SessionStorage,
	sessionsRoot: string = getSessionsDir(),
): Promise<string> {
	const names = getDefaultSessionDirName(cwd);
	const root = path.isAbsolute(sessionsRoot) ? sessionsRoot : path.resolve(sessionsRoot);
	if (!migratedSessionRoots.has(root)) {
		let pending = migratingSessionRoots.get(root);
		if (!pending) {
			pending = runDirectoryScan(migrateHomeSessionDirs(root)).finally(() => {
				migratingSessionRoots.delete(root);
			});
			migratingSessionRoots.set(root, pending);
		}
		await pending;
	}
	return runDirectoryScan(prepareProjectSessionDir(names, storage, root, sessionsRoot));
}

interface CwdIdentity {
	dev: string;
	ino: string;
}

export function readCwdIdentity(cwd: string): CwdIdentity | undefined {
	try {
		const st = fs.statSync(path.resolve(cwd), { bigint: true });
		return st.isDirectory() ? { dev: st.dev.toString(), ino: st.ino.toString() } : undefined;
	} catch {
		return undefined;
	}
}

/** Same-filesystem rename preserves `dev`+`ino`; missing identity never counts as move evidence. */
export function hasPositiveMovedProjectEvidence(cwdIdentity: CwdIdentity | undefined, targetCwd: string): boolean {
	if (!cwdIdentity) return false;
	const target = readCwdIdentity(targetCwd);
	return target !== undefined && target.dev === cwdIdentity.dev && target.ino === cwdIdentity.ino;
}

function writeIfChangedSync(file: string, content: string): void {
	try {
		if (fs.readFileSync(file, "utf8") === content) return;
	} catch {}
	fs.mkdirSync(path.dirname(file), { recursive: true });
	fs.writeFileSync(file, content);
}

function isFoundByManagedScan(file: string): boolean {
	if (!file.endsWith(".jsonl")) return false;
	// Check the nearest existing ancestor when missing so a bucket symlink cannot escape
	// the managed root; dangling links and inaccessible paths stay tracked via markers.
	const root = getSessionsDir();
	try {
		const present = fs.lstatSync(file, { throwIfNoEntry: false });
		if (!present) {
			const bucket = path.dirname(file);
			if (path.dirname(bucket) === root && !fs.lstatSync(bucket, { throwIfNoEntry: false })?.isSymbolicLink()) {
				return !path.basename(bucket).startsWith(".") && !path.basename(file).startsWith(".");
			}
		}
		const realRoot = fs.realpathSync(root);
		let existing = file;
		if (!present) {
			if (relativePathWithinNormalizedRoot(realRoot, file) === null) return false;
			do {
				if (path.basename(existing).startsWith(".")) return false;
				const parent = path.dirname(existing);
				if (parent === existing) return false;
				existing = parent;
			} while (!fs.lstatSync(existing, { throwIfNoEntry: false }));
		}
		const relative = relativePathWithinNormalizedRoot(realRoot, fs.realpathSync(existing));
		if (relative === null || relative.startsWith(".") || relative.includes(`${path.sep}.`)) return false;
		return !present || relative.endsWith(".jsonl");
	} catch {
		return false;
	}
}

export function writeTerminalBreadcrumb(
	cwd: string,
	sessionFile: string,
	fresh = false,
	scope?: { remoteStorage?: boolean },
): void {
	if (!scope?.remoteStorage) {
		try {
			const resolved = path.resolve(cwd, sessionFile);
			if (!isFoundByManagedScan(resolved)) {
				writeIfChangedSync(path.join(getCustomSessionFilesDir(), hashPath(resolved)), resolved);
			}
		} catch (err) {
			if (!isEnoent(err)) logger.debug("Custom session file record failed", { err });
		}
	}
	// Missing target returns null unless marked `fresh` (a never-written lazy `/new` boundary).
	const terminalId = getTerminalId();
	if (!terminalId) return;
	const extras: string[] = [];
	if (fresh) extras.push("fresh");
	const identity = readCwdIdentity(cwd);
	if (identity) extras.push(`${CWDSTAT_PREFIX}${identity.dev} ${identity.ino}`);
	const content = `${cwd}\n${sessionFile}\n${extras.length > 0 ? `${extras.join("\n")}\n` : ""}`;
	// Synchronous + best-effort: a lazy fresh-session crumb is re-stamped non-fresh on
	// materialization, so async writes could land out of order and strand a fresh marker.
	try {
		writeIfChangedSync(path.join(getTerminalSessionsDir(), terminalId), content);
	} catch (err) {
		if (!isEnoent(err)) logger.debug("Terminal breadcrumb write failed", { err });
	}
}

export async function readTerminalBreadcrumbEntry(): Promise<{
	cwd: string;
	sessionFile: string;
	exists: boolean;
	fresh: boolean;
	cwdIdentity?: CwdIdentity;
} | null> {
	// Missing target returns null unless marked `fresh` (a never-written lazy `/new` boundary).
	const terminalId = getTerminalId();
	if (!terminalId) return null;
	try {
		const lines = (await Bun.file(path.join(getTerminalSessionsDir(), terminalId)).text()).trim().split("\n");
		if (lines.length < 2) return null;
		let fresh = false;
		let cwdIdentity: CwdIdentity | undefined;
		for (let i = 2; i < lines.length; i++) {
			const extra = lines[i];
			if (extra === "fresh") fresh = true;
			else if (extra.startsWith(CWDSTAT_PREFIX)) {
				const [dev, ino] = extra.slice(CWDSTAT_PREFIX.length).split(" ");
				if (dev && ino) cwdIdentity = { dev, ino };
			}
		}
		const exists = fs.statSync(lines[1], { throwIfNoEntry: false })?.isFile() === true;
		if (exists || fresh) return { cwd: lines[0], sessionFile: lines[1], exists, fresh, cwdIdentity };
	} catch (err) {
		if (!isEnoent(err)) logger.debug("Terminal breadcrumb read failed", { err });
	}
	return null;
}
