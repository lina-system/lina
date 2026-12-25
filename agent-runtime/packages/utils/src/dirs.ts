/** Centralized path helpers for omp config directories (XDG-aware on Linux/macOS). */

import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { version } from "../package.json" with { type: "json" };
import type * as NativePathMod from "@lina-agent-runtime/natives/path";
import type * as FsErrorMod from "./fs-error";
import type * as TestRuntimeMod from "./test-runtime";

let cachedFsError: typeof FsErrorMod | undefined;
const getFsError = (): typeof FsErrorMod => (cachedFsError ??= require("./fs-error") as typeof FsErrorMod);
let cachedTestRuntime: typeof TestRuntimeMod | undefined;
const isBunTest = (): boolean =>
	(cachedTestRuntime ??= require("./test-runtime") as typeof TestRuntimeMod).isBunTestRuntime();

let nativePath: typeof NativePathMod | undefined;
function expandWindowsLongPath(inputPath: string): string {
	// Lazy-load so non-Windows startup never loads @lina-agent-runtime/natives/path.
	nativePath ??= require("@lina-agent-runtime/natives/path") as typeof NativePathMod;
	return nativePath.expandWindowsLongPath(inputPath);
}

export const APP_NAME = "omp";
export const APP_URL = "https://omp.sh/";
export const CONFIG_DIR_NAME = ".omp";
export const MAIN_CONFIG_FILENAMES = ["config.yml", "config.yaml"] as const;
export const VERSION: string = version;
export const USER_AGENT = `omp/${VERSION}`;

const PROFILE_NAME_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const PROFILE_ENV_KEYS = ["OMP_PROFILE", "PI_PROFILE"] as const;
// Windows reserves CON/PRN/AUX/NUL/COM0-9/LPT0-9 in any case, including with an extension.
const WINDOWS_RESERVED_BASENAME_RE = /^(?:CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])(?:\..*)?$/i;

export function isWindowsReservedBasename(name: string): boolean {
	return WINDOWS_RESERVED_BASENAME_RE.test(name);
}

export function normalizeProfileName(profile: string | undefined): string | undefined {
	const normalized = profile?.trim();
	if (!normalized || normalized === "default") return undefined;
	if (
		normalized === "." ||
		normalized === ".." ||
		normalized.endsWith(".") ||
		!PROFILE_NAME_RE.test(normalized) ||
		isWindowsReservedBasename(normalized)
	) {
		throw new Error(
			`Invalid OMP profile "${profile}". Profile names must match ${PROFILE_NAME_RE.source}, ` +
				`cannot be "." or "..", cannot end with ".", and cannot be a Windows reserved device name ` +
				`(CON, PRN, AUX, NUL, COM0-9, LPT0-9, or any of those with an extension).`,
		);
	}
	return normalized;
}

/** Resolve active profile: OMP_PROFILE wins (even empty), PI_PROFILE is legacy fallback. */
export function resolveProfileEnv(omp: string | undefined, pi: string | undefined): string | undefined {
	return normalizeProfileName(omp !== undefined ? omp : pi);
}

function readProfileSafe(omp: string | undefined, pi?: string): string | undefined {
	// Never throw at module load; CLI re-validates so users get a clean error message.
	try {
		return resolveProfileEnv(omp, pi);
	} catch {
		return undefined;
	}
}

export function getBaseConfigRoot(): string {
	return path.join(os.homedir(), getConfigDirName());
}

function getProfileConfigRoot(profile: string | undefined): string {
	const root = getBaseConfigRoot();
	return profile ? path.join(root, "profiles", profile) : root;
}

function isProfileDerivedAgentDir(profile: string | undefined, agentDirEnv: string | undefined): boolean {
	return profile !== undefined && agentDirEnv === path.join(getProfileConfigRoot(profile), "agent");
}
// =============================================================================
// Project directory
// =============================================================================

/**
 * On macOS, strip /private prefix only when both paths resolve to the same location.
 * This preserves aliases like /private/tmp -> /tmp without rewriting unrelated paths.
 */
function standardizeMacOSPath(p: string): string {
	if (process.platform !== "darwin" || !p.startsWith("/private/")) return p;
	const stripped = p.slice("/private".length);
	try {
		if (fs.realpathSync(p) === fs.realpathSync(stripped)) {
			return stripped;
		}
	} catch {}
	return p;
}

/** Keep the current directory's spelling while expanding Windows 8.3 aliases. */
function standardizeProjectPath(p: string): string {
	return process.platform === "win32" ? expandWindowsLongPath(p) : standardizeMacOSPath(p);
}

interface EquivalentPathOptions {
	/**
	 * Resolve a path that does not exist yet through its deepest existing ancestor, keeping the
	 * missing suffix, so a symlinked parent canonicalizes the same before and after the path appears.
	 */
	throughMissing?: boolean;
}

/**
 * Drop the Windows extended-length prefix (`\\?\C:\x` → `C:\x`, `\\?\UNC\host\share` → `\\host\share`),
 * so prefixed and plain spellings of one path agree. Other device paths (`\\?\Volume{…}\x`) have no plain
 * spelling and stay as they are. Identity off Windows, where the prefix means nothing.
 */
