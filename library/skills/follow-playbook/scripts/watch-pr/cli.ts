import { setTimeout as delay } from "node:timers/promises";
import { parseArgs as nodeParseArgs } from "node:util";
import { GhGitHubReader, WatcherQueryError, discoverStack, resolveChecks, resolveContext, resolveReviewThreads } from "./github.ts";
import type * as T from "./types.ts";
import { nonEmpty, parsePrNumber } from "./types.ts";

// --- Render ---
export const renderJson = (verdict: T.WatcherVerdict): string => `${JSON.stringify(verdict)}\n`;
const plural = (n: number, word: string): string => `${n} ${word}${n === 1 ? "" : "s"}`;
function ciCell(row: T.PrSnapshot): string {
  if (row.kind !== "open") return "\u2014";
  const was = row.ci.hadPreviousPassingCi ? ", was ✅" : "";
  switch (row.ci.kind) {
    case "ci-clean": return "✅";
    case "ci-pending": return `⏳ ${row.ci.pending.length} pending${was}`;
    case "ci-failing": return `❌ ${row.ci.failed.length} failed${row.ci.pending.length ? `, ${row.ci.pending.length} pending` : ""}${was}`;
    case "ci-github-rejected": return `❌ GitHub reports failing checks${was}`;
  }
}
const reviewCell = (row: T.PrSnapshot): string => row.kind !== "open" ? "\u2014" : row.reviewAutomationRunning ? (row.threads.length ? `🤖 running, ${row.threads.length} open` : "🤖 running") : (row.threads.length ? `📝 ${row.threads.length} open` : "✅");
const mergeCell = (row: T.PrSnapshot): string => row.kind === "merged" ? "✅ merged" : row.kind === "closed" ? "❌ closed" : row.facts.isDraft ? "⏸ draft" : row.facts.reviewDecision === "CHANGES_REQUESTED" ? "⚠️ changes requested" : (row.facts.mergeable === "CONFLICTING" || row.facts.mergeStateStatus === "DIRTY" || row.facts.mergeStateStatus === "CONFLICTING") ? "⚠️ conflict" : "✅";

export function renderStatusTable(rows: T.NonEmpty<T.PrSnapshot>): string {
  const lines = ["| PR | CI | Review | Merge |", "| --- | --- | --- | --- |", ...rows.map((r) => `| [#${r.context.number}](https://github.com/${r.context.owner}/${r.context.repo}/pull/${r.context.number}) | ${ciCell(r)} | ${reviewCell(r)} | ${mergeCell(r)} |`)];
  return `${lines.join("\n")}\n`;
}
const threadLine = (t: T.ReviewThread): string => { const c = t.firstComment; return `${t.id} ${c?.path ?? "None"} ${c?.line ?? "None"} ${c?.authorLogin ?? "None"} isBugBot=${t.isBugbot} bugbotReviewPasses=${t.bugbotReviewPasses} ${(c?.body ?? "").split(/\r?\n/, 1)[0]?.slice(0, 180) ?? ""}`; };
const GATE_ACTIONS: Record<T.MergeGateReason, string> = { "closed-without-merge": "restore or remove the closed PR from the queued stack", "draft-pr": "mark the PR ready for review before waiting for the merge queue", "changes-requested": "resolve the changes-requested review before waiting for the merge queue" };

