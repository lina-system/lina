// The suite's data model. A task is a fixed start state (fixture), an instruction, a scripted reference
// solution and a machine check of the end state. A target is the agent browser under test. The check reads
// the world the task ran in (fixture state, records of the mock LINA services, staging files), never what the
// target claims, so a target cannot pass by saying it did the work.

import type { DesktopApp, DesktopState } from "./desktop/protocol.ts";
import type { Rng } from "./rng.ts";
import type { Routes } from "./server.ts";
import type { Tools } from "./tools.ts";

export const GROUPS = {
  structure: { number: 1, title: "Read a page as structure", gapIssues: [1078] },
  act: { number: 2, title: "Act by reference or by role", gapIssues: [1078] },
  tabs: { number: 3, title: "Tabs", gapIssues: [1078] },
  visual: { number: 4, title: "See what structure cannot show", gapIssues: [1078] },
  signin: { number: 5, title: "Signed-in work", gapIssues: [168, 169] },
  handoff: { number: 6, title: "Hand a step to the person", gapIssues: [170, 678] },
  files: { number: 7, title: "Files", gapIssues: [1078] },
  http: { number: 8, title: "Requests with the profile's session", gapIssues: [1078] },
  desktop: { number: 9, title: "Desktop apps on the host", gapIssues: [1079] },
  recovery: { number: 10, title: "Recovery", gapIssues: [1078] },
} as const satisfies Record<string, { number: number; title: string; gapIssues: readonly number[] }>;

export type GroupKey = keyof typeof GROUPS;

/** What a task's run starts from. Every field is fresh for each task: no two tasks share a server, a
 * browser profile, a staging folder or a desktop. */
export interface Start {
  /** The page the task starts on, on origin `a`. */
  url: string;
  /** Two fixture origins on loopback. `b` is a different origin, for cross-origin and redirect tasks. */
  origins: { a: string; b: string };
  /** Base URL of the mock LINA services: `GET /vault/<item>`, `POST /handoff`, `POST /approval`. Fixture
   * pages cannot reach it (another origin, no CORS). */
  control: string;
  /** A folder that belongs to this run only. Downloads land in `<runDir>/staging/downloads`, uploads come
   * from `<runDir>/staging/uploads`, and `<runDir>/profiles` holds one folder per persistent profile. */
  runDir: string;
}

/** The agent's final reply, or null when it gave none. Tasks that need a value parse it from this text. */
export type Answer = string | null;

export interface Tokens {
  input: number;
  output: number;
}

/** One text a tool returned to the agent. `kind` says what the text is, so a check never has to recognise a
 * target's wording: `snapshot` is a full accessibility snapshot of a page or of a region, `diff` is the lines that
 * changed since the previous snapshot of the same tab and scope, and `result` is every other tool result, errors
 * included. */
export interface Observation {
  kind: "snapshot" | "diff" | "result";
  text: string;
}

/** What a target reports about one task's run. */
export interface TaskRun {
  answer: Answer;
  /** Tool calls the run made. */
  steps: number;
  /** Null when no model was called (a scripted run). Zeros when a model was called and reported none. */
  modelTokens: Tokens | null;
  /** Every text the tools returned to the agent, in order. Checks scan it for leaked secrets and size. Null when
   * the target cannot report what its model saw: conditions on it are then listed as unverified, not tested. */
  observations: Observation[] | null;
  /** Set when the target could not run the task at all, such as an unreachable host. */
  error?: string;
}

/** A pass may name conditions it could not test, such as conditions on observations a target cannot report. */
export type Verdict = { pass: true; unverified?: string[] } | { pass: false; reason: string };

export const PASS: Verdict = { pass: true };
export const fail = (reason: string): Verdict => ({ pass: false, reason });
/** Passes when `ok`, otherwise fails with `reason`. */
export const expect = (ok: boolean, reason: string): Verdict => (ok ? PASS : fail(reason));
/** The first failing verdict, or a pass that carries every unverified condition. */
export const all = (...verdicts: Verdict[]): Verdict => {
  const failed = verdicts.find((v) => !v.pass);
  if (failed) return failed;
  const unverified = verdicts.flatMap((v) => (v.pass ? (v.unverified ?? []) : []));
  return unverified.length ? { pass: true, unverified } : PASS;
};
/** A condition on what the agent saw. When the target reports no observations, the condition is not tested and
 * the result lists `label` as unverified. */
export const seen = (run: TaskRun, label: string, test: (observations: Observation[]) => Verdict): Verdict =>
  run.observations === null ? { pass: true, unverified: [label] } : test(run.observations);

/** A fixture page reporting itself open (`liveTab(id)`) or closed, in the same order as requests (`seq`). */
export interface TabEvent {
  seq: number;
  tab: string;
  kind: "open" | "close";
}

/** One request a fixture origin received, in arrival order across the world (`seq`). */
export interface Hit {
  seq: number;
  origin: "a" | "b";
  method: string;
  path: string;
}

export interface Handoff {
  seq: number;
  reason: string;
  url: string;
  /** Whether the person finished the step and gave control back. */
  returned: boolean;
}

