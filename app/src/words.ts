/**
 * Every fixed string the screens show, in one place: the shared term table.
 * Components never hold their own screen text; they read it from here.
 */
import type { ToolStep, WorkState } from "./api/client";

export const STATE_WORD: Record<WorkState, string> = {
  planned: "예정",
  in_progress: "진행 중",
  waiting: "대기",
  stopped: "중단됨",
  done: "완료",
};

/**
 * An approval's short label by the code of the rule that asked (lina#1554). A read with no code, or one not listed
 * here, shows the command alone.
 */
export const APPROVAL_RULE: Readonly<Record<string, string>> = {
  delete_in_root: "루트 경로 삭제",
  recursive_delete: "폴더째 삭제",
  world_writable: "모두에게 쓰기 권한",
  chown_root: "소유자를 root로 변경",
  format_filesystem: "디스크 포맷",
  disk_copy: "디스크 복사",
  block_device: "디스크에 직접 쓰기",
  sql_drop: "테이블 삭제",
  sql_delete: "데이터 전체 삭제",
  sql_truncate: "테이블 비우기",
  system_config: "시스템 설정 변경",
  system_service: "서비스 중지",
  kill_all: "모든 프로세스 종료",
  force_kill: "프로세스 강제 종료",
  kill_by_regex: "패턴으로 프로세스 종료",
  fork_bomb: "포크 폭탄",
  pipe_to_shell: "받은 스크립트 실행",
  process_substitution: "받은 스크립트 실행",
  command_substitution: "받은 명령 실행",
  cloud_metadata: "클라우드 인증 정보 읽기",
  obfuscated_shell: "숨긴 명령 실행",
  secret_upload: "비밀 정보 업로드",
  hidden_unicode: "숨은 문자",
  overwrite_system_file: "시스템 파일 덮어쓰기",
  overwrite_project_config: "프로젝트 설정 덮어쓰기",
  xargs_rm: "여러 파일 삭제",
  find_exec_rm: "찾은 파일 삭제",
  find_dynamic: "찾기 명령의 변수 옵션",
  find_delete: "찾은 파일 삭제",
  dynamic_exec: "변수로 정한 프로그램 실행",
  kill_expansion: "찾은 프로세스 종료",
  copy_system_config: "시스템 설정에 파일 넣기",
  sensitive_path: "인증 파일에 파일 넣기",
  edit_sensitive: "인증 파일 수정",
  edit_system_config: "시스템 설정 수정",
  shell_heredoc: "셸 스크립트 실행",
  git_reset_hard: "Git 변경 사항 버리기",
  git_force_push: "Git 강제 푸시",
  git_clean: "Git 추적 안 된 파일 삭제",
  git_branch_force: "Git 브랜치 강제 삭제",
  chmod_execute: "실행 권한 주고 실행",
  sudo_privilege: "관리자 권한",
  package_uninstall: "패키지 제거",
  mail_send: "메일 보내기",
  secret_delete: "비밀 정보 삭제",
  secret_share: "비밀 정보 공유",
};

/** A secret write's label by its `action` (lina#1669), where it stands as a goal's decision. */
export const SECRET_WRITE: Readonly<Record<string, string>> = { add: "비밀 정보 추가", change: "비밀 정보 변경", archive: "비밀 정보 보관" };

/** API reason codes that read as one word after the state. Other codes (gate, budget, cancelled, unknown) show none. */
export const REASON_WORD: Readonly<Record<string, string>> = {
  decision: "결정 필요",
  feedback: "피드백",
  review: "검증 중",
  hold: "보류",
  blocked_by_item: "진행 대기",
  no_response: "응답 없음",
  unresponsive: "응답 없음",
  failed: "실패",
  rejected: "실패",
  result_missing: "결과 누락",
};

/**
 * A task's reading by its latest run (lina-app#337, #355), and a goal the core holds while the person's open judgement
 * to-dos are at the ceiling (`ceiling`, lina-app#511): the word is said alone, with no state word before it.
 */
