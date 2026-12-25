/**
 * Measures the cost of guarded `ArtifactManager.save()` writes across synthetic session trees
 * of 10, 100, 1,000, and 10,000 files at fixed depth 3 (`<session>/local/bXX/sYY/fZZZZ.log`).
 *
 * Compares:
 * - macOS default guard path (`platform: "darwin"`, `osConfined: false`, locked `0500`/`0400` tree)
 * - Kernel-confined path (`platform: "linux"`, `osConfined: true`, matching `isOsScratchConfined`,
 *   default owner `0700`/`0600` modes with guard pass-through)
 *
 * Usage (from `agent-runtime/`):
 *   bun run lina/bench/session-guard-write.ts [--sizes 10,100,1000,10000] [--samples 20] [--warmup 3] [--json out.json]
 */
import { spyOn } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { ArtifactManager } from "../../packages/coding-agent/src/session/artifacts";
import { isOsScratchConfined, lockSessionTree, SessionFolderGuard, unlockSessionTree } from "../session-guard";

type GuardMode = "macos-guarded" | "kernel-confined";
type Pattern = "isolated" | "overlapping-4";

interface Stats {
	n: number;
	min: number;
	p50: number;
	p95: number;
	max: number;
	mean: number;
}

interface SyscallCounts {
	readdir: number;
	lstat: number;
	chmod: number;
	batchesMeasured: number;
	writesMeasured: number;
	fullShare: boolean;
}

interface ScenarioResult {
	size: number;
	dirs: number;
	mode: GuardMode;
	pattern: Pattern;
	concurrency: number;
	batchMs: Stats;
	perWriteLatencyMs: Stats;
	amortizedPerWriteMs: Stats;
	syscallsPerBatch: SyscallCounts;
	syscallsPerWrite: { readdir: number; lstat: number; chmod: number };
	/** Number of batches in the un-spied timing pass that used the locked state as expected. */
	verifiedLockedAfterBatch: boolean;
	verifiedDefaultModePreserved: boolean;
}

interface WholeTurnShareRow {
	size: number;
	pattern: Pattern;
	macosP50Ms: number;
	kernelP50Ms: number;
	saveableCeilingP50Ms: number;
	saveableCeilingP95Ms: number;
	sharesPctByTurnMs: Record<string, { p50: number; p95: number }>;
}

interface BenchReport {
	meta: {
		platform: NodeJS.Platform;
		arch: string;
		osRelease: string;
		bunVersion: string;
		payloadBytes: number;
		fixedDepth: number;
		maxFilesPerLeafDir: number;
		overlapConcurrency: number;
		samples: number;
		warmup: number;
		loadAvg1m: number;
		referenceTurnMs: number[];
		defaultMacosGuardEnabled: boolean;
		landlockEnvDetected: boolean;
	};
	results: ScenarioResult[];
	wholeTurnShares: WholeTurnShareRow[];
}

const FIXED_DEPTH = 3;
const MAX_FILES_PER_LEAF_DIR = 100;
const LEAF_DIRS_PER_BUCKET = 10;
const OVERLAP_CONCURRENCY = 4;
const PAYLOAD_BYTES = 32 * 1024;
const REFERENCE_TURN_MS = [1_000, 3_000, 10_000, 30_000];
const DEFAULT_SIZES = [10, 100, 1_000, 10_000];
const DEFAULT_SAMPLES = 20;
const DEFAULT_WARMUP = 3;

const PAYLOAD = "A".repeat(PAYLOAD_BYTES);

