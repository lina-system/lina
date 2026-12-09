import type { SceneReport } from "./reports";
import type { AgentCard, GoalItem, Item, Notice, Routes, Run, Settings, SettingsAuditLine, SettingsDevice, SettingsModel, TaskItem, TodoItem } from "../api/client";
import type { GoalCounts } from "../model/card";
import { diffSettings } from "../model/settings";

/**
 * The synthetic scene behind tests, captures and the verify skill. It is generated from a seed, never copied
 * from a real home: agent and machine names are invented words, titles are invented Korean work phrases, and
 * every time is relative to the `now` it is generated for, so a capture always reads "12분 전 시작", never a date.
 * Every route the app reads has its body here, shaped by the generated schema types. The work record is one list of
 * rows (`Item`): goals, tasks and waits, as the core keeps it.
 */
export const SYNTHETIC_SEED = 0x5eed;

const AGENT_NAMES = ["Mirel", "Tavo", "Quenna", "Orli", "Pesk"] as const;
const MACHINE_NAMES = ["솔방울", "징검돌", "모래톱", "물레방아"] as const;
// The owner reads by a person's name, as on the hub; "나" would make a line like `나 확인 필요` (lina-app#125).
const OWNER = { id: "owner", name: "도윤" } as const;
export const SYNTHETIC_OWNER = OWNER;

type Rng = () => number;

function mulberry32(seed: number): Rng {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let value = state;
    value = Math.imul(value ^ (value >>> 15), value | 1);
    value ^= value + Math.imul(value ^ (value >>> 7), value | 61);
    return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
  };
}

function shuffle<T>(rng: Rng, values: readonly T[]): T[] {
  const result = [...values];
  for (let index = result.length - 1; index > 0; index -= 1) {
    const other = Math.floor(rng() * (index + 1));
    [result[index], result[other]] = [result[other], result[index]];
  }
  return result;
}

export interface SceneOptions {
  readonly now: number;
  /** Two rows handed to a fourth agent under another agent's goal, with a namesake goal and a delivered task. */
  readonly delegatedTodos?: boolean;
  /**
   * The owner holds 50 more to-dos (`&todos=many`, lina-app#141), as on the hub, and the running task k-102 sits in a goal
   * with a long title: the work tab's first screen and the titles' second line are measured on it.
   */
  readonly manyTodos?: boolean;
  /** The work settings (`&settings=`): this device may only read them, or no revision was ever written. */
  readonly settings?: SettingsVariant | null;
  /**
   * MANY_FINISHED more finished tasks (`&finished=many`, lina-app#186), three hours apart before k-105, each its own line:
   * more than one page of the final rows (lina-app#295).
   */
  readonly manyFinished?: boolean;
  /**
   * The to-do list's rows for browser QA (`&todos=list`, lina-app#295): a to-do of the person's own due today and one with
   * no date, and a goal before its plan. The source adds each open goal's and to-do's card to its agent's chat.
   */
  readonly todoList?: boolean;
  /** The rows the first agent's cards stand for (`&cards=demo`, lina-app#293): CARD_IDS. */
  readonly cards?: boolean;
  /** Two agents with a last message, so the chat list has an order to show and a chat this device has not shown (`&chats=demo`, lina-app#514): LAST_MESSAGE_BEFORE_TODAY. */
  readonly chats?: boolean;
}

/** The items of `&cards=demo` that stand as cards in the first agent's window, the open questions last (newest). */
export const CARD_IDS = {
  goals: ["G6", "G7", "G8", "G9"],
  todo: "c-todo",
  /** A question the agent ended on the person's earlier word (lina-app#477). */
  ended: "c-ended",
  /** A question the agent ended with the person's words of that turn (lina-app#422). */
  answered: "c-answered",
  questions: ["c-ask-1", "c-ask-2", "c-ask-3"],
} as const;

/** An option that is one picture with its label: a small inline SVG, written as the markdown image an agent writes. */
function picture(label: string, svg: string): string {
  const data = encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 30">${svg}</svg>`).replace(/\(/g, "%28").replace(/\)/g, "%29");
  return `![${label}](data:image/svg+xml,${data})`;
}

const SEA = picture("바다", '<rect width="40" height="30" fill="#bfe3f5"/><circle cx="31" cy="8" r="4" fill="#f7d36b"/><rect y="18" width="40" height="12" fill="#3a8fc4"/>');
const HILL = picture("산", '<rect width="40" height="30" fill="#dcefd9"/><polygon points="0,30 14,10 26,30" fill="#4f9a5a"/><polygon points="16,30 28,14 40,30" fill="#2f7a45"/>');

