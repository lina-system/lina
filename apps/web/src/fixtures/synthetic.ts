import type { AgentCard, GoalItem, Item, Notice, Routes, Run, Settings, SettingsAuditLine, SettingsDevice, SettingsModel, TaskItem, TodoItem } from "../../../client/src/api/client";
import { localDay } from "../../../client/src/model";
import type { GoalCounts } from "../../../client/src/model/card";
import { diffSettings } from "../../../client/src/model/settings";
import type { SceneReport } from "./reports";
import { RUN_ARTIFACTS } from "./run-files";

export const SYNTHETIC_SEED = 0x5eed, SYNTHETIC_OWNER = { id: "owner", name: "도윤" } as const;
const AGENT_NAMES = ["Mirel", "Tavo", "Quenna", "Orli", "Pesk"] as const, MACHINE_NAMES = ["솔방울", "징검돌", "모래톱", "물레방아"] as const;
type Rng = () => number;
function mulberry32(seed: number): Rng {
  let state = seed >>> 0;
  return () => { state = (state + 0x6d2b79f5) >>> 0; let v = Math.imul(state ^ (state >>> 15), state | 1); v ^= v + Math.imul(v ^ (v >>> 7), v | 61); return ((v ^ (v >>> 14)) >>> 0) / 4294967296; };
}
function shuffle<T>(rng: Rng, values: readonly T[]): T[] {
  const res = [...values];
  for (let i = res.length - 1; i > 0; i -= 1) { const j = Math.floor(rng() * (i + 1)); [res[i], res[j]] = [res[j], res[i]]; }
  return res;
}