function parseArgs(argv: string[]): { sizes: number[]; samples: number; warmup: number; jsonPath?: string } {
	let sizes = DEFAULT_SIZES;
	let samples = DEFAULT_SAMPLES;
	let warmup = DEFAULT_WARMUP;
	let jsonPath: string | undefined;
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i];
		if (arg === "--sizes") {
			sizes = argv[++i]
				.split(",")
				.map(s => Number.parseInt(s.trim(), 10))
				.filter(n => Number.isFinite(n) && n > 0);
		} else if (arg === "--samples") {
			samples = Number.parseInt(argv[++i], 10);
		} else if (arg === "--warmup") {
			warmup = Number.parseInt(argv[++i], 10);
		} else if (arg === "--json") {
			jsonPath = argv[++i];
		} else {
			throw new Error(`Unknown argument: ${arg}`);
		}
	}
	if (sizes.length === 0) throw new Error("At least one positive size is required");
	if (!Number.isFinite(samples) || samples < 1) throw new Error("--samples must be >= 1");
	if (!Number.isFinite(warmup) || warmup < 0) throw new Error("--warmup must be >= 0");
	return { sizes, samples, warmup, jsonPath };
}

function round(value: number, digits = 3): number {
	const factor = 10 ** digits;
	return Math.round(value * factor) / factor;
}

/** Nearest-rank percentile matching `docs/core/bench.md`. */
function summarize(values: number[]): Stats {
	const sorted = [...values].sort((a, b) => a - b);
	const n = sorted.length;
	const percentile = (p: number): number => {
		const rank = Math.ceil((p / 100) * n);
		return sorted[Math.min(Math.max(rank - 1, 0), n - 1)];
	};
	const sum = sorted.reduce((acc, v) => acc + v, 0);
	return {
		n,
		min: round(sorted[0]),
		p50: round(percentile(50)),
		p95: round(percentile(95)),
		max: round(sorted[n - 1]),
		mean: round(sum / n),
	};
}

/**
 * Seeds `fileCount` synthetic files at exact depth 3 relative to `sessionFolder`:
 * `<sessionFolder>/local/bXX/sYY/fZZZZ.log`, with at most `MAX_FILES_PER_LEAF_DIR` files per leaf
 * directory and `LEAF_DIRS_PER_BUCKET` leaf directories per bucket.
 */
async function seedTree(
	sessionFolder: string,
	fileCount: number,
): Promise<{ localDir: string; dirs: number; sampleFile: string }> {
	const localDir = path.join(sessionFolder, "local");
	await fs.mkdir(localDir, { recursive: true });
	const leafDirCount = Math.ceil(fileCount / MAX_FILES_PER_LEAF_DIR);
	const bucketCount = Math.ceil(leafDirCount / LEAF_DIRS_PER_BUCKET);
	const createdLeaves: string[] = [];
	for (let leaf = 0; leaf < leafDirCount; leaf++) {
		const bucket = Math.floor(leaf / LEAF_DIRS_PER_BUCKET);
		const sub = leaf % LEAF_DIRS_PER_BUCKET;
		const dir = path.join(localDir, `b${String(bucket).padStart(2, "0")}`, `s${String(sub).padStart(2, "0")}`);
		await fs.mkdir(dir, { recursive: true });
		createdLeaves.push(dir);
	}
	let sampleFile = "";
	const writeBatchSize = 64;
	for (let start = 0; start < fileCount; start += writeBatchSize) {
		const end = Math.min(start + writeBatchSize, fileCount);
		const ops: Promise<number>[] = [];
		for (let i = start; i < end; i++) {
			const leafIndex = Math.floor(i / MAX_FILES_PER_LEAF_DIR);
			const filePath = path.join(createdLeaves[leafIndex], `f${String(i).padStart(4, "0")}.log`);
			if (i === 0) sampleFile = filePath;
			ops.push(Bun.write(filePath, `seed-${i}\n`));
		}
		await Promise.all(ops);
	}
	// sessionFolder + local + buckets + leaves
	const dirs = 2 + bucketCount + leafDirCount;
	return { localDir, dirs, sampleFile };
}

function createGuardAndManager(
	sessionFolder: string,
	localDir: string,
	mode: GuardMode,
): { guard: SessionFolderGuard; artifacts: ArtifactManager } {
	const guard =
		mode === "macos-guarded"
			? new SessionFolderGuard(sessionFolder, { platform: "darwin", osConfined: false })
			: new SessionFolderGuard(sessionFolder, { platform: "linux", osConfined: true });
	const artifacts = new ArtifactManager(
		localDir,
		sessionFolder,
		undefined,
		async texts => [...texts],
		fn => guard.withWrite(fn),
	);
	return { guard, artifacts };
}