export const READING_WORD = { queued: "대기열", no_machine: "머신 없음", verifying: "검증 중", ceiling: "결정 대기" } as const;

export function reasonWord(reason: string | null | undefined): string | null {
  if (!reason) return null;
  return Object.hasOwn(REASON_WORD, reason) ? REASON_WORD[reason] : null;
}

/**
 * What a wait waits for, by the core's reason, the one word a record's line and a stopped card's row read for it
 * (lina-app#174): 결정 필요, 승인 필요 (STOP_WAIT), 다른 일 대기 (STOP_WORD.why); null for any other reason.
 */
export function todoWord(reason: string | null | undefined): string | null {
  if (!reason) return null;
  if (Object.hasOwn(STOP_WAIT, reason)) return STOP_WAIT[reason];
  return reason === "blocked_by_item" ? STOP_WORD.why.blocked_by_item : null;
}

/** A record's state with its reason's word; a wait word stands for 대기, so no line says 대기 twice (lina-app#174). */
export function stateLabel(state: WorkState, reason?: string | null): string {
  if (reason === "queued" || reason === "no_machine" || reason === "verifying" || reason === "ceiling") return READING_WORD[reason];
  const wait = todoWord(reason);
  if (wait) return state === "waiting" ? wait : `${STATE_WORD[state]} · ${wait}`;
  const word = reasonWord(reason);
  return word ? `${STATE_WORD[state]} · ${word}` : STATE_WORD[state];
}

export const SEP = " · ";
const JUST_NOW = "방금";
export const CRUMB = " › ";