function renderBlocker(b: T.MergeBlocker | Extract<T.BlockerVerdict, { readonly exitCode: 7 }>["blocker"]): string {
  switch (b.kind) {
    case "merge-conflicts": return `BLOCKER: merge-conflicts\npr=${b.pr.number}\nmergeable=${b.facts.mergeable}\nmergeStateStatus=${b.facts.mergeStateStatus}\naction=resolve merge conflicts before waiting for CI`;
    case "review-threads": return ["BLOCKER: review-threads", `pr=${b.pr.number}`, `unresolved=${b.threads.length}`, ...b.threads.map(threadLine)].join("\n");
    case "failing-checks": {
      const failed = b.ci.kind === "ci-failing" ? b.ci.failed : [], details = failed.map((c) => `${c.name} ${c.reportedState} ${c.description} ${c.link}`);
      if (b.ci.kind === "ci-github-rejected") details.push(`mergeStateStatus=${b.ci.github.mergeStateStatus}`, `headRollupState=${b.ci.github.headRollupState}`);
      return ["BLOCKER: failing-checks", `pr=${b.pr.number}`, `failed=${failed.length}`, ...details].join("\n");
    }
    case "merge-gate": return `BLOCKER: ${b.reason}\npr=${b.pr.number}\naction=${GATE_ACTIONS[b.reason]}`;
    case "status-query": return `BLOCKER: status-query\nfailures=${b.failures}\ndetail=${b.failure.detail}\naction=verify current PR context, GitHub authentication, and API availability, then rearm`;
  }
}
export function renderPretty(v: T.WatcherVerdict): string {
  switch (v.kind) {
    case "QUEUE": return `QUEUE: captured ${plural(v.queue.length, "PR")} bottom-to-top: ${v.queue.map((pr) => `#${pr.number}`).join(",")}\n`;
    case "STATUS": return renderStatusTable(v.rows);
    case "WAITING": return v.reason.kind === "pending-checks" ? `WAITING: frontier=#${v.frontier.number}; ${plural(v.reason.pending.length, "check")} pending\n` : `WAITING: frontier=#${v.frontier.number} is blocker-free; waiting for merge queue (${plural(v.reason.unmergedCount, "PR")} unmerged)\n`;
    case "ADVANCE": return `ADVANCE: merged #${v.merged.number}; next=#${v.frontier.number}; remaining=${v.remaining}\n`;
    case "RETRY": return `RETRY: GitHub status query failed; retrying in ${v.retryInSeconds}s\ndetail=${v.failure.detail}\n`;
    case "BLOCKER": return `${renderBlocker(v.blocker)}\n`;
    case "READY": {
      const detail = v.scope.kind === "single" && v.scope.pr.kind === "ready-pr" ? `\nmergeStateStatus=${v.scope.pr.proof.ci.github.mergeStateStatus}\nreviewDecision=${v.scope.pr.proof.gate.reviewDecision}\nisDraft=${v.scope.pr.proof.gate.draft === "draft-allowed"}${v.scope.pr.proof.gate.draft === "draft-allowed" ? "\nnote=draft allowed (--allow-draft); leave draft \u2014 do not mark ready" : ""}` : "";
      return `READY: no merge conflicts, no unresolved review threads, no failing or pending checks${detail}\n`;
    }
    case "COMPLETE": return `COMPLETE: queued stack merged (${plural(v.queue.length, "PR")})\n`;
    case "TIMEOUT": return v.reason.kind === "pending-checks" ? "TIMEOUT: checks still pending\n" : v.reason.kind === "status-unavailable" ? "TIMEOUT: GitHub status remained unavailable\n" : `TIMEOUT: queued stack still has ${plural(v.reason.unmergedCount, "PR")} unmerged; frontier=#${v.reason.frontier.number}\n`;
  }
}

// --- Policy ---
export function assessGitHubMerge(args: { readonly mergeStateStatus: T.MergeStateStatus; readonly headRollupState: T.RollupState }): T.GitHubMergeAssessment {
  if (args.mergeStateStatus === "BLOCKED") {
    return args.headRollupState === "ERROR" || args.headRollupState === "FAILURE"
      ? { kind: "refused", mergeStateStatus: args.mergeStateStatus, headRollupState: args.headRollupState }
      : { kind: "allowed", basis: "rollup", mergeStateStatus: args.mergeStateStatus, headRollupState: args.headRollupState };
  }
  return { kind: "allowed", basis: "merge-state", mergeStateStatus: args.mergeStateStatus, headRollupState: args.headRollupState };
}
async function mergeAssessment(reader: T.GitHubReader, facts: T.PullRequestFacts) {
  const commits = await reader.commitRollups(facts.context), headRollupState = facts.headRefOid === null ? null : (commits.find((c) => c.oid === facts.headRefOid)?.state ?? null);
  return { hadPreviousPassingCi: commits.some((c) => c.oid !== facts.headRefOid && c.state === "SUCCESS"), github: assessGitHubMerge({ mergeStateStatus: facts.mergeStateStatus, headRollupState }) };
}
const AUTOMATION_TOKENS = ["bugbot", "security review", "pr review automation", "review automation"] as const;
export async function readSnapshot(args: { readonly reader: T.GitHubReader; readonly context: T.PrContext; readonly pendingHistory: "include" | "omit"; readonly allowDraft: boolean }): Promise<T.PrSnapshot> {
  const facts = await args.reader.pullRequest(args.context);
  if (facts.state === "MERGED" || facts.mergedAt !== null) return { kind: "merged", context: args.context, facts };
  if (facts.state === "CLOSED") return { kind: "closed", context: args.context, facts };
  const threads = await resolveReviewThreads(args.reader, args.context), checks = await resolveChecks(args.reader, args.context);
  const failed = nonEmpty(checks.checks.filter((c): c is T.FailedCheck => c.kind === "failed")), pending = nonEmpty(checks.checks.filter((c): c is T.PendingCheck => c.kind === "pending"));
  let ci: T.CiState;
  if (failed === null && pending !== null && args.pendingHistory === "omit") ci = { kind: "ci-pending", source: checks.source, all: checks.checks, failed: [], pending, hadPreviousPassingCi: false };
  else {
    const merge = await mergeAssessment(args.reader, facts), base = { source: checks.source, all: checks.checks, hadPreviousPassingCi: merge.hadPreviousPassingCi };
    if (failed !== null) ci = { ...base, kind: "ci-failing", failed, pending: pending ?? [], github: merge.github };
    else if (merge.github.kind === "refused") ci = { ...base, kind: "ci-github-rejected", failed: [], pending: pending ?? [], github: merge.github };
    else if (pending !== null) ci = { ...base, kind: "ci-pending", failed: [], pending };
    else ci = { ...base, kind: "ci-clean", failed: [], pending: [], github: merge.github };
  }
  return { kind: "open", context: args.context, facts, threads, ci, reviewAutomationRunning: checks.checks.some((c) => c.kind === "pending" && AUTOMATION_TOKENS.some((t) => c.name.toLowerCase().includes(t))) };
}

