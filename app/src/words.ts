/**
 * Every fixed string the screens show, in one place: the shared term table.
 * Components never hold their own screen text; they read it from here.
 */
import type { WorkState } from "./api/client";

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
};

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

/** A task's reading by its latest run (lina-app#337, #355): the word is said alone, with no state word before it. */
export const READING_WORD = { queued: "대기열", no_machine: "머신 없음", verifying: "검증 중" } as const;

export const STATE_WORDS = Object.values(STATE_WORD);
export const REASON_WORDS = [...new Set(Object.values(REASON_WORD))];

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
  if (reason === "queued" || reason === "no_machine" || reason === "verifying") return READING_WORD[reason];
  const wait = todoWord(reason);
  if (wait) return state === "waiting" ? wait : `${STATE_WORD[state]} · ${wait}`;
  const word = reasonWord(reason);
  return word ? `${STATE_WORD[state]} · ${word}` : STATE_WORD[state];
}

export const SEP = " · ";
const NONE = "—";
const JUST_NOW = "방금";
export const CRUMB = " › ";

export const W = {
  app: "LINA",
  appToken: "앱 토큰",
  appTokenAsk: "코어의 앱 토큰",
  appTokenUnkept: "이 브라우저에는 보관할 수 없습니다",
  appTokenRefused: "이 토큰은 거절되었습니다",
  /** The glasses' lens while the phone keeps no app token, or the core refused the one it keeps. */
  lensNoToken: "앱 토큰 없음",
  lensTokenRefused: "앱 토큰 거절됨",
  lensNoAgent: "에이전트 없음",
  enter: "들어가기",
  thisDevice: "이 기기",
  forgetDevice: "이 기기에서 잊기",
  inbox: "수신함",
  running: "진행 중인 작업",
  due: "마감일",
  done: "완료",
  notDone: "완료 안 됨",
  agents: "에이전트",
  goals: "목표",
  status: "상태",
  back: "뒤로",
  sidebar: "메뉴",

  decide: "결정 필요",
  review: "검증 중",
  mine: "내 할 일",
  ask: "질문",
  act: "요청",

  dueOverdue: "지남",
  dueToday: "오늘",
  dueWeek: "이번 주",
  dueLater: "이후",

  agentRunning: "진행 중",
  agentReview: "검증 중",
  agentGoals: "목표",
  doneToday: (n: number) => `완료 · 오늘 ${n}`,

  why: "왜",
  follows: "이어서",
  ownerWords: "내 말",
  todos: "할 일",
  cards: "작업",
  runs: "실행",
  comments: "댓글",
  evidence: "완료 근거",
  now: "지금",
  todo: "할 일",

  devices: "기기",
  quota: "쿼터",
  stoppedCount: (n: number) => `중단됨 ${n}`,
  machineState: { ok: "정상", warn: "경고", down: "꺼짐" } as Record<string, string>,
  load: (running: number | null, cap: number) => `작업 ${running ?? NONE}/${cap}`,
  runnerWhy: {
    update: "업데이트 필요",
    prepare: "준비 필요",
    sign_in: "로그인 필요",
    unreachable: "연결 끊김",
    unknown: "확인 중",
  } as Readonly<Record<string, string>>,
  /** A runner the core reports nothing on: no version, no state (lina-app#150). */
  runnerUnchecked: "확인 안 됨",
  signedIn: "로그인됨",
  signIn: "로그인",
  signingIn: "로그인 중",
  deviceMissing: "기기를 찾을 수 없음",
  deviceBusy: "이미 진행 중",
  deviceUnsupported: "아직 지원하지 않음",
  deviceRefused: "기기가 거절함",
  restart: "다시 시작",
  restartOf: (name: string) => `${name} 다시 시작`,
  /** The row's restart control names what it restarts: the services on that node, the worker or the model link. */
  restartService: "서비스 다시 시작",
  restartServiceOf: (name: string) => `${name} 서비스 다시 시작`,
  /** Each status block counts what it lists: the nodes, then the owner's own Macs, which the nodes' count leaves out. */
  workDeviceHead: (all: number, ok: number, warn: number, down: number) => [`작업 기기 ${all}`, `정상 ${ok}`, warn ? `경고 ${warn}` : "", down ? `꺼짐 ${down}` : ""].filter(Boolean).join(SEP),
  personHead: (all: number, connected: number, offline: number) => [`내 기기 ${all}`, connected ? `연결됨 ${connected}` : "", offline ? `연결 끊김 ${offline}` : ""].filter(Boolean).join(SEP),
  /** A runner's update: the version the node has, then the fleet's. */
  versionGap: (installed: string, fleet: string) => `${installed} → ${fleet}`,
  restartWorker: "작업 실행기",
  restartOcx: "모델 연결",
  /** The sheet's confirmation names the node, so a mis-tap on a phone is seen before anything restarts (lina-app#200). */
  restartWorkerConfirm: (name: string) => `${name}의 작업 실행기를 다시 시작합니다.`,
  restartOcxConfirm: (name: string) => `${name}의 모델 연결을 다시 시작합니다.`,
  connected: "연결됨",
  cpu: "CPU",
  memory: "메모리",
  disk: "디스크",
  meter: (label: string, n: number | null) => `${label} ${n === null ? NONE : `${Math.round(n)}%`}`,
  none: NONE,
  percent: (n: number) => `${Math.round(n)}%`,
  rateTitle: "최근 5시간 평균",
  /** The model proxy's own row last in the quota list, never named: the models on, then only the links that are down. */
  ocxLine: (enabled: number, down: readonly string[]) => [`모델 ${enabled}개 켜짐`, ...(down.length ? [`연결 끊김: ${down.join(", ")}`] : [])].join(SEP),

  power: "전원",
  powerFresh: (ago: string) => `갱신 ${ago}`,
  powerWhy: { stopped: "감시 끊김", cloud: "클라우드 읽기 실패" } as Readonly<Record<string, string>>,
  powerMissing: "전원 기록 없음",
  powerBroken: "전원 기록 읽기 오류",
  powerCharge: { charging: "충전 중", on_battery: "배터리 사용", full: "완충", idle: "대기" } as Readonly<Record<string, string>>,
  powerIn: (watts: number) => `입력 ${Math.round(watts)}W`,
  powerOut: (watts: number) => `출력 ${Math.round(watts)}W`,
  temperature: (celsius: number) => `${Math.round(celsius)}°C`,
  powerRunsOut: (until: string) => `${until} 방전`,
  powerAlerts: (alerts: readonly string[]) => `경고: ${alerts.join(SEP)}`,
  powerAlert: {
    outage: "정전",
    temp: (name: string) => `${name} 온도`,
    offline: (name: string) => `${name} 연결 끊김`,
    cloud: "클라우드 읽기 실패",
    mqtt: (name: string) => `${name} 실시간 연결 끊김`,
    device: "전원 장비",
    other: "기타 경고",
  },
  hub: "허브",
  wallAdapter: (on: boolean) => (on ? "벽 전원 연결됨" : "벽 전원 끊김"),
  hubBattery: (percent: number) => `배터리 ${Math.round(percent)}%`,
  uplink: { wired: "유선", hotspot: "핫스팟" } as Readonly<Record<string, string>>,

  checks: "점검",
  checksEmpty: "점검 없음",
  checksOk: (n: number) => `정상 ${n}`,
  checkState: { failing: "실패", stale: "갱신 지연", error: "읽기 오류" } as Record<string, string>,

  /** 방금 in its first seconds, never `갱신 0초 전` (lina-app#33). */
  fresh: (seconds: number) => `갱신 ${seconds < 5 ? JUST_NOW : `${seconds}초 전`}`,
  connecting: "연결 중",
  stale: "갱신 지연",
  offline: "연결 끊김",
  readFailed: (source?: string) => (source ? `읽기 실패: ${source}` : "읽기 실패"),
  loading: "불러오는 중",
  notFound: "찾을 수 없음",
  empty: "없음",

  commentField: "댓글 달기",
  send: "보내기",
  /** Why 보내기 under 댓글 and 답 cannot send yet, one line beside it (lina-app#142, #158): an empty field, or the last one on its way. */
  sendWhyBusy: "보내는 중",
  sentTo: (agent: string) => `${agent}에게 보냄`,
  justNow: JUST_NOW,
  resolved: "해결됨",
  writeFailed: "보내지 못함",

  answerField: "답 달기",
  recommended: "추천",
  waitingOn: (titles: string) => `진행 대기: ${titles}`,
  answered: "답함",
  undo: "되돌리기",
  isDone: (title: string) => `${title} 완료됨`,
  withOpenQuestion: (n: number) => `열린 할 일 ${n}개도 함께 완료할까요?`,
  withOpen: "함께 완료",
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
  /** One agent's share of a line of many, in the detail it opens (lina-app#237). */
  cardsCount: (n: number) => `${n}건`,
  /** A goal the record closed with to-dos still open, in its own count: how many (lina-app#237). */
  todosLeft: (n: number) => `할 일 ${n}개 남음`,
  /** A goal the record still plans while every card under it is finished: how many (lina-app#237). */
  workDone: (n: number) => `작업 ${n}건 완료`,
  /** A lone stopped run whose only name is an internal one in Latin, never shown (lina-app#134). */
  unnamedRun: "이름 없는 실행",
  /** A stopped card with no title or goal left once its references go: whose it is (lina-app#148). */
  stoppedCardOf: (agent: string | null) => (agent ? `${agent}의 중단 카드` : "중단 카드"),
  /** A stopped row's words for who it waits on (lina-app#116). */
  needsCheck: "확인 필요",
  waitReview: "검증 중",
  notRetried: "다시 시도 안 함",
  retryScheduled: "다시 시도 예정",
  retryText: "다시 시도해 주세요.",
  requestedTo: (agent: string) => `${agent}에게 요청함`,
  errOpenTodos: "열린 할 일 있음",
  errUndoExpired: "10분 지나 되돌릴 수 없음",
  errNotOwnersMark: "되돌릴 완료 표시 없음",
  errNoDecision: "열린 결정 없음",
  errClosed: "이미 닫힌 항목",
  errNoText: "글 없음",
  errTextLength: "글은 2000자까지",
  errTooMany: "쓰기가 너무 많음",

  /** An approval card's two options, declining first. */
  approvalReject: "거절",
  approvalApprove: "승인",
  /** A decided approval's fold when the app was not shown its rule or command. */
  approvalAsked: "승인 요청",

  talk: "대화",
  talkField: "메시지",
  /** Ends the running turn. A round control beside 보내기 while a turn is in flight (lina-app#286). */
  talkStop: "중단",
  /** One quiet choice on the field while a reply streams: the next message waits until this turn ends (lina-app#286). */
  afterThis: "이 다음에",
  /** The typing dots' name for a screen reader; nothing shows it as text (lina-app#187). */
  replying: "답하는 중",
  /** 맨 아래로, with how many messages came in while the owner read up (lina-app#187). */
  toLatest: (unseen: number) => (unseen ? `맨 아래로 ${unseen}` : "맨 아래로"),
  /** The date between days in 대화 that are neither 오늘 nor 어제, with its year when it is not this year. */
  talkDate: (month: number, date: number, year: number | null) => (year ? `${year}년 ${month}월 ${date}일` : `${month}월 ${date}일`),
  carried: (agent: string) => (agent ? `${agent} 대화에 남음` : "대화에 남음"),
  talkBusy: "에이전트가 바쁨",
  talkDown: "에이전트 연결 안 됨",
  talkNoAgent: "맡은 에이전트 없음",
  /** A goal or to-do that names an agent, as a read-only label on the work-only item page. */
  assignedBot: (name: string) => `맡은 봇${SEP}${name}`,
  talkTooLong: "글은 4000자까지",
  talkFailed: "답을 받지 못함",
  talkUnknownAgent: "없는 에이전트",
  talkRefusedKey: "에이전트가 연결을 거절함",
  historyFailed: "지난 대화를 읽지 못함",
  agentCard: "에이전트",

  tabWork: "작업",
  me: "나",
  desk: "데스크",
  /** The one line of a screen that is not built yet (the Desk). */
  soon: "준비 중",
  today: "오늘",
  todayDecide: (n: number) => `결정 필요 ${n}`,
  todayRunning: (n: number) => `진행 중 ${n}`,
  todayDue: (n: number) => `오늘 마감 ${n}`,
  todayDone: (n: number) => `오늘 완료 ${n}`,

  bell: "알림",
  readAll: "모두 읽음",
  unread: (n: number) => `안 읽음 ${n}`,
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
  /** lina-app#154: the to-do field's own limit, a refusal that names the core's number, any other refusal, the window's state. */
  quickAddLeft: (n: number) => `${n}자 남음`,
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
  progress: (done: number, total: number) => `${done}/${total}`,
  runningCount: (n: number) => `진행 중 ${n}`,

  doneSoFar: "완료된 것",
  round: (n: number) => `라운드 ${n}`,
  summariesStopped: "요약 중단됨",
  folded: "접힌 댓글",
  /** A run of comments with nothing left to read, one line (lina-app#149). */
  foldedRun: (n: number) => (n > 1 ? `접힌 댓글 ${n}건` : "접힌 댓글"),
  /** An old done card whose history the core does not keep (`detail: false`). */
  noHistory: "기록 보관 안 됨",
  noStart: "시작 기록 없음",
  runStarted: "작업 시작",
  untitledRun: "제목 없음",
  latest: (time: string) => `최근 활동 ${time}`,
  allAgents: "전체",
  todoProgress: (done: number, total: number) => `할 일 ${done}/${total}`,
  record: "기록",
  toolSteps: (n: number) => `도구 사용 ${n}번`,
  repeated: (n: number) => `×${n}`,
  result: "결과",
  outcome: { accepted: "검증 통과", rejected: "검증 실패", stopped: "중단됨", ended: "완료", unknown: "완료 기록 없음", going: "진행 중" },
  /** A closed round's one sentence when nothing it left stands whole (criterion 2): what its outcome says, never its word alone. */
  /**
   * A closed round's verdict as a mark beside a card's history line (G138), after its time: that round's event, so never a
   * word a card's state or reason reads (중단됨, 완료), which would read as the card's state now.
   */
  mark: { stopped: "작업 중단", ended: "작업 완료", unknown: "완료 기록 없음" },
  outcomeSaid: { stopped: "작업이 중단됐다", ended: "작업을 마쳤다", unknown: "완료 기록이 없다" },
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
  defaultRunner: "기본 실행기",
  fallbackModel: "대체 모델",
  followDefault: "기본값 따름",
  runners: "실행기",
  turnOn: "켜기",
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
  workDevices: "작업 기기",
  fileDevices: "파일 기기",
  myDevices: "내 기기",
  bid: "입찰",
  named: "지정",
  caps: (bid: number, named: number) => `입찰 ${bid} · 지정 ${named}`,
  namedCaps: (named: number) => `지정 ${named}`,
  statusOnly: "상태만 봅니다",
  bidCap: "동시 작업 (입찰)",
  namedCap: "동시 작업 (지정)",
  fewer: (what: string) => `${what} 줄이기`,
  moreOf: (what: string) => `${what} 늘리기`,
  repoWork: "저장소 작업",
  fastDevice: "빠른 기기",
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
  sizes: { s: "작게", m: "보통", l: "크게" } as const,
  /** The sheet on a phone: drag up for the whole screen. */
  sheetFull: "크게 보기",
  sheetHalf: "반만 보기",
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

/** The kind word beside a work card's icon in its detail. */
export const KIND_WORD = { code: "코드", docs: "문서", research: "조사", device: "기기" } as const;

/** What a card is called when the core has no checked title for it: its kind of work, never its raw title. */
export const KIND_TITLE = { code: "코드 작업", docs: "문서 작업", research: "조사", device: "기기 작업" } as const;

/** The one reason word after a machine's state, from the core's `why`. `down` is the state itself and shows none. */
export const MACHINE_WHY: Readonly<Record<string, string>> = {
  unreachable: "연결 끊김",
  disk: "디스크",
  memory: "메모리",
  cpu: "CPU",
  temp: "온도",
  runner: "실행기",
  service: "실행기",
  over: "작업 초과",
  quiet: "응답 없음",
  pending: "응답 없음",
};

export function machineWhy(why: string | null | undefined): string | null {
  return why && Object.hasOwn(MACHINE_WHY, why) ? MACHINE_WHY[why] : null;
}

/** The one reason word in a runner cell. A reason the table does not know yet reads as 확인 중. */
export function runnerReason(why: string | null | undefined): string {
  return why && Object.hasOwn(W.runnerWhy, why) ? W.runnerWhy[why] : W.runnerWhy.unknown;
}

/** Why a node shows no CPU, memory or disk reading, from the core's `metricsWhy` (lina-app#144). */
export const METRICS_WHY: Readonly<Record<string, string>> = {
  no_source: "측정 원본 없음",
  unknown: "측정 기록 없음",
  down: "기기 응답 없음",
};

/** One reason for missing readings. A value the table does not know, or none, reads by whether the node answered. */
export function metricsReason(why: string | null | undefined, reachable: boolean): string {
  if (why && Object.hasOwn(METRICS_WHY, why)) return METRICS_WHY[why];
  return reachable ? METRICS_WHY.unknown : METRICS_WHY.down;
}

/** The version number in what a node reports installed (`omo 5.1.51 (engine: …)` reads `5.1.51`), or null. */
export function versionOf(installed: string | null | undefined): string | null {
  if (!installed) return null;
  return /\d+(?:\.\d+)+(?:-[0-9A-Za-z.]+)?/.exec(installed)?.[0] ?? null;
}

export type CheckOutcome = "ok" | "hold" | "fail";

/** A check whose own line is not Korean reads one of these, by the check's id and the line's ok/hold/fail. */
export const CHECK_LINE: Readonly<Record<string, Readonly<Record<CheckOutcome, string>>>> = {
  "runner-sync": { ok: "실행기 업데이트 완료", hold: "실행기 업데이트 보류", fail: "실행기 업데이트 실패" },
};

/** The line for a check the table does not know. */
export const CHECK_OUTCOME_LINE: Readonly<Record<CheckOutcome, string>> = { ok: "점검 정상", hold: "점검 보류", fail: "점검 실패" };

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
  devices: "기기",
  metrics: "기기 상태",
  quota: "쿼터",
  usage: "사용량",
  modelsState: "모델",
  checks: "점검",
  settings: "설정",
  settingsHistory: "설정 기록",
  settingsModels: "모델",
  board: "현황",
  items: "목표",
  goals: "목표",
  cards: "작업",
  inbox: "수신함",
  detail: "상세",
};