export const W = {
  appToken: "앱 토큰",
  appTokenUnkept: "이 브라우저에는 보관할 수 없습니다",
  appTokenRefused: "이 토큰은 거절되었습니다",
  /** The glasses' lens while the phone keeps no app token, or the core refused the one it keeps. */
  lensNoToken: "앱 토큰 없음",
  lensTokenRefused: "앱 토큰 거절됨",
  lensNoAgent: "에이전트 없음",
  enter: "들어가기",
  thisDevice: "이 기기",
  versionGroup: "버전",
  appVersion: "앱",
  coreVersion: "코어",
  forgetDevice: "이 기기에서 잊기",
  due: "마감일",
  done: "완료",
  notDone: "완료 안 됨",
  agents: "에이전트",
  goals: "목표",
  sidebar: "메뉴",
  wordmark: "LINA",
  /** The sidebar's surfaces (lina-app#514): what an agent is doing, its goals, and the kinds of automation later screens hold. */
  activity: "활동",
  automations: "자동화",
  routine: "루틴",
  monitor: "모니터",
  /** The chat list's search, the chat head's panel button and its back control. */
  search: "검색",
  searchNone: "결과 없음",
  panel: "패널",
  resize: "폭 조절",
  back: "뒤로",

  ask: "질문",
  act: "승인",

  dueOverdue: "지남",
  dueToday: "오늘",
  dueWeek: "이번 주",
  agentGoals: "목표",
  why: "왜",
  follows: "이어서",
  decided: "결정",
  /** A decision a default made, before its line in 결정 (lina-app#505). */
  byDefault: "기본값",
  ownerWords: "내 말",
  todos: "할 일",
  cards: "작업",
  runs: "실행",
  todo: "할 일",

  devices: "기기",
  stoppedCount: (n: number) => `중단됨 ${n}`,
  /** 방금 in its first seconds, never `갱신 0초 전` (lina-app#33). */
  fresh: (seconds: number) => `갱신 ${seconds < 5 ? JUST_NOW : `${seconds}초 전`}`,
  connecting: "연결 중",
  stale: "갱신 지연",
  offline: "연결 끊김",
  readFailed: (source?: string) => (source ? `읽기 실패: ${source}` : "읽기 실패"),
  loading: "불러오는 중",
  notFound: "찾을 수 없음",
  empty: "없음",

  send: "보내기",
  /** Why 보내기 under 댓글 and 답 cannot send yet, one line beside it (lina-app#142, #158): an empty field, or the last one on its way. */
  sendWhyBusy: "보내는 중",
  justNow: JUST_NOW,
  writeFailed: "보내지 못함",

  answerField: "답 달기",
  waitingOn: (titles: string) => `진행 대기: ${titles}`,
  answered: "답함",
  undo: "되돌리기",
  cancel: "취소",
  retry: "다시 시도",
  /** A row the core cannot describe: no checked title, no goal or card, no own name that may be drawn. */
  untitled: "제목 없음",
  /** The home's one grey line for the work nothing names (lina-app#124). */
  untitledCount: (n: number) => `제목 없는 ${n}건`,
  /** Whose that grey line's cards are when they are more than one agent's (lina-app#237): how many, no one name. */
  agentsCount: (n: number) => `에이전트 ${n}명`,
  /** The time of the newest card a line of many stands for, said as such (lina-app#237). */
  newest: (time: string) => `가장 최근 ${time}`,
  /** A goal the record closed with to-dos still open, in its own count: how many (lina-app#237). */
  todosLeft: (n: number) => `할 일 ${n}개 남음`,
  /** A goal the record still plans while every card under it is finished: how many (lina-app#237). */
  workDone: (n: number) => `작업 ${n}건 완료`,
  /** A stopped row's words for who it waits on (lina-app#116). */
  needsCheck: "확인 필요",
  waitReview: "검증 중",
  notRetried: "다시 시도 안 함",
  retryScheduled: "다시 시도 예정",
  retryText: "다시 시도해 주세요.",
  errOpenTodos: "열린 할 일 있음",
  errUndoExpired: "10분 지나 되돌릴 수 없음",
  errNotOwnersMark: "되돌릴 완료 표시 없음",
  errNotReopenable: "직접 완료한 할 일만 다시 열 수 있음",
  errNoDecision: "열린 결정 없음",
  errClosed: "이미 닫힌 항목",
  errNoText: "글 없음",
  errTextLength: "글은 2000자까지",
  errTooMany: "쓰기가 너무 많음",
  errSignInRunning: "로그인 진행 중",

  /** A decided approval's answer in its fold. */
  approvalReject: "거절",
  approvalApprove: "승인",
  /** A decided approval's fold when the app was not shown its rule or command (lina-app#372). */
  approvalAsked: "승인",
  /** A secret share's link: how long it opens, and that it opens once. */
  linkFor: (span: string) => `${span} 유효`,
  opensOnce: "한 번만 열림",
  duringConversation: "이 대화 동안",
  /** An archived secret the person can bring back. */
  restorable: "복원 가능",

  talk: "대화",
  talkField: "메시지",
  /** Ends the running turn. A round control beside 보내기 while a turn is in flight (lina-app#286). */
  talkStop: "중단",
  /** One quiet choice on the field while a reply streams: the next message waits until this turn ends (lina-app#286). */
  afterThis: "이 다음에",
  /** The line above the field while a turn goes and no step is known, and the typing dots' name (lina-app#187, #467). */
  replying: "답하는 중",
  /** 맨 아래로, with how many messages came in while the owner read up (lina-app#187). */
  toLatest: (unseen: number) => (unseen ? `맨 아래로 ${unseen}` : "맨 아래로"),
  /** The date between days in 대화 that are neither 오늘 nor 어제, with its year when it is not this year. */
  talkDate: (month: number, date: number, year: number | null) => (year ? `${year}년 ${month}월 ${date}일` : `${month}월 ${date}일`),
  talkBusy: "에이전트가 바쁨",
  talkDown: "에이전트 연결 안 됨",
  talkNoAgent: "맡은 에이전트 없음",
  /** A goal or to-do that names an agent, as a read-only label on the work-only item page. */
  assignedBot: (name: string) => `맡은 봇${SEP}${name}`,
  talkTooLong: "글은 4000자까지",
  talkFailed: "답을 받지 못함",
  /** One line per cause of a failed turn's `error` frame (lina#1720); a cause not here reads as talkFailed. */
  talkFailedCause: {
    refused: "모델이 요청을 거절함",
    unreachable: "모델에 연결 안 됨",
    limit: "사용 한도 도달",
    ended_early: "답이 중간에 끊김",
    store: "대화를 저장하지 못함",
  } as Readonly<Record<string, string>>,
  /** A usage limit with its reset time: 14:05, 어제 23:41 or 11월 2일 09:10. */
  talkLimitUntil: (at: string) => `사용 한도 도달${SEP}${at}에 풀림`,
  talkUnknownAgent: "없는 에이전트",
  talkRefusedKey: "에이전트가 연결을 거절함",
  historyFailed: "지난 대화를 읽지 못함",

  tabWork: "작업",
  me: "나",
  desk: "데스크",
  deskInbox: "인박스",
  deskAreas: "영역",
  today: "오늘",
  bell: "알림",
  close: "닫기",
  /** The to-do list (lina-app#295): its group after 오늘 and 이번 주, the dated ones after this week and the person's own with no date. */
  todoLater: "나중",
  /** Who keeps a to-do, on its row opened in place. */
  kept: (name: string) => `${name} 챙김`,
  /** A to-do's way to its keeper's chat (lina-app#386): 과 after a Hangul final consonant, else 와. */
  talkTo: (name: string) => {
    const last = name.charCodeAt(name.length - 1) - 0xac00;
    return `${name}${last >= 0 && last < 11172 && last % 28 ? "과" : "와"} 대화 ›`;
  },
  /** The panel's control that opens its chat in the main area. */
  panelWide: "크게 보기",
  /** A count that may not be all: the finished rows while a page more may remain. */
  atLeast: (n: number) => `${n}+`,
  /** The finished fold's last row: reads a page more. */
  readMore: "더 보기",
  quickAdd: "할 일 추가",
  quickAddField: "할 일",
  save: "저장",
  errTextMax: (n: number) => `글은 ${n}자까지`,
  saveFailed: "저장하지 못함 · 다시 시도",
  /** lina-app#183: a text the writing guide refuses, by the rules the core says it hit, or every rule when it names none. No retry: the same text is refused again. */
  errGuide: (rules: string, subject: string) => `글쓰기 규칙 · ${rules} 없는 ${subject}만 저장됨`,
  errGuideAny: (subject: string) => `글쓰기 규칙에 맞지 않는 ${subject} · 번호, 명령·옵션, 경로, 내부 이름, 괄호, 앞의 '이름: ' 꼬리표는 뺌`,
  guideTitle: "제목",
  guideText: "글",
  guideRule: {
    number: "번호",
    command: "명령·옵션",
    path: "경로",
    internalName: "내부 이름",
    parentheses: "괄호",
    tag: "앞의 '이름: ' 꼬리표",
    device: "기기 이름",
  },
  talkMissing: "찾을 수 없는 대화",
  markDone: (title: string) => `${title} 완료로 표시`,
  reopen: (title: string) => `${title} 다시 열기`,
  renameGoal: (title: string) => `${title} 이름 바꾸기`,
  goalTitle: "목표 이름",
  /** A refused rename by the core's `error.code` (lina-app#505); a code not here reads as renameFailed. */
  renameRefused: { empty_title: "목표 이름이 비어 있음", unknown_item: "찾을 수 없는 목표", not_owner_device: "이 기기에서는 바꿀 수 없음" } as Readonly<Record<string, string>>,
  renameFailed: "이름을 바꾸지 못함 · 다시 시도",
  progress: (done: number, total: number) => `${done}/${total}`,
  todoProgress: (done: number, total: number) => `할 일 ${done}/${total}`,
  record: "기록",
  repeated: (n: number) => `×${n}`,
  outcome: { accepted: "검증 통과", rejected: "검증 실패", stopped: "중단됨" },
  yesterday: "어제",

  pushRow: "알림 받기",
  pushAddToHome: "공유 › 홈 화면에 추가 후 켤 수 있음",
  pushUnsupported: "이 브라우저는 받을 수 없음",
  pushBlocked: "브라우저에서 알림 차단됨",
  pushUnknown: "알림 설정을 읽지 못함",
  pushOnFailed: "켜지 못함",
  pushOffFailed: "끄지 못함",

  settings: "설정",
  settingsReadOnly: "이 기기에서는 볼 수만 있습니다",
  settingsStale: "다른 곳에서 먼저 바뀌었습니다 · 새로 읽었습니다",
  more: (n: number) => `외 ${n}개`,
  defaults: "기본값",
  defaultValue: "기본값",
  ownModel: "자체 모델",
  defaultRunner: "기본 모델",
  fallbackModel: "대체 모델",
  followDefault: "기본값 따름",
  runnerState: { passing: "정상", failing: "실패" } as Readonly<Record<string, string>>,
  failureWord: { no_start: "시작 안 됨", version: "버전 안 맞음", timeout: "시간 초과", no_token: "로그인 필요", sandbox: "샌드박스 오류", unknown: "알 수 없는 오류" } as Readonly<Record<string, string>>,
  runnerFailing: (name: string) => `${name} 실패`,
  signIn: "로그인",
  workModels: "작업 모델",
  turnOn: "켜기",
  switchOn: "켜짐",
  switchOff: "꺼짐",
  turnedOn: "켬",
  turnedOff: "끔",
  model: "모델",
  effort: "생각 깊이",
  effortWord: { none: "없음", minimal: "최소", low: "낮음", medium: "보통", high: "높음", xhigh: "매우 높음" } as Readonly<Record<string, string>>,
  access: "접근 권한",
  accessWord: { "read-only": "읽기만", "workspace-write": "작업 폴더 쓰기", full: "전체" } as Readonly<Record<string, string>>,
  command: "명령",
  rules: "배정 규칙",
  ruleOther: "그 외",
  ruleTo: (label: string, runner: string) => `${label} → ${runner}`,
  edit: "편집",
  editDone: "완료",
  ruleAdd: "규칙 추가",
  ruleLabel: "라벨",
  ruleSize: "크기",
  add: "추가",
  remove: (what: string) => `${what} 삭제`,
  moveUp: (what: string) => `${what} 위로`,
  moveDown: (what: string) => `${what} 아래로`,
  machine: "머신",
  workMachines: "작업 머신",
  fileMachines: "파일 머신",
  myDevices: "내 기기",
  connected: "연결됨",
  statusOnly: "상태만 봅니다",
  concurrency: "동시 작업",
  fewer: (what: string) => `${what} 줄이기`,
  moreOf: (what: string) => `${what} 늘리기`,
  repoWork: "저장소 작업",
  fastMachine: "빠른 머신",
  modelsOcx: "모델",
  modelsOn: (n: number) => `켜진 모델 ${n}개`,
  quotaLeft: (left: number, reset: string | null) => [`남은 양 ${Math.round(left)}%`, reset].filter(Boolean).join(SEP),
  usedUp: "다 씀",
  quotaUnknown: "확인 못 함",
  ocxDown: (time: string) => `모델 상태 읽기 실패 · ${time} 기준`,
  asOf: (time: string) => `${time} 기준`,
  noAccount: "계정 없음",
  history: "기록",
  allHistory: "모든 기록",
  byKind: { app: "앱", cli: "CLI", outside: "바깥 편집", rollback: "되돌리기" } as Readonly<Record<string, string>>,
  noChange: "바뀐 것 없음",
  added: (what: string) => `${what} 추가`,
  rule: (name: string) => `${name} 규칙`,
  ruleOrder: "배정 규칙 순서",
  alias: (name: string) => `${name} 별칭`,
  modeDefault: (mode: string) => `${mode} 기본`,
  rollbackOne: "한 단계 되돌리기",
  rollbackQuestion: "이전 설정으로 되돌립니다. 되돌리기도 기록에 남습니다.",
  rollbackConfirm: "이전 설정으로 되돌리기",

  // lina-app#293: the card.
  /** A stuck goal's status line says so first, then how it is being handled. */
  stuck: "문제 생김",
  /** Under a question's tiles while two or more questions wait for its goal: answers each with its recommendation. */
  restAsRecommended: "나머지는 추천대로",

  // lina-app#153: the detail frame, UI QA round 5.
  /** An answered decision's slot: its question and the owner's answer (`질문 · 답`). */
  answer: "답",
};

