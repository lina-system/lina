import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import type { AgentToolResult } from "@lina-agent-runtime/agent-core";
import { Settings } from "@lina-agent-runtime/coding-agent/config/settings";
import { createTools, type ToolSession } from "@lina-agent-runtime/coding-agent/tools";
import type { GrepToolDetails } from "@lina-agent-runtime/coding-agent/tools/details/grep";
import { GrepTool, MULTI_FILE_PER_FILE_MATCHES } from "@lina-agent-runtime/coding-agent/tools/grep";
import { setSearchGate } from "@lina-agent-runtime/coding-agent/tools/search-gate";
import { ToolAbortError, ToolError } from "@lina-agent-runtime/coding-agent/tools/tool-errors";
import type { GrepOptions, GrepResult } from "@lina-agent-runtime/natives";
import { removeWithRetries } from "@lina-agent-runtime/utils";
import { resultText as textOf, toolSession } from "../helpers/ucodingagen7";

function makeSession(cwd: string, settingsOverrides: Record<string, unknown> = {}): ToolSession {
	return toolSession(cwd, {
		getSessionSpawns: () => "*",
		settings: Settings.isolated(settingsOverrides),
	});
}

function hit(file: string, lineNumber: number, line: string): GrepResult {
	return {
		matches: [{ path: file, lineNumber, line }],
		totalMatches: 1,
		filesWithMatches: 1,
		filesSearched: 1,
		limitReached: false,
	};
}

function emptyResult(filesSearched = 1): GrepResult {
	return {
		matches: [],
		totalMatches: 0,
		filesWithMatches: 0,
		filesSearched,
		limitReached: false,
	};
}

function settledFlag(promise: Promise<unknown>): () => boolean {
	let settled = false;
	const mark = () => {
		settled = true;
	};
	void promise.then(mark, mark);
	return () => settled;
}

function makeRoots(base: string, count: number): Promise<string[]> {
	return Promise.all(
		Array.from({ length: count }, async (_, index) => {
			const dir = path.join(base, `root-${String(index).padStart(2, "0")}`);
			await Bun.write(path.join(dir, `hit-${index}.txt`), `needle from root ${index}\n`);
			return dir;
		}),
	);
}