const conflictBlocker = (r: T.PrSnapshot): T.MergeBlocker | null => r.kind === "open" && (r.facts.mergeable === "CONFLICTING" || r.facts.mergeStateStatus === "DIRTY" || r.facts.mergeStateStatus === "CONFLICTING") ? { kind: "merge-conflicts", pr: r.context, facts: r.facts } : null;
const threadBlocker = (r: T.PrSnapshot): T.MergeBlocker | null => { if (r.kind !== "open") return null; const threads = nonEmpty(r.threads); return threads ? { kind: "review-threads", pr: r.context, threads } : null; };
const ciBlocker = (r: T.PrSnapshot): T.MergeBlocker | null => r.kind === "open" && (r.ci.kind === "ci-failing" || r.ci.kind === "ci-github-rejected") ? { kind: "failing-checks", pr: r.context, ci: r.ci } : null;
function gateReason(r: T.PrSnapshot, allowDraft: boolean): T.MergeGateReason | null {
  if (r.kind === "merged") return null;
  if (r.kind === "closed") return "closed-without-merge";
  if (r.facts.isDraft && !allowDraft) return "draft-pr";
  return r.facts.reviewDecision === "CHANGES_REQUESTED" ? "changes-requested" : null;
}
function gateBlocker(r: T.PrSnapshot, allowDraft: boolean): T.MergeBlocker | null {
  const reason = gateReason(r, allowDraft);
  return reason === null || (reason === "draft-pr" && r.kind === "open" && r.ci.kind === "ci-pending") ? null : { kind: "merge-gate", pr: r.context, reason };
}
function readyContribution(r: T.PrSnapshot, allowDraft: boolean): T.ReadyPr | T.MergedPr | null {
  if (r.kind === "merged") return { kind: "merged-pr", context: r.context, mergedAt: r.facts.mergedAt };
  if (r.kind !== "open" || r.ci.kind !== "ci-clean" || r.threads.length !== 0 || conflictBlocker(r) !== null || gateReason(r, allowDraft) !== null) return null;
  const reviewDecision = r.facts.reviewDecision; if (reviewDecision === "CHANGES_REQUESTED") return null;
  return { kind: "ready-pr", context: r.context, proof: { mergeability: "clear", threads: [], ci: r.ci, gate: { state: "OPEN", reviewDecision, draft: r.facts.isDraft ? "draft-allowed" : "not-draft" } } };
}
export function classifyPr(row: T.PrSnapshot, allowDraft = false): T.PrDecision {
  for (const check of [conflictBlocker, threadBlocker, ciBlocker, (r: T.PrSnapshot) => gateBlocker(r, allowDraft)]) { const b = check(row); if (b) return { kind: "blocker", blocker: b }; }
  if (row.kind === "open" && row.ci.kind === "ci-pending") return { kind: "waiting", frontier: row.context, pending: row.ci.pending };
  const ready = readyContribution(row, allowDraft); if (!ready) throw new Error("snapshot has no classified decision");
  return ready.kind === "merged-pr" ? { kind: "merged", pr: ready } : { kind: "ready", pr: ready };
}
export function selectTierMajorStackDecision(rows: T.NonEmpty<T.PrSnapshot>, allowDraft = false): T.StackDecision {
  for (const tier of [conflictBlocker, threadBlocker, ciBlocker, (r: T.PrSnapshot) => gateBlocker(r, allowDraft)]) for (const row of rows) { const b = tier(row); if (b) return { kind: "blocker", blocker: b }; }
  for (const row of rows) if (row.kind === "open" && row.ci.kind === "ci-pending") return { kind: "waiting", frontier: row.context, pending: row.ci.pending };
  const prs = nonEmpty(rows.map((r) => readyContribution(r, allowDraft)).filter((r): r is T.ReadyPr | T.MergedPr => r !== null));
  if (!prs || prs.length !== rows.length) throw new Error("stack has no classified decision");
  return { kind: "clear", prs };
}