/**
 * A to-do the core raises about a goal (lina#1510) carries codes: its title is the goal's state and its options are
 * choices. The app draws them with these words (lina-app#388).
 */
export const GOAL_ASK = {
  state: { stuck: "문제 생김", stopped: "한도 도달" } as Readonly<Record<string, string>>,
  choice: { continue: "계속하기", change: "방향 바꾸기", stop: "그만두기" } as Readonly<Record<string, string>>,
};

/** The choices of a to-do a goal's end opens for a decision the agent made on the person's ground (lina#1836). */
export const DECISION_CHOICE: Readonly<Record<string, string>> = { keep: "그대로 두기", change: "바꾸기" };

/** The words of a run's state (work-client.yaml Run.state). */
export const RUN_STATE_WORD: Readonly<Record<string, string>> = {
  queued: READING_WORD.queued,
  running: STATE_WORD.in_progress,
  checking: READING_WORD.verifying,
  unverified: "검증 중",
  proven: W.outcome.accepted,
  accepted: W.outcome.accepted,
  rejected: W.outcome.rejected,
  cancelled: W.outcome.stopped,
};

/** The report viewer, its card and its blocks (lina-app#50, #83, #114). */
export const REPORT_WORD = {
  report: "보고서",
  /** The card's grey line: the agent and when the report last changed (`<agent> · 업데이트 · 12분 전`). */
  updated: "업데이트",
  /** The small mark beside the time when the open report got a new version. */
  updatedNow: "업데이트됨",
  version: (n: number) => `v${n}`,
  versions: (count: number) => `버전 ${count}개`,
  history: "버전 기록",
  /** The line over an earlier version, with the way back to the newest. */
  olderShown: (n: number) => `이전 버전 v${n}을 보는 중`,
  newest: "최신 보기",
  goal: "목표",
  close: "닫기",
  resize: "보고서 폭 조절",
  textSize: "글자 크기",
  /** The letter each size button draws at its size. */
  sizeSample: "가",
  sizes: { s: "작게", m: "보통", l: "크게" } as const,
  missing: "보고서를 찾을 수 없음",
  failed: "보고서를 읽지 못함",
  /** An image whose address is not one of the report's own files is not drawn. */
  imageOutside: "보고서 밖 그림이라 보이지 않음",
  /** One of the report's own images the core did not give (refused, gone or no answer). */
  imageFailed: "그림을 불러오지 못함",
  imageOpen: (caption: string) => `그림 크게 보기: ${caption}`,
  imagePrev: "이전 그림",
  imageNext: "다음 그림",
  imageCount: (n: number, of: number) => `${n} / ${of}`,
  image: "그림",
  // Report blocks (lina-app#83).
  blockBroken: (kind: string) => `${kind} 블록을 그리지 못함`,
  chart: "차트",
  chartKinds: { bar: "막대", line: "선", donut: "비율", stacked: "비율 막대" },
  diagram: "다이어그램",
  callout: "알림 상자",
  fold: "접힌 부분",
  unknownBlock: (name: string) => `모르는 블록 ${name}`,
  noTable: "표가 없음",
  noRows: "값이 있는 행이 없음",
  tooManySeries: (count: number) => `계열이 ${count}개: 4개까지 그림`,
  notNumber: (cell: string) => `숫자가 아닌 칸 "${cell}"`,
  chartKind: (kind: string) => `모르는 차트 종류 "${kind}"`,
  negativeShare: (cell: string) => `비율 차트에 음수 값 "${cell}"`,
  calloutKind: (kind: string) => `모르는 상자 종류 "${kind}"`,
  emptyBlock: "내용이 없음",
  noTitle: "제목이 없음",
  calloutWord: { note: "참고", decision: "결정 필요", warning: "주의" } as const,
  /** The mark on a closed fold that holds a decision or warning box. */
  foldHolds: (word: string) => `안에 ${word}`,
  zoomIn: "확대",
  zoomOut: "축소",
  zoomFit: "맞춤",
  drawing: "그리는 중",
  total: "합계",
} as const;