export function stripWindowsExtendedLengthPrefix(inputPath: string): string {
	if (process.platform !== "win32" || !inputPath.startsWith("\\\\?\\")) return inputPath;
	const rest = inputPath.slice(4);
	if (/^[a-z]:/i.test(rest)) return rest;
	return /^unc\\/i.test(rest) ? `\\\\${rest.slice(4)}` : inputPath;
}

export function resolveEquivalentPath(inputPath: string, options?: EquivalentPathOptions): string {
	const resolvedPath = path.resolve(stripWindowsExtendedLengthPrefix(inputPath));
	// Windows 8.3 aliases survive `realpathSync`; expand them so short and long spellings agree.
	// Only an existing path can be expanded, so a missing suffix is joined after its ancestor's expansion.
	try {
		return expandWindowsLongPath(fs.realpathSync(resolvedPath));
	} catch {
		if (!options?.throughMissing) return resolvedPath;
	}
	const missing: string[] = [];
	let current = resolvedPath;
	for (;;) {
		const parent = path.dirname(current);
		if (parent === current) return resolvedPath;
		missing.unshift(path.basename(current));
		current = parent;
		try {
			return path.join(expandWindowsLongPath(fs.realpathSync(current)), ...missing);
		} catch {
			// Keep walking: a higher ancestor may exist.
		}
	}
}

function comparablePath(inputPath: string, options?: EquivalentPathOptions): string {
	const resolvedPath = resolveEquivalentPath(inputPath, options);
	return process.platform === "win32" ? resolvedPath.toLowerCase() : resolvedPath;
}

export function normalizePathForComparison(inputPath: string): string {
	return comparablePath(inputPath);
}

/**
 * Compare paths already normalized by {@link normalizePathForComparison}.
 *
 * Returns the relative path (an empty string when the paths are equal), or
 * `null` when the candidate is outside the root. Callers classifying one
 * candidate against several static roots can normalize each side once and
 * reuse the public helpers' containment semantics without repeating realpath
 * work.
 *
 * The comparison itself is lexical: it never resolves symlinks. Callers that
 * want a purely lexical check may pass `path.resolve()`d paths instead, as long
 * as both sides are prepared the same way.
 */
export function relativePathWithinNormalizedRoot(normalizedRoot: string, normalizedCandidate: string): string | null {
	const relative = path.relative(normalizedRoot, normalizedCandidate);
	// `..name` is a child; only a `..` segment leaves the root.
	if (relative === ".." || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)) return null;
	return relative;
}

/**
 * Lexical containment: `candidate` is `root` itself or below it. Symlinks are not resolved; the
 * comparison is `path.relative`'s, so it follows the platform (case-insensitive on Windows).
 * Callers resolve or normalize both sides first. Use {@link pathIsWithin} to compare through
 * symlinks.
 */
export function pathIsWithinLexical(root: string, candidate: string): boolean {
	return relativePathWithinNormalizedRoot(root, candidate) !== null;
}

/** `options` apply to `candidate` only. */
export function pathIsWithin(root: string, candidate: string, options?: EquivalentPathOptions): boolean {
	const normalizedRoot = normalizePathForComparison(root);
	const normalizedCandidate = comparablePath(candidate, options);
	return relativePathWithinNormalizedRoot(normalizedRoot, normalizedCandidate) !== null;
}

export function relativePathWithinRoot(root: string, candidate: string): string | null {
	const normalizedRoot = normalizePathForComparison(root);
	const normalizedCandidate = normalizePathForComparison(candidate);
	return relativePathWithinNormalizedRoot(normalizedRoot, normalizedCandidate) || null;
}

let projectDir: string | undefined;

/** Get the project directory. */
export function getProjectDir(): string {
	if (projectDir === undefined) {
		let cwd: string | undefined;
		try {
			cwd = process.cwd();
		} catch {
			const candidates = [process.env.PWD, os.homedir(), os.tmpdir()];
			for (const candidate of candidates) {
				if (!candidate || !path.isAbsolute(candidate)) continue;
				try {
					process.chdir(candidate);
					cwd = candidate;
					break;
				} catch {}
			}
			if (cwd === undefined) {
				throw new Error("Unable to determine an accessible working directory");
			}
		}
		// Normalize outside the fallback: a native-addon failure is not an inaccessible cwd,
		// and must surface as itself instead of relocating the process.
		projectDir = standardizeProjectPath(cwd);
	}
	return projectDir;
}

/** Set the project directory. */
export function setProjectDir(dir: string): void {
	const resolved = standardizeProjectPath(path.resolve(dir));
	process.chdir(resolved);
	projectDir = resolved;
}

/** Reset the cached project directory (test seam). */
export function __resetProjectDirCacheForTests(): void {
	projectDir = undefined;
}

async function statIsDir(dir: string, missingResult: boolean, strict?: boolean): Promise<boolean> {
	try {
		const isDir = (await fs.promises.stat(dir)).isDirectory();
		return missingResult ? !isDir : isDir;
	} catch (error) {
		const { isEnoent, isEnotdir } = getFsError();
		if (isEnoent(error) || isEnotdir(error)) return missingResult;
		if (strict) throw error;
		return false;
	}
}