export const queryBackoffSeconds = (interval: number, failures: number): number => Math.min(Math.max(interval, 60) * 2 ** (failures - 1), 300);
interface Envelope<M extends T.WatchMode> { readonly schemaVersion: 1; readonly sequence: number; readonly observedAt: string; readonly mode: M; }
type Payload<V> = V extends unknown ? Omit<V, keyof Envelope<T.WatchMode>> : never;
type VerdictPayload = Payload<T.WatcherVerdict>;
export interface VerdictStamp<M extends T.WatchMode = T.WatchMode> {
  <const P extends VerdictPayload>(payload: P): Envelope<M> & P;
  <const P extends VerdictPayload, M2 extends T.WatchMode>(payload: P, mode: M2): Envelope<M2> & P;
}
export function verdictFactory<M extends T.WatchMode>(clock: WatchClock, mode: M): VerdictStamp<M> {
  let sequence = 0;
  function stamp<const P extends VerdictPayload>(payload: P): Envelope<M> & P;
  function stamp<const P extends VerdictPayload, M2 extends T.WatchMode>(payload: P, mode: M2): Envelope<M2> & P;
  function stamp<const P extends VerdictPayload>(payload: P, override?: T.WatchMode): Envelope<T.WatchMode> & P {
    return { schemaVersion: 1, sequence: (sequence += 1), observedAt: clock.observedAt(), mode: override ?? mode, ...payload };
  }
  return stamp;
}
function blockerVerdict(stamp: VerdictStamp, blocker: T.MergeBlocker): T.BlockerVerdict {
  const exit = { "merge-conflicts": 2, "review-threads": 3, "failing-checks": 4, "merge-gate": 6 }[blocker.kind];
  return stamp({ kind: "BLOCKER", terminal: true, exitCode: exit, blocker } as Payload<T.BlockerVerdict>) as T.BlockerVerdict;
}
export const statusQueryVerdict = (stamp: VerdictStamp, failures: number, failure: T.QueryFailure): T.BlockerVerdict =>
  stamp({ kind: "BLOCKER", terminal: true, exitCode: 7, blocker: { kind: "status-query", failures, failure } });
export interface WatchClock { now(): number; observedAt(): string; sleep(seconds: number): Promise<void>; }
export interface RunDependencies { readonly reader: T.GitHubReader; readonly clock: WatchClock; readonly emit: (verdict: T.ProgressVerdict) => void; }
const deadlinePassed = (started: number, options: T.PollingOptions, now: number): boolean => options.timeout > 0 && now - started >= options.timeout;
type StepResult<V> = { readonly kind: "terminal"; readonly verdict: V } | { readonly kind: "sleep"; readonly seconds: number; readonly onDeadline?: () => V } | { readonly kind: "continue" };

async function pollUntilTerminal<V>(args: { readonly dependencies: RunDependencies; readonly options: T.PollingOptions; readonly stamp: VerdictStamp; readonly step: () => Promise<StepResult<V>> }): Promise<V | T.BlockerVerdict | T.TimeoutVerdict> {
  let failures = 0; const started = args.dependencies.clock.now();
  const sleep = async (seconds: number): Promise<void> => args.dependencies.clock.sleep(Math.min(seconds, args.options.timeout > 0 ? Math.max(0, args.options.timeout - (args.dependencies.clock.now() - started)) : seconds));
  while (true) {
    let result: StepResult<V>;
    try { result = await args.step(); failures = 0; } catch (error) {
      if (!(error instanceof WatcherQueryError)) throw error;
      failures += 1;
      if (!error.failure.retryable || failures >= args.options.maxQueryErrors) return statusQueryVerdict(args.stamp, failures, error.failure);
      const retryInSeconds = queryBackoffSeconds(args.options.interval, failures);
      args.dependencies.emit(args.stamp({ kind: "RETRY", terminal: false, failure: error.failure, consecutiveFailures: failures, retryInSeconds }));
      if (deadlinePassed(started, args.options, args.dependencies.clock.now())) return args.stamp({ kind: "TIMEOUT", terminal: true, exitCode: 5, reason: { kind: "status-unavailable", failure: error.failure } });
      await sleep(retryInSeconds); continue;
    }
    if (result.kind === "terminal") return result.verdict;
    if (result.kind === "sleep") { if (result.onDeadline && deadlinePassed(started, args.options, args.dependencies.clock.now())) return result.onDeadline(); await sleep(result.seconds); }
  }
}