/**
 * A push notification's first body line, by the kind of item it is about (push-client.yaml ShowMessage.kind).
 * public/sw.js keeps a copy; src/sw.test.ts holds the two equal.
 */
export const PUSH_LINE = { ask: "결정 필요", reply: "답글", blocked: "중단됨 · 승인 필요", question: "중단됨 · 승인 필요" } as const;

/** What a card is called when the core has no checked title for it: its kind of work, never its raw title. */
export const KIND_TITLE = { code: "코드 작업", docs: "문서 작업", research: "조사", device: "기기 작업" } as const;

/** Display names for the services the core knows; any other service shows as the core gives it. */
export const SERVICE_NAME: Readonly<Record<string, string>> = {
  anthropic: "Claude",
  openai: "ChatGPT",
  google: "Gemini",
  xai: "Grok",
};

export function serviceName(service: string): string {
  return Object.hasOwn(SERVICE_NAME, service) ? SERVICE_NAME[service] : service;
}

export const SOURCE_WORD: Readonly<Record<string, string>> = {
  approvals: "승인",
  work: "할 일",
  worker: "작업",
  metrics: "기기 상태",
  quota: "쿼터",
  usage: "사용량",
  settings: "설정",
  settingsHistory: "설정 기록",
  settingsModels: "모델",
  board: "현황",
  items: "목표",
  goals: "목표",
  cards: "작업",
  detail: "상세",
};