/**
 * How many seconds before the start of today each agent's last message was, in `&chats=demo` and by agent index
 * (lina-app#514): the chat list orders by the newest message and dots a chat this device has not shown. The first and the
 * third agent have one; the second has none. The time is the same for every load of the day, as a core's is, so a chat
 * this device has shown stays without its dot after a reload. The synthetic source seeds the same exchanges into the
 * conversations.
 */
export const LAST_MESSAGE_BEFORE_TODAY: readonly (number | undefined)[] = [0, undefined, 86_400];

export const MANY_FINISHED = 60;
/** Which of them (from the newest) has the hub's holed title (lina-app#228): neither the newest five nor the oldest. */
const FINISHED_HOLED = 20;
const FINISHED_WORK = ["문서", "백업", "배포", "점검", "정리", "보고", "목록", "설정"];
const FINISHED_STEP = ["다듬기", "확인하기", "옮기기", "묶기", "살피기", "고치기", "나누기", "올리기"];

export type SettingsVariant = "readonly" | "empty" | "ocx-down" | "many-warnings";

/** The work settings (lina-app#48) as the core keeps them; the synthetic source writes into it. */
export interface SettingsScene {
  readonly writable: boolean;
  /** The settings of r0 (the empty start), r1, r2, …: the newest last. */
  readonly revisions: Settings[];
  /** One audit line per revision after r0, oldest first. */
  readonly history: SettingsAuditLine[];
  /** The models OCX has on; a model it has off is not in the list. */
  readonly models: SettingsModel[];
  /** `&settings=ocx-down`: OCX does not answer, and the models are the last good list, read at this time. */
  readonly ocxReadAt: number | null;
  readonly linaAgent?: string;
  readonly personName?: string;
  readonly personPicture?: boolean;
}

export interface Scene {
  readonly now: number;
  /** The work record: every row, open and closed, in the order the core lists them. The synthetic source writes into it. */
  readonly rows: Item[];
  readonly agents: Routes["agents"];
  /** The machines 설정 lists as joined (lina-app#408). */
  readonly devices: Routes["devices"];
  readonly settings: SettingsScene;
  /** Reports by id (lina#263): none unless `&reports=demo` adds the synthetic ones (src/fixtures/reports.ts). */
  readonly reports: Record<string, SceneReport>;
  /** The bell's notices (lina#1655), newest first: two unread, one a core event's whose sentence never came. */
  readonly notices: Notice[];
}

const MIN = 60;
const HOUR = 3600;
const DAY = 86400;