export function directoryIsMissing(dir: string, options?: { strict?: boolean }): Promise<boolean> {
	return statIsDir(dir, true, options?.strict);
}

export function directoryExists(dir: string, options?: { strict?: boolean }): Promise<boolean> {
	return statIsDir(dir, false, options?.strict);
}

/** Checks stat + X_OK because POSIX stat alone succeeds without directory search permission. */
export async function directoryIsEnterable(dir: string): Promise<boolean> {
	try {
		const [stats] = await Promise.all([fs.promises.stat(dir), fs.promises.access(dir, fs.constants.X_OK)]);
		return stats.isDirectory();
	} catch {
		return false;
	}
}

export function directoryIsEnterableSync(dir: string): boolean {
	try {
		fs.accessSync(dir, fs.constants.X_OK);
		return fs.statSync(dir).isDirectory();
	} catch {
		return false;
	}
}

export function getSafeProjectCwd(dir?: string): string {
	if (dir !== undefined && directoryIsEnterableSync(dir)) return dir;
	try {
		const projectDir = getProjectDir();
		if (directoryIsEnterableSync(projectDir)) return projectDir;
	} catch {}
	return os.homedir();
}

export function getConfigDirName(): string {
	return process.env.PI_CONFIG_DIR || CONFIG_DIR_NAME;
}

type XdgCategory = "data" | "state" | "cache";
const WORKTREES_SUBDIR = "wt";
const REMOTE_SUBDIR = "remote";

function resolveXdgDir(envVar: string, profile?: string): string | undefined {
	if (process.platform !== "linux" && process.platform !== "darwin") return undefined;
	const value = process.env[envVar];
	if (!value) return undefined;
	try {
		const appRoot = path.join(value, envVar === "XDG_STATE_HOME" ? "lina-agent-runtime" : APP_NAME);
		const candidate = profile ? path.join(appRoot, "profiles", profile) : appRoot;
		return fs.existsSync(candidate) ? candidate : undefined;
	} catch {
		return undefined;
	}
}

class DirResolver {
	readonly configRoot: string;
	readonly agentDir: string;
	readonly rootDirs: Readonly<Record<XdgCategory, string>>;
	readonly #agentDirs: Record<XdgCategory, string>;
	readonly baseRootDirs: Readonly<Record<XdgCategory, string>>;
	readonly #rootCache = new Map<string, string>();
	readonly #agentCache = new Map<string, string>();

	constructor(options: { agentDirOverride?: string; profile?: string } = {}) {
		const profile = normalizeProfileName(options.profile);
		this.configRoot = getProfileConfigRoot(profile);
		const defaultAgent = path.join(this.configRoot, "agent");
		const agentDirOverride = profile ? undefined : options.agentDirOverride;
		this.agentDir = agentDirOverride ? path.resolve(agentDirOverride) : defaultAgent;
		const useProfileXdg = this.agentDir === defaultAgent;
		const xdgData = useProfileXdg ? resolveXdgDir("XDG_DATA_HOME", profile) : undefined;
		const xdgState = useProfileXdg ? resolveXdgDir("XDG_STATE_HOME", profile) : undefined;
		const xdgCache = useProfileXdg ? resolveXdgDir("XDG_CACHE_HOME", profile) : undefined;
		this.rootDirs = {
			data: xdgData ?? this.configRoot,
			state: xdgState ?? this.configRoot,
			cache: xdgCache ?? this.configRoot,
		};
		// XDG flattens the agent/ prefix: ~/.omp/agent/sessions -> $XDG_DATA_HOME/omp/sessions
		this.#agentDirs = {
			data: xdgData ?? this.agentDir,
			state: xdgState ?? this.agentDir,
			cache: xdgCache ?? this.agentDir,
		};
		const baseRoot = getBaseConfigRoot();
		this.baseRootDirs = {
			data: resolveXdgDir("XDG_DATA_HOME") ?? baseRoot,
			state: resolveXdgDir("XDG_STATE_HOME") ?? baseRoot,
			cache: resolveXdgDir("XDG_CACHE_HOME") ?? baseRoot,
		};
	}

	baseRootSubdir(subdir: string, xdg?: XdgCategory): string {
		return path.join(xdg ? this.baseRootDirs[xdg] : getBaseConfigRoot(), subdir);
	}

	#lookup(
		cache: Map<string, string>,
		base: string,
		dirs: Readonly<Record<XdgCategory, string>>,
		subdir: string,
		xdg?: XdgCategory,
	): string {
		const cached = cache.get(subdir);
		if (cached) return cached;
		const result = path.join(xdg ? dirs[xdg] : base, subdir);
		cache.set(subdir, result);
		return result;
	}

	rootSubdir(subdir: string, xdg?: XdgCategory): string {
		return this.#lookup(this.#rootCache, this.configRoot, this.rootDirs, subdir, xdg);
	}

	agentSubdir(userAgentDir: string | undefined, subdir: string, xdg?: XdgCategory): string {
		if (userAgentDir && userAgentDir !== this.agentDir) return path.join(userAgentDir, subdir);
		return this.#lookup(this.#agentCache, this.agentDir, this.#agentDirs, subdir, xdg);
	}
}

