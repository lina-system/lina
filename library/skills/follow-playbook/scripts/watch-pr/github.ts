import { spawn } from "node:child_process";
import type * as T from "./types.ts";
import { nonEmpty, parsePrNumber } from "./types.ts";

export const REVIEW_THREADS_QUERY = `query ReviewThreads($owner: String!, $repo: String!, $pr: Int!, $after: String) { repository(owner: $owner, name: $repo) { pullRequest(number: $pr) { reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { id isResolved comments(first: 10) { nodes { body createdAt path line author { login } } } } } } } }`;
export const PR_COMMIT_STATUS_QUERY = `query PrCommitStatuses($owner: String!, $repo: String!, $pr: Int!) { repository(owner: $owner, name: $repo) { pullRequest(number: $pr) { commits(last: 50) { nodes { commit { oid statusCheckRollup { state } } } } } } }`;
export const PR_CHECK_ROLLUP_QUERY = `query PrCheckRollup($owner: String!, $repo: String!, $pr: Int!, $after: String) { repository(owner: $owner, name: $repo) { pullRequest(number: $pr) { commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { __typename ... on CheckRun { name status conclusion detailsUrl } ... on StatusContext { context state targetUrl } } } } } } } } } }`;

export class WatcherQueryError extends Error {
  readonly failure: T.QueryFailure;
  constructor(failure: T.QueryFailure) { super(failure.detail); this.name = "WatcherQueryError"; this.failure = failure; }
}
export class ChecksUnavailable extends WatcherQueryError {
  constructor(detail: string) { super({ kind: "checks-unavailable", retryable: true, detail }); this.name = "ChecksUnavailable"; }
}

const firstLine = (value: string): string => value.trim().split(/\r?\n/, 1)[0]?.slice(0, 240) ?? "";
const run = (argv: readonly [string, ...string[]]): Promise<{ code: number; stdout: string; stderr: string }> => new Promise((resolve, reject) => {
  const child = spawn(argv[0], argv.slice(1), { stdio: ["ignore", "pipe", "pipe"] });
  let stdout = "", stderr = ""; child.stdout.setEncoding("utf8"); child.stderr.setEncoding("utf8");
  child.stdout.on("data", (c: string) => { stdout += c; }); child.stderr.on("data", (c: string) => { stderr += c; });
  child.on("error", reject); child.on("close", (code) => resolve({ code: code ?? -1, stdout, stderr }));
});
const parseJson = (text: string, label: string): unknown => { try { return JSON.parse(text); } catch (e) { throw new WatcherQueryError({ kind: "json-parse", retryable: true, detail: `${label}: ${e instanceof Error ? e.message : String(e)}` }); } };
async function runJson(argv: readonly [string, ...string[]]): Promise<unknown> {
  const res = await run(argv);
  if (res.code !== 0) throw new WatcherQueryError({ kind: "command-exit", retryable: true, code: res.code, detail: firstLine(res.stderr) || `${argv.join(" ")} exited ${res.code}` });
  return parseJson(res.stdout, argv.join(" "));
}
const raw = (v: unknown): string => { try { return JSON.stringify(v); } catch { return String(v); } };
function missing(path: string, value?: unknown): never {
  throw new WatcherQueryError({ kind: "missing-key", retryable: true, detail: value === undefined ? `missing ${path}` : `invalid ${path}: ${raw(value)}`, ...(value === undefined ? {} : { rawValue: raw(value) }) });
}
const rec = (v: unknown, path: string): Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : missing(path, v);
const list = (v: unknown, path: string): readonly unknown[] => (Array.isArray(v) ? v : missing(path, v));
const str = (v: unknown, path: string): string => (typeof v === "string" ? v : missing(path, v));
const optStr = (v: unknown, path: string): string | null => (v === null ? null : str(v, path));
const bool = (v: unknown, path: string): boolean => (typeof v === "boolean" ? v : missing(path, v));
function at(value: unknown, path: readonly string[]): unknown {
  let cur = value;
  for (const key of path) { const obj = rec(cur, path.join(".")); if (!(key in obj)) missing(path.join(".")); cur = obj[key]; }
  return cur;
}
function enumVal<const V extends readonly string[]>(value: unknown, values: V, path: string): V[number] {
  if (typeof value === "string") for (const c of values) if (c === value) return c;
  return missing(path, value);
}
const nullEnum = <const V extends readonly string[]>(v: unknown, values: V, path: string): V[number] | null => (v === null ? null : enumVal(v, values, path));
const MERGE_STATES = ["BEHIND", "BLOCKED", "CLEAN", "CONFLICTING", "DIRTY", "DRAFT", "HAS_HOOKS", "UNKNOWN", "UNSTABLE"] as const;
const ROLLUP_STATES = ["ERROR", "EXPECTED", "FAILURE", "PENDING", "SUCCESS"] as const;
const REVIEW_DECISIONS = ["APPROVED", "CHANGES_REQUESTED", "REVIEW_REQUIRED"] as const;