export async function runSimple(args: { readonly dependencies: RunDependencies; readonly contexts: T.NonEmpty<T.PrContext>; readonly mode: T.WatchMode; readonly statusOnly: boolean; readonly options: T.PollingOptions }): Promise<T.TerminalVerdict> {
  const stamp = verdictFactory(args.dependencies.clock, args.mode);
  const step = async (): Promise<StepResult<T.TerminalVerdict>> => {
    const rows: T.PrSnapshot[] = [];
    for (const context of args.contexts) rows.push(await readSnapshot({ reader: args.dependencies.reader, context, pendingHistory: "include", allowDraft: args.options.allowDraft }));
    const complete = nonEmpty(rows); if (!complete) throw new Error("watch context cannot be empty");
    if (args.statusOnly) return { kind: "terminal", verdict: stamp({ kind: "STATUS", terminal: true, exitCode: 0, reason: "status-only", rows: complete }) };
    if (args.mode === "queued-stack") throw new Error("queued-stack requires status-only in the simple runner");
    if (args.mode === "stack") args.dependencies.emit(stamp({ kind: "STATUS", terminal: false, reason: "poll", rows: complete }, args.mode));
    const decision = args.mode === "single" ? classifyPr(complete[0], args.options.allowDraft) : selectTierMajorStackDecision(complete, args.options.allowDraft);
    if (decision.kind === "blocker") return { kind: "terminal", verdict: blockerVerdict(stamp, decision.blocker) };
    if (decision.kind === "ready" || decision.kind === "merged") return { kind: "terminal", verdict: stamp({ kind: "READY", terminal: true, exitCode: 0, scope: { kind: "single", pr: decision.pr } }, args.mode) };
    if (decision.kind === "clear") return { kind: "terminal", verdict: stamp({ kind: "READY", terminal: true, exitCode: 0, scope: { kind: "stack", prs: decision.prs } }, args.mode) };
    args.dependencies.emit(stamp({ kind: "WAITING", terminal: false, frontier: decision.frontier, reason: { kind: "pending-checks", pending: decision.pending } }));
    return { kind: "sleep", seconds: args.options.interval, onDeadline: () => stamp({ kind: "TIMEOUT", terminal: true, exitCode: 5, reason: { kind: "pending-checks", pending: decision.pending } }) };
  };
  return pollUntilTerminal({ dependencies: args.dependencies, options: args.options, stamp, step });
}

export type QueueWork = { readonly kind: "whole-stack-sweep"; readonly remaining: T.NonEmpty<T.PrContext> } | { readonly kind: "frontier-poll"; readonly frontier: T.PrContext };
export interface QueueState { readonly queue: T.NonEmpty<T.PrContext>; readonly snapshots: ReadonlyMap<T.PrNumber, T.PrSnapshot>; readonly work: QueueWork | null; readonly nextSweepAt: number; readonly frontier: T.PrContext | null; readonly lastWaitKey: string | null; readonly startedAt: number; }
export const createQueueState = (queue: T.NonEmpty<T.PrContext>, now: number): QueueState => ({ queue, snapshots: new Map(), work: { kind: "whole-stack-sweep", remaining: queue }, nextSweepAt: now, frontier: null, lastWaitKey: null, startedAt: now });
const orderedRows = (state: QueueState, snapshots = state.snapshots): T.PrSnapshot[] => state.queue.flatMap((c) => { const r = snapshots.get(c.number); return r ? [r] : []; });
const activeRows = (state: QueueState): T.PrSnapshot[] => orderedRows(state).filter((r) => r.kind !== "merged");