function day(now: number, offsetDays: number): string {
  const date = new Date((now + offsetDays * DAY) * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function daysToNextWeek(now: number): number {
  const weekday = (new Date(now * 1000).getDay() + 6) % 7;
  return 7 - weekday;
}

/** What every row names; the part of its kind is added by goal, task or wait. */
interface Fields {
  id: string;
  title: string;
  state: Item["state"];
  since: number;
  owner: string;
  doer?: string;
  line?: string;
  detail?: string[];
  goal?: string;
  task?: string;
  due?: string | null;
}

function common(fields: Fields, onPerson: boolean) {
  return {
    id: fields.id,
    title: fields.title,
    state: fields.state,
    detail: fields.detail ?? [],
    since: Math.round(fields.since),
    line: fields.line ?? "",
    agent: fields.owner,
    doer: fields.doer ?? null,
    on_person: onPerson,
    goal_id: fields.goal ?? null,
    task_id: fields.task ?? null,
    conversation_id: fields.goal ? `conv-${fields.goal}` : null,
    due: fields.due ?? null,
  };
}

/** A goal with the ring's two counts (lina-system/lina#1400), null unless given; the spread keeps the generated type satisfied. */
const goalRow = (fields: Fields & { purpose?: string; direction: string; counts?: GoalCounts; waits?: GoalItem["goal"]["waits"]; decisions?: GoalItem["goal"]["decisions"] }): GoalItem => {
  const counts: GoalCounts = fields.counts ?? { tasks_verified: null, tasks_planned: null };
  return { ...common(fields, false), kind: "goal", conversation_id: `conv-${fields.id}`, goal: { area: null, purpose: fields.purpose ?? null, direction: fields.direction, decided: [], decisions: fields.decisions ?? [], ...counts, waits: fields.waits ?? [] } };
};

const taskRow = (fields: Fields & { n: number; purpose?: string; doneWhen: string; after?: number[]; runs: Run[] }): TaskItem => ({ ...common(fields, false), kind: "task", task: { n: fields.n, purpose: fields.purpose ?? null, done_when: fields.doneWhen, after: fields.after ?? [], runs: fields.runs } });

/** An open wait on the person: a question an agent opened (a goal's, or one with options), or a to-do the person added. */
const todoRow = (fields: Omit<Fields, "state"> & { options?: string[]; recommend?: string; reason?: string; material?: string }): TodoItem => ({
  ...common({ ...fields, state: "waiting" }, true),
  kind: "todo",
  todo: { options: fields.options ?? [], recommend: fields.recommend ?? "", reason: fields.reason ?? "", material: fields.material ?? "", answer: null, note: null, answered_by: null, answer_source: null, opened_by: fields.goal || fields.options ? "agent" : "person", judgement: false, endable: !(fields.goal || fields.options) },
});

export function generateScene(seed: number = SYNTHETIC_SEED, options: SceneOptions): Scene {
  const { now } = options;
  const rng = mulberry32(seed);
  const names = shuffle(rng, AGENT_NAMES).slice(0, options.delegatedTodos ? 4 : 3);
  const machines = shuffle(rng, MACHINE_NAMES).slice(0, 3);
  const agentModels: Pick<AgentCard, "model" | "reasoning_effort">[] = [
    { model: "anthropic/model-a", reasoning_effort: "high" },
    { model: "openai/model-c", reasoning_effort: "medium" },
  ];
  const agents: AgentCard[] = names.map((name, index) => ({ id: `ag-${index + 1}`, name, specialty: "", color: null, ...(agentModels[index] ?? { model: null, reasoning_effort: null }), ...(!options.chats || LAST_MESSAGE_BEFORE_TODAY[index] === undefined ? {} : { last_message_at: Math.floor(now / DAY) * DAY - LAST_MESSAGE_BEFORE_TODAY[index] }) }));
  const agentId = (index: number) => agents[index].id;
  const weekOffset = Math.min(2, daysToNextWeek(now) - 1);
  const delegate = options.delegatedTodos ? agentId(3) : undefined;

  // A task's run: its last state change `at`, on the machine it ran on.
  // Each run's id: a fixed uuid by the order the scene makes it.
  let runs = 0;
  const run = (attempt: number, state: Run["state"], at: number, machine: string | null, line: string | null = null, artifacts: string[] = [], noMachine = false): Run => ({ run: `00000000-0000-4000-8000-${String(++runs).padStart(12, "0")}`, attempt, state, no_machine: noMachine, silent_since: null, line, machine, at: Math.round(at), pull_request: null, artifacts });

  const goals: GoalItem[] = [
    goalRow({ id: "G1", owner: agentId(0), title: "릴리스 노트 정리", state: "running", since: now - 2 * DAY, due: day(now, 0), purpose: "배포 뒤에 무엇이 바뀌었는지 다시 묻지 않으려고", direction: "이번 릴리스의 변경이 모두 노트에 실림", line: "릴리스마다 바뀐 점을 한곳에서 보고 싶어요.",
      decisions: [
        { sentence: "노트는 기능별로 묶는다", data: null, origin: "person", tier: 3 },
        { sentence: "내부 변경은 노트에서 뺀다", data: null, origin: "agent", tier: 1 },
        { sentence: "노트는 문서 폴더에 올린다", data: null, origin: "default", tier: null },
      ],
    }),
    goalRow({ id: "G2", owner: agentId(1), title: options.delegatedTodos ? "릴리스 노트 정리" : options.manyTodos ? "결제 화면 개편: 카드사별 실패 문구와 다시 시도 버튼 정리" : "결제 화면 개편", state: "running", since: now - 5 * DAY, due: day(now, -2), direction: "새 결제 화면이 모든 카드사에서 통과", line: "결제 중에 이탈이 많다는 말을 들었어요." }),
    goalRow({ id: "G3", owner: agentId(2), title: "백업 주기 점검", state: "waiting", since: now - 3 * DAY, detail: ["person: 복구 연습에 쓸 두 시간 확인 필요"], waits: [{ kind: "todo", todo: "복구 연습에 쓸 두 시간 확인 필요" }], direction: "복구 연습을 한 번 마침", line: "백업이 실제로 복구되는지 확인하고 싶어요." }),
    goalRow({ id: "G4", owner: agentId(0), title: "온보딩 문서 갱신", state: "done", since: now - DAY, direction: "새 가이드가 문서 사이트에 올라감", line: "처음 온 사람이 혼자 시작할 수 있게요." }),
    goalRow({ id: "G5", owner: agentId(1), title: "검색 속도 개선", state: "running", since: now - 4 * DAY, due: day(now, 20), direction: "느린 질의 상위 열 개 1초 안에 완료", line: "검색이 느리다는 의견이 많아요." }),
    // Work that cannot run yet (lina-app#337): the core reads this goal waiting while its task's one run is queued.
    goalRow({ id: "G10", owner: agentId(2), title: "월간 통계 정리", state: "waiting", since: now - 30 * MIN, detail: ["queued: 통계: 월별 합계 만들기"], waits: [{ kind: "queued", task: "통계: 월별 합계 만들기" }], direction: "월별 합계가 한 표에 모임", line: "월별 합계를 한곳에서 보고 싶어요." }),
    // The same wait with no machine joined that can take the run (lina-app#411).
    goalRow({ id: "G11", owner: agentId(2), title: "분기 보고서 정리", state: "waiting", since: now - 20 * MIN, detail: ["queued: 보고서: 분기 표 만들기"], waits: [{ kind: "queued", task: "보고서: 분기 표 만들기" }], direction: "분기 표가 보고서에 들어감", line: "분기 숫자를 한 장에 보고 싶어요." }),
    // A new goal the core holds while the person's open judgement to-dos are at the ceiling (lina#1541, lina-app#511).
    goalRow({ id: "G12", owner: agentId(1), title: "환불 문의 답장 정리", state: "not_started", since: now - 10 * MIN, detail: ["judgement to-dos are at the ceiling"], direction: "밀린 환불 문의에 모두 답함", line: "" }),
  ];

  // k-101 is in its third follow-up round (three runs); k-102's checked lines are all missing, so its own title stands in.
  const tasks: TaskItem[] = [
    taskRow({
      id: "k-101",
      goal: "G1",
      owner: agentId(0),
      doer: delegate ?? agentId(0),
      title: options.delegatedTodos ? "Review invoices" : "릴리스 변경 목록 정리",
      state: options.delegatedTodos ? "done" : "running",
      since: options.delegatedTodos ? now : now - 12 * MIN,
      line: "변경마다 한 줄 요약을 붙이는 중",
      n: 1,
      purpose: "릴리스 노트에 바뀐 점을 빠짐없이 실으려고",
      doneWhen: options.delegatedTodos ? "변경 목록의 항목마다 근거가 있음" : "병합된 변경이 빠짐없이 목록에 있음",
      runs: [
        run(1, "accepted", now - 2 * HOUR - 40 * MIN, machines[0], "초안을 남김"),
        run(2, "rejected", now - 40 * MIN, machines[1], "변경마다 한 줄 요약이 빠짐"),
        run(3, options.delegatedTodos ? "accepted" : "running", options.delegatedTodos ? now : now - 12 * MIN, machines[0]),
      ],
    }),
    taskRow({ id: "k-102", goal: "G2", owner: agentId(1), doer: agentId(1), title: "위키: 결제 화면 문서 정리", state: "running", since: now - 2 * HOUR, n: 1, doneWhen: "입력 폼이 모든 화면 폭에서 맞음", runs: [run(1, "running", now - 2 * HOUR, machines[1])] }),
    taskRow({
      id: "k-103",
      goal: "G2",
      owner: agentId(1),
      doer: agentId(1),
      title: "결제: 오류 문구 바꾸기",
      state: "stopped",
      since: now - 52 * MIN,
      detail: ["응답이 없어 멈췄어요"],
      n: 2,
      doneWhen: "오류 문구가 새 문체로 바뀜",
      runs: [run(1, "accepted", now - 2 * HOUR, machines[2], "오류 문구 초안을 남김"), run(2, "accepted", now - 90 * MIN, machines[2]), run(3, "cancelled", now - 52 * MIN, machines[2])],
    }),
    taskRow({
      id: "k-104",
      goal: "G2",
      owner: agentId(1),
      doer: agentId(1),
      title: "결제: 실패 화면 검토",
      state: "waiting",
      since: now - 3 * HOUR,
      detail: ["검토를 기다리는 중"],
      line: "실패 화면 세 곳의 문구와 버튼을 비교함",
      n: 3,
      doneWhen: "실패 화면 검토를 마침",
      runs: [run(1, "unverified", now - 3 * HOUR, machines[0])],
    }),
    taskRow({ id: "k-105", goal: "G3", owner: agentId(2), doer: agentId(2), title: "백업: 지난 기록 살펴보기", state: "done", since: now - 2 * HOUR, line: "지난 한 달 백업이 모두 끝까지 돌았음", n: 1, doneWhen: "지난 한 달 백업 기록을 확인함", runs: [run(1, "accepted", now - 2 * HOUR - 9 * MIN, machines[1], "지난 한 달 기록을 살펴봄", ["백업 기록 요약"])] }),
    // Just created and not started: 예정, no run yet.
    taskRow({ id: "k-106", goal: "G3", owner: agentId(2), doer: agentId(2), title: "백업: 복구 연습 준비하기", state: "not_started", since: now - 5 * MIN, n: 2, after: [1], doneWhen: "복구 연습 날짜가 정해짐", runs: [] }),
    taskRow({ id: "T10", goal: "G4", owner: agentId(0), doer: agentId(0), title: "가이드 초안 쓰기", state: "done", since: now - DAY, line: "새 가이드를 문서 사이트에 올리고 첫 화면에 연결함", n: 1, doneWhen: "초안이 검토를 통과함", runs: [run(1, "accepted", now - DAY - 20 * MIN, machines[1])] }),
    taskRow({ id: "T11", goal: "G5", owner: agentId(1), doer: agentId(1), title: "색인 구조 비교", state: "stuck", since: now - 5 * HOUR, detail: ["두 색인 구조의 속도를 비교하지 못했어요"], n: 1, doneWhen: "두 색인 구조의 속도를 비교함", runs: [run(1, "rejected", now - 5 * HOUR, machines[0], "두 구조 모두 시간 안에 끝나지 않음")] }),
    // The core reads both running: no machine took the first one's only run, the second one's latest run is being checked.
    taskRow({ id: "k-107", goal: "G10", owner: agentId(2), doer: agentId(2), title: "통계: 월별 합계 만들기", state: "running", since: now - 30 * MIN, n: 1, doneWhen: "월마다 합계가 있음", runs: [run(1, "queued", now - 30 * MIN, null)] }),
    taskRow({ id: "k-111", goal: "G11", owner: agentId(2), doer: agentId(2), title: "보고서: 분기 표 만들기", state: "running", since: now - 20 * MIN, n: 1, doneWhen: "분기마다 합계가 있음", runs: [run(1, "queued", now - 20 * MIN, null, null, [], true)] }),
    taskRow({ id: "k-108", owner: agentId(0), doer: agentId(0), title: "통계: 지난달 합계 맞춰 보기", state: "running", since: now - 25 * MIN, n: 1, doneWhen: "지난달 합계가 원본과 같음", runs: [run(1, "checking", now - 8 * MIN, machines[0])] }),
    // The core reads both running. One queued run no joined machine can take, one a machine can (lina-app#355).
    taskRow({ id: "k-109", owner: agentId(0), doer: agentId(0), title: "월별 합계 만들기", state: "running", since: now - 30 * MIN, n: 1, doneWhen: "월마다 합계가 있음", runs: [run(1, "queued", now - 30 * MIN, null, null, [], true)] }),
    taskRow({ id: "k-110", owner: agentId(0), doer: agentId(0), title: "지난달 합계 맞추기", state: "running", since: now - 20 * MIN, n: 1, doneWhen: "지난달 합계가 원본과 같음", runs: [run(1, "queued", now - 20 * MIN, null)] }),
  ];

  // The owner's questions (a wait with a goal) and own to-dos (a wait with none). Another agent's wait under G5: an agent's goals count only its own.
  const todos: TodoItem[] = [
    todoRow({ id: "T2", goal: "G1", owner: delegate ?? agentId(0), title: "배포를 금요일 오후에 할지 결정 필요", since: now - 3 * DAY, options: ["금요일 오후", "월요일 오전"], recommend: "금요일 오후", reason: "금요일 오후가 사용량이 가장 적어요." }),
    // Raised by the closed task k-105, which k-106 follows: the one to-do the person is to check.
    todoRow({ id: "G3-ask", goal: "G3", task: "k-105", owner: agentId(2), title: "복구 연습에 쓸 두 시간 확인 필요", since: now - 2 * HOUR, material: "이번 주 후보 시간 두 개를 골라 둠" }),
    todoRow({ id: "T12", goal: "G5", owner: agentId(2), title: "자주 쓰는 검색어 열 개 확인 필요", since: now - DAY }),
    todoRow({ id: "k-102-ask", goal: "G2", task: "k-102", owner: agentId(1), title: "카드 번호를 앞 여섯 자리까지 표시할지 결정 필요", since: now - DAY - 4 * HOUR }),
    todoRow({ id: "T3", owner: agentId(0), title: "공지 문구 확인", since: now - DAY, due: day(now, weekOffset) }),
    todoRow({ id: "T9", owner: agentId(2), title: "저장소 접근 권한 주기", since: now - 2 * DAY, due: day(now, 30) }),
  ];

  if (options.manyTodos) {
    const topics = ["연말 행사 촬영 장소와 소품 목록을 정리하고 담당자 확인", "계약서 검토", "사진 고르기", "월간 정산 자료 모으기", "회의 일정 잡기"];
    todos.push(...Array.from({ length: 50 }, (_, index) => todoRow({ id: `T${100 + index}`, owner: agentId(index % 3), title: `${topics[index % topics.length]} ${index + 1}`, since: now - DAY })));
  }

  if (options.todoList) {
    goals.push(goalRow({ id: "G6", owner: agentId(2), title: "팀 회고 준비", state: "running", since: now - 3 * HOUR, detail: ["plan"], direction: "회고 날짜와 안건이 정해짐" }));
    todos.push(
      todoRow({ id: "T14", owner: agentId(0), title: "회의실 예약하기", since: now - DAY - 2 * HOUR, due: day(now, 0) }),
      todoRow({ id: "T15", owner: agentId(1), title: "명함 새로 주문하기", since: now - 2 * DAY }),
    );
  }

  const rows: Item[] = [...goals, ...tasks, ...todos];

  if (options.cards) {
    // One goal of each look: before its plan, with a plan, stuck, done with a file; the person's to-do; three questions.
    const keeper = agentId(0);
    const done = (at: number, artifacts: string[] = []) => ({ ...run(1, "accepted", at, machines[1]), artifacts });
    // Two questions its agent ended, as the core sends them (lina#1756): one on the person's earlier word, no answer and
    // the agent's note; one with the person's words of that turn as the answer.
    const ended = todoRow({ id: CARD_IDS.ended, goal: "G7", owner: keeper, title: "사진은 몇 년치까지 넣을까요?", since: now - 50 * MIN, recommend: "최근 5년", reason: "오래된 사진은 화질이 낮아요." });
    const answered = todoRow({ id: CARD_IDS.answered, goal: "G7", owner: keeper, title: "앨범 이름은 뭐로 할까요?", since: now - 45 * MIN, reason: "공유 링크에 이름이 보여요." });
    rows.push(
      goalRow({ id: "G6", owner: keeper, title: "견적서 양식 정리", state: "running", since: now - 2 * HOUR, detail: ["plan"], direction: "견적서를 한 양식으로 씀", line: "지난 견적서부터 모아 볼게요." }),
      goalRow({ id: "G7", owner: keeper, title: "가족 사진첩 정리", state: "running", since: now - 2 * DAY, direction: "가족 앨범을 날짜별로 나눠 공유함", line: "사진을 날짜별로 나누고 있어요.", counts: { tasks_verified: 1, tasks_planned: 3 } }),
      goalRow({ id: "G8", owner: keeper, title: "가계부 자동 정리", state: "stuck", since: now - 5 * HOUR, direction: "카드 내역이 매달 가계부에 들어감", line: "은행 파일이 안 열려 다른 내보내기를 찾고 있어요.", counts: { tasks_verified: 1, tasks_planned: 3 } }),
      goalRow({ id: "G9", owner: keeper, title: "이사 체크리스트", state: "done", since: now - 3 * HOUR, direction: "이사 전에 할 일이 한 장에 정리됨", line: "새 집 체크리스트가 공유 폴더에 있어요.", counts: { tasks_verified: 3, tasks_planned: 3 } }),
      taskRow({ id: "k-201", goal: "G7", owner: keeper, doer: keeper, title: "앨범 목록 만들기", state: "done", since: now - DAY, line: "앨범 목록을 만들었어요.", n: 1, doneWhen: "앨범마다 날짜와 장수가 있음", runs: [done(now - DAY - 10 * MIN)] }),
      taskRow({ id: "k-202", goal: "G7", owner: keeper, doer: keeper, title: "날짜별로 나누기", state: "running", since: now - HOUR, line: "사진을 날짜별로 나누고 있어요.", n: 2, doneWhen: "사진이 모두 날짜별 앨범에 있음", runs: [run(1, "running", now - HOUR, machines[0])] }),
      taskRow({ id: "k-203", goal: "G7", owner: keeper, doer: keeper, title: "공유 링크 만들기", state: "not_started", since: now - HOUR, n: 3, doneWhen: "가족이 앨범을 열어 봄", runs: [] }),
      taskRow({ id: "k-204", goal: "G9", owner: keeper, doer: keeper, title: "체크리스트 쓰기", state: "done", since: now - 3 * HOUR, line: "체크리스트를 공유 폴더에 올렸어요.", n: 1, doneWhen: "할 일이 날짜순으로 한 장에 있음", runs: [done(now - 3 * HOUR - 10 * MIN, ["이사 체크리스트.pdf"])] }),
      todoRow({ id: CARD_IDS.todo, owner: keeper, title: "세탁소 옷 찾기", since: now - DAY, due: day(now, weekOffset) }),
      { ...ended, state: "done", on_person: false, line: "지난번에 최근 5년만 넣자고 하셨어요.", todo: { ...ended.todo, note: "지난번에 최근 5년만 넣자고 하셨어요.", answered_by: "agent", answer_source: "earlier" } },
      { ...answered, state: "done", on_person: false, line: "우리 가족 앨범으로 정했어요.", todo: { ...answered.todo, answer: "우리 가족 앨범", note: "우리 가족 앨범으로 정했어요.", answered_by: "agent", answer_source: "this_turn" } },
      todoRow({ id: "c-ask-1", goal: "G7", owner: keeper, title: "가족 앨범을 누구까지 볼 수 있게 할까요?", since: now - 40 * MIN, options: ["가족만", "친구까지", "링크 받은 사람 모두"], recommend: "가족만", reason: "아이 사진이 많아요. 가족만 열어 두면 나중에 넓히기 쉬워요." }),
      todoRow({ id: "c-ask-2", goal: "G7", owner: keeper, title: "앨범 표지는 어느 사진으로 할까요?", since: now - 30 * MIN, options: [SEA, HILL], recommend: SEA, reason: "바다 사진이 가장 많이 나온 여행이에요." }),
      todoRow({ id: "c-ask-3", owner: keeper, title: "정기 점검은 어느 요일에 할까요?", since: now - 20 * MIN, options: ["화요일 오전", "목요일 오후"], reason: "두 날 모두 비어 있어요." }),
    );
  }

  if (options.manyFinished) {
    const done = tasks.find((task) => task.id === "k-105");
    if (done) {
      for (let index = 0; index < MANY_FINISHED; index++) {
        const ended = now - (3 + 3 * index) * HOUR;
        // In no goal, as most of the hub's finished cards (lina-app#237): each is a line of its own title.
        const title = `${FINISHED_WORK[index % FINISHED_WORK.length]} ${FINISHED_STEP[Math.floor(index / FINISHED_WORK.length)]}`;
        rows.push({ ...done, id: `k-${300 + index}`, goal_id: null, conversation_id: null, title, line: "끝까지 마쳤음", since: ended, task: { ...done.task, n: 1, runs: [run(1, "accepted", ended - 9 * MIN, machines[1])] } });
      }
      // The title shape UI QA round 21 met on the hub (lina-app#228), in made-up words: a Latin word and a ref glued to the bracket after its colon.
      const holed = rows.find((row) => row.id === `k-${300 + FINISHED_HOLED}`);
      if (holed) holed.title = "정산 Sheet 표 한 번 손보기: lina-app#12(지난 판 되돌림) 이후 마무리";
    }
  }

  // Work machines the record holds: one needs nothing, one is busy, one has not reported for hours, then the file machine.
  const filesName = MACHINE_NAMES.find((name) => !machines.includes(name)) ?? MACHINE_NAMES[0];
  // Every runner passes and is signed in, but those named in `failing`; one with no token needs the person.
  type Machine = Scene["devices"]["machines"][number];
  type Failure = NonNullable<Machine["runners"][number]["failure"]>;
  const machineRow = (name: string, keeper: string, seenAt: number | null, cap: number, running: number, runners: string[], failing: Readonly<Record<string, Failure>> = {}): Machine => ({
    name,
    keeper,
    joined: seenAt !== null,
    seenAt,
    cap,
    running,
    runners: runners.map((runner) => ({ name: runner, state: failing[runner] ? "failing" : "passing", failure: failing[runner] ?? null, signIn: failing[runner]?.kind === "no_token" ? "needs_person" : "signed_in", signingIn: false })),
    os: "linux",
    arch: "x86_64",
    cpus: 8,
    memory: 16384,
    steady: true,
    fastLink: true,
    unconfined: [],
    userSetup: [],
    gpus: [],
  });
  const devices: Scene["devices"] = {
    version: 1,
    at: now,
    machines: [
      machineRow(machines[0], agentId(0), now - 20, 4, 2, ["글결", "탐색"]),
      machineRow(machines[1], agentId(1), now - 25, 4, 1, ["글결", "탐색"], { 탐색: { kind: "no_token", exitCode: 1, tail: "", since: now - 2 * HOUR } }),
      machineRow(machines[2], agentId(1), now - 3 * HOUR, 2, 0, ["글결", "탐색"], { 글결: { kind: "timeout", exitCode: null, tail: "", since: now - 4 * HOUR } }),
      machineRow(filesName, agentId(2), now - 15, 2, 0, ["보관"]),
    ],
  };

  return {
    now,
    devices,
    rows,
    agents: { agents },
    settings: { ...settingsScene(now, options.settings ?? null), linaAgent: agents[0].id, personName: OWNER.name, personPicture: true },
    reports: {},
    notices: [
      { id: "6f1d2c3a-0000-4000-8000-000000000001", agent: agentId(0), kind: "word", sentence: "릴리스 노트 초안을 문서 폴더에 올렸어요.", data: null, item_id: "G1", at: now - 5 * MIN, read: false },
      { id: "6f1d2c3a-0000-4000-8000-000000000002", agent: agentId(1), kind: "secret_write", sentence: "", data: { action: "add", title: "결제 테스트 키", vault: "작업", fields: ["키"] }, item_id: "G2", at: now - 2 * HOUR, read: false },
      { id: "6f1d2c3a-0000-4000-8000-000000000003", agent: agentId(2), kind: "tool_failing", sentence: "솔방울에서 탐색 툴이 실패하기 시작했어요.", data: { machine: "솔방울", tools: [{ tool: "탐색", kind: "no_token", exit_code: 1 }] }, item_id: null, at: now - DAY, read: true },
    ],
  };
}

/** A work node as the settings keep it: the defaults the core fills in, then what the node names. */
const device = (fields: Partial<SettingsDevice>): SettingsDevice => ({ deny: [], kind: "lina", model_check: "http://127.0.0.1:3425/v1/models", root: "lina-file-node", scan_s: 300, volumes: [], ...fields });

/**
 * The work settings: three runners (dsh's model is off in OCX, codex's out of quota, so two warnings show), two
 * routing rules, two work machines, a file machine and a person's device, written in three revisions by the CLI,
 * this app and an outside edit. OCX has three of the four models on, from two services.
 */
function settingsScene(now: number, variant: SettingsVariant | null): SettingsScene {
  const models: SettingsModel[] = [
    { provider: "anthropic", id: "model-a", state: "ok", left: 72, resetAt: now + 3 * HOUR - 10 * MIN, accounts: 1 },
    { provider: "anthropic", id: "model-b", state: "ok", left: 40, resetAt: now + 2 * DAY, accounts: 1 },
    { provider: "openai", id: "model-c", state: "out_of_quota", left: 0, resetAt: now + 5 * HOUR, accounts: 1 },
  ];
  const ocxReadAt = variant === "ocx-down" ? now - 7 * MIN : null;
  if (variant === "empty") return { writable: true, revisions: [{}], history: [], models, ocxReadAt };
  const r1: Settings = {
    devices: {
      workers: {
        모래톱: device({ host: "모래톱", role: "work", cap: 1, named_cap: 2, fast: true }),
        솔방울: device({ host: "솔방울", role: "work", cap: 1, no_repo: true }),
        징검돌: device({ host: "징검돌", role: "files", named_cap: 1, no_repo: true }),
        나침반: device({ role: "person" }),
      },
    },
    worker: {
      default_runner: "claude",
      models: { fallback: "anthropic/model-b" },
      runners: {
        claude: { type: "claude", on: true, model: "anthropic/model-a:high", access: "full" },
        codex: { type: "command", argv: ["codex", "exec", "-"], on: true, model: "openai/model-c:low", fallback_model: "anthropic/model-b", access: "workspace-write" },
        dsh: { type: "command", argv: ["dsh", "-"], on: true, model: "openai/model-d", access: "read-only" },
      },
      routing: [{ name: "docs", when: { labels_any: ["문서"] }, runner: "codex" }],
    },
  };
  const r2: Settings = structuredClone(r1);
  r2.worker!.runners!.codex.model = "openai/model-c:medium";
  const r3: Settings = structuredClone(r2);
  r3.worker!.routing!.push({ name: "quick", when: { labels_any: ["급함"], size: ["S"] }, runner: "dsh" });
  r3.devices!.workers!.모래톱.cap = 2;
  if (variant === "many-warnings") {
    // Four models warned about: claude's and the fallback off, codex's out of quota, dsh's off with no fallback to take.
    r3.worker!.runners!.claude.model = "openai/model-d";
    r3.worker!.models!.fallback = "openai/model-d";
  }
  const revisions = [{}, r1, r2, r3];
  const by = [
    { kind: "cli", principal: OWNER.id, device: "local", at: now - 3 * DAY },
    { kind: "app", principal: OWNER.id, device: "나침반", at: now - DAY },
    { kind: "outside", principal: "", device: "", at: now - 2 * HOUR },
  ] as const;
  const history = by.map(({ at, ...who }, index): SettingsAuditLine => ({ rev: `r${index + 1}`, base: `r${index}`, at, by: who, changes: diffSettings(revisions[index], revisions[index + 1]) }));
  return { writable: variant !== "readonly", revisions, history, models, ocxReadAt };
}

/** The numbers the scene is built to show. The fixture test holds the scene to them. */
export const SCENE_COUNTS = {
  agents: 3,
  goals: 8,
  tasks: 13,
  // Waits on the person: four questions (under a goal) and two to-dos of their own (none).
  todos: 6,
  questions: 4,
  mine: 2,
} as const;