export const REPLY_RESULT: Readonly<Record<string, string>> = {
  applied: "반영함",
  needs_answer: "답변 필요",
  not_applied: "반영 안 함",
};

export const BANNED_WORDS = ["세션", "일꾼", "회차", "판정", "장부", "준 기다림", "멈춤", "막힘", "끝남", "끝난", "샌 것", "심박", "분째", "시간째", "일째", "작업 마침", "소식이 끊김", "오래됨", "OCX"];

/** lina-app#156: what a stopped card that waits on the owner waits for, by the core's reason; no person is named. */
export const STOP_WAIT: Readonly<Record<string, string>> = { decision: "결정 필요", feedback: "승인 필요" };

/** G138: what a card at work or waiting waits for, as its top line, when the core says so and gives no now line of its own. */
export const NOW_WORD = {
  item: "다른 일을 기다리는 중",
  agent: "다른 에이전트를 기다리는 중",
  review: "검증 중",
  gate: "검사를 기다리는 중",
  time: "정한 시각을 기다리는 중",
} as const;

/**
 * lina-app#156: the name a tool reads by on the status tab, by the key the hub serves for a runner or an owner's tool.
 * An alias reads as the tool it runs; a key the table does not know reads as it is, its `-command` suffix dropped.
 */
export const TOOL_NAME: Readonly<Record<string, string>> = {
  omo: "OMO",
  "omo-astra": "OMO Astra",
  claude: "Claude",
  codex: "Codex",
  grok: "Grok",
  cursor: "Cursor",
  "cursor-agent": "Cursor",
  agy: "Antigravity",
};