async function resetWrittenFiles(
	sessionFolder: string,
	localDir: string,
	ids: string[],
	mode: GuardMode,
): Promise<void> {
	if (mode === "macos-guarded") {
		await unlockSessionTree(sessionFolder);
	}
	await Promise.all(ids.map(id => fs.rm(path.join(localDir, `${id}.log`), { force: true })));
	if (mode === "macos-guarded") {
		await lockSessionTree(sessionFolder);
	}
}

async function prepareMode(sessionFolder: string, mode: GuardMode): Promise<void> {
	if (mode === "macos-guarded") {
		await lockSessionTree(sessionFolder);
		return;
	}
	await unlockSessionTree(sessionFolder);
}

/**
 * Counts `readdir`, `lstat`, and `chmod` invocations on `node:fs/promises` during one call,
 * kept strictly separate from timing passes so wrappers never distort latency percentiles.
 */
async function countFsCalls<T>(
	fn: () => Promise<T>,
): Promise<{ result: T; readdir: number; lstat: number; chmod: number }> {
	const origReaddir = fs.readdir;
	const origLstat = fs.lstat;
	const origChmod = fs.chmod;
	let readdir = 0;
	let lstat = 0;
	let chmod = 0;
	const readdirSpy = spyOn(fs, "readdir").mockImplementation(((...args: Parameters<typeof origReaddir>) => {
		readdir++;
		return origReaddir(...args);
	}) as typeof fs.readdir);
	const lstatSpy = spyOn(fs, "lstat").mockImplementation(((...args: Parameters<typeof origLstat>) => {
		lstat++;
		return origLstat(...args);
	}) as typeof fs.lstat);
	const chmodSpy = spyOn(fs, "chmod").mockImplementation(((...args: Parameters<typeof origChmod>) => {
		chmod++;
		return origChmod(...args);
	}) as typeof fs.chmod);
	try {
		const result = await fn();
		return { result, readdir, lstat, chmod };
	} finally {
		readdirSpy.mockRestore();
		lstatSpy.mockRestore();
		chmodSpy.mockRestore();
	}
}