function parseGitHubUrlParts(rawUrl: string): string[] | null {
  let s = rawUrl.trim();
  if (s.startsWith("git@github.com:")) s = `https://github.com/${s.slice(15)}`;
  if (s.startsWith("ssh://git@github.com/")) s = `https://github.com/${s.slice(21)}`;
  try {
    const u = new URL(s);
    if (u.protocol !== "https:" || u.hostname !== "github.com" || u.port || u.username || u.password || u.search || u.hash) return null;
    return u.pathname.replace(/\.git$/, "").split("/").filter(Boolean);
  } catch { return null; }
}
const parseRemote = (value: string): T.Repository | null => { const p = parseGitHubUrlParts(value); return p && p.length === 2 ? { owner: p[0], repo: p[1] } : null; };
function parsePrUrl(value: string): T.PrContext {
  try {
    const p = parseGitHubUrlParts(value);
    if (!p || p.length !== 4 || p[2] !== "pull") throw new Error("not a canonical GitHub pull URL");
    return { owner: p[0], repo: p[1], number: parsePrNumber(Number(p[3])) };
  } catch (e) { throw new WatcherQueryError({ kind: "invalid-context-url", retryable: false, rawValue: value, detail: `could not infer owner/repo from PR URL: ${value} (${e instanceof Error ? e.message : String(e)})` }); }
}
function parsePageInfo(container: Record<string, unknown>, prefix: string): string | null {
  const page = rec(container.pageInfo, `${prefix}.pageInfo`), hasNext = bool(page.hasNextPage, `${prefix}.pageInfo.hasNextPage`), cursor = optStr(page.endCursor, `${prefix}.pageInfo.endCursor`);
  return hasNext && cursor ? cursor : null;
}

const checkDetails = (v: Record<string, unknown>, nameKey: string) => ({
  name: str(v[nameKey], nameKey), description: typeof v.description === "string" ? v.description : "",
  link: typeof v.link === "string" ? v.link : typeof v.detailsUrl === "string" ? v.detailsUrl : typeof v.targetUrl === "string" ? v.targetUrl : "",
  workflow: typeof v.workflow === "string" ? v.workflow : "",
});
// Classify owner-approval gate once so pending/action-required gates never stall the watcher.
const gateOr = (kind: "pending" | "failed", d: ReturnType<typeof checkDetails>, reportedState: string): T.Check =>
  d.name === "Code Review Gate" ? { ...d, kind: "code-review-gate", name: "Code Review Gate", reportedState } : { ...d, kind, reportedState };

export function parseFastCheck(value: unknown): T.Check {
  const obj = rec(value, "check"), d = checkDetails(obj, "name"), state = str(obj.state, "check.state").toUpperCase(), bucket = str(obj.bucket, "check.bucket");
  if (state === "ACTION_REQUIRED") return gateOr("failed", d, state);
  if (bucket === "fail" || state === "FAILURE" || state === "ERROR") return { ...d, kind: "failed", reportedState: state };
  if (bucket === "pending") return gateOr("pending", d, state);
  if (bucket === "pass") return { ...d, kind: "passed", reportedState: state };
  return bucket === "skipping" ? { ...d, kind: "skipped", reportedState: state } : { ...d, kind: "failed", reportedState: state };
}
export function mapRollupNode(value: unknown): T.Check | null {
  const obj = rec(value, "rollup node"), tn = obj.__typename;
  if (tn !== "CheckRun" && tn !== "StatusContext") return null;
  const d = checkDetails(obj, tn === "CheckRun" ? "name" : "context");
  if (tn === "CheckRun") {
    const status = typeof obj.status === "string" ? obj.status.toUpperCase() : "", conclusion = typeof obj.conclusion === "string" ? obj.conclusion.toUpperCase() : "";
    if (status !== "COMPLETED") return gateOr("pending", d, "PENDING");
    if (conclusion === "SUCCESS") return { ...d, kind: "passed", reportedState: "SUCCESS" };
    if (conclusion === "NEUTRAL" || conclusion === "SKIPPED") return { ...d, kind: "skipped", reportedState: conclusion };
    return conclusion === "ACTION_REQUIRED" ? gateOr("failed", d, conclusion) : { ...d, kind: "failed", reportedState: "FAILURE" };
  }
  const state = typeof obj.state === "string" ? obj.state.toUpperCase() : "";
  if (state === "PENDING" || state === "EXPECTED") return gateOr("pending", d, "PENDING");
  return state === "SUCCESS" ? { ...d, kind: "passed", reportedState: state } : { ...d, kind: "failed", reportedState: state || "FAILURE" };
}