// Never snapshot a profile-derived PI_CODING_AGENT_DIR as the default-mode baseline.
function resolvePreProfileAgentDir(
	profile: string | undefined,
	agentDirEnv: string | undefined,
	profileAgentDirSource: string | undefined = profile,
): string | undefined {
	return isProfileDerivedAgentDir(profile ?? profileAgentDirSource, agentDirEnv) ? undefined : agentDirEnv;
}

let activeProfile = readProfileSafe(process.env.OMP_PROFILE, process.env.PI_PROFILE);
const resolveActiveAgentDirOverride = () =>
	activeProfile
		? undefined
		: resolvePreProfileAgentDir(undefined, process.env.PI_CODING_AGENT_DIR, readProfileSafe(process.env.PI_PROFILE));

let dirs: DirResolver | undefined;
let preProfileAgentDirEnv: string | undefined = resolvePreProfileAgentDir(
	activeProfile,
	process.env.PI_CODING_AGENT_DIR,
	activeProfile ?? readProfileSafe(process.env.PI_PROFILE),
);
// Captured at module load so getPluginsDir(home) stays stable across os.homedir() mocks.
const RESOLVER_HOME = os.homedir();

function getDirs(): DirResolver {
	return (dirs ??= new DirResolver({ agentDirOverride: resolveActiveAgentDirOverride(), profile: activeProfile }));
}

export function refreshDirsFromEnv(): void {
	dirs = undefined;
}

export function getConfigRootDir(): string {
	return getDirs().configRoot;
}

export function getManagedFileChangeRoots(): { stateRoots: string[]; workRoots: string[] } {
	const current = getDirs();
	const base = getBaseConfigRoot();
	const stateRoots = new Set([base, current.configRoot, current.agentDir]);
	for (const category of ["data", "state", "cache"] as const) {
		stateRoots.add(current.rootDirs[category]);
		stateRoots.add(current.baseRootDirs[category]);
	}
	if (preProfileAgentDirEnv) stateRoots.add(path.resolve(preProfileAgentDirEnv));
	const workRoots = new Set([getWorktreesDir(), getRemoteDir()]);
	for (const root of new Set([base, current.configRoot, current.baseRootDirs.data, current.rootDirs.data])) {
		workRoots.add(path.join(root, WORKTREES_SUBDIR));
		workRoots.add(path.join(root, REMOTE_SUBDIR));
	}
	for (const root of stateRoots) workRoots.delete(root);
	return { stateRoots: [...stateRoots], workRoots: [...workRoots] };
}

export function setAgentDir(dir: string): void {
	activeProfile = undefined;
	dirs = new DirResolver({ agentDirOverride: dir });
	process.env.PI_CODING_AGENT_DIR = dir;
	preProfileAgentDirEnv = dir;
	for (const key of PROFILE_ENV_KEYS) delete process.env[key];
}

export function __resetProfileSnapshotForTests(): void {
	preProfileAgentDirEnv = resolvePreProfileAgentDir(
		activeProfile,
		process.env.PI_CODING_AGENT_DIR,
		activeProfile ?? readProfileSafe(process.env.PI_PROFILE),
	);
}

export function __resetDirsFromEnvForTests(): void {
	activeProfile = readProfileSafe(process.env.OMP_PROFILE, process.env.PI_PROFILE);
	__resetProfileSnapshotForTests();
	refreshDirsFromEnv();
}

const AGENT_DIR_ENV_KEYS = ["PI_CODING_AGENT_DIR", ...PROFILE_ENV_KEYS] as const;

export function __saveDirsForTests(): () => void {
	const savedDirs = dirs;
	const savedProfile = activeProfile;
	const savedPreProfileAgentDirEnv = preProfileAgentDirEnv;
	const savedEnv = AGENT_DIR_ENV_KEYS.map(key => [key, process.env[key]] as const);
	return () => {
		activeProfile = savedProfile;
		dirs = savedDirs;
		preProfileAgentDirEnv = savedPreProfileAgentDirEnv;
		for (const [key, value] of savedEnv) {
			if (value === undefined) delete process.env[key];
			else process.env[key] = value;
		}
	};
}

export function setProfile(profile: string | undefined): void {
	const next = normalizeProfileName(profile);
	if (next && !activeProfile) {
		preProfileAgentDirEnv = resolvePreProfileAgentDir(
			undefined,
			process.env.PI_CODING_AGENT_DIR,
			readProfileSafe(process.env.PI_PROFILE),
		);
	}
	activeProfile = next;
	if (activeProfile) {
		dirs = new DirResolver({ profile: activeProfile });
		process.env.OMP_PROFILE = activeProfile;
		process.env.PI_PROFILE = activeProfile;
		process.env.PI_CODING_AGENT_DIR = dirs.agentDir;
	} else {
		for (const key of PROFILE_ENV_KEYS) delete process.env[key];
		if (preProfileAgentDirEnv === undefined) delete process.env.PI_CODING_AGENT_DIR;
		else process.env.PI_CODING_AGENT_DIR = preProfileAgentDirEnv;
		dirs = new DirResolver({ agentDirOverride: preProfileAgentDirEnv });
	}
}