async function runScenario(
	size: number,
	mode: GuardMode,
	pattern: Pattern,
	samples: number,
	warmup: number,
): Promise<ScenarioResult> {
	const concurrency = pattern === "isolated" ? 1 : OVERLAP_CONCURRENCY;
	const root = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "lina-guard-bench-")));
	const sessionFolder = path.join(root, "session");
	try {
		const { localDir, dirs, sampleFile } = await seedTree(sessionFolder, size);
		const { guard, artifacts } = createGuardAndManager(sessionFolder, localDir, mode);
		await prepareMode(sessionFolder, mode);

		const runOnceTimed = async (): Promise<{ batchMs: number; latencies: number[]; ids: string[] }> => {
			const batchStart = performance.now();
			const writes = Array.from({ length: concurrency }, async () => {
				const start = performance.now();
				const id = await artifacts.save(PAYLOAD);
				if (id === undefined) throw new Error("ArtifactManager.save returned undefined");
				return { id, elapsed: performance.now() - start };
			});
			const done = await Promise.all(writes);
			const batchMs = performance.now() - batchStart;
			return {
				batchMs,
				latencies: done.map(item => item.elapsed),
				ids: done.map(item => item.id),
			};
		};

		// Warm up memoized directory scan in ArtifactManager and OS metadata caches.
		for (let w = 0; w < warmup; w++) {
			const { ids } = await runOnceTimed();
			await resetWrittenFiles(sessionFolder, localDir, ids, mode);
		}

		const batchTimes: number[] = [];
		const perWriteLatencies: number[] = [];
		const amortizedTimes: number[] = [];
		let verifiedLockedAfterBatch = true;
		let verifiedDefaultModePreserved = true;

		for (let s = 0; s < samples; s++) {
			const { batchMs, latencies, ids } = await runOnceTimed();
			batchTimes.push(batchMs);
			perWriteLatencies.push(...latencies);
			amortizedTimes.push(batchMs / concurrency);
			if (s === 0) {
				const rootMode = (await fs.lstat(sessionFolder)).mode & 0o777;
				const seedMode = (await fs.lstat(sampleFile)).mode & 0o777;
				const writtenMode = (await fs.lstat(path.join(localDir, `${ids[0]}.log`))).mode & 0o777;
				if (mode === "macos-guarded") {
					verifiedLockedAfterBatch = rootMode === 0o500 && seedMode === 0o400 && writtenMode === 0o400;
					verifiedDefaultModePreserved = writtenMode === 0o400;
				} else {
					verifiedLockedAfterBatch = false;
					verifiedDefaultModePreserved =
						rootMode === 0o700 && seedMode === 0o600 && (writtenMode & 0o200) === 0o200;
				}
			}
			await resetWrittenFiles(sessionFolder, localDir, ids, mode);
		}

		// Separate syscall counting pass (1 batch after warmup, zero timing impact).
		const counted = await countFsCalls(async () => {
			const ids = await Promise.all(
				Array.from({ length: concurrency }, async () => {
					const id = await artifacts.save(PAYLOAD);
					if (id === undefined) throw new Error("ArtifactManager.save returned undefined");
					return id;
				}),
			);
			return ids;
		});
		await resetWrittenFiles(sessionFolder, localDir, counted.result, mode);
		await guard.close();

		// Full sharing for macos-guarded means 1 unlock walk (`dirs` readdir) + 1 endWrite root check (1 readdir)
		// + 1 lock walk (`dirs` readdir) = `2 * dirs + 1`.
		const expectedFullShareReaddir = mode === "macos-guarded" ? 2 * dirs + 1 : 0;
		const fullShare = mode === "kernel-confined" || counted.readdir === expectedFullShareReaddir;

		return {
			size,
			dirs,
			mode,
			pattern,
			concurrency,
			batchMs: summarize(batchTimes),
			perWriteLatencyMs: summarize(perWriteLatencies),
			amortizedPerWriteMs: summarize(amortizedTimes),
			syscallsPerBatch: {
				readdir: counted.readdir,
				lstat: counted.lstat,
				chmod: counted.chmod,
				batchesMeasured: 1,
				writesMeasured: concurrency,
				fullShare,
			},
			syscallsPerWrite: {
				readdir: round(counted.readdir / concurrency, 2),
				lstat: round(counted.lstat / concurrency, 2),
				chmod: round(counted.chmod / concurrency, 2),
			},
			verifiedLockedAfterBatch,
			verifiedDefaultModePreserved,
		};
	} finally {
		await unlockSessionTree(root).catch(() => {});
		await fs.rm(root, { recursive: true, force: true, maxRetries: 3 });
	}
}

function buildWholeTurnShares(results: ScenarioResult[], sizes: number[]): WholeTurnShareRow[] {
	const rows: WholeTurnShareRow[] = [];
	for (const size of sizes) {
		for (const pattern of ["isolated", "overlapping-4"] as const) {
			const mac = results.find(r => r.size === size && r.pattern === pattern && r.mode === "macos-guarded");
			const kernel = results.find(r => r.size === size && r.pattern === pattern && r.mode === "kernel-confined");
			if (!mac || !kernel) continue;
			const ceilingP50 = round(Math.max(0, mac.batchMs.p50 - kernel.batchMs.p50));
			const ceilingP95 = round(Math.max(0, mac.batchMs.p95 - kernel.batchMs.p95));
			const sharesPctByTurnMs: Record<string, { p50: number; p95: number }> = {};
			for (const turnMs of REFERENCE_TURN_MS) {
				sharesPctByTurnMs[String(turnMs)] = {
					p50: round((ceilingP50 / turnMs) * 100, 3),
					p95: round((ceilingP95 / turnMs) * 100, 3),
				};
			}
			rows.push({
				size,
				pattern,
				macosP50Ms: mac.batchMs.p50,
				kernelP50Ms: kernel.batchMs.p50,
				saveableCeilingP50Ms: ceilingP50,
				saveableCeilingP95Ms: ceilingP95,
				sharesPctByTurnMs,
			});
		}
	}
	return rows;
}