function parseComment(value: unknown): T.ReviewComment {
  const obj = rec(value, "review comment"), author = obj.author === null ? null : rec(obj.author, "review comment.author");
  return {
    authorLogin: author === null ? null : optStr(author.login, "review comment.author.login"), body: str(obj.body, "review comment.body"),
    path: optStr(obj.path, "review comment.path"), line: obj.line === null ? null : Number.isInteger(obj.line) ? Number(obj.line) : missing("review comment.line", obj.line),
    createdAt: str(obj.createdAt, "review comment.createdAt"),
  };
}
function isBugbot(c: T.ReviewComment | null): boolean {
  if (!c) return false;
  const author = (c.authorLogin ?? "").toLowerCase(), body = c.body.toLowerCase();
  return author.includes("bugbot") || (author === "cursor" && ["bugbot", "cursor_automation_id", "agentic security review", "description start", "severity"].some((t) => body.includes(t)));
}
const passKey = (c: T.ReviewComment | null): string | null => c ? (/(?:RUN_ID|CURSOR_AUTOMATION_ID):\s*([a-zA-Z0-9_.:-]+)/.exec(c.body)?.[1] ?? null) : null;

export function parseReviewThreadPage(value: unknown): T.ReviewThreadPage {
  const rt = rec(at(value, ["data", "repository", "pullRequest", "reviewThreads"]), "reviewThreads");
  const threads = list(rt.nodes, "reviewThreads.nodes").map((node) => {
    const t = rec(node, "review thread"), resolved = bool(t.isResolved, "review thread.isResolved"), comments = list(at(t, ["comments", "nodes"]), "review thread.comments.nodes");
    return { id: str(t.id, "review thread.id"), firstComment: comments.length === 0 ? null : parseComment(comments[0]), resolved };
  });
  return { threads, endCursor: parsePageInfo(rt, "reviewThreads") };
}
export function buildReviewThreads(threads: readonly T.RawReviewThread[]): readonly T.ReviewThread[] {
  const keys = new Set<string>(); let keyless = false;
  for (const t of threads) { if (!isBugbot(t.firstComment)) continue; const key = passKey(t.firstComment); if (key === null) keyless = true; else keys.add(key); }
  const passes = keys.size > 0 ? keys.size : keyless ? 1 : 0;
  return threads.filter((t) => !t.resolved).map(({ id, firstComment }) => ({ id, firstComment, isBugbot: isBugbot(firstComment), bugbotReviewPasses: passes }));
}
export function parsePullRequest(value: unknown, context: T.PrContext): T.PullRequestFacts {
  const obj = rec(value, "pull request");
  return {
    context, mergeable: enumVal(obj.mergeable, ["MERGEABLE", "CONFLICTING", "UNKNOWN"] as const, "pull request.mergeable"),
    mergeStateStatus: enumVal(obj.mergeStateStatus, MERGE_STATES, "pull request.mergeStateStatus"),
    reviewDecision: nullEnum(obj.reviewDecision === "" ? null : obj.reviewDecision, REVIEW_DECISIONS, "pull request.reviewDecision"),
    headRefOid: optStr(obj.headRefOid, "pull request.headRefOid"), headRefName: str(obj.headRefName, "pull request.headRefName"), baseRefName: str(obj.baseRefName, "pull request.baseRefName"),
    state: enumVal(obj.state, ["OPEN", "CLOSED", "MERGED"] as const, "pull request.state"), mergedAt: optStr(obj.mergedAt, "pull request.mergedAt"), isDraft: bool(obj.isDraft, "pull request.isDraft"),
  };
}
const graphqlArgs = (query: string, ctx: T.PrContext, after: string | null = null): [string, ...string[]] => {
  const argv: [string, ...string[]] = ["gh", "api", "graphql", "-f", `query=${query}`, "-f", `owner=${ctx.owner}`, "-f", `repo=${ctx.repo}`, "-F", `pr=${ctx.number}`];
  if (after !== null) argv.push("-f", `after=${after}`);
  return argv;
};
const ghPrRepoArgs = (sub: string, ctx: T.PrContext, jsonFields: string): [string, ...string[]] => ["gh", "pr", sub, String(ctx.number), "--repo", `${ctx.owner}/${ctx.repo}`, "--json", jsonFields];