export const BANNED_WORDS = ["세션", "일꾼", "회차", "판정", "장부", "준 기다림", "멈춤", "막힘", "끝남", "끝난", "샌 것", "심박", "분째", "시간째", "일째", "작업 마침", "소식이 끊김", "오래됨", "OCX"];

/** lina-app#156: what a stopped card that waits on the owner waits for, by the core's reason; no person is named. */
export const STOP_WAIT: Readonly<Record<string, string>> = { decision: "결정 필요", feedback: "승인 필요" };

/** The line above the chat's field while a tool runs, by the tool's step (lina-app#467, lina#1731). */
export const STEP_WORD: Readonly<Record<ToolStep, string>> = {
  searching_the_web: "웹에서 찾는 중",
  reading_a_page: "페이지 읽는 중",
  running_a_command: "명령 실행 중",
  reading_a_file: "파일 보는 중",
  writing_a_file: "파일 쓰는 중",
  todo_list: "할 일 정리하는 중",
  goal: "목표로 넘기는 중",
  memory: "기억 찾는 중",
  report: "보고서 쓰는 중",
  asking_the_person: "물어보는 중",
  other: "작업 중",
};

/** G138: what a card at work or waiting waits for, as its top line, when the core says so and gives no now line of its own. */
export const NOW_WORD = {
  item: "다른 일을 기다리는 중",
  agent: "다른 에이전트를 기다리는 중",
  review: "검증 중",
  gate: "검사를 기다리는 중",
  time: "정한 시각을 기다리는 중",
} as const;

export const DETAIL_WORD = {
  /** Opens a stop's reason longer than its three lines (lina-app#241). */
  more: "더 보기",
  /** Closes an opened reason (lina-app#241). */
  close: "접기",
};

/**
 * lina-app#160: a stopped row's word by the reason the core sends (work_api._block_stop), said first whoever has to act.
 * `hold` is a time wait only when the core runs it again by itself (`retry: scheduled`).
 */
export const STOP_WORD = {
  why: { blocked_by_item: "다른 일 대기", failed: "실패", rejected: "실패", gate: "승인 필요", budget: "예산 초과" } as Readonly<Record<string, string>>,
  timeWait: "시각 대기",
  /** A time wait with the time the core gives for it. */
  timeWaitUntil: (time: string) => `시각 대기 · ${time}`,
};

export const ROUND9_WORD = {
  talkWith: (name: string) => `${name} 대화`,
};