/** Get the active named profile. Undefined means the default profile. */
export function getActiveProfile(): string | undefined {
	return activeProfile;
}

/** Get the agent config directory (~/.omp/agent). */
export function getAgentDir(): string {
	return getDirs().agentDir;
}

/** Get the project-local config directory (.omp). */
export function getProjectAgentDir(cwd: string = getProjectDir()): string {
	return path.join(cwd, CONFIG_DIR_NAME);
}

// =============================================================================
// Config-root subdirectories (~/.omp/*)
// =============================================================================

/**
 * Return a per-user directory (`<tmpdir>/<prefix>-<uid>`) under the OS temp dir
 * so `bun test` state never collides across accounts sharing `/tmp`.
 */
export function getTestTempDir(prefix: string): string {
	const uid = typeof process.getuid === "function" ? process.getuid() : os.userInfo().username;
	return path.join(os.tmpdir(), `${prefix}-${uid}`);
}

let logsDirOverride: string | undefined;

/** Point {@link getLogsDir} at `dir` until the process exits. */
export function setLogsDir(dir: string): void {
	logsDirOverride = dir;
}

/**
 * Get the logs directory (~/.omp/logs). {@link setLogsDir} wins over every fallback below.
 * `bun test` processes get `<tmpdir>/omp-test-logs-<uid>` instead, so suites never
 * write into the developer's real logs; the uid suffix (as for the test session-owners
 * dir) keeps users of a shared `/tmp` from owning each other's directory.
 */
export function getLogsDir(): string {
	if (logsDirOverride) return logsDirOverride;
	if (isBunTest()) {
		return getTestTempDir("omp-test-logs");
	}
	return getDirs().rootSubdir("logs", "state");
}

/**
 * Local-timezone `YYYY-MM-DD` day key (zero-padded), formatted exactly like
 * the rotating log sink's file naming: log files are named `omp.<day>.<pid>.log`
 * with the LOCAL day, not the UTC day `toISOString()` yields. Anything that
 * computes "today's" log path or matches same-day log files by name must use
 * this key, or between local midnight and UTC midnight it points at files that
 * do not exist (e.g. 00:00–08:00 in UTC+8).
 */