function printSummary(report: BenchReport): void {
	console.log(
		`Session guard artifact write bench | ${report.meta.platform}/${report.meta.arch} | bun ${report.meta.bunVersion} | payload ${report.meta.payloadBytes}B | depth ${report.meta.fixedDepth} | samples=${report.meta.samples} warmup=${report.meta.warmup}`,
	);
	console.log(
		`defaultMacosGuardEnabled=${report.meta.defaultMacosGuardEnabled} landlockEnvDetected=${report.meta.landlockEnvDetected} loadAvg1m=${report.meta.loadAvg1m}`,
	);
	console.log("");
	console.log(
		"| files | dirs | mode | pattern | batch p50 (ms) | batch p95 (ms) | amort p50 (ms) | readdir/batch | lstat/batch | chmod/batch | fullShare | modesOK |",
	);
	console.log("| ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |");
	for (const r of report.results) {
		console.log(
			`| ${r.size} | ${r.dirs} | ${r.mode} | ${r.pattern} | ${r.batchMs.p50} | ${r.batchMs.p95} | ${r.amortizedPerWriteMs.p50} | ${r.syscallsPerBatch.readdir} | ${r.syscallsPerBatch.lstat} | ${r.syscallsPerBatch.chmod} | ${r.syscallsPerBatch.fullShare} | ${r.verifiedDefaultModePreserved} |`,
		);
	}
	console.log("");
	console.log(
		"| files | pattern | saveable p50 (ms) | saveable p95 (ms) | % of 1s turn (p50/p95) | % of 3s turn (p50/p95) | % of 10s turn (p50/p95) | % of 30s turn (p50/p95) |",
	);
	console.log("| ---: | --- | ---: | ---: | --- | --- | --- | --- |");
	for (const row of report.wholeTurnShares) {
		const fmt = (ms: number): string => {
			const s = row.sharesPctByTurnMs[String(ms)];
			return `${s.p50}% / ${s.p95}%`;
		};
		console.log(
			`| ${row.size} | ${row.pattern} | ${row.saveableCeilingP50Ms} | ${row.saveableCeilingP95Ms} | ${fmt(1000)} | ${fmt(3000)} | ${fmt(10000)} | ${fmt(30000)} |`,
		);
	}
}

async function main(): Promise<void> {
	const { sizes, samples, warmup, jsonPath } = parseArgs(process.argv.slice(2));
	const results: ScenarioResult[] = [];
	for (const size of sizes) {
		for (const pattern of ["isolated", "overlapping-4"] as const) {
			for (const mode of ["macos-guarded", "kernel-confined"] as const) {
				results.push(await runScenario(size, mode, pattern, samples, warmup));
			}
		}
	}
	const report: BenchReport = {
		meta: {
			platform: process.platform,
			arch: process.arch,
			osRelease: os.release(),
			bunVersion: Bun.version,
			payloadBytes: PAYLOAD_BYTES,
			fixedDepth: FIXED_DEPTH,
			maxFilesPerLeafDir: MAX_FILES_PER_LEAF_DIR,
			overlapConcurrency: OVERLAP_CONCURRENCY,
			samples,
			warmup,
			loadAvg1m: round(os.loadavg()[0], 2),
			referenceTurnMs: REFERENCE_TURN_MS,
			defaultMacosGuardEnabled: new SessionFolderGuard(os.tmpdir(), { platform: "darwin" }).enabled,
			landlockEnvDetected: isOsScratchConfined("linux", { LINA_LANDLOCK_FD: "7", LINA_WRITE_ROOT: os.tmpdir() }),
		},
		results,
		wholeTurnShares: buildWholeTurnShares(results, sizes),
	};
	printSummary(report);
	if (jsonPath) {
		await Bun.write(jsonPath, `${JSON.stringify(report, null, "\t")}\n`);
	}
}

await main();