describe("GrepTool shared scan deadline", () => {
	let root: string;

	beforeEach(async () => {
		root = await fs.mkdtemp(path.join(os.tmpdir(), "pi-grep-deadline-"));
	});

	afterEach(async () => {
		setSearchGate(undefined);
		await removeWithRetries(root);
	});

	it.each([2, 8, 32])(
		"shares one 30s budget across %i separate roots, finishes cleanup, and returns only permitted earlier hits",
		async count => {
			const dirs = await makeRoots(root, count);
			const secretDir = dirs[1]!;
			const secretName = path.basename(secretDir);
			const allowedFile = path.join(dirs[0]!, "hit-0.txt");
			const blockedFile = path.join(dirs[0]!, "secret.txt");
			await Bun.write(blockedFile, "needle PRIVATE_VALUE\n");

			setSearchGate(async request => {
				const refused = new Set<string>();
				if (request.files.has(blockedFile)) refused.add(blockedFile);
				return {
					refused,
					note: refused.size > 0 ? `Left out ${refused.size} blocked file(s).` : undefined,
				};
			});

			let clockMs = 0;
			const calls: Array<{ path: string; timeoutMs: number | undefined; maxCount: number | undefined }> = [];
			const heldCleanup = Promise.withResolvers<void>();
			const heldStarted = Promise.withResolvers<void>();
			let cleanupFinished = false;

			const tool = new GrepTool(makeSession(root), {
				timeoutMs: 30_000,
				now: () => clockMs,
				nativeGrep: async (options: GrepOptions): Promise<GrepResult> => {
					calls.push({ path: options.path, timeoutMs: options.timeoutMs, maxCount: options.maxCount });
					if (options.path === dirs[0]) {
						clockMs += 12_000;
						return {
							matches: [
								{ path: "hit-0.txt", lineNumber: 1, line: "needle from root 0" },
								{ path: "secret.txt", lineNumber: 1, line: "needle PRIVATE_VALUE" },
							],
							totalMatches: 2,
							filesWithMatches: 2,
							filesSearched: 2,
							limitReached: false,
						};
					}
					if (options.path === secretDir) {
						heldStarted.resolve();
						await heldCleanup.promise;
						clockMs += options.timeoutMs ?? 0;
						cleanupFinished = true;
						throw new Error("GenericFailure, Aborted: Timeout");
					}
					throw new Error(`Unexpected scan past deadline: ${options.path}`);
				},
			});

			const execution = tool.execute("deadline", {
				pattern: "needle",
				path: dirs.join("; "),
			});
			const isSettled = settledFlag(execution);
			await heldStarted.promise;
			await Bun.sleep(0);
			expect(isSettled()).toBe(false);

			heldCleanup.resolve();
			const result = await execution;
			const text = textOf(result);

			expect(cleanupFinished).toBe(true);
			expect(clockMs).toBe(30_000);
			expect(calls).toHaveLength(2);
			expect(calls[0]?.timeoutMs).toBe(30_000);
			expect(calls[1]?.timeoutMs).toBe(18_000);
			expect(result.details?.timedOut).toBe(true);
			expect(result.details?.truncated).toBe(true);
			expect(result.details?.files).toEqual([path.relative(root, allowedFile).replace(/\\/g, "/")]);
			expect(text).toContain("needle from root 0");
			expect(text).not.toContain("PRIVATE_VALUE");
			expect(text).not.toContain("secret.txt");
			expect(text).toContain("Left out 1 blocked file(s).");
			expect(text).toContain(`Grep timed out after 30s (1 of ${count} targets finished`);
			if (count > 2) expect(text).toContain(`${count - 2} not started`);
			else expect(text).not.toContain("not started");
			expect(text).toContain("results are incomplete");
			// Do not expose skipped target names in the timeout notice.
			const noticeLine = text.split("\n").find(line => line.startsWith("Grep timed out after")) ?? "";
			expect(noticeLine).not.toContain(secretName);
			expect(noticeLine).not.toContain("root-02");
		},
	);

	it("stops before launching later roots when an earlier target consumes the full 30s budget", async () => {
		const dirs = await makeRoots(root, 8);
		let clockMs = 0;
		const seenPaths: string[] = [];

		const tool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			now: () => clockMs,
			nativeGrep: async options => {
				seenPaths.push(options.path);
				clockMs += 30_000;
				return hit("hit-0.txt", 1, "needle from root 0");
			},
		});

		const result = await tool.execute("exhausted", { pattern: "needle", path: dirs.join("; ") });
		expect(seenPaths).toEqual([dirs[0]!]);
		expect(result.details?.timedOut).toBe(true);
		expect(result.details?.truncated).toBe(true);
		expect(textOf(result)).toContain("Grep timed out after 30s (1 of 8 targets finished, 7 not started)");
	});

	it("keeps interrupted scans, invalid patterns, timed-out empties, and complete empties distinct", async () => {
		const dirs = await makeRoots(root, 2);

		// 1. Interrupted scan rejects with ToolAbortError after draining active scan cleanup.
		const controller = new AbortController();
		const scanStarted = Promise.withResolvers<void>();
		const releaseScan = Promise.withResolvers<void>();
		let abortObserved = false;
		let scanSettled = false;
		const abortTool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			nativeGrep: async options => {
				const sig = options.signal as AbortSignal;
				sig.addEventListener(
					"abort",
					() => {
						abortObserved = true;
					},
					{ once: true },
				);
				scanStarted.resolve();
				await releaseScan.promise;
				scanSettled = true;
				throw new Error("GenericFailure, Aborted: Signal");
			},
		});
		const abortPromise = abortTool.execute("abort", { pattern: "needle", path: dirs.join("; ") }, controller.signal);
		const abortDone = settledFlag(abortPromise);
		await scanStarted.promise;
		controller.abort();
		await Bun.sleep(0);
		expect(abortObserved).toBe(true);
		expect(abortDone()).toBe(false);
		releaseScan.resolve();
		await expect(abortPromise).rejects.toBeInstanceOf(ToolAbortError);
		expect(scanSettled).toBe(true);

		// 2. Invalid regex throws ToolError("Invalid regex: ...") distinctly from timeout/abort/empty.
		const invalidRegexTool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			nativeGrep: async () => {
				throw new Error("regex parse error: unclosed character class");
			},
		});
		const regexErr = await invalidRegexTool
			.execute("bad-regex", { pattern: "[unclosed", path: dirs[0]! })
			.catch((err: unknown) => err);
		expect(regexErr).toBeInstanceOf(ToolError);
		expect((regexErr as Error).message).toBe("Invalid regex: unclosed character class");
		// Real native grep stays usable on the literal-fallback pattern.
		const realTool = new GrepTool(makeSession(root));

		// 3. Timed-out empty scan returns timedOut=true without claiming "No matches found".
		const timeoutEmptyTool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			nativeGrep: async () => {
				throw new Error("GenericFailure, Aborted: Timeout");
			},
		});
		const timedOutEmpty = await timeoutEmptyTool.execute("timeout-empty", { pattern: "needle", path: dirs[0]! });
		expect(timedOutEmpty.details?.timedOut).toBe(true);
		expect(timedOutEmpty.details?.truncated).toBe(true);
		expect(textOf(timedOutEmpty)).toContain("NOT proof of absence");
		expect(textOf(timedOutEmpty)).not.toContain("No matches found");

		// 4. Complete empty result leaves timedOut unset and reports "No matches found".
		const completeEmpty = await realTool.execute("empty", { pattern: "no-such-token-xyz", path: dirs[0]! });
		expect(completeEmpty.details?.timedOut).toBeUndefined();
		expect(completeEmpty.details?.truncated).toBe(false);
		expect(textOf(completeEmpty)).toBe("No matches found");
	});

	it("returns a partial timeout result when earlier hits were all refused by the search gate", async () => {
		const dirs = await makeRoots(root, 2);
		const blockedFile = path.join(dirs[0]!, "hit-0.txt");
		setSearchGate(async request => ({
			refused: new Set([...request.files.keys()].filter(file => file === blockedFile)),
			note: "Left out 1 refused file.",
		}));

		const tool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			nativeGrep: async options => {
				if (options.path === dirs[0]) return hit("hit-0.txt", 1, "needle secret");
				throw new Error("GenericFailure, Aborted: Timeout");
			},
		});
		const result = await tool.execute("refused-partial", { pattern: "needle", path: dirs.join("; ") });
		const text = textOf(result);
		expect(result.details?.timedOut).toBe(true);
		expect(result.details?.truncated).toBe(true);
		expect(result.details?.matchCount).toBe(0);
		expect(text).not.toContain("needle secret");
		expect(text).not.toContain("No matches found");
		expect(text).toContain("before returning permitted matches");
		expect(text).toContain("Left out 1 refused file.");
	});

	it("bounds retained hits across 32 roots to 2000 and marks incomplete coverage when later roots are skipped", async () => {
		const dirs = await makeRoots(root, 32);
		const maxCounts: Array<number | undefined> = [];
		const seenPaths: string[] = [];

		const tool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			nativeGrep: async options => {
				seenPaths.push(options.path);
				maxCounts.push(options.maxCount);
				const idx = dirs.indexOf(options.path);
				const count = Math.min(200, options.maxCount ?? 200);
				return {
					matches: Array.from({ length: count }, (_, matchIndex) => ({
						path: `f-${matchIndex}.txt`,
						lineNumber: 1,
						line: `needle root-${idx}-${matchIndex}`,
					})),
					totalMatches: count,
					filesWithMatches: count,
					filesSearched: count,
					limitReached: false,
				};
			},
		});

		const result = await tool.execute("cap", { pattern: "needle", path: dirs.join("; ") });
		const text = textOf(result);
		expect(seenPaths).toHaveLength(10);
		expect(maxCounts[0]).toBe(2000);
		expect(maxCounts[9]).toBe(200);
		expect(result.details?.truncated).toBe(true);
		expect(result.details?.timedOut).toBeUndefined();
		expect(text).toContain("Match cap (2000) reached across targets (22 of 32 targets not started)");
		expect(text).not.toContain("root-10");
	});

	it("keeps per-target range fetch budgets isolated so a peer without ranges stays at the base cap", async () => {
		const rangedFile = path.join(root, "ranged.txt");
		const plainFile = path.join(root, "plain.txt");
		await Bun.write(
			rangedFile,
			Array.from({ length: 600 }, (_, i) => (i === 549 ? "needle target line" : "needle filler")).join("\n"),
		);
		await Bun.write(plainFile, "needle plain\n");

		const seen = new Map<string, { maxCount: number | undefined; maxCountPerFile: number | undefined }>();
		const tool = new GrepTool(makeSession(root), {
			nativeGrep: async options => {
				seen.set(options.path, { maxCount: options.maxCount, maxCountPerFile: options.maxCountPerFile });
				if (options.path === rangedFile) {
					const n = Math.min(options.maxCountPerFile ?? 600, 600);
					return {
						matches: Array.from({ length: n }, (_, i) => ({
							path: rangedFile,
							lineNumber: i + 1,
							line: i === 549 ? "needle target line" : "needle filler",
						})),
						totalMatches: n,
						filesWithMatches: 1,
						filesSearched: 1,
						limitReached: n < 600,
					};
				}
				return hit(plainFile, 1, "needle plain");
			},
		});

		const result = await tool.execute("ranges", {
			pattern: "needle",
			path: "ranged.txt:549-551; plain.txt",
		});
		const text = textOf(result);
		expect(seen.get(rangedFile)).toEqual({ maxCount: 551, maxCountPerFile: 551 });
		expect(seen.get(plainFile)).toEqual({
			maxCount: MULTI_FILE_PER_FILE_MATCHES + 1,
			maxCountPerFile: MULTI_FILE_PER_FILE_MATCHES + 1,
		});
		expect(text).toContain("needle target line");
		expect(text).toContain("needle plain");
		expect(text).not.toContain("Match cap (2000)");
	});

	it("bounds the optional zero-hit gitignore probe inside the shared scan budget", async () => {
		await Bun.write(path.join(root, ".gitignore"), "ignored.log\n");
		await Bun.write(path.join(root, "ignored.log"), "needle ignored\n");
		let clockMs = 0;
		const probeTimeouts: Array<number | undefined> = [];

		const withinBudget = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			now: () => clockMs,
			nativeGrep: async options => {
				if (options.gitignore === true) {
					clockMs += 28_000;
					return emptyResult();
				}
				probeTimeouts.push(options.timeoutMs);
				return hit("ignored.log", 1, "needle ignored");
			},
		});
		const res1 = await withinBudget.execute("probe-bounded", { pattern: "needle", path: "." });
		expect(probeTimeouts).toEqual([2_000]);
		expect(textOf(res1)).toContain("Gitignored files match (e.g. ignored.log)");

		clockMs = 0;
		let probeCalled = false;
		const exhausted = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			now: () => clockMs,
			nativeGrep: async options => {
				if (options.gitignore === true) {
					clockMs += 30_000;
					return emptyResult();
				}
				probeCalled = true;
				return hit("ignored.log", 1, "needle ignored");
			},
		});
		const res2 = await exhausted.execute("probe-skipped", { pattern: "needle", path: "." });
		expect(probeCalled).toBe(false);
		expect(textOf(res2)).toContain("No matches found");
		expect(textOf(res2)).toContain("Ignored-file check skipped (scan budget exhausted).");
	});

	it("excludes time awaiting permission in the search gate from the remaining scan budget", async () => {
		const nbPath = path.join(root, "notes.ipynb");
		await Bun.write(
			nbPath,
			JSON.stringify({
				cells: [{ cell_type: "code", source: ["needle in notebook\n"], metadata: {}, outputs: [] }],
				metadata: {},
				nbformat: 4,
				nbformat_minor: 5,
			}),
		);
		let clockMs = 0;
		const seenTimeouts: Array<number | undefined> = [];
		setSearchGate(async () => {
			clockMs += 25_000;
			return { refused: new Set() };
		});

		const tool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			now: () => clockMs,
			nativeGrep: async options => {
				seenTimeouts.push(options.timeoutMs);
				clockMs += 2_000;
				return hit("notes.ipynb", 1, "needle in notebook");
			},
		});
		const result = await tool.execute("gate-wait", { pattern: "needle", path: "." });
		expect(seenTimeouts).toEqual([30_000, 28_000]);
		expect(textOf(result)).toContain("needle in notebook");
	});

	it("exercises the real tool registry and native add-on for multi-root results, dedup, pagination, ranges, and real timeout", async () => {
		const dirA = path.join(root, "a");
		const dirB = path.join(root, "b");
		await Bun.write(path.join(dirA, "shared.txt"), "needle shared\n");
		for (let i = 0; i < 25; i++) {
			await Bun.write(path.join(dirB, `f${String(i).padStart(2, "0")}.txt`), `needle ${i}\n`);
		}
		await Bun.write(path.join(root, ".gitignore"), "hidden.log\n");
		await Bun.write(path.join(root, "hidden.log"), "only-ignored-needle\n");

		const [registered] = await createTools(makeSession(root), ["grep"]);
		expect(registered?.name).toBe("grep");
		const full = (await registered!.execute("reg-full", {
			pattern: "needle",
			path: `${dirA}; ${path.join(dirA, "shared.txt")}; ${dirB}`,
		})) as AgentToolResult<GrepToolDetails>;
		expect(full.details?.matchCount).toBe(20);
		expect(full.details?.fileCount).toBe(20);
		expect(textOf(full)).toContain("Showing files 1-20 of 26. Use skip=20 for the next page");
		expect(full.details?.timedOut).toBeUndefined();
		const page2 = (await registered!.execute("reg-page-2", {
			pattern: "needle",
			path: `${dirA}; ${path.join(dirA, "shared.txt")}; ${dirB}`,
			skip: 20,
		})) as AgentToolResult<GrepToolDetails>;
		expect(page2.details?.matchCount).toBe(6);
		expect(page2.details?.fileCount).toBe(6);

		const ignored = (await registered!.execute("reg-ignored", {
			pattern: "only-ignored-needle",
			path: ".",
		})) as AgentToolResult<GrepToolDetails>;
		expect(textOf(ignored)).toContain("Gitignored files match (e.g. hidden.log)");

		// Real native add-on honors the shared short deadline and returns earlier hits.
		const heldNative = new GrepTool(makeSession(root), {
			timeoutMs: 80,
			nativeGrep: async options => {
				if (options.path === dirA) {
					return hit("shared.txt", 1, "needle shared");
				}
				const aborted = Promise.withResolvers<never>();
				const sig = options.signal as AbortSignal;
				const onAbort = () => aborted.reject(new Error("GenericFailure, Aborted: Timeout"));
				if (sig.aborted) onAbort();
				else sig.addEventListener("abort", onAbort, { once: true });
				try {
					return await aborted.promise;
				} finally {
					sig.removeEventListener("abort", onAbort);
				}
			},
		});
		const started = performance.now();
		const timedOut = await heldNative.execute("short-deadline", { pattern: "needle", path: `${dirA}; ${dirB}` });
		const elapsed = performance.now() - started;
		expect(elapsed).toBeLessThan(1500);
		expect(timedOut.details?.timedOut).toBe(true);
		expect(textOf(timedOut)).toContain("needle shared");
		expect(textOf(timedOut)).toContain("Grep timed out after 0.1s (1 of 2 targets finished");
	});

	it("applies per-file retention before charging the shared cap so a hot ranged file does not skip peers", async () => {
		const hotFile = path.join(root, "hot.txt");
		const peerFile = path.join(root, "peer.txt");
		await Bun.write(hotFile, Array.from({ length: 3000 }, (_, i) => `needle hot line ${i + 1}`).join("\n"));
		await Bun.write(peerFile, "needle peer hit\n");

		const tool = new GrepTool(makeSession(root), {
			nativeGrep: async options => {
				if (options.path === hotFile) {
					const count = Math.min(options.maxCount ?? 3000, 3000);
					return {
						matches: Array.from({ length: count }, (_, i) => ({
							path: hotFile,
							lineNumber: i + 1,
							line: `needle hot line ${i + 1}`,
						})),
						totalMatches: count,
						filesWithMatches: 1,
						filesSearched: 1,
						limitReached: false,
					};
				}
				return hit(peerFile, 1, "needle peer hit");
			},
		});

		const result = await tool.execute("hot-ranged", {
			pattern: "needle",
			path: "hot.txt:1-3000; peer.txt",
		});
		const text = textOf(result);
		expect(result.details?.files).toEqual(["hot.txt", "peer.txt"]);
		expect(text).toContain("needle peer hit");
		expect(text).toContain(`More than ${MULTI_FILE_PER_FILE_MATCHES} matches in hot.txt`);
		expect(text).not.toContain("Match cap (2000)");
	});

	it("allows overlapping duplicate hits without starving unseen files in a parent target", async () => {
		const parent = path.join(root, "a");
		const sub = path.join(parent, "sub");
		await Bun.write(path.join(sub, "seed.txt"), "needle\n");
		await Bun.write(path.join(parent, "top.txt"), "needle\n");

		const subMatches = Array.from({ length: 1650 }, (_, i) => {
			const fileIdx = Math.floor(i / 10);
			const line = (i % 10) + 1;
			return {
				path: `f${String(fileIdx).padStart(3, "0")}.txt`,
				lineNumber: line,
				line: `needle sub ${i}`,
			};
		});
		const parentDuplicates = subMatches.map(match => ({
			...match,
			path: path.join("sub", match.path),
		}));
		const parentNew = Array.from({ length: 330 }, (_, i) => {
			const fileIdx = Math.floor(i / 10);
			const line = (i % 10) + 1;
			return {
				path: `top-${String(fileIdx).padStart(2, "0")}.txt`,
				lineNumber: line,
				line: `needle top ${i}`,
			};
		});
		const allParent = [...parentDuplicates, ...parentNew];
		const seenMaxCounts: number[] = [];

		const tool = new GrepTool(makeSession(root), {
			nativeGrep: async options => {
				seenMaxCounts.push(options.maxCount ?? -1);
				const list = options.path === sub ? subMatches : allParent;
				const sliced = list.slice(0, options.maxCount ?? list.length);
				return {
					matches: sliced,
					totalMatches: sliced.length,
					filesWithMatches: new Set(sliced.map(entry => entry.path)).size,
					filesSearched: list.length,
					limitReached: sliced.length < list.length,
				};
			},
		});

		const result = await tool.execute("overlap-cap", {
			pattern: "needle",
			path: `${sub}/*.txt; ${parent}`,
			skip: 165,
		});
		const text = textOf(result);
		expect(seenMaxCounts).toEqual([2000, 2000]);
		expect(result.details?.fileCount).toBe(20);
		expect(text).toContain("Showing files 166-185 of 198. Use skip=185 for the next page");
		expect(result.details?.files).toContain("a/top-00.txt");
		expect(text).not.toContain("Match cap (2000)");
	});

	it("preserves ranged-file encounter order and page placement within an overlapping directory scan", async () => {
		const rangedPath = path.join(root, "a.txt");
		await Bun.write(rangedPath, Array.from({ length: 80 }, (_, i) => `needle line ${i + 1}`).join("\n"));
		for (let i = 0; i < 20; i++) {
			await Bun.write(path.join(root, `f${String(i).padStart(2, "0")}.txt`), `needle peer ${i}\n`);
		}

		const [registered] = await createTools(makeSession(root), ["grep"]);
		const result = (await registered!.execute("ranged-dir-order", {
			pattern: "needle",
			path: ".; a.txt:50-60",
		})) as AgentToolResult<GrepToolDetails>;
		const files = result.details?.files ?? [];
		expect(files).toHaveLength(20);
		expect(files[0]).toBe("a.txt");
		const text = textOf(result);
		expect(text).toContain("needle line 50");
		expect(text).not.toContain("needle line 1\n");
		expect(text).toContain("Showing files 1-20 of 21. Use skip=20 for the next page");
	});

	it("recomputes remaining deadline after notebook preparation and skips projection when exhausted", async () => {
		const nbPath = path.join(root, "notes.ipynb");
		await Bun.write(
			nbPath,
			JSON.stringify({
				cells: [{ cell_type: "code", source: ["needle in notebook\n"], metadata: {}, outputs: [] }],
				metadata: {},
				nbformat: 4,
				nbformat_minor: 5,
			}),
		);
		const ticks = [0, 0, 0, 0, 29_500, 30_000];
		let tickIdx = 0;
		const seenTimeouts: Array<number | undefined> = [];
		const tool = new GrepTool(makeSession(root), {
			timeoutMs: 30_000,
			now: () => ticks[Math.min(tickIdx++, ticks.length - 1)]!,
			nativeGrep: async options => {
				seenTimeouts.push(options.timeoutMs);
				return hit("notes.ipynb", 1, "needle in notebook");
			},
		});
		const result = await tool.execute("nb-deadline", { pattern: "needle", path: "." });
		expect(seenTimeouts).toEqual([30_000]);
		expect(result.details?.timedOut).toBe(true);
		expect(result.details?.truncated).toBe(true);
		expect(textOf(result)).toContain("Grep timed out after 30s");
	});
});