export function toolName(key: string): string {
  const bare = key.replace(/-command$/, "");
  return Object.hasOwn(TOOL_NAME, bare) ? TOOL_NAME[bare] : bare;
}

/** A command runner whose tool another runner of the same device already names. */
export const toolCommand = (name: string) => `${name} 명령`;

/** The detail frame's words added for lina-app#157: why a stopped card stopped, and a folded block of history that is no comment. */
export const DETAIL_WORD = {
  /** A stopped card's line under its head when the card gives neither a reason nor an ask (else todoWord, lina-app#174). */
  noReason: "이유 없음",
  /** The owner decided after the card stopped, and the card has not moved since. */
  decidedSinceStop: "결정 기록 있음 · 상태는 아직 중단됨",
  /** A card's record from before the core kept its history (G138): one fold, closed, that holds it whole. */
  earlier: "이전 기록",
  /** A card's worker runs no line of its steps links: one fold, closed, that opens to their rows (G138). */
  workerRuns: (n: number) => `작업 실행 ${n}건`,
  /** A worker run's record rows that do not stand whole: one line with their count, which opens to them (lina-app#161, #241). */
  foldedRecords: (n: number) => `접힌 기록 ${n}건`,
  /** A stop's reason that the one gate does not pass: one line that opens to all of it (lina-app#241). */
  foldedReason: "접힌 이유",
  /** Opens a stop's reason longer than its three lines (lina-app#241). */
  more: "더 보기",
  /** Closes an opened folded line or reason (lina-app#241). */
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
  /** A stop the core gives no reason for. */
  none: "이유 없음",
};