export function planQueue(state: QueueState, now: number): QueueState {
  if (state.work !== null) return state;
  if (state.snapshots.size === 0 || now >= state.nextSweepAt) {
    const remaining = nonEmpty(state.queue.filter((c) => state.snapshots.get(c.number)?.kind !== "merged"));
    if (remaining) return { ...state, work: { kind: "whole-stack-sweep", remaining } };
  }
  const frontier = activeRows(state)[0]?.context;
  return frontier ? { ...state, work: { kind: "frontier-poll", frontier } } : state;
}
export interface QueueSnapshotResult { readonly state: QueueState; readonly completedSweepRows: T.NonEmpty<T.PrSnapshot> | null; }
export function applyQueueSnapshot(state: QueueState, snapshot: T.PrSnapshot, now: number, options: T.PollingOptions): QueueSnapshotResult {
  if (!state.work) throw new Error("queue has no read in flight");
  const snapshots = new Map(state.snapshots).set(snapshot.context.number, snapshot), base = { ...state, snapshots };
  if (state.work.kind === "frontier-poll") return { state: { ...base, work: null }, completedSweepRows: null };
  const [head, ...tail] = state.work.remaining; if (head.number !== snapshot.context.number) throw new Error("snapshot does not match sweep head");
  const remaining = nonEmpty(tail);
  if (remaining) return { state: { ...base, work: { kind: "whole-stack-sweep", remaining } }, completedSweepRows: null };
  const rows = nonEmpty(orderedRows(state, snapshots));
  if (!rows || rows.length !== state.queue.length) throw new Error("sweep completed without every snapshot");
  return { state: { ...base, work: null, nextSweepAt: now + options.sweepInterval }, completedSweepRows: rows };
}
export type QueueEvaluation =
  | { readonly kind: "complete"; readonly state: QueueState; readonly merged: T.NonEmpty<T.MergedPr> }
  | { readonly kind: "blocker"; readonly state: QueueState; readonly blocker: T.MergeBlocker }
  | { readonly kind: "advance"; readonly state: QueueState; readonly merged: T.PrContext; readonly frontier: T.PrContext; readonly remaining: number }
  | { readonly kind: "timeout"; readonly state: QueueState; readonly frontier: T.PrContext; readonly unmergedCount: number }
  | { readonly kind: "waiting"; readonly state: QueueState; readonly frontier: T.PrContext; readonly reason: { readonly kind: "pending-checks"; readonly pending: T.NonEmpty<T.PendingCheck> } | { readonly kind: "merge-queue"; readonly unmergedCount: number }; readonly emit: boolean };

export function evaluateQueue(state: QueueState, now: number, options: T.PollingOptions): QueueEvaluation {
  const active = activeRows(state);
  if (active.length === 0) {
    const merged = nonEmpty(orderedRows(state).flatMap((r) => r.kind === "merged" ? [{ kind: "merged-pr" as const, context: r.context, mergedAt: r.facts.mergedAt }] : []));
    if (!merged) throw new Error("empty queue cannot complete");
    return { kind: "complete", state, merged };
  }
  const rows = nonEmpty(active); if (!rows) throw new Error("active queue cannot be empty");
  const decision = selectTierMajorStackDecision(rows, options.allowDraft);
  if (decision.kind === "blocker") return { kind: "blocker", state, blocker: decision.blocker };
  const frontier = rows[0].context;
  if (state.frontier && state.frontier.number !== frontier.number) return { kind: "advance", state: { ...state, frontier, lastWaitKey: null }, merged: state.frontier, frontier, remaining: active.length };
  if (deadlinePassed(state.startedAt, options, now)) return { kind: "timeout", state: { ...state, frontier }, frontier, unmergedCount: active.length };
  const row = rows[0], pending = row.kind === "open" && row.ci.kind === "ci-pending" ? row.ci.pending : null;
  const reason = pending ? ({ kind: "pending-checks", pending } as const) : ({ kind: "merge-queue", unmergedCount: active.length } as const);
  const key = reason.kind === "pending-checks" ? `pending:${frontier.number}:${reason.pending.length}` : `queue:${frontier.number}:${reason.unmergedCount}`;
  return { kind: "waiting", state: { ...state, frontier, lastWaitKey: key }, frontier, reason, emit: state.lastWaitKey !== key };
}
export async function runQueued(args: { readonly dependencies: RunDependencies; readonly contexts: T.NonEmpty<T.PrContext>; readonly options: T.PollingOptions }): Promise<T.QueueTerminalVerdict> {
  let state = createQueueState(args.contexts, args.dependencies.clock.now());
  const stamp = verdictFactory(args.dependencies.clock, "queued-stack");
  args.dependencies.emit(stamp({ kind: "QUEUE", terminal: false, queue: args.contexts }));
  const step = async (): Promise<StepResult<T.QueueTerminalVerdict>> => {
    state = planQueue(state, args.dependencies.clock.now());
    if (!state.work) {
      const done = evaluateQueue(state, args.dependencies.clock.now(), args.options);
      if (done.kind !== "complete") throw new Error("queue has no work while active");
      return { kind: "terminal", verdict: stamp({ kind: "COMPLETE", terminal: true, exitCode: 0, queue: state.queue, merged: done.merged }) };
    }
    const context = state.work.kind === "whole-stack-sweep" ? state.work.remaining[0] : state.work.frontier;
    const snapshot = await readSnapshot({ reader: args.dependencies.reader, context, pendingHistory: "omit", allowDraft: args.options.allowDraft });
    const applied = applyQueueSnapshot(state, snapshot, args.dependencies.clock.now(), args.options); state = applied.state;
    if (applied.completedSweepRows) args.dependencies.emit(stamp({ kind: "STATUS", terminal: false, reason: "whole-stack-sweep", rows: applied.completedSweepRows }));
    if (state.work !== null) return { kind: "continue" };
    const ev = evaluateQueue(state, args.dependencies.clock.now(), args.options); state = ev.state;
    switch (ev.kind) {
      case "complete": return { kind: "terminal", verdict: stamp({ kind: "COMPLETE", terminal: true, exitCode: 0, queue: state.queue, merged: ev.merged }) };
      case "blocker": return { kind: "terminal", verdict: blockerVerdict(stamp, ev.blocker) };
      case "advance": args.dependencies.emit(stamp({ kind: "ADVANCE", terminal: false, merged: ev.merged, frontier: ev.frontier, remaining: ev.remaining })); return { kind: "continue" };
      case "timeout": return { kind: "terminal", verdict: stamp({ kind: "TIMEOUT", terminal: true, exitCode: 5, reason: { kind: "queued-stack", frontier: ev.frontier, unmergedCount: ev.unmergedCount } }) };
      case "waiting": if (ev.emit) args.dependencies.emit(stamp({ kind: "WAITING", terminal: false, frontier: ev.frontier, reason: ev.reason })); return { kind: "sleep", seconds: args.options.interval };
    }
  };
  return pollUntilTerminal({ dependencies: args.dependencies, options: args.options, stamp, step });
}