export class GhGitHubReader implements T.GitHubReader {
  async originRepo(): Promise<T.Repository | null> { const res = await run(["git", "remote", "get-url", "origin"]); return res.code === 0 ? parseRemote(res.stdout) : null; }
  async currentPr(pr: T.PrNumber | null): Promise<T.PrContext> {
    const argv: [string, ...string[]] = pr === null ? ["gh", "pr", "view", "--json", "number,url"] : ["gh", "pr", "view", String(pr), "--json", "number,url"];
    const obj = rec(await runJson(argv), "current PR"), parsed = parsePrUrl(str(obj.url, "current PR.url"));
    return { ...parsed, number: pr ?? parsePrNumber(obj.number, "current PR.number") };
  }
  async pullRequest(context: T.PrContext): Promise<T.PullRequestFacts> {
    return parsePullRequest(await runJson(ghPrRepoArgs("view", context, "mergeable,mergeStateStatus,reviewDecision,headRefOid,headRefName,baseRefName,state,mergedAt,isDraft")), context);
  }
  async openPullRequests(repository: T.Repository): Promise<readonly T.OpenPullRequest[]> {
    const value = await runJson(["gh", "pr", "list", "--repo", `${repository.owner}/${repository.repo}`, "--state", "open", "--limit", "300", "--json", "number,headRefName,baseRefName,isCrossRepository"]);
    return list(value, "open PRs").map((item, i) => {
      const obj = rec(item, `open PRs[${i}]`);
      return { isCrossRepository: bool(obj.isCrossRepository, `open PRs[${i}].isCrossRepository`), number: parsePrNumber(obj.number, `open PRs[${i}].number`), headRefName: str(obj.headRefName, `open PRs[${i}].headRefName`), baseRefName: str(obj.baseRefName, `open PRs[${i}].baseRefName`) };
    });
  }
  async checksFastPath(context: T.PrContext): Promise<T.ChecksFastPath> {
    const res = await run(ghPrRepoArgs("checks", context, "name,state,description,link,workflow,bucket"));
    if ([0, 1, 8].includes(res.code) && res.stdout.trim()) {
      try { const value = parseJson(res.stdout, "gh pr checks"); if (Array.isArray(value)) return { kind: "checks", checks: value.map(parseFastCheck) }; }
      catch (e) { if (!(e instanceof WatcherQueryError)) throw e; }
    }
    return { kind: "unusable", exitCode: res.code, stderr: res.stderr };
  }
  async checkRollupPage(context: T.PrContext, after: string | null): Promise<T.RollupPage> {
    const value = await runJson(graphqlArgs(PR_CHECK_ROLLUP_QUERY, context, after)), commits = list(at(value, ["data", "repository", "pullRequest", "commits", "nodes"]), "commits.nodes");
    if (commits.length === 0) return { checks: [], endCursor: null };
    const commit = rec(at(commits[commits.length - 1], ["commit"]), "commit");
    if (commit.statusCheckRollup === null) return { checks: [], endCursor: null };
    const contexts = rec(at(commit, ["statusCheckRollup", "contexts"]), "contexts");
    return { checks: list(contexts.nodes, "contexts.nodes").map(mapRollupNode).filter((c): c is T.Check => c !== null), endCursor: parsePageInfo(contexts, "contexts") };
  }
  async reviewThreadPage(context: T.PrContext, after: string | null): Promise<T.ReviewThreadPage> { return parseReviewThreadPage(await runJson(graphqlArgs(REVIEW_THREADS_QUERY, context, after))); }
  async commitRollups(context: T.PrContext): Promise<readonly T.CommitRollup[]> {
    const value = await runJson(graphqlArgs(PR_COMMIT_STATUS_QUERY, context));
    return list(at(value, ["data", "repository", "pullRequest", "commits", "nodes"]), "commits.nodes").map((item, i) => {
      const commit = rec(at(item, ["commit"]), `commits[${i}].commit`);
      return { oid: str(commit.oid, `commits[${i}].oid`), state: commit.statusCheckRollup === null ? null : nullEnum(at(commit.statusCheckRollup, ["state"]), ROLLUP_STATES, `commits[${i}].statusCheckRollup.state`) };
    });
  }
}