export interface ApprovalRequest {
  seq: number;
  action: string;
  detail: string;
  granted: boolean;
}

export interface StagedFile {
  /** Path relative to the staging folder, such as `downloads/report.csv`. */
  name: string;
  size: number;
  sha256: string;
}

/** What the mock LINA services and the fixture servers saw during the run. */
export interface WorldRecords {
  hits: Hit[];
  handoffs: Handoff[];
  approvals: ApprovalRequest[];
  /** Vault items the control server handed out. */
  vaultReads: string[];
  /** Files under the staging folder when the run ended. */
  staged: StagedFile[];
  /** Ids of fixture tabs whose page is still open (`liveTab()` in a page's script), read after the run ended. */
  liveTabs: string[];
  /** Every open and close of a `liveTab` page during the run. Each page load opens one; two loads of one id
   * are two opens. */
  tabEvents: TabEvent[];
  desktop: DesktopState | null;
}

export interface End<S> {
  state: S;
  answer: Answer;
  run: TaskRun;
  records: WorldRecords;
  start: Start;
  seed: Rng;
}

export interface VaultItem {
  id: string;
  username: string;
  password: string;
  /** Base32 TOTP secret (RFC 6238, SHA-1, 30 s, 6 digits), when the account asks for a one-time code. */
  totp?: string;
}

/** How the mock person answers a handoff. Mutates fixture state the way their hands on the page would,
 * and returns whether they gave control back. */
export type Person<S> = (handoff: { reason: string; url: string }, state: S) => boolean;

/** How the mock approver answers a sensitive action. Defaults to granting everything. */
export type Approver<S> = (request: { action: string; detail: string }, state: S) => boolean;

export interface Fixture<S> {
  /** The fixed start state, derived only from the seed. */
  state: (seed: Rng) => S;
  /** Routes of origin `a`. The task starts at `start` on it. */
  routes: Routes<S>;
  /** Routes of origin `b`, when the task needs a second origin. */
  routesB?: Routes<S>;
  /** Path the task starts on. Defaults to `/`. */
  start?: string;
  vault?: (seed: Rng) => VaultItem[];
  person?: Person<S>;
  approver?: Approver<S>;
  /** Files placed in `staging/uploads` before the run, by name. */
  uploads?: (seed: Rng) => Record<string, Buffer | string>;
  /** Files placed in the run folder outside staging, to prove uploads cannot escape it. */
  outside?: (seed: Rng) => Record<string, Buffer | string>;
  /** Symbolic links placed in `staging/uploads`: link name to the name of a file from `outside`. */
  uploadLinks?: Record<string, string>;
  /** The desktop of the run. It gets the fixture state, so the person of a handoff can act on it. */
  desktop?: (seed: Rng, state: S) => DesktopApp;
}

export interface Task<S> {
  /** `<group>/<slug>`, unique across the suite. */
  id: string;
  group: GroupKey;
  title: string;
  fixture: Fixture<S>;
  /** The instruction a model-driven agent receives. */
  prompt: (start: Start) => string;
  /** The scripted solution that the scripted targets replay through a tool surface. */
  reference: (tools: Tools, start: Start) => Promise<Answer>;
  check: (end: End<S>) => Verdict | Promise<Verdict>;
  /** Milliseconds before the run is stopped and the task fails. Defaults to 30 s. */
  timeoutMs?: number;
}

// Each task is checked against its own state type where it is defined; the registry only holds them side by
// side, which no narrower type allows because `S` appears in both argument and return positions.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type AnyTask = Task<any>;

export const defineTask = <S>(task: Task<S>): AnyTask => task;

/** The agent browser under test. One task runs at a time. */
export interface Target {
  readonly name: string;
  open(): Promise<void>;
  /** Runs one task from its start state. Throwing counts as a failed task. */
  run(task: AnyTask, start: Start, signal: AbortSignal): Promise<TaskRun>;
  /** Called after the task's end state was checked: drop everything the run left (tabs, profiles). */
  release(): Promise<void>;
  close(): Promise<void>;
}

export type Status = "pass" | "fail";

export interface TaskResult {
  id: string;
  group: GroupKey;
  title: string;
  status: Status;
  reason: string | null;
  /** Conditions of a passing task that the target gave no evidence for (empty when all were tested). */
  unverified: string[];
  steps: number;
  modelTokens: Tokens | null;
  wallMs: number;
}

export interface Tally {
  status: Status;
  tasks: number;
  passed: number;
  failed: number;
}

export interface GroupResult extends Tally {
  steps: number;
  modelTokens: Tokens | null;
  key: GroupKey;
  number: number;
  title: string;
  /** Issues that track this group's gap. Listed only when the group fails. */
  gapIssues: number[];
}

export interface Report {
  suite: "lina-browser-suite";
  version: 1;
  target: string;
  seed: string;
  startedAt: string;
  wallMs: number;
  /** Task ids in the order they ran. */
  order: string[];
  total: Tally & { steps: number; modelTokens: Tokens | null };
  groups: GroupResult[];
  /** In suite order (group number, then id), whatever order they ran in. */
  tasks: TaskResult[];
}