export function localDay(date: Date): string {
	return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`;
}

/** Get this process's dated log path (~/.omp/logs/omp.YYYY-MM-DD.PID.log, local-day named like the rotating sink). */
export function getLogPath(date = new Date(), pid = process.pid): string {
	return path.join(getLogsDir(), `${APP_NAME}.${localDay(date)}.${pid}.log`);
}

/**
 * Get the plugins directory (~/.omp/plugins or its XDG equivalent).
 *
 * No-arg form (production callers) goes through the XDG-aware DirResolver so
 * reads and writes always agree. The optional `home` parameter is for test
 * isolation: when it differs from `os.homedir()` it short-circuits the resolver
 * and returns `<home>/<configDir>/plugins` so tests with a temp HOME get a
 * deterministic path. Passing `os.homedir()` explicitly is identical to the
 * no-arg form — XDG semantics are preserved.
 */
export function getPluginsDir(home?: string): string {
	if (home !== undefined && home !== RESOLVER_HOME) {
		return path.join(home, getConfigDirName(), "plugins");
	}
	return getDirs().rootSubdir("plugins", "data");
}

/** Where npm installs packages (~/.omp/plugins/node_modules). */
export function getPluginsNodeModules(home?: string): string {
	return path.join(getPluginsDir(home), "node_modules");
}

/** Plugin manifest (~/.omp/plugins/package.json). */
export function getPluginsPackageJson(home?: string): string {
	return path.join(getPluginsDir(home), "package.json");
}

/** Plugin lock file (~/.omp/plugins/omp-plugins.lock.json). */
export function getPluginsLockfile(home?: string): string {
	return path.join(getPluginsDir(home), "omp-plugins.lock.json");
}

/** Get the remote mount directory (~/.omp/remote). */
export function getRemoteDir(): string {
	return getDirs().rootSubdir(REMOTE_SUBDIR, "data");
}

/**
 * Expand a leading `~` and require an absolute result. Returns `undefined` for
 * empty/whitespace input or a path that is still relative after expansion.
 *
 * Worktree bases and the natives directory are process-global: a worktree base
 * is consumed by both creation (PR checkout, task isolation) and cleanup
 * (`omp worktree`), and every launch extracts or loads the native addon from
 * the same natives directory. A relative value would resolve against whatever
 * cwd happened to launch `omp`, so those readers could disagree — we refuse it
 * rather than silently bind it to cwd.
 */
function resolveAbsoluteDir(value: string | undefined): string | undefined {
	const trimmed = value?.trim();
	if (!trimmed) return undefined;
	let p = trimmed;
	if (p === "~") p = os.homedir();
	else if (p.startsWith("~/") || p.startsWith("~\\")) p = os.homedir() + p.slice(1);
	return path.isAbsolute(p) ? path.normalize(p) : undefined;
}

let worktreesDirOverride: string | undefined;

/**
 * Relocate the base directory for agent-managed worktrees (PR checkouts, task
 * isolation, and `omp worktree` cleanup all read the same base). Driven by the
 * `worktree.base` setting in coding-agent; pass `undefined`/empty to clear and
 * fall back to `OMP_WORKTREE_DIR` or the `~/.omp/wt` default.
 *
 * `~` is expanded and a relative path is rejected (see {@link resolveAbsoluteDir}).
 * Returns the absolute path that took effect, or `undefined` if the input was
 * cleared or rejected — callers can warn on a non-empty input that returns
 * `undefined`.
 */
export function setWorktreesDir(dir: string | undefined): string | undefined {
	worktreesDirOverride = resolveAbsoluteDir(dir);
	return worktreesDirOverride;
}

/**
 * Get the agent-managed worktrees directory. Resolution order: the
 * `OMP_WORKTREE_DIR` env var, then the {@link setWorktreesDir} override (the
 * `worktree.base` setting), then the `~/.omp/wt` default. The env var and the
 * override are both `~`-expanded and must be absolute; a relative value is
 * ignored and resolution falls through.
 */
export function getWorktreesDir(): string {
	return (
		resolveAbsoluteDir(process.env.OMP_WORKTREE_DIR) ??
		worktreesDirOverride ??
		getDirs().rootSubdir(WORKTREES_SUBDIR, "data")
	);
}

/** Get the shared Python gateway state directory (~/.omp/agent/python-gateway; XDG default: $XDG_STATE_HOME/lina-agent-runtime/python-gateway). */
export function getPythonGatewayDir(): string {
	return getDirs().agentSubdir(undefined, "python-gateway", "state");
}

/**
 * Stable 7-character hex digest of an absolute filesystem path.
 *
 * Used to pack the project identity into a single short fs-safe segment
 * (e.g. PR-checkout and task-isolation worktree dirs under `~/.omp/wt/`).
 * Bun.hash is non-cryptographic — collision space is ~2^28, which is fine
 * for naming a handful of repos on a single machine. Same input on the
 * same Bun runtime yields the same output.
 */
export function hashPath(absPath: string): string {
	return Bun.hash(path.resolve(absPath)).toString(16).padStart(16, "0").slice(-7);
}

/** Get the path to a single worktree directory (~/.omp/wt/<segment>). */
export function getWorktreeDir(segment: string): string {
	return path.join(getWorktreesDir(), segment);
}

function cachePath(envKey: string, filename: string): string {
	return process.env[envKey] || getDirs().rootSubdir(path.join("cache", filename), "cache");
}

export function getGithubCacheDbPath(): string {
	return cachePath("OMP_GITHUB_CACHE_DB", "github-cache.db");
}
export function getCommitCacheDbPath(): string {
	return cachePath("OMP_COMMIT_CACHE_DB", "commit-inference.db");
}
export function getJudgmentCacheDbPath(): string {
	return cachePath("OMP_JUDGMENT_CACHE_DB", "judgment-cache.db");
}
export function getAuthBrokerSnapshotCachePath(): string {
	return cachePath("OMP_AUTH_BROKER_SNAPSHOT_CACHE", "auth-broker-snapshot.enc");
}

/**
 * Get the directory the native addon loads downloaded tree-sitter wasm grammars
 * from (`<natives dir>/grammars`, ~/.omp/natives/grammars). The natives loader
 * configures the addon with the same path.
 */
export function getNativeGrammarsDir(): string {
	return path.join(getNativesDir(), "grammars");
}

/**
 * Get the natives directory. LINA_AGENT_RUNTIME_NATIVES_DIR, else LINA_ENGINE_NATIVES_DIR (its name before the rename to
 * lina-agent-runtime), overrides the usual cache root; relative values are ignored.
 */
export function getNativesDir(): string {
	return (
		resolveAbsoluteDir(process.env.LINA_AGENT_RUNTIME_NATIVES_DIR) ??
		resolveAbsoluteDir(process.env.LINA_ENGINE_NATIVES_DIR) ??
		getDirs().rootSubdir("natives", "cache")
	);
}

/** Get the stats database path (~/.omp/stats.db). */
export function getStatsDbPath(): string {
	return getDirs().rootSubdir("stats.db", "data");
}

// =============================================================================
// Agent subdirectories (~/.omp/agent/*)
// =============================================================================

/** Get the path to agent.db (SQLite database for settings and auth storage). */
export function getAgentDbPath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "agent.db", "data");
}

/** Get the last-seen-changelog-version marker file (~/.omp/agent/last-changelog-version). */
export function getLastChangelogVersionPath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "last-changelog-version", "state");
}

/**
 * Get the foreign config review marker (~/.omp/agent/foreign-config-reviewed; XDG default:
 * $XDG_STATE_HOME/lina-agent-runtime/foreign-config-reviewed). Copies a legacy agent-dir marker to the XDG
 * path on first resolve, so a review answered before enabling XDG is not asked again.
 */
export function getForeignConfigReviewedPath(agentDir?: string): string {
	const current = getDirs();
	const marker = current.agentSubdir(agentDir, "foreign-config-reviewed", "state");
	adoptLegacyFile(path.join(agentDir ?? current.agentDir, "foreign-config-reviewed"), marker);
	return marker;
}

/** Get the path to history.db (SQLite database for session history). */
export function getHistoryDbPath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "history.db", "data");
}

/** Get the path to transcripts.db (full-text index of session transcripts). */
export function getTranscriptIndexDbPath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "transcripts.db", "data");
}

/** Get the path to models.db (model cache database). */
export function getModelDbPath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "models.db", "data");
}

/** Get the tiny title model cache directory (~/.omp/agent/cache/tiny-models). */
export function getTinyModelsCacheDir(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, path.join("cache", "tiny-models"), "cache");
}

/** Get the document conversion cache directory (~/.omp/agent/cache/document-conversions; XDG default: $XDG_CACHE_HOME/omp/cache/document-conversions). */
export function getDocumentConversionCacheDir(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, path.join("cache", "document-conversions"), "cache");
}
/** Get the composer speculative cache database (~/.omp/agent/cache/composer.db; XDG default: $XDG_CACHE_HOME/omp/cache/composer.db). */
export function getComposerCacheDbPath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, path.join("cache", "composer.db"), "cache");
}

/** Get the parsed task-agent cache (~/.omp/agent/cache/task-agents.bin; XDG default: $XDG_CACHE_HOME/omp/cache/task-agents.bin). */
export function getTaskAgentsCachePath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, path.join("cache", "task-agents.bin"), "cache");
}

/** Get the skill descriptions database (~/.omp/agent/skill-descriptions.db; XDG default: $XDG_DATA_HOME/omp/skill-descriptions.db). */
export function getSkillDescriptionsDbPath(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "skill-descriptions.db", "data");
}
/** Get the text-predict engine state directory (~/.omp/agent/predict/<method>; XDG default: $XDG_DATA_HOME/omp/predict/<method>). Adopts legacy engine state on first XDG resolution. */
export function getPredictStateDir(agentDir: string | undefined, method: string): string {
	const current = getDirs();
	const subdir = path.join("predict", method);
	const stateDir = current.agentSubdir(agentDir, subdir, "data");
	adoptLegacyDir(path.join(agentDir ?? current.agentDir, subdir), stateDir);
	return stateDir;
}

/** Get the sessions directory (~/.omp/agent/sessions). */
export function getSessionsDir(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "sessions", "data");
}

/** Get the content-addressed blob store directory (~/.omp/agent/blobs). */
export function getBlobsDir(agentDir?: string): string {
	// LINA: one folder for one engine process (`lina/blobs.ts`), so no process removes a file another needs.
	if (process.env.LINA_AGENT_RUNTIME_BLOBS_DIR) return process.env.LINA_AGENT_RUNTIME_BLOBS_DIR;
	return getDirs().agentSubdir(agentDir, "blobs", "data");
}

/** Get the prompts directory (~/.omp/agent/prompts). */
export function getPromptsDir(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "prompts");
}

/** Get the terminal sessions directory (~/.omp/agent/terminal-sessions). */
export function getTerminalSessionsDir(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "terminal-sessions", "state");
}

/**
 * Get the persistent registry of custom session files
 * (~/.omp/agent/custom-session-files). Each `--session-dir`/`--session`
 * transcript is recorded here as one marker file so storage GC can scan its
 * exact path after its terminal breadcrumb is overwritten by a later session.
 */
export function getCustomSessionFilesDir(agentDir?: string): string {
	return getDirs().agentSubdir(agentDir, "custom-session-files", "state");
}

/**
 * Best-effort one-time copy of a legacy config-root file to its redirected XDG
 * location. Existing installs that enable XDG after the file was created keep
 * their data (e.g. a placeholder key whose loss would break deobfuscation of
 * persisted transcripts). The legacy file is left in place for older omp
 * versions sharing the profile.
 */
function adoptLegacyFile(legacyPath: string, targetPath: string): void {
	if (targetPath === legacyPath) return;
	try {
		if (fs.existsSync(targetPath) || !fs.existsSync(legacyPath)) return;
		fs.mkdirSync(path.dirname(targetPath), { recursive: true });
		fs.copyFileSync(legacyPath, targetPath, fs.constants.COPYFILE_EXCL);
	} catch {
		// Opportunistic: a copy race or unwritable XDG dir falls back to a fresh
		// file at the new path — the pre-adoption behavior.
	}
}

/**
 * Best-effort one-time copy of a legacy directory to its redirected XDG
 * location, so learned state survives enabling XDG. The copy is staged next to
 * the target and renamed into place, so a reader never sees a partial tree and
 * a concurrent adopter cannot clobber a finished one. The legacy directory is
 * left in place for older omp versions sharing the profile.
 */
function adoptLegacyDir(legacyPath: string, targetPath: string): void {
	if (targetPath === legacyPath) return;
	const staging = `${targetPath}.adopt-${process.pid}`;
	try {
		if (fs.existsSync(targetPath) || !fs.statSync(legacyPath, { throwIfNoEntry: false })?.isDirectory()) return;
		fs.mkdirSync(path.dirname(targetPath), { recursive: true });
		fs.rmSync(staging, { recursive: true, force: true });
		fs.cpSync(legacyPath, staging, { recursive: true });
		fs.renameSync(staging, targetPath);
	} catch {
		// Opportunistic: a lost race or unwritable XDG dir falls back to fresh
		// state at the new path — the pre-adoption behavior.
		fs.rmSync(staging, { recursive: true, force: true });
	}
}

/** Get the secret placeholder key path (~/.omp/agent/secret-placeholder.key; XDG default: $XDG_STATE_HOME/lina-agent-runtime/secret-placeholder.key). Adopts a legacy key on first XDG resolution. */
export function getSecretPlaceholderKeyPath(): string {
	const current = getDirs();
	const keyPath = current.agentSubdir(undefined, "secret-placeholder.key", "state");
	adoptLegacyFile(path.join(current.agentDir, "secret-placeholder.key"), keyPath);
	return keyPath;
}

/** Runtime directory of the single per-user omp daemon (~/.omp/run/daemon; XDG default: $XDG_STATE_HOME/lina-agent-runtime/run/daemon). Shared across profiles; holds its socket, token, sqlite store and unit logs. */
export function getDaemonDir(): string {
	return getDirs().baseRootSubdir(path.join("run", "daemon"), "state");
}

/**
 * Directory naming session ownership leases (~/.omp/run/session-owners; XDG
 * default: $XDG_STATE_HOME/lina-agent-runtime/run/session-owners). Shared across profiles:
 * every omp process that opens a session must meet the same lease.
 */
export function getSessionOwnersDir(): string {
	return getDirs().baseRootSubdir(path.join("run", "session-owners"), "state");
}

// =============================================================================
// Project subdirectories (.omp/*)
// =============================================================================

/** Get the project-level prompts directory (.omp/prompts). */
export function getProjectPromptsDir(cwd: string = getProjectDir()): string {
	return path.join(getProjectAgentDir(cwd), "prompts");
}

/** Get the project-level plugin overrides path (.omp/plugin-overrides.json). */
export function getProjectPluginOverridesPath(cwd: string = getProjectDir()): string {
	return path.join(getProjectAgentDir(cwd), "plugin-overrides.json");
}

// =============================================================================
// MCP config paths
// =============================================================================

function scopeConfigPath(scope: "user" | "project", filename: string, cwd: string): string {
	return path.join(scope === "user" ? getAgentDir() : getProjectAgentDir(cwd), filename);
}

export function getMCPConfigPath(scope: "user" | "project", cwd: string = getProjectDir()): string {
	return scopeConfigPath(scope, "mcp.json", cwd);
}

export function getSSHConfigPath(scope: "user" | "project", cwd: string = getProjectDir()): string {
	return scopeConfigPath(scope, "ssh.json", cwd);
}

// =============================================================================
// Install identity
// =============================================================================

let cachedInstallId: string | null = null;

const INSTALL_ID_FILE = "install-id";
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * Persistent per-install UUID stored at `~/.omp/install-id`.
 *
 * Generated lazily on first call and persisted with `O_CREAT|O_EXCL` so
 * concurrent first-call races don't clobber each other (loser re-reads the
 * winner's id). Survives independently of agent state: deleting
 * `~/.omp/agent/` does not regenerate it. Server-side dedup for grievance
 * pushes (and similar telemetry) keys on this id.
 *
 * Anchored to the base config root (`~/.omp/install-id`) regardless of the
 * active profile: install identity is per-install, not per-profile, so every
 * profile shares one id and the global cache stays correct no matter the
 * profile / `getInstallId` call order.
 */
export function getInstallId(): string {
	if (cachedInstallId) return cachedInstallId;
	const filePath = path.join(getBaseConfigRoot(), INSTALL_ID_FILE);

	let observedInvalid = false;
	try {
		const existing = fs.readFileSync(filePath, "utf8").trim();
		if (UUID_RE.test(existing)) {
			cachedInstallId = existing;
			return existing;
		}
		// File present but unparseable — fall through and overwrite below.
		observedInvalid = existing.length > 0;
	} catch {}

	const next = crypto.randomUUID();
	try {
		fs.mkdirSync(path.dirname(filePath), { recursive: true });
		// If we already saw garbage in the file, unlink first so O_EXCL doesn't
		// trip on it. Ignored if the unlink races against another writer.
		if (observedInvalid) {
			try {
				fs.unlinkSync(filePath);
			} catch {}
		}
		const fd = fs.openSync(filePath, fs.constants.O_WRONLY | fs.constants.O_CREAT | fs.constants.O_EXCL, 0o600);
		try {
			fs.writeSync(fd, `${next}\n`);
		} finally {
			fs.closeSync(fd);
		}
	} catch (err) {
		// Lost the create race — re-read whatever the winner wrote.
		if ((err as NodeJS.ErrnoException).code === "EEXIST") {
			try {
				const existing = fs.readFileSync(filePath, "utf8").trim();
				if (UUID_RE.test(existing)) {
					cachedInstallId = existing;
					return existing;
				}
			} catch {}
		}
		// Any other failure: keep the generated id in-memory so the rest of
		// this process has a stable value; future processes will retry.
	}

	cachedInstallId = next;
	return next;
}

/** Test-only: clear cached install id. Never call from production code. */
export function __resetInstallIdCacheForTests(): void {
	cachedInstallId = null;
}