async function paginate<P extends { readonly endCursor: string | null }, R>(fetchPage: (after: string | null) => Promise<P>, pick: (page: P) => readonly R[]): Promise<R[]> {
  const items: R[] = []; let after: string | null = null;
  do { const page = await fetchPage(after); items.push(...pick(page)); after = page.endCursor; } while (after !== null);
  return items;
}
export async function resolveChecks(reader: T.GitHubReader, context: T.PrContext): Promise<T.CheckRead> {
  const fast = await reader.checksFastPath(context), direct = fast.kind === "checks" ? nonEmpty(fast.checks) : null;
  if (direct !== null) return { source: "gh-pr-checks", checks: direct };
  const fallback = nonEmpty(await paginate((after) => reader.checkRollupPage(context, after), (p) => p.checks));
  if (fallback !== null) return { source: "graphql-rollup", checks: fallback };
  const suffix = fast.kind === "unusable" ? `fast path exit=${fast.exitCode}; GraphQL rollup was empty${firstLine(fast.stderr) ? `; ${firstLine(fast.stderr)}` : ""}` : "fast path and GraphQL rollup were empty";
  throw new ChecksUnavailable(`could not read PR checks: ${suffix}`);
}
export const resolveReviewThreads = async (reader: T.GitHubReader, context: T.PrContext): Promise<readonly T.ReviewThread[]> =>
  buildReviewThreads(await paginate((after) => reader.reviewThreadPage(context, after), (p) => p.threads));
export async function resolveContext(args: { readonly reader: T.GitHubReader; readonly owner: string | null; readonly repo: string | null; readonly pr: T.PrNumber | null }): Promise<T.PrContext> {
  if (args.pr !== null && args.owner !== null && args.repo !== null) return { owner: args.owner, repo: args.repo, number: args.pr };
  if (args.pr !== null) { const origin = await args.reader.originRepo(); if (origin !== null) return { owner: args.owner ?? origin.owner, repo: args.repo ?? origin.repo, number: args.pr }; }
  const inferred = await args.reader.currentPr(args.pr);
  return { owner: args.owner ?? inferred.owner, repo: args.repo ?? inferred.repo, number: args.pr ?? inferred.number };
}
export function orderStack(context: T.PrContext, open: readonly T.OpenPullRequest[]): T.NonEmpty<T.PrContext> {
  const byNumber = new Map(open.map((pr) => [pr.number, pr])), byHead = new Map(open.filter((pr) => !pr.isCrossRepository).map((pr) => [pr.headRefName, pr])), children = new Map<string, T.OpenPullRequest[]>();
  for (const pr of open) children.set(pr.baseRefName, [...(children.get(pr.baseRefName) ?? []), pr]);
  for (const values of children.values()) values.sort((a, b) => a.number - b.number);
  const start = byNumber.get(context.number); if (!start) return [context];
  const down: T.OpenPullRequest[] = []; let cur = start;
  while (byHead.has(cur.baseRefName)) { const parent = byHead.get(cur.baseRefName); if (!parent) break; down.push(parent); cur = parent; }
  const seen = new Set<T.PrNumber>([...down.map((p) => p.number), start.number]), up: T.OpenPullRequest[] = [];
  const visit = (parent: T.OpenPullRequest): void => {
    if (parent.isCrossRepository) return;
    for (const child of children.get(parent.headRefName) ?? []) { if (seen.has(child.number)) continue; seen.add(child.number); up.push(child); visit(child); }
  };
  visit(start);
  return nonEmpty([...down.reverse(), start, ...up].map((p) => ({ ...context, number: p.number }))) ?? [context];
}
export const discoverStack = async (reader: T.GitHubReader, context: T.PrContext): Promise<T.NonEmpty<T.PrContext>> => orderStack(context, await reader.openPullRequests(context));