// --- CLI ---
export interface CliOptions { readonly owner: string | null; readonly repo: string | null; readonly pr: T.PrNumber | null; readonly mode: T.WatchMode; readonly stackPrs: readonly T.PrNumber[]; readonly statusOnly: boolean; readonly pretty: boolean; readonly polling: T.PollingOptions; }
class CliError extends Error { readonly exitCode: number; constructor(message: string, exitCode = 64) { super(message); this.exitCode = exitCode; } }
const HELP = `Usage: watch-pr [options]

Watch one pull request, a connected stack, or an immutable queued stack.
JSON (NDJSON while polling) is the default; --pretty renders human text.

Options:
  --owner <owner>            GitHub repository owner
  --repo <repo>              GitHub repository name
  --pr <number>              pull request number
  --stack                    watch the connected open stack
  --queued-stack             watch the captured stack until all PRs merge
  --stack-prs <n,...>        frozen bottom-to-top queue (queued mode only)
  --interval <seconds>       poll interval (default: 60)
  --sweep-interval <seconds> whole-stack sweep interval (default: 300)
  --timeout <seconds>        deadline; 0 disables it (default: 0)
  --max-query-errors <count> consecutive query-error budget (default: 5)
  --status-only              print one status table and exit 0
  --allow-draft              do not treat a draft as a merge gate
  --pretty                   render human text instead of JSON
  -h, --help                 display help for command
`;
const parseNum = (flag: string, raw: string | undefined, fallback: number, test: (n: number) => boolean, why: string): number => {
  if (raw === undefined) return fallback; const n = Number(raw); if (!test(n)) throw new CliError(`error: option '${flag}' argument '${raw}' is invalid (${why})`); return n;
};
const prNumber = (value: string, flag = "--pr <number>"): T.PrNumber => { try { return parsePrNumber(Number(value.replace(/^#/, ""))); } catch { throw new CliError(`error: option '${flag}' argument '${value}' is invalid (must be a positive integer)`); } };
function stackPrList(value: string): T.NonEmpty<T.PrNumber> {
  const numbers = value.split(",").map((part) => prNumber(part.trim(), "--stack-prs <n,...>"));
  if (new Set(numbers).size !== numbers.length) throw new CliError("error: option '--stack-prs <n,...>' contains a duplicate PR");
  const parsed = nonEmpty(numbers); if (!parsed) throw new CliError("error: option '--stack-prs <n,...>' cannot be empty"); return parsed;
}
export function parseArgs(argv: readonly string[], io: Pick<CliRuntime, "stdout" | "stderr">): CliOptions {
  const fail = (msg: string): never => { io.stderr(`${msg}\n`); throw new CliError(msg, 64); };
  let v: Record<string, string | boolean | undefined>;
  try {
    v = nodeParseArgs({ args: [...argv], strict: true, allowPositionals: false, options: {
      owner: { type: "string" }, repo: { type: "string" }, pr: { type: "string" }, stack: { type: "boolean", default: false }, "queued-stack": { type: "boolean", default: false },
      "stack-prs": { type: "string" }, interval: { type: "string" }, "sweep-interval": { type: "string" }, timeout: { type: "string" }, "max-query-errors": { type: "string" },
      "status-only": { type: "boolean", default: false }, "allow-draft": { type: "boolean", default: false }, pretty: { type: "boolean", default: false }, help: { type: "boolean", short: "h", default: false },
    } }).values;
  } catch (e) { return fail(`error: ${e instanceof Error ? e.message : String(e)}`); }
  if (v.help) { io.stdout(HELP); throw new CliError("help", 0); }
  try {
    const stack = Boolean(v.stack), queued = Boolean(v["queued-stack"]);
    if (stack && queued) throw new CliError("error: option '--stack' cannot be used with option '--queued-stack'");
    if (v["stack-prs"] !== undefined && !queued) throw new CliError("error: --stack-prs requires --queued-stack");
    const stackPrs = typeof v["stack-prs"] === "string" ? stackPrList(v["stack-prs"]) : [];
    return {
      owner: typeof v.owner === "string" ? v.owner : null, repo: typeof v.repo === "string" ? v.repo : null, pr: typeof v.pr === "string" ? prNumber(v.pr) : null,
      mode: queued ? "queued-stack" : stack ? "stack" : "single", stackPrs, statusOnly: Boolean(v["status-only"]), pretty: Boolean(v.pretty),
      polling: {
        interval: parseNum("--interval <seconds>", v.interval as string | undefined, 60, (n) => Number.isFinite(n) && n > 0, "must be greater than zero"),
        sweepInterval: parseNum("--sweep-interval <seconds>", v["sweep-interval"] as string | undefined, 300, (n) => Number.isFinite(n) && n > 0, "must be greater than zero"),
        timeout: parseNum("--timeout <seconds>", v.timeout as string | undefined, 0, (n) => Number.isFinite(n) && n >= 0, "must be zero or greater"),
        maxQueryErrors: parseNum("--max-query-errors <count>", v["max-query-errors"] as string | undefined, 5, (n) => Number.isInteger(n) && n > 0, "must be a positive integer"),
        allowDraft: Boolean(v["allow-draft"]),
      },
    };
  } catch (e) { if (e instanceof CliError) return fail(e.message); throw e; }
}
export interface CliRuntime { readonly reader: T.GitHubReader; readonly clock: WatchClock; readonly stdout: (value: string) => void; readonly stderr: (value: string) => void; }
const realRuntime = (): CliRuntime => ({
  reader: new GhGitHubReader(), clock: { now: () => performance.now() / 1_000, observedAt: () => new Date().toISOString(), sleep: async (s) => { await delay(s * 1_000); } },
  stdout: (value) => process.stdout.write(value), stderr: (value) => process.stderr.write(value),
});
export async function main(argv: readonly string[], runtime: CliRuntime = realRuntime()): Promise<number> {
  let options: CliOptions;
  try { options = parseArgs(argv, runtime); } catch (e) { if (e instanceof CliError) return e.exitCode; throw e; }
  const render = options.pretty ? renderPretty : renderJson, emit = (verdict: T.ProgressVerdict): void => runtime.stdout(render(verdict));
  let contexts: T.NonEmpty<T.PrContext>;
  try {
    const seed = await resolveContext({ reader: runtime.reader, owner: options.owner, repo: options.repo, pr: options.pr ?? options.stackPrs[0] ?? null });
    contexts = nonEmpty(options.stackPrs.map((number) => ({ ...seed, number }))) ?? (options.mode === "single" ? [seed] : await discoverStack(runtime.reader, seed));
  } catch (e) { if (!(e instanceof WatcherQueryError)) throw e; const v = statusQueryVerdict(verdictFactory(runtime.clock, options.mode), 1, e.failure); runtime.stdout(render(v)); return v.exitCode; }
  const dependencies = { reader: runtime.reader, clock: runtime.clock, emit };
  const verdict = options.mode === "queued-stack" && !options.statusOnly ? await runQueued({ dependencies, contexts, options: options.polling }) : await runSimple({ dependencies, contexts, mode: options.mode, statusOnly: options.statusOnly, options: options.polling });
  runtime.stdout(render(verdict)); return verdict.exitCode;
}