/** lina-app#160: the status tab's words added in UI QA round 7. */
export const STATUS_WORD = {
  /** A warning whose value the core did not send. */
  noValue: "값 없음",
  /** Tools the glossary (TOOL_NAME) did not name yet: the DeepSeek runner and the Aside app. */
  toolMore: { dsh: "DeepSeek", aside: "Aside" } as Readonly<Record<string, string>>,
  /** Why an engine's English check line failed, as a few words after the check's own line; any other line says none. */
  checkCause: [
    [/no api key/i, "API 키 없음"],
    [/timed? ?out/i, "시간 초과"],
    [/not signed in|sign[- ]?in required|login required|unauthori[sz]ed/i, "로그인 필요"],
    [/permission denied/i, "권한 없음"],
  ] as readonly (readonly [RegExp, string])[],
};

/** A tool's display name (toolName), with the names the glossary lacked (STATUS_WORD.toolMore, lina-app#160). */
export function glossaryToolName(key: string): string {
  const bare = key.replace(/-command$/, "");
  return Object.hasOwn(STATUS_WORD.toolMore, bare) ? STATUS_WORD.toolMore[bare] : toolName(key);
}

/** Whether the glossary names this tool key, so a line may say its name. */
export function glossaryKnows(key: string): boolean {
  const bare = key.replace(/-command$/, "");
  return Object.hasOwn(TOOL_NAME, bare) || Object.hasOwn(STATUS_WORD.toolMore, bare);
}

/** lina-app#166: the detail's words added in UI QA round 8. */
export const RUN_LINE_WORD = {
  /** A card's worker run that ended with no round on record to say how (the screen words table's 결과 누락). */
  noResult: REASON_WORD.result_missing,
};

/** lina-app#171: the detail's words added in UI QA round 9. */
export const ROUND9_WORD = {
  /** The head of a folded line's cards, in its detail. */
  foldMembers: (n: number) => `묶인 작업 ${n}건`,
  /** Where the owner answers a read-only card that waits on them: its agent's 대화. */
  answerWhere: "답할 곳",
  /** That agent's conversation, as its link reads. */
  talkWith: (name: string) => `${name} 대화`,
};

/** lina-app#179: the words added in UI QA round 11. */
export const ROUND11_WORD = {
  /** A pending decision's one state word: 수신함's row, its record's head and its goal's 할 일 say it (STOP_WAIT.decision). */
  decisionWait: STOP_WAIT.decision,
  /** A card's detail with nothing of its own to show yet (no to-do, run, line or comment), one line under its head. */
  nothingYet: "아직 기록 없음",
};