export interface SceneOptions { readonly now: number; readonly delegatedTodos?: boolean; readonly manyTodos?: boolean; readonly settings?: SettingsVariant | null; readonly manyFinished?: boolean; readonly todoList?: boolean; readonly preparedTodos?: boolean; readonly cards?: boolean; readonly chats?: boolean; }
export const CARD_IDS = { goals: ["G6", "G7", "G8", "G9"], todo: "c-todo", ended: "c-ended", answered: "c-answered", questions: ["c-ask-1", "c-ask-2", "c-ask-3"], closedGoal: { id: "G9", question: "c-g9-ask", merge: "c-g9-merge" } } as const;
const picture = (label: string, svg: string) => `![${label}](data:image/svg+xml,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 30">${svg}</svg>`).replace(/\(/g, "%28").replace(/\)/g, "%29")})`;
const SEA = picture("바다", '<rect width="40" height="30" fill="#bfe3f5"/><circle cx="31" cy="8" r="4" fill="#f7d36b"/><rect y="18" width="40" height="12" fill="#3a8fc4"/>');
const HILL = picture("산", '<rect width="40" height="30" fill="#dcefd9"/><polygon points="0,30 14,10 26,30" fill="#4f9a5a"/><polygon points="16,30 28,14 40,30" fill="#2f7a45"/>');

export const LAST_MESSAGE_BEFORE_TODAY: readonly (number | undefined)[] = [0, undefined, 86_400], MANY_FINISHED = 60;
const FINISHED_HOLED = 20, FINISHED_WORK = ["문서", "백업", "배포", "점검", "정리", "보고", "목록", "설정"], FINISHED_STEP = ["다듬기", "확인하기", "옮기기", "묶기", "살피기", "고치기", "나누기", "올리기"];
/** `refused` holds a saved value that the core no longer takes, so it refuses every save. */
export type SettingsVariant = "readonly" | "empty" | "models-down" | "accounts" | "refused";
/** One subscription account as the gateway counts it. A short limit is a five-hour one, which the core counts for a model but never sends as a limit. */
export interface SceneAccount { readonly provider: string; readonly id: string; readonly plan: string; readonly limits: { readonly key: string; percent: number; readonly resetAt: number | null; readonly short?: true; readonly readAt?: number | null; readonly notReadSince?: number | null }[]; readonly state?: "paused" | "reauth" | "unknown"; }
export interface SettingsScene { readonly writable: boolean; readonly revisions: Settings[]; readonly history: SettingsAuditLine[]; readonly models: SettingsModel[]; readonly accounts: SceneAccount[]; readonly modelsDown: boolean; readonly linaAgent?: string; readonly personName?: string; readonly personPicture?: boolean; }
export interface Scene { readonly now: number; readonly rows: Item[]; readonly agents: Routes["agents"]; readonly devices: Routes["devices"]; readonly settings: SettingsScene; readonly reports: Record<string, SceneReport>; readonly notices: Notice[]; }

const MIN = 60, HOUR = 3600, DAY = 86400;
const day = (now: number, offsetDays: number) => localDay(now + offsetDays * DAY), daysToNextWeek = (now: number) => 7 - ((new Date(now * 1000).getDay() + 6) % 7);

interface Fields { id: string; title: string; state: Item["state"]; since: number; owner: string; doer?: string; line?: string; detail?: string[]; goal?: string; task?: string; due?: string | null; }
const common = (f: Fields, onPerson: boolean) => ({ id: f.id, title: f.title, state: f.state, detail: f.detail ?? [], since: Math.round(f.since), line: f.line ?? "", agent: f.owner, doer: f.doer ?? null, on_person: onPerson, goal_id: f.goal ?? null, task_id: f.task ?? null, conversation_id: f.goal ? `conv-${f.goal}` : null, due: f.due ?? null });
const goalRow = (f: Fields & { purpose?: string; direction: string; expected?: string; counts?: GoalCounts; spend?: GoalItem["goal"]["spend"]; waits?: GoalItem["goal"]["waits"]; decisions?: GoalItem["goal"]["decisions"] }): GoalItem => ({ ...common(f, false), kind: "goal", conversation_id: `conv-${f.id}`, goal: { area: null, purpose: f.purpose ?? null, direction: f.direction, expected: f.expected ?? null, follows: null, followed_by: [], decisions: f.decisions ?? [], finish: null, ...(f.counts ?? { tasks_verified: null, tasks_planned: null }), spend: f.spend, waits: f.waits ?? [], since: Math.round(f.since), nowLine: null, workers: [], flag: null } });
const BRANCH_HEAD = "3f9c2a1b7d4e6f8091a2b3c4d5e6f708192a3b4c";
// A run on a code task: names the core makes, on a repository of the reserved example domain.
const syntheticBranch = (task: string): Run["branch"] => ({
  repository: "https://git.example.com/home/payments.git", name: `lina/${task}`, head: BRANCH_HEAD,
  open_command: `git fetch origin lina/${task} && git worktree add --detach ../lina-${task} ${BRANCH_HEAD}`,
});
const taskRow = (f: Fields & { n: number; purpose?: string; doneWhen: string; after?: number[]; runs: Run[] }): TaskItem => ({ ...common(f, false), kind: "task", task: { n: f.n, purpose: f.purpose ?? null, done_when: f.doneWhen, after: f.after ?? [], branch_holder: "run", owner_branch: null, runs: f.runs } });
const todoRow = (f: Omit<Fields, "state"> & { options?: string[]; recommend?: string; reason?: string; material?: string; judgement?: boolean }): TodoItem => ({ ...common({ ...f, state: "waiting" }, true), kind: "todo", todo: { options: f.options ?? [], recommend: f.recommend ?? "", reason: f.reason ?? "", material: f.material ?? "", answer: null, note: null, answered_by: null, answer_source: null, opened_by: f.goal || f.options ? "agent" : "person", judgement: f.judgement ?? false, shown: true, went_ahead: false, endable: !(f.goal || f.options), assignedAgent: null, prepared: null, accepts: { options: f.options ?? [], reason: null }, reopen: { allowed: false, reason: "not_reopenable" } } });

type Machine = Scene["devices"]["nodes"][number];
type Failure = NonNullable<Machine["tools"][number]["failure"]>;
export const machineRow = (name: string, keeper: string, seenAt: number | null, cap: number, running: number, tools: string[], failing: Readonly<Record<string, Failure>> = {}): Machine => ({
  name, keeper, joined: seenAt !== null, reported: seenAt !== null, seenAt, cap, running, os: "linux", arch: "x86_64", cpus: 8, memory: 16384, steady: true, fastLink: true, unconfined: [], userSetup: [], gpus: [], provenAt: null, osOnly: false,
  grants: { screenRecording: null, accessibility: null, browser: null }, allocation: "container_slots", ...(seenAt === null ? {} : { lastReport: { at: seenAt } }),
  tools: tools.map((name) => ({
    name, state: failing[name] ? "failing" : "passing", failure: failing[name] ?? null, signingIn: false,
    signIn: failing[name]?.kind === "no_token" ? "needs_person" : "signed_in",
    ...(name === "탐색" && !failing[name] ? { signInChecked: true } : {}),
  })),
});

/** The core gives a node's report twice: as the present one and as the last one with its time. */
const reporting = (row: Machine, live: NonNullable<Machine["live"]>): Machine => ({ ...row, live, ...(row.lastReport ? { lastReport: { ...row.lastReport, live } } : {}) });

export function generateScene(seed: number = SYNTHETIC_SEED, options: SceneOptions): Scene {
  const { now } = options, rng = mulberry32(seed), names = shuffle(rng, AGENT_NAMES).slice(0, options.delegatedTodos ? 4 : 3), machines = shuffle(rng, MACHINE_NAMES).slice(0, 3);
  const agentModels: Pick<AgentCard, "model" | "reasoning_effort">[] = [{ model: "anthropic/model-a", reasoning_effort: "high" }, { model: "openai/model-c", reasoning_effort: "medium" }];
  const agents: AgentCard[] = names.map((name, i) => ({
    id: `ag-${i + 1}`, name, specialty: "", color: null, ...(agentModels[i] ?? { model: null, reasoning_effort: null }),
    ...(!options.chats || LAST_MESSAGE_BEFORE_TODAY[i] === undefined ? {} : { last_message_at: Math.floor(now / DAY) * DAY - LAST_MESSAGE_BEFORE_TODAY[i] }),
  }));
  const agentId = (i: number) => agents[i].id, weekOffset = Math.min(2, daysToNextWeek(now) - 1), delegate = options.delegatedTodos ? agentId(3) : undefined;
  let runs = 0;
  const run = (attempt: number, state: Run["state"], at: number, machine: string | null, line: string | null = null, artifacts: string[] = [], noMachine = false): Run => ({ run: `00000000-0000-4000-8000-${String(++runs).padStart(12, "0")}`, attempt, state, mid_state: null, no_node: noMachine, silent_since: null, line, node: machine, at: Math.round(at), pull_request: null, branch: null, artifacts });

  const goals: GoalItem[] = [
    goalRow({ id: "G1", owner: agentId(0), title: "릴리스 노트 정리", state: "running", since: now - 2 * DAY, due: day(now, 0), purpose: "배포 뒤에 무엇이 바뀌었는지 다시 묻지 않으려고", direction: "이번 릴리스의 변경이 모두 노트에 실림", expected: "변경 17건이 기능별로 한 줄씩 노트에 있음", line: "릴리스마다 바뀐 점을 한곳에 모으는 중", decisions: [{ sentence: "노트는 기능별로 묶는다", data: null, origin: "person", tier: 3 }, { sentence: "내부 변경은 노트에서 뺀다", data: null, origin: "agent", tier: 1 }, { sentence: "노트는 문서 폴더에 올린다", data: null, origin: "default", tier: null }] }),
    goalRow({ id: "G2", owner: agentId(1), title: options.delegatedTodos ? "릴리스 노트 정리" : options.manyTodos ? "결제 화면 개편: 카드사별 실패 문구와 다시 시도 버튼 정리" : "결제 화면 개편", state: "running", since: now - 5 * DAY, due: day(now, -2), direction: "새 결제 화면이 모든 카드사에서 통과", line: "결제 중 이탈이 많다는 의견을 확인함" }),
    goalRow({ id: "G3", owner: agentId(2), title: "백업 주기 점검", state: "waiting", since: now - 3 * DAY, detail: ["person: 복구 연습에 쓸 두 시간 확인 필요"], waits: [{ kind: "todo", todo: "복구 연습에 쓸 두 시간 확인 필요" }], direction: "복구 연습을 한 번 마침", line: "백업이 실제로 복구되는지 확인하는 중" }),
    goalRow({ id: "G4", owner: agentId(0), title: "온보딩 문서 갱신", state: "done", since: now - DAY, direction: "새 가이드가 문서 사이트에 올라감", line: "처음 온 사람이 혼자 시작할 수 있게 정리함" }),
    goalRow({ id: "G5", owner: agentId(1), title: "검색 속도 개선", state: "running", since: now - 4 * DAY, due: day(now, 20), direction: "느린 질의 상위 열 개 1초 안에 완료", line: "검색이 느리다는 의견이 많음" }),
    goalRow({ id: "G10", owner: agentId(2), title: "월간 통계 정리", state: "waiting", since: now - 30 * MIN, detail: ["queued: 통계: 월별 합계 만들기"], waits: [{ kind: "queued", task: "통계: 월별 합계 만들기" }], direction: "월별 합계가 한 표에 모임", line: "월별 합계를 한곳에 모으는 중" }),
    goalRow({ id: "G11", owner: agentId(2), title: "분기 보고서 정리", state: "waiting", since: now - 20 * MIN, detail: ["queued: 보고서: 분기 표 만들기"], waits: [{ kind: "queued", task: "보고서: 분기 표 만들기" }], direction: "분기 표가 보고서에 들어감", line: "분기 숫자를 한 장에 모으는 중" }),
    goalRow({ id: "G12", owner: agentId(1), title: "환불 문의 답장 정리", state: "not_started", since: now - 10 * MIN, detail: ["judgement to-dos are at the ceiling"], direction: "밀린 환불 문의에 모두 답함", line: "" }),
  ];

  const tasks: TaskItem[] = [
    taskRow({ id: "k-101", goal: "G1", owner: agentId(0), doer: delegate ?? agentId(0), title: options.delegatedTodos ? "Review invoices" : "릴리스 변경 목록 정리", state: options.delegatedTodos ? "done" : "running", since: options.delegatedTodos ? now : now - 12 * MIN, line: "변경마다 한 줄 요약을 붙이는 중", n: 1, purpose: "릴리스 노트에 바뀐 점을 빠짐없이 실으려고", doneWhen: options.delegatedTodos ? "변경 목록의 항목마다 근거가 있음" : "병합된 변경이 빠짐없이 목록에 있음", runs: [run(1, "accepted", now - 2 * HOUR - 40 * MIN, machines[0], "초안을 남김"), run(2, "rejected", now - 40 * MIN, machines[1], "변경마다 한 줄 요약이 빠짐"), run(3, options.delegatedTodos ? "accepted" : "running", options.delegatedTodos ? now : now - 12 * MIN, machines[0])] }),
    taskRow({ id: "k-102", goal: "G2", owner: agentId(1), doer: agentId(1), title: "위키: 결제 화면 문서 정리", state: "running", since: now - 2 * HOUR, n: 1, doneWhen: "입력 폼이 모든 화면 폭에서 맞음", runs: [{ ...run(1, "running", now - 2 * HOUR, machines[1]), branch: syntheticBranch("k-102") }] }),
    taskRow({ id: "k-103", goal: "G2", owner: agentId(1), doer: agentId(1), title: "결제: 오류 문구 바꾸기", state: "stopped", since: now - 52 * MIN, detail: ["응답이 없어 중단됨"], n: 2, doneWhen: "오류 문구가 새 문체로 바뀜", runs: [run(1, "accepted", now - 2 * HOUR, machines[2], "오류 문구 초안을 남김"), run(2, "accepted", now - 90 * MIN, machines[2]), run(3, "cancelled", now - 52 * MIN, machines[2])] }),
    taskRow({ id: "k-104", goal: "G2", owner: agentId(1), doer: agentId(1), title: "결제: 실패 화면 검토", state: "waiting", since: now - 3 * HOUR, detail: ["검토를 기다리는 중"], line: "실패 화면 세 곳의 문구와 버튼을 비교함", n: 3, doneWhen: "실패 화면 검토를 마침", runs: [run(1, "unverified", now - 3 * HOUR, machines[0], "4 tests passed and 2 failed.")] }),
    taskRow({ id: "k-105", goal: "G3", owner: agentId(2), doer: agentId(2), title: "백업: 지난 기록 살펴보기", state: "done", since: now - 2 * HOUR, line: "지난 한 달 백업이 모두 끝까지 돌았음", n: 1, doneWhen: "지난 한 달 백업 기록을 확인함", runs: [run(1, "accepted", now - 2 * HOUR - 9 * MIN, machines[1], "지난 한 달 기록을 살펴봄", ["백업 기록 요약", "contract.pdf"])] }),
    taskRow({ id: "k-106", goal: "G3", owner: agentId(2), doer: agentId(2), title: "백업: 복구 연습 준비하기", state: "not_started", since: now - 5 * MIN, n: 2, after: [1], doneWhen: "복구 연습 날짜가 정해짐", runs: [] }),
    taskRow({ id: "T10", goal: "G4", owner: agentId(0), doer: agentId(0), title: "가이드 초안 쓰기", state: "done", since: now - DAY, line: "새 가이드를 문서 사이트에 올리고 첫 화면에 연결함", n: 1, doneWhen: "초안이 검토를 통과함", runs: [run(1, "accepted", now - DAY - 20 * MIN, machines[1])] }),
    taskRow({ id: "T11", goal: "G5", owner: agentId(1), doer: agentId(1), title: "색인 구조 비교", state: "stuck", since: now - 5 * HOUR, detail: ["두 색인 구조의 속도를 비교하지 못함"], n: 1, doneWhen: "두 색인 구조의 속도를 비교함", runs: [run(1, "rejected", now - 5 * HOUR, machines[0], "두 구조 모두 시간 안에 끝나지 않음")] }),
    taskRow({ id: "k-107", goal: "G10", owner: agentId(2), doer: agentId(2), title: "통계: 월별 합계 만들기", state: "running", since: now - 30 * MIN, n: 1, doneWhen: "월마다 합계가 있음", runs: [run(1, "queued", now - 30 * MIN, null)] }),
    taskRow({ id: "k-111", goal: "G11", owner: agentId(2), doer: agentId(2), title: "보고서: 분기 표 만들기", state: "running", since: now - 20 * MIN, n: 1, doneWhen: "분기마다 합계가 있음", runs: [run(1, "queued", now - 20 * MIN, null, null, [], true)] }),
    taskRow({ id: "k-108", owner: agentId(0), doer: agentId(0), title: "통계: 지난달 합계 맞춰 보기", state: "running", since: now - 25 * MIN, n: 1, doneWhen: "지난달 합계가 원본과 같음", runs: [run(1, "checking", now - 8 * MIN, machines[0])] }),
    taskRow({ id: "k-109", owner: agentId(0), doer: agentId(0), title: "월별 합계 만들기", state: "running", since: now - 30 * MIN, n: 1, doneWhen: "월마다 합계가 있음", runs: [run(1, "queued", now - 30 * MIN, null, null, [], true)] }),
    taskRow({ id: "k-110", owner: agentId(0), doer: agentId(0), title: "지난달 합계 맞추기", state: "running", since: now - 20 * MIN, n: 1, doneWhen: "지난달 합계가 원본과 같음", runs: [run(1, "queued", now - 20 * MIN, null)] }),
  ];

  const todos: TodoItem[] = [
    todoRow({ id: "T2", goal: "G1", owner: delegate ?? agentId(0), title: "배포를 금요일 오후에 할지 결정 필요", since: now - 3 * DAY, options: ["금요일 오후", "월요일 오전"], recommend: "금요일 오후", reason: "금요일 오후가 사용량이 가장 적어요." }),
    todoRow({ id: "G3-ask", goal: "G3", task: "k-105", owner: agentId(2), title: "복구 연습에 쓸 두 시간 확인 필요", since: now - 2 * HOUR, material: "이번 주 후보 시간 두 개를 골라 둠" }),
    todoRow({ id: "T12", goal: "G5", owner: agentId(2), title: "자주 쓰는 검색어 열 개 확인 필요", since: now - DAY, judgement: true }),
    todoRow({ id: "k-102-ask", goal: "G2", task: "k-102", owner: agentId(1), title: "카드 번호를 앞 여섯 자리까지 표시할지 결정 필요", since: now - DAY - 4 * HOUR }),
    todoRow({ id: "T3", owner: agentId(0), title: "공지 문구 확인", since: now - DAY, due: day(now, weekOffset) }),
    todoRow({ id: "T9", owner: agentId(2), title: "저장소 접근 권한 주기", since: now - 2 * DAY, due: day(now, 30) }),
  ];

  if (options.manyTodos) {
    const topics = ["연말 행사 촬영 장소와 소품 목록을 정리하고 담당자 확인", "계약서 검토", "사진 고르기", "월간 정산 자료 모으기", "회의 일정 잡기"];
    todos.push(...Array.from({ length: 50 }, (_, i) => todoRow({ id: `T${100 + i}`, owner: agentId(i % 3), title: `${topics[i % topics.length]} ${i + 1}`, since: now - DAY })));
  }
  if (options.todoList) {
    goals.push(goalRow({ id: "G6", owner: agentId(2), title: "팀 회고 준비", state: "running", since: now - 3 * HOUR, detail: ["plan"], direction: "회고 날짜와 안건이 정해짐" }));
    todos.push(todoRow({ id: "T14", owner: agentId(0), title: "회의실 예약하기", since: now - DAY - 2 * HOUR, due: day(now, 0) }), todoRow({ id: "T15", owner: agentId(1), title: "명함 새로 주문하기", since: now - 2 * DAY }));
  }

  if (options.preparedTodos) {
    // Two to-dos another agent prepared (lina#60): one whose file is on the Desk, one whose file is still the run's own.
    const checked = tasks.find((t) => t.id === "k-105")!.task.runs[0];
    const prepared = (row: TodoItem, by: string, prep: NonNullable<TodoItem["todo"]["prepared"]>): TodoItem => ({ ...row, todo: { ...row.todo, assignedAgent: by, prepared: prep } });
    todos.push(
      prepared(todoRow({ id: "T16", owner: agentId(0), title: "녹음실 예약하기", since: now - 3 * HOUR, due: day(now, 0) }), agentId(1), { line: "녹음실 두 곳의 견적을 받아 비교함", results: { kind: "desk", repo: "inbox", path: "quote.pdf" }, needs: "계약금 결제", by: agentId(1), at: now - 40 * MIN }),
      prepared(todoRow({ id: "T17", owner: agentId(1), title: "백업 계약 갱신하기", since: now - 5 * HOUR }), agentId(2), { line: "지난 계약서와 한 달 백업 기록을 모아 둠", results: { kind: "artifact", run: checked.run, name: "contract.pdf" }, needs: null, by: agentId(2), at: now - 2 * HOUR }),
    );
  }
  const rows: Item[] = [...goals, ...tasks, ...todos];
  if (options.cards) {
    const keeper = agentId(0), done = (at: number, artifacts: string[] = []) => ({ ...run(1, "accepted", at, machines[1]), artifacts });
    const ended = todoRow({ id: CARD_IDS.ended, goal: "G7", owner: keeper, title: "사진은 몇 년치까지 넣을까요?", since: now - 50 * MIN, recommend: "최근 5년", reason: "오래된 사진은 화질이 낮아요." });
    const answered = todoRow({ id: CARD_IDS.answered, goal: "G7", owner: keeper, title: "앨범 이름은 뭐로 할까요?", since: now - 45 * MIN, reason: "공유 링크에 이름이 보여요." });
    // The ended goal G9's record: a question, then the merge the person allowed, then its close (lina#68).
    const byPerson = (row: TodoItem, answer: string): TodoItem => ({ ...row, state: "done", on_person: false, todo: { ...row.todo, answer, answered_by: "person", answer_source: "this_turn" } });
    const movingDay = byPerson(todoRow({ id: CARD_IDS.closedGoal.question, goal: "G9", owner: keeper, title: "이사 날짜 결정 필요", since: now - 3 * HOUR - 50 * MIN, options: ["이번 달 말", "다음 달 첫 주"] }), "다음 달 첫 주");
    const merge = byPerson(todoRow({ id: CARD_IDS.closedGoal.merge, goal: "G9", owner: keeper, title: "병합 승인", since: now - 3 * HOUR - 20 * MIN }), "검사 통과 후 병합");
    rows.push(
      goalRow({ id: "G6", owner: keeper, title: "견적서 양식 정리", state: "running", since: now - 2 * HOUR, detail: ["plan"], direction: "견적서를 한 양식으로 씀", line: "지난 견적서부터 모으는 중" }),
      goalRow({ id: "G7", owner: keeper, title: "가족 사진첩 정리", state: "running", since: now - 2 * DAY, direction: "가족 앨범을 날짜별로 나눠 공유함", line: "사진을 날짜별로 나누는 중", counts: { tasks_verified: 1, tasks_planned: 3 }, spend: { budget: "50", used: "12", left: "38", reserved: "0", results: [{ label: "앨범", url: "https://example.org/album" }] } }),
      goalRow({ id: "G8", owner: keeper, title: "가계부 자동 정리", state: "stuck", since: now - 5 * HOUR, direction: "카드 내역이 매달 가계부에 들어감", line: "은행 파일이 안 열려 다른 내보내기를 찾는 중", counts: { tasks_verified: 1, tasks_planned: 3 } }),
      goalRow({ id: "G9", owner: keeper, title: "이사 체크리스트", state: "done", since: now - 3 * HOUR, purpose: "이사하는 날 빠뜨리는 일이 없게 하려고", direction: "이사 전에 할 일이 한 장에 정리됨", expected: "이사 전날까지 할 일 14개가 날짜순으로 한 장에 있음", line: "새 집 체크리스트를 공유 폴더에 올림", counts: { tasks_verified: 3, tasks_planned: 3 }, decisions: [{ sentence: "이사는 다음 달 첫 주에 한다", data: null, origin: "person", tier: null }, { sentence: "할 일은 날짜별로 묶는다", data: null, origin: "agent", tier: null }, { sentence: "체크리스트는 공유 폴더에 둔다", data: null, origin: "default", tier: null }] }),
      taskRow({ id: "k-201", goal: "G7", owner: keeper, doer: keeper, title: "앨범 목록 만들기", state: "done", since: now - DAY, line: "앨범 목록을 만듦", n: 1, doneWhen: "앨범마다 날짜와 장수가 있음", runs: [done(now - DAY - 10 * MIN)] }),
      taskRow({ id: "k-202", goal: "G7", owner: keeper, doer: keeper, title: "날짜별로 나누기", state: "running", since: now - HOUR, line: "사진을 날짜별로 나누는 중", n: 2, doneWhen: "사진이 모두 날짜별 앨범에 있음", runs: [run(1, "running", now - HOUR, machines[0])] }),
      taskRow({ id: "k-203", goal: "G7", owner: keeper, doer: keeper, title: "공유 링크 만들기", state: "not_started", since: now - HOUR, n: 3, doneWhen: "가족이 앨범을 열어 봄", runs: [] }),
      taskRow({ id: "k-204", goal: "G9", owner: keeper, doer: keeper, title: "체크리스트 쓰기", state: "done", since: now - 3 * HOUR, line: "체크리스트를 공유 폴더에 올림", n: 1, doneWhen: "할 일이 날짜순으로 한 장에 있음", runs: [{ ...done(now - 3 * HOUR - 10 * MIN, [...RUN_ARTIFACTS]), pull_request: "/forge/pulls/0b9c1f4e-8f3a-4c2e-9d1b-7a6e5f4d3c2b", branch: syntheticBranch("k-204") }] }),
      taskRow({ id: "k-205", goal: "G9", owner: keeper, doer: keeper, title: "업체 연락처 모으기", state: "done", since: now - 4 * HOUR, line: "업체 세 곳의 연락처를 모음", n: 2, doneWhen: "업체 세 곳의 전화번호가 표에 있음", runs: [run(1, "proven", now - 4 * HOUR, machines[1])] }),
      taskRow({ id: "k-206", goal: "G9", owner: keeper, doer: keeper, title: "공유 폴더 열어 보기", state: "done", since: now - 3 * HOUR, line: "공유 폴더에서 체크리스트가 열림", n: 3, after: [1], doneWhen: "공유 폴더에서 체크리스트가 열림", runs: [run(1, "proven", now - 3 * HOUR, machines[1])] }),
      movingDay, merge,
      todoRow({ id: CARD_IDS.todo, owner: keeper, title: "세탁소 옷 찾기", since: now - DAY, due: day(now, weekOffset) }),
      { ...ended, state: "done", on_person: false, line: "지난번에 최근 5년만 넣자고 하셨어요.", todo: { ...ended.todo, note: "지난번에 최근 5년만 넣자고 하셨어요.", answered_by: "agent", answer_source: "earlier" } },
      { ...answered, state: "done", on_person: false, line: "우리 가족 앨범으로 정했어요.", todo: { ...answered.todo, answer: "우리 가족 앨범", note: "우리 가족 앨범으로 정했어요.", answered_by: "agent", answer_source: "this_turn" } },
      todoRow({ id: "c-ask-1", goal: "G7", owner: keeper, title: "가족 앨범을 누구까지 볼 수 있게 할까요?", since: now - 40 * MIN, options: ["가족만", "친구까지", "링크 받은 사람 모두"], recommend: "가족만", reason: "아이 사진이 많아요. 가족만 열어 두면 나중에 넓히기 쉬워요." }),
      todoRow({ id: "c-ask-2", goal: "G7", owner: keeper, title: "앨범 표지는 어느 사진으로 할까요?", since: now - 30 * MIN, options: [SEA, HILL], recommend: SEA, reason: "바다 사진이 가장 많이 나온 여행이에요." }),
      todoRow({ id: "c-ask-3", owner: keeper, title: "정기 점검은 어느 요일에 할까요?", since: now - 20 * MIN, options: ["화요일 오전", "목요일 오후"], reason: "두 날 모두 비어 있어요." }),
    );
  }
  if (options.manyFinished) {
    const done = tasks.find((t) => t.id === "k-105");
    if (done) {
      for (let i = 0; i < MANY_FINISHED; i++) {
        const ended = now - (3 + 3 * i) * HOUR;
        rows.push({ ...done, id: `k-${300 + i}`, goal_id: null, conversation_id: null, title: `${FINISHED_WORK[i % FINISHED_WORK.length]} ${FINISHED_STEP[Math.floor(i / FINISHED_WORK.length)]}`, line: "끝까지 마쳤음", since: ended, task: { ...done.task, n: 1, runs: [run(1, "accepted", ended - 9 * MIN, machines[1])] } });
      }
      const holed = rows.find((r) => r.id === `k-${300 + FINISHED_HOLED}`);
      if (holed) holed.title = "정산 Sheet 표 한 번 손보기: lina-app#12(지난 판 되돌림) 이후 마무리";
    }
  }
  // A done goal's finish, read from its tasks as the core reads it (lina#109, lina#55).
  for (const { id, line, goal } of rows.filter((row): row is GoalItem => row.kind === "goal" && row.state === "done")) {
    const checked = (state: Run["state"]) => rows.filter((row): row is TaskItem => row.kind === "task" && row.goal_id === id && row.task.runs.some((each) => each.state === state))
      .map(({ id: task, title, task: { n, done_when, runs } }) => ({ task, n, title, done_when, pull_request: runs.find((each) => each.state === state)!.pull_request }));
    goal.finish = {
      proven: checked("proven"), not_proven: checked("accepted"), delegated: [], expected: goal.expected, result: line,
      decisions: goal.decisions.flatMap(({ origin, sentence, data }, at) => (origin === "person" ? [] : [{ decision: at + 1, origin, sentence, data }])),
    };
  }
  const filesName = MACHINE_NAMES.find((n) => !machines.includes(n)) ?? MACHINE_NAMES[0];
  return {
    now, rows, agents: { agents }, reports: {},
    devices: { version: 1, at: now, silentAfter: 1890, nodes: [
      reporting(machineRow(machines[0], agentId(0), now - 20, 4, 2, ["글결", "탐색"]),
        { cap: 2, avail_memory_mib: 6144, avail_cpus: 2.5, free_gpus: [], pressure: "ok", build_runs: 2, unrealized_memory_mib: 512, disk_mib: 122_880 }),
      { ...machineRow(machines[1], agentId(1), now - 25, 4, 1, ["글결", "탐색"], { 탐색: { kind: "no_token", exitCode: 1, tail: "", since: now - 2 * HOUR } }),
        os: "macos", arch: "aarch64", osOnly: true, grants: { screenRecording: true, accessibility: false, browser: null }, allocation: "whole_device" },
      reporting(machineRow(machines[2], agentId(1), now - 3 * HOUR, 2, 0, ["글결", "탐색"], { 글결: { kind: "timeout", exitCode: null, tail: "", since: now - 4 * HOUR } }),
        { avail_memory_mib: 4096, avail_cpus: 2, free_gpus: [], pressure: "ok", build_runs: 0, unrealized_memory_mib: 0, disk_mib: 40_960 }),
      machineRow(filesName, agentId(2), now - 15, 2, 0, ["보관"]),
    ] },
    settings: { ...settingsScene(now, options.settings ?? null), linaAgent: agents[0].id, personName: SYNTHETIC_OWNER.name, personPicture: true },
    notices: [
      { id: "6f1d2c3a-0000-4000-8000-000000000001", agent: agentId(0), kind: "word", sentence: "릴리스 노트 초안을 문서 폴더에 올렸어요.", data: null, item_id: "G1", at: now - 5 * MIN, read: false },
      { id: "6f1d2c3a-0000-4000-8000-000000000002", agent: agentId(1), kind: "secret_write", sentence: "", data: { action: "add", title: "결제 테스트 키", vault: "작업", fields: ["키"] }, item_id: "G2", at: now - 2 * HOUR, read: false },
      { id: "6f1d2c3a-0000-4000-8000-000000000003", agent: agentId(2), kind: "tool_failing", sentence: "솔방울에서 탐색 툴이 실패하기 시작했어요.", data: { machine: "솔방울", tools: [{ tool: "탐색", kind: "no_token", exit_code: 1 }] }, item_id: null, at: now - DAY, read: true },
    ],
  };
}

const device = (fields: Partial<SettingsDevice>): SettingsDevice => ({ deny: [], kind: "lina", model_check: "http://127.0.0.1:3425/v1/models", root: "lina-file-node", scan_s: 300, volumes: [], ...fields });
function settingsScene(now: number, variant: SettingsVariant | null): SettingsScene {
  const models: SettingsModel[] = [{ provider: "anthropic", id: "model-a", state: "ok", left: 72, resetAt: now + 3 * HOUR - 10 * MIN, accounts: 1 }, { provider: "anthropic", id: "model-b", state: "ok", left: 40, resetAt: now + 2 * DAY, accounts: 1 }, { provider: "openai", id: "model-c", state: "out_of_quota", left: 0, resetAt: now + 5 * HOUR, accounts: 1 }];
  const account = (provider: string, n: number, limits: SceneAccount["limits"], state?: SceneAccount["state"]): SceneAccount => ({ provider, id: `digest-${provider}-${n}`, plan: "plan-max", limits, ...(state ? { state } : {}) });
  const claude = account("anthropic", 1, [{ key: "fiveHour", percent: 10, resetAt: now + 3 * HOUR - 10 * MIN, short: true }, { key: "weekly", percent: 28, resetAt: now + 5 * DAY }, { key: "custom:model-b · 7 days", percent: 60, resetAt: now + 2 * DAY }]);
  let accounts = [claude, account("openai", 1, [{ key: "weekly", percent: 100, resetAt: now + 5 * HOUR }])];
  if (variant === "accounts") {
    accounts = [account("anthropic", 0, [{ key: "weekly", percent: 100, resetAt: now + 3 * DAY }]), claude, account("anthropic", 2, [], "reauth"), account("openai", 1, [], "paused"), account("openai", 2, [], "reauth"), account("google", 1, []),
      account("anthropic", 3, [{ key: "weekly", percent: 10, resetAt: now + 4 * DAY, readAt: now - 9 * HOUR }], "unknown"),
      account("xai", 1, [{ key: "weekly", percent: 60, resetAt: now + 3 * DAY, readAt: now - 7 * HOUR }, { key: "monthly", percent: 20, resetAt: now + 20 * DAY, readAt: now - 7 * HOUR }], "unknown"),
      account("antigravity", 1, [{ key: "weekly", percent: 0, resetAt: null, readAt: now - 9 * HOUR, notReadSince: now - HOUR }]),
      account("antigravity", 2, [{ key: "weekly", percent: 45, resetAt: now - HOUR, readAt: now - 9 * HOUR }], "unknown"),
      account("cursor", 1, [{ key: "monthly", percent: 45, resetAt: now + 9 * DAY, readAt: null }], "unknown")];
    models[2] = { ...models[2], state: "unknown", left: null, resetAt: null };
  }
  const modelsDown = variant === "models-down";
  if (variant === "empty") return { writable: true, revisions: [{}], history: [], models, accounts, modelsDown };
  const r1: Settings = {
    devices: { nodes: { 모래톱: device({ host: "모래톱", role: "work", cap: 1, named_cap: 2, fast: true }), 솔방울: device({ host: "솔방울", role: "work", cap: 1, no_repo: true }), 징검돌: device({ host: "징검돌", role: "files", named_cap: 1, no_repo: true }), 나침반: device({ role: "person" }) } },
    worker: { default_runner: "claude", models: { fallback: "anthropic/model-b" }, runners: { claude: { type: "claude", on: true, model: "anthropic/model-a:high", access: "full" }, codex: { type: "command", argv: ["codex", "exec", "-"], on: true, model: "openai/model-c:low", fallback_model: "anthropic/model-b", access: "workspace-write" }, dsh: { type: "command", argv: ["dsh", "-"], on: true, model: "openai/model-d", access: "read-only" } }, routing: [{ name: "docs", when: { labels_any: ["문서"] }, runner: "codex" }] },
  };
  const r2: Settings = structuredClone(r1), r3: Settings = structuredClone(r1);
  r2.worker!.runners!.codex.model = "openai/model-c:medium";
  r3.worker!.runners!.codex.model = "openai/model-c:medium";
  r3.worker!.routing!.push({ name: "quick", when: { labels_any: ["급함"], size: ["S"] }, runner: "dsh" }); r3.devices!.nodes!.모래톱.cap = 2;
  if (variant === "refused") r3.worker!.runners!.claude.on = false;
  const revisions = [{}, r1, r2, r3];
  const by = [{ kind: "cli", principal: SYNTHETIC_OWNER.id, device: "local", at: now - 3 * DAY }, { kind: "app", principal: SYNTHETIC_OWNER.id, device: "나침반", at: now - DAY }, { kind: "outside", principal: "", device: "", at: now - 2 * HOUR }] as const;
  return { writable: variant !== "readonly", revisions, history: by.map(({ at, ...who }, i): SettingsAuditLine => ({ rev: `r${i + 1}`, base: `r${i}`, at, by: who, changes: diffSettings(revisions[i], revisions[i + 1]) })), models, accounts, modelsDown };
}
export const SCENE_COUNTS = { agents: 3, goals: 8, tasks: 13, todos: 6, questions: 4, mine: 2 } as const;
