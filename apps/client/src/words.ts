import type { Effort, Run, ToolStep, WorkState } from "./api/client";
import { say } from "./language";
import { WORK_ONLY_NAME } from "./work-name";

export const STATE_WORD: Record<WorkState, string> = say("STATE_WORD", { planned: "예정", in_progress: "진행 중", waiting: "대기", stopped: "중단됨", done: "완료" });

export const SECRET_WRITE: Readonly<Record<string, string>> = say("SECRET_WRITE", { add: "비밀 정보 추가", change: "비밀 정보 변경", archive: "비밀 정보 보관" });

export const REASON_WORD: Readonly<Record<string, string>> = say("REASON_WORD", {
  decision: "결정 필요", feedback: "피드백", review: "검증 중", hold: "보류", blocked_by_item: "진행 대기",
  no_response: "응답 없음", unresponsive: "응답 없음", failed: "실패", rejected: "실패", result_missing: "결과 누락",
});

export const READING_WORD = say("READING_WORD", { queued: "대기열", no_node: "머신 없음", verifying: "검증 중", unchecked: "검증 안 됨", ceiling: "결정 대기",
  awaiting_input: "결정 필요", progress_stalled: "응답 없음", account_limit: "한도 도달" });
const wordIn = (map: Readonly<Record<string, string>>, key: string | null | undefined): string | null =>
  key && Object.hasOwn(map, key) ? map[key] : null;
export const reasonWord = (reason: string | null | undefined) => wordIn(REASON_WORD, reason);
export const todoWord = (reason: string | null | undefined) =>
  wordIn(STOP_WAIT, reason) ?? (reason === "blocked_by_item" ? STOP_WORD.why.blocked_by_item : null);

export function stateLabel(state: WorkState, reason?: string | null): string {
  const reading = wordIn(READING_WORD, reason);
  if (reading) return reading;
  const wait = todoWord(reason);
  if (wait) return state === "waiting" ? wait : `${STATE_WORD[state]} · ${wait}`;
  const word = reasonWord(reason);
  return word ? `${STATE_WORD[state]} · ${word}` : STATE_WORD[state];
}

export const SEP = " · ";
/** The locale numbers are written in. */
export const LOCALE = say("LOCALE", "ko-KR");

export const TIME_WORD = say("TIME_WORD", {
  minutesAgo: (n: number) => `${n}분 전`, hoursAgo: (n: number) => `${n}시간 전`, daysAgo: (n: number) => `${n}일 전`,
  started: (ago: string) => `${ago} 시작`,
  minutes: (n: number) => `${n}분`, hours: (n: number) => `${n}시간`, days: (n: number) => `${n}일`,
  inHours: (n: number) => `${n}시간 후`, inDays: (n: number) => `${n}일 후`,
  monthDay: (month: number, date: number) => `${month}월 ${date}일`, dayClock: (day: string, clock: string) => `${day} ${clock}`,
});

export const FEED_WORD = say("FEED_WORD", {
  compose: "글쓰기", publish: "게시", photo: "사진", destination: "피드에 게시", placeholder: "내용 입력",
  title: "피드", view: "피드 보기", timeline: "타임라인", articles: "아티클", posts: "글",
  published: (at: string) => `${at} 게시`, readTime: (n: number) => `읽는 시간 ${n}분`,
  mark: "밑줄", unmark: "밑줄 해제", note: "메모", unfold: "펼치기", fold: "접기",
  newPosts: "새 글", since: "지난번 이후", original: "원문 열기", unbuilt: "아직 제공되지 않음",
});

export const SCENARIO_WORD = say("SCENARIO_WORD", {
  title: "시나리오", search: "시나리오 검색", mine: "내 시나리오", official: "공식", none: "저장한 시나리오 없음",
  example: "결과 예시", inputs: "필요한 재료", steps: "실행 단계", agent: "추천 에이전트", start: "대화로 시작",
});
/** What a device says that opened a pairing QR, before and just after it is let in. */
export const PAIR_WORD = say("PAIR_WORD", {
  title: "기기 연결", pairing: "연결 중",
  check: { address: "주소 연결", core: "LINA 응답", code: "코드 확인" },
  state: { done: "확인됨", failed: "실패", skipped: "확인 안 함" },
  failed: { address: "이 주소에 연결하지 못함", core: "LINA가 응답하지 않음", code: "쓸 수 없는 코드 · 새 QR 필요" },
  code: "연결 코드", typeCode: "연결 코드 입력",
  connected: "이미 연결된 기기", replaceLoss: "바꾸면 보내지 않은 글이 사라질 수 있음", replace: "연결 바꾸기", typeToken: "앱 토큰 입력",
  limits: "이 기기에서는 읽기와 대화만 가능 · 승인 불가", understood: "확인",
});
const JUST_NOW = "방금";
export const CRUMB = " › ";

export const W = say("W", {
  noBrowser: "브라우저 없는 기기", deviceLogin: "기기 코드로 로그인", deviceHint: "공유 금지",
  toolMissing: "도구 없음", cancelLogin: "로그인 취소", loginUnverified: "로그인 여부 미확인", signedOut: "로그인되지 않음", loginCheckFailed: "로그인 상태 확인 실패",
  cancelUnconfirmed: "로그인 취소 여부 미확인", retryCancel: "취소 다시 시도",
  loginRequested: "로그인 요청됨", loginCancelled: "로그인 취소됨", loginExpired: "로그인 시간 만료", loginFailed: "로그인 실패",
  mcpLogin: "외부 서비스 로그인", mcpDefault: "기본 계정", mcpRoute: "서버 이름", mcpAccount: "계정", callback: "콜백 URL", openLogin: "브라우저에서 로그인", badCallback: "잘못된 콜백 URL", nextLogin: "다른 방식으로 로그인", loggedIn: "로그인됨", signOutMcp: "로그아웃", finishLogin: "로그인 완료",
  appToken: "앱 토큰", appTokenUnkept: "이 브라우저에는 보관할 수 없음", appTokenRefused: "거절된 토큰", appTokenPlace: "서버의 ~/lina-server/env 파일에 있는 LINA_APP_TOKEN 값",
  lensNoToken: "앱 토큰 없음", lensTokenRefused: "앱 토큰 거절됨", lensNoAgent: "에이전트 없음", enter: "들어가기",
  thisDevice: "이 기기", versionGroup: "버전", appVersion: "앱", coreVersion: "코어", updateNeeded: { app: "앱 업데이트 필요", core: "코어 업데이트 필요" }, forgetDevice: "이 기기에서 잊기",
  due: "마감일", done: "완료", notDone: "완료 안 됨", agents: "에이전트", goals: "목표", sidebar: "메뉴", wordmark: "LINA", workOnlyName: WORK_ONLY_NAME,
  activity: "활동", activityOf: (name: string) => `${name}의 활동`, goalRunning: "목표를 진행 중", weekRecords: "이번 주 기록", allRecords: "전체 기록", period: "기간", search: "검색", searchNone: "결과 없음", searchClear: "검색어 지우기", panel: "패널", resize: "폭 조절", sheetTaller: "전체 높이로", sheetShorter: "절반 높이로", back: "뒤로", ask: "질문",
  dueOverdue: "지남", dueToday: "오늘", dueTomorrow: "내일", dueIn: (days: number) => `${days}일 남음`, duePast: (days: number) => `${days}일 지남`, dueWeek: "이번 주", agentGoals: "목표", why: "왜", follows: "이어서", decided: "결정",
  results: "결과",
  reply: "답글", react: "반응", share: "공유", moreActions: "더보기",
  copyLink: "링크 복사", saveToDesk: "데스크에 저장", addToTodo: "할 일로",
  byDefault: "기본값", ownerWords: "내 말", todos: "할 일", cards: "작업", runs: "실행", todo: "할 일",
  plan: "계획", noPlan: "계획 없음", evidence: "근거",
  preview: "미리보기", previewOpen: "미리보기 열기", previewClosed: "미리보기가 닫혀 있음",
  stoppedCount: (n: number) => `중단됨 ${n}`,
  spend: (spend: { budget: string; used: string; left: string }) => [`예산 ${spend.budget}`, `사용 ${spend.used}`, `남음 ${spend.left}`].join(SEP),
  fresh: (seconds: number) => `갱신 ${seconds < 5 ? JUST_NOW : `${seconds}초 전`}`,
  connecting: "연결 중", stale: "갱신 지연", offline: "연결 끊김",
  reconnecting: "실시간 연결을 다시 잇는 중", lastUpdate: (time: string) => `마지막 갱신 ${time}`,
  updateReady: "새 버전", updateNow: "새로고침", updateBusy: "보내거나 읽는 중 · 잠시 뒤 다시 시도", updateUnsaved: "저장하지 않은 글 있음", updateFailed: "쓰던 글을 보관하지 못함", updateSetting: "저장하지 않은 설정 있음", updateStopped: "새 버전을 열지 못함",
  unsupportedPreview: "미리보기를 지원하지 않는 형식", missingFileUrl: "파일 주소 없음",
  fileExpired: "파일 주소 만료", fileRefused: "파일 접근 거절",
  approvalTime: (seconds: number) => {
    if (seconds <= 0) return "승인 기한 만료";
    if (seconds < 60) return `${seconds}초 남음`;
    const hours = Math.floor(seconds / 3600), minutes = Math.floor(seconds / 60) % 60;
    return hours ? `${hours}시간 ${minutes}분 남음` : `${minutes}분 남음`;
  },
  readFailed: (source?: string) => (source ? `읽기 실패: ${source}` : "읽기 실패"),
  callRan: "허용", callHeld: "실행 안 함", ruleUnnamed: "규칙 이름 없음",
  loading: "불러오는 중", notFound: "찾을 수 없음", empty: "없음", send: "보내기", sendWhyBusy: "보내는 중",
  justNow: JUST_NOW, writeFailed: "보내지 못함", answerField: "답 달기", answerSend: "답하기", answered: "답함", undo: "되돌리기", cancel: "취소", retry: "다시 시도",
  untitled: "제목 없음", newest: (time: string) => `가장 최근 ${time}`, needsCheck: "확인 필요", waitReview: "검증 중",
  errOpenTodos: "열린 할 일 있음", errUndoExpired: "10분 지나 되돌릴 수 없음", errNotOwnersMark: "되돌릴 완료 표시 없음",
  errNotReopenable: "직접 완료한 할 일만 다시 열 수 있음", errNoDecision: "열린 결정 없음", errClosed: "이미 닫힌 항목",
  answerRefused: { not_owner_device: "이 기기에서는 답할 수 없음", device_unknown: "기기를 확인하지 못해 답할 수 없음", no_answer: "답을 받지 않는 카드", not_open: "이미 닫힌 항목" },
  reopenRefused: { not_owner_device: "이 기기에서는 다시 열 수 없음", device_unknown: "기기를 확인하지 못해 다시 열 수 없음" },
  errNoText: "글 없음", errTextLength: "글은 2000자까지", errTooMany: "쓰기가 너무 많음", errSignInRunning: "로그인 진행 중",
  branch: "브랜치", branchHead: (commit: string) => `마지막 커밋 ${commit}`, branchNoHead: "올린 커밋 없음", branchCopy: "열기 명령 복사",
  branchYours: "내가 맡는 중 · 실행 없음", branchStartCopy: "시작 명령 복사", takeOver: "내가 넘겨받기", handBack: "돌려주기", errBranchNotHeld: "지금은 넘기거나 돌려줄 수 없음",
  branchUnconfirmed: (commit: string) => `보고 안 된 커밋 ${commit}`, handBackCommit: "올린 커밋 ID", handingBack: "실행이 origin에서 그 커밋을 찾는 중 · 찾을 때까지 내 브랜치",
  approvalReject: "거절", approvalApprove: "승인", approvalAsked: "승인",
  restorable: "복원 가능",
  environment: "내 환경", chooseGoal: "목표 지정", waitingFor: (count: number) => `기다리는 것 ${count}`,
  talk: "대화", talkField: "메시지", talkStop: "중단", afterThis: "이 다음에", replying: "답하는 중",
  // What the empty field shows: who the message goes to, an agent or a goal.
  talkFieldTo: (name: string) => `${name}에게 메시지`, talkFieldGoal: (title: string) => `${title}에 메시지`,
  toLatest: (unseen: number) => (unseen ? `최신 글로 ${unseen}` : "최신 글로"),
  talkDate: (month: number, date: number, year: number | null) => (year ? `${year}년 ${month}월 ${date}일` : `${month}월 ${date}일`),
  talkBusy: "에이전트가 바쁨", talkDown: "에이전트 연결 안 됨", talkNoAgent: "맡은 에이전트 없음",
  assignedBot: (name: string) => `맡은 에이전트${SEP}${name}`, forwardedFrom: (from: string) => `전달됨${SEP}${from}`, talkTooLong: "글은 4000자까지", talkFailed: "답을 받지 못함", talkUnsent: "보내지 못함", talkUnsentTurn: "보내지 못한 메시지", talkResend: "다시 보내기",
  sourcePick: "데스크 출처 선택", sourceLoading: "출처 확인 중", sourceFailed: "출처 확인 실패 · 다시 선택", sourceHidden: "출처를 열 수 없음", sourceAttached: "첨부", sourceSent: "워커에게 전달", sourceCited: "워커가 인용", sourceClear: "출처 해제", sourceOpen: "출처 열기",
  talkReply: "답장", cancelReply: "답장 취소", replyOriginal: "원래 메시지로 이동",
  quote: "인용", quoteGoal: (title: string) => `${title} 인용`, sendTo: "보낼 곳", clearTalkTarget: "목표 지정 해제", goal: "목표", goalCount: (n: number) => `목표 ${n}`,
  goalDelivery: { queued: "대기 중", delivered: "전달됨", read: "읽음", stopped: "중단됨", superseded: "새 요청으로 대체됨", applied: "반영됨" },
  talkPicturesTooLarge: "사진은 20MB까지", talkAttachFile: "파일 추가", talkAttachedTooLarge: "사진과 파일은 합쳐서 20MB까지", talkFilesTooLong: "붙인 파일의 내용이 너무 김",
  talkFileTooLarge: (name: string, mb: number) => `${name}${SEP}파일 하나는 ${mb}MB까지`, talkAttached: "붙인 것", talkReferenceList: "파일과 주소",
  talkPictureNo: (n: number) => `사진 ${n}`, talkRemovePicture: (n: number) => `사진 ${n} 빼기`, talkRemoveReference: (target: string) => `${target} 빼기`, talkViewReference: "도구",
  talkSentPicture: (n: number) => `보낸 사진 ${n}`, talkPictureFailed: "사진을 불러오지 못함",
  talkQuoteOpen: "저장한 글 인용",
  talkQuotePick: "저장한 글",
  talkQuoteNone: "저장한 글 없음",
  talkQuoteFailed: "저장한 글을 불러오지 못함",
  talkQuoteTo: (name: string) => `${name}에게 보낼 인용`,
  talkQuoteQuestion: "내 질문",
  talkQuoteRemove: "인용 빼기",
  talkQuoteCancel: "인용 취소",
  talkQuoteGone: "저장한 글을 쓸 수 없음",
  talkQuoteOption: (title: string, origin: string) => `${title}${SEP}${origin}`,
  talkFailedCause: {
    refused: "모델이 요청을 거절함", unreachable: "모델에 연결 안 됨", limit: "사용 한도 도달",
    ended_early: "답이 중간에 끊김", repeated: "같은 호출이 되풀이됨", store: "대화를 저장하지 못함",
  } as Readonly<Record<string, string>>,
  talkLimitUntil: (at: string) => `사용 한도 도달${SEP}${at}에 풀림`,
  talkUnknownAgent: "없는 에이전트", historyFailed: "지난 대화를 읽지 못함",
  talkCopyFetching: "최신 내용을 가져오는 중", talkCopyOnly: `이 기기에 저장된 대화${SEP}최신 내용을 읽지 못함`,
  home: "홈", feed: FEED_WORD.title, scenarios: SCENARIO_WORD.title, tabWork: "작업", me: "나", desk: "데스크", deskInbox: "인박스", deskAreas: "영역", today: "오늘", bell: "알림", noticesAll: "전체", noticesUnread: "안 읽음", noticesMarkAll: "모두 읽음", noticeGone: "삭제됐거나 볼 수 없는 항목", close: "닫기",
  recentScreens: "최근 항목", pinned: "핀 고정", filterFiles: "필터", groupBy: "묶기", todoDate: "날짜", noGoal: "목표 없음", agentWork: "에이전트가 하는 것",
  todoLater: "나중", kept: (name: string) => `${name} 챙김`,
  prepared: "준비", preparer: (name: string) => `${name} 맡음`, needs: (what: string) => `남은 일${SEP}${what}`,
  evidenceKind: { approval_mail: "결재 메일", sent_mail: "보낸 메일", approval_notice: "결재 알림" }, checkEvidence: (count: number) => `근거 있는 ${count}건 확인`, checkWith: (title: string) => `${title} 함께 확인`,
  talkTo: (name: string) => {
    const last = name.charCodeAt(name.length - 1) - 0xac00;
    return `${name}${last >= 0 && last < 11172 && last % 28 ? "과" : "와"} 대화 ›`;
  },
  panelWide: "크게 보기", atLeast: (n: number) => `${n}+`, readMore: "더 보기", quickAdd: "할 일 추가", assignee: "담당", quickAddField: "할 일",
  save: "저장", errTextMax: (n: number) => `글은 ${n}자까지`, saveFailed: "저장하지 못함 · 다시 시도",
  errGuide: (rules: string, subject: string) => `글쓰기 규칙 · ${rules} 없는 ${subject}만 저장됨`,
  errGuideAny: (subject: string) => `글쓰기 규칙에 맞지 않는 ${subject} · 번호, 명령·옵션, 경로, 내부 이름, 괄호, 앞의 '이름: ' 꼬리표는 뺌`,
  guideTitle: "제목", guideText: "글",
  guideRule: { number: "번호", command: "명령·옵션", path: "경로", internalName: "내부 이름", parentheses: "괄호", tag: "앞의 '이름: ' 꼬리표", device: "기기 이름" },
  talkMissing: "찾을 수 없는 대화",
  chooseDestination: "보낼 곳 다시 선택", chooseOrdinaryChat: "일반 대화 선택",
  markDone: (title: string) => `${title} 완료로 표시`, reopen: (title: string) => `${title} 다시 열기`,
  renameGoal: (title: string) => `${title} 이름 바꾸기`, goalTitle: "목표 이름",
  renameRefused: { empty_title: "목표 이름이 비어 있음", unknown_item: "찾을 수 없는 목표", not_owner_device: "이 기기에서는 바꿀 수 없음" } as Readonly<Record<string, string>>,
  renameFailed: "이름을 바꾸지 못함 · 다시 시도", record: "기록", yesterday: "어제",
  pushRow: "알림 받기", pushAddToHome: "홈 화면에 추가 안 됨", pushUnsupported: "이 브라우저는 받을 수 없음", pushCoreOff: "코어에서 꺼짐",
  pushBlocked: "알림 차단됨 · 기기나 브라우저 설정에서 허용 필요", pushUnknown: "알림 설정을 읽지 못함", pushOnFailed: "켜지 못함", pushOffFailed: "끄지 못함",
  notebook: "실험 노트", notebookEmpty: "기록 없음", notebookDenied: "실험 노트 접근 권한 없음", notebookFailed: "실험 노트를 읽지 못함",
  notebookCount: (count: number) => `${count}개`, verdict: { kept: "유지", dropped: "버림", open: "진행 중" }, openedAt: "작성", verdictAt: "갱신", expectedResult: "기대 결과",
  attempts: "시도", noAttempts: "시도 없음", changedSince: "재시도 이유", dropIdea: "버리기", reopenIdea: "다시 열기",
  notebookSource: { file: "파일", web_page: "웹 페이지", tool_result: "도구 결과", pasted_text: "붙여넣은 글", channel_message: "채널 메시지" },
  notebookRequest: (id: string, reopen: boolean) => `실험 노트에서 이 항목을 ${reopen ? "다시 열어 줘" : "버려 줘"}. (${id})`,
  agentSettings: "에이전트 설정", agentRecords: "기록과 설정", agentName: "이름", faceColor: "얼굴 색", otherColor: "다른 색", specialty: "역할", timezone: "시간대",
  doingNow: "지금 하는 일", resting: "쉬는 중", tastes: "취향", relationship: "요즘 사이", byTalking: "대화로 바꾸기", agentDenied: "설정 접근 권한 없음", agentLoadFailed: "설정을 읽지 못함",
  notifyAll: "모든 기기 알림",
  profile: "프로필", unread: (count: number) => `읽지 않음 ${count}`, theme: "화면 모드", themeLight: "밝게", themeDark: "어둡게", themeSystem: "시스템", escKey: "Esc",
  language: "언어", languageUnkept: "이 브라우저에는 보관할 수 없음", languageStopped: "언어를 바꾸지 못함",
  quickSettings: "빠른 설정", moreLinks: "더 보기", agentCount: (count: number) => `에이전트 ${count}명`,
  settings: "설정", settingsUse: "사용 환경", settingsData: "사용량과 연결", settingsManage: "기기와 관리", advanced: "고급",
  settingsReadOnly: "이 기기에서는 보기만 가능", settingsStale: "다른 곳에서 먼저 바뀜 · 새로 읽음",
  more: (n: number) => `외 ${n}개`, defaults: "기본값", defaultValue: "기본값",
  defaultRunner: "기본 실행 도구", fallbackModel: "대체 모델",
  toolState: { passing: "정상", failing: "실패" } as Readonly<Record<string, string>>,
  failureWord: { no_start: "시작 안 됨", version: "버전 안 맞음", timeout: "시간 초과", no_token: "로그인 필요", sandbox: "샌드박스 오류", unknown: "알 수 없는 오류" } as Readonly<Record<string, string>>,
  toolFailing: (name: string) => `${name} 실패`, signIn: "로그인", runner: "실행 도구",
  turnOn: "켜기", act: (what: string, verb: string) => `${what} ${verb}`, switchOn: "켜짐", switchOff: "꺼짐", turnedOn: "켬", turnedOff: "끔",
  model: "모델", effort: "생각 깊이",
  effortWord: { none: "없음", minimal: "최소", low: "낮음", medium: "보통", high: "높음", xhigh: "매우 높음", max: "최대" } satisfies Record<Effort, string>,
  access: "접근 권한", accessWord: { "read-only": "읽기만", "workspace-write": "작업 폴더 쓰기", full: "전체" } as Readonly<Record<string, string>>,
  command: "명령", rules: "배정 규칙", ruleCount: (n: number) => `배정 규칙 ${n}개`, ruleOther: "그 외", ruleTo: (label: string, runner: string) => `${label} → ${runner}`,
  edit: "편집", ruleAdd: "규칙 추가", ruleLabel: "라벨", ruleSize: "크기", anySize: "모두", add: "추가", up: "위로", delete: "삭제",
  remove: (what: string) => `${what} 삭제`, moveUp: (what: string) => `${what} 위로`,
  machine: "기기", workMachines: "일하는 컴퓨터", fileMachines: "파일 보관", myDevices: "내 기기",
  assignment: "작업 배정", takesWork: "새 작업 받기", tools: "도구", nodeLoad: "작업 / 한도", nodeAssigned: "배정",
  nodePressure: { ok: "사용 가능", backpressure: "배정 대기", drain: "배정 중단" }, nodeDisk: "디스크 공간 확인 필요",
  nodes: "노드", nodeJoin: "노드 추가", nodeName: "노드 이름", nodeInvite: "코드 받기", nodeWaiting: "참여 대기", nodeJoined: "참여함",
  nodeValid: (time: string) => `${time} 동안 유효`, toolFailed: (tool: string, why: string) => `${tool} ${why}`,
  osWord: { linux: "리눅스", macos: "macOS" } as Readonly<Record<string, string>>, cpuWord: "프로세서", memoryWord: "메모리", gpuWord: "GPU", cpuCount: (n: number) => `프로세서 ${n}개`, memoryGb: (n: number) => `메모리 ${n} GB`, gpuCount: (n: number) => `GPU ${n}개`,
  errNodeName: "이름이 올바르지 않음", errNodeExists: "이미 참여한 이름", errNoKeeper: "맡을 에이전트 없음",
  nodesEmpty: "노드 없음", nodeKeeper: "맡은 에이전트", nodeToken: "토큰", renew: "교체", takeOut: "제거", nodeRenew: "토큰 교체", nodeRemove: "노드 제거", errNameTaken: "이미 있는 이름", errNoAgent: "없는 에이전트",
  connected: "연결됨", statusOnly: "상태만 보기", concurrency: "동시 작업",
  fewer: (what: string) => `${what} 줄이기`, moreOf: (what: string) => `${what} 늘리기`,
  repoWork: "저장소 작업", fastMachine: "빠른 머신",
  quotaLeft: (left: number, reset: string | null) => [`남은 양 ${Math.max(1, Math.round(left))}%`, reset].filter(Boolean).join(SEP),
  usedUp: "다 씀", quotaSpent: (reset: string | null) => ["다 씀", reset].filter(Boolean).join(SEP), quotaUnknown: "확인 못 함",
  modelsDown: (time: string) => `모델 상태 읽기 실패 · ${time} 기준`,
  history: "기록", changes: "바꾼 기록",
  byKind: { app: "앱", cli: "CLI", outside: "바깥 편집", rollback: "되돌리기" } as Readonly<Record<string, string>>,
  noChange: "바뀐 것 없음", added: (what: string) => `${what} 추가`, rule: (name: string) => `${name} 규칙`,
  ruleOrder: "배정 규칙 순서", alias: (name: string) => `${name} 별칭`, modeDefault: (mode: string) => `${mode} 기본`,
  rollbackOne: "한 단계 되돌리기", rollbackQuestion: "이전 설정으로 되돌리기", rollbackUnknown: "되돌리기 결과 확인 못 함",
  stuck: "문제 생김", restAsRecommended: "나머지는 추천대로", judgement: "판단", answer: "답",
  // A goal ring's name for assistive tech. A part above 0 never reads 0%, and one below 1 never reads 100%.
  progressOf: (done: number, planned: number) => `진행 ${done}/${planned}`,
  progressUnknown: "진행률 미상", progressPercent: (part: number) => `${part > 0 && part < 1 ? Math.min(99, Math.max(1, Math.round(part * 100))) : Math.round(part * 100)}%`,
});

export const AUTOMATION = say("AUTOMATION", {
  monitor: "모니터", follow_up: "후속 확인", quiet: "변경 없음", failed: "실패", skipped_by_check: "사전 확인으로 건너뜀", reported: "확인 결과 보고됨",
  title: "반복 작업", routine: "정기 실행", on: "사용 중", off: "일시 중지됨",
  watching: "감시 중", crossed: "조건 도달", ended: "종료됨", waiting: "대기 중", fired: "실행됨", dropped: "취소됨",
  pause: "일시 중지", resume: "재개", run: "지금 실행",
  direction: {
    above: (measure: string, amount: string) => `${measure} ${amount} 초과`, below: (measure: string, amount: string) => `${measure} ${amount} 미만`,
    at_least: (measure: string, amount: string) => `${measure} ${amount} 이상`, at_most: (measure: string, amount: string) => `${measure} ${amount} 이하`,
  },
  condition: "조건", runsAt: "실행 시각", history: "실행 기록", last: "최근 실행", next: "다음 실행", daily: "매일", weekdays: "평일", weekend: "주말", dayNames: ["일", "월", "화", "수", "목", "금", "토"],
  weekly: (days: string) => `매주 ${days}`, monthly: (date: number) => `매월 ${date}일`, everyMinutes: (count: number) => `${count}분마다`, everyHours: (count: number) => `${count}시간마다`,
  missed: (count: number) => `${count}회 건너뜀`,
});

export const WORK_GROUP = say("WORK_GROUP", { goal: W.goals, todo: "내 할 일", idea: "아이디어", task: W.cards, card: "카드", result: "작업 결과", file: "파일" });

export const GOAL_ASK = say("GOAL_ASK", {
  state: { stuck: "문제 생김", stopped: "한도 도달" } as Readonly<Record<string, string>>,
  choice: { continue: "계속하기", change: "방향 바꾸기", stop: "그만두기" } as Readonly<Record<string, string>>,
});
export const DECISION_CHOICE: Readonly<Record<string, string>> = say("DECISION_CHOICE", { keep: "그대로 두기", change: "바꾸기" });
export const RUN_STATE_WORD: Readonly<Record<string, string>> = say("RUN_STATE_WORD", {
  queued: READING_WORD.queued, running: STATE_WORD.in_progress, checking: READING_WORD.verifying,
  unverified: READING_WORD.unchecked, proven: "검증 통과", accepted: "검증 통과", rejected: "검증 실패", cancelled: STATE_WORD.stopped,
});
export const runWord = (run: Pick<Run, "state" | "mid_state">) => (run.mid_state ? READING_WORD[run.mid_state] : RUN_STATE_WORD[run.state]);
// The parts of `goal.finish`: what the core checked by itself reads apart from what the goal's agent judged (lina#109).
export const FINISH_WORD = say("FINISH_WORD", { result: "실제 결과", proven: "자동 검증", not_proven: "에이전트 판단" });
/** The tabs of a goal's detail, in their order. */
export const GOAL_TAB_WORD = say("GOAL_TAB_WORD", { steps: "진행", proof: "근거", workers: "워커", decisions: "질문·승인", results: "결과물" });

export const FILE_WORDS = say("FILE_WORDS", {
  recent: "최근 파일", download: "파일 받기", columns: { name: "파일", author: "수정자", date: "수정일", size: "크기", type: "종류" },
  search: "파일 검색", brain: "기억", links: "연결", openInDesk: "데스크에서 열기", line: (n: number) => `${n}행`, run: (n: number) => `실행 ${n}`,
});

export const FILE_VERSION_WORD = say("FILE_VERSION_WORD", {
  label: "파일 버전", draft: "초안", final: "최종본", accept: "최종 승인", upload: "새 버전 올리기",
  person: "사람", same: "차이 없음",
  edit: "텍스트 편집", mine: "내 초안", draftSize: (lines: number, size: string) => `UTF-8 · ${lines}줄 · ${size}`, changed: "새 버전 있음", current: "최신 버전", readAgain: "최신 버전 다시 읽기", download: "최신 파일 받기",
  restoreFailed: "새 버전이 있어 복원하지 못함", downloadOf: (n: number) => `v${n} 받기`, restoreVersion: (n: number) => `v${n} 복원`, closeCompare: "비교 닫기", compareCurrent: "현재 버전과 비교", openVersion: (n: number) => `v${n} 열기`,
  shown: "이 버전", downloadShown: "이 버전 받기",
  added: (n: number) => `추가 ${n}줄`, removed: (n: number) => `삭제 ${n}줄`, signs: { "+": "추가", "-": "삭제" } as const,
  saveOver: "최신 버전 위에 저장", reopen: "새 버전 있음 · 다시 열기 필요", outdated: (compared: string, now: string) => `${compared} 기준 비교 · 새 버전 ${now} 있음`, draftFrom: (version: string) => `내 초안은 ${version} 기준`,
  discardAsk: "올리지 않은 파일은 되돌릴 수 없음", discard: "파일 버리기", discardKeep: "계속 편집", denied: "이 기기에 변경 권한 없음",
});

export const REPORT_WORD = say("REPORT_WORD", {
  report: "보고서", updated: "업데이트", updatedNow: "업데이트됨",
  version: (n: number) => `v${n}`, currentVersion: (n: number) => `v${n} 현재`, history: "버전 기록",
  olderShown: (n: number) => `이전 버전 v${n}을 보는 중`, newest: "최신 보기", goal: "목표", close: "닫기",
  resize: "보고서 폭 조절", textSize: "글자 크기", sizes: { s: "작게", m: "보통", l: "크게" } as const,
  missing: "보고서를 찾을 수 없음", failed: "보고서를 읽지 못함", readingTime: (minutes: number) => `읽는 시간 ${minutes}분`, imageOutside: "보고서 밖 그림이라 보이지 않음",
  imageFailed: "그림을 불러오지 못함", imageOpen: (caption: string) => `그림 크게 보기: ${caption}`,
  imagePrev: "이전 그림", imageNext: "다음 그림", imageCount: (n: number, of: number) => `${n} / ${of}`, image: "그림",
  imageMissing: "그림을 찾을 수 없음", imageSeePrev: "이전 그림 보기", imageSeeNext: "다음 그림 보기", imageTotal: (n: number) => `그림 ${n}장`, workResult: "작업 결과",
  blockBroken: (kind: string) => `${kind} 블록을 그리지 못함`, chart: "차트",
  chartKinds: { bar: "막대", line: "선", donut: "비율", stacked: "비율 막대" },
  diagram: "다이어그램", callout: "알림 상자", fold: "접힌 부분", unknownBlock: (name: string) => `모르는 블록 ${name}`,
  noTable: "표가 없음", noRows: "값이 있는 행이 없음", tooManySeries: (count: number) => `계열이 ${count}개: 4개까지 그림`,
  notNumber: (cell: string) => `숫자가 아닌 칸 "${cell}"`, chartKind: (kind: string) => `모르는 차트 종류 "${kind}"`,
  negativeShare: (cell: string) => `비율 차트에 음수 값 "${cell}"`, calloutKind: (kind: string) => `모르는 상자 종류 "${kind}"`,
  emptyBlock: "내용이 없음", noTitle: "제목이 없음", calloutWord: { note: "참고", decision: "결정 필요", warning: "주의" } as const,
  foldHolds: (word: string) => `안에 ${word}`, zoomIn: "확대", zoomOut: "축소", zoomFit: "맞춤", drawing: "그리는 중", total: "합계",
});

export const PUSH_LINE = say("PUSH_LINE", { ask: "결정 필요", reply: W.reply, blocked: "중단됨 · 승인 필요", question: "중단됨 · 승인 필요" });
export const PUSH_RECOMMEND = say("PUSH_RECOMMEND", "추천");
export const KIND_TITLE = say("KIND_TITLE", { code: "코드 작업", docs: "문서 작업", research: "조사", device: "기기 작업" });
export const SERVICE_NAME: Readonly<Record<string, string>> = { anthropic: "Claude", openai: "ChatGPT", OpenAI: "ChatGPT", google: "Gemini", xai: "Grok" };
export const serviceName = (service: string) => wordIn(SERVICE_NAME, service) ?? service;

export const SOURCE_WORD: Readonly<Record<string, string>> = say("SOURCE_WORD", {
  approvals: "승인", work: "할 일", worker: "워커", metrics: "기기 상태", quota: "쿼터", usage: "사용량",
  settings: "설정", settingsHistory: "설정 기록", settingsModels: "모델", board: "현황", items: "목표", goals: "목표", cards: "작업", detail: "상세",
});

export const BANNED_WORDS = ["세션", "일꾼", "회차", "판정", "장부", "준 기다림", "멈춤", "막힘", "끝남", "끝난", "샌 것", "심박", "분째", "시간째", "일째", "작업 마침", "소식이 끊김", "오래됨", "OCX"];
export const STOP_WAIT: Readonly<Record<string, string>> = say("STOP_WAIT", { decision: "결정 필요", feedback: "승인 필요" });
export const CODE_WORD = say("CODE_WORD", { copy: "복사", copyCode: "코드 복사", copied: "복사됨" });
// How long a tool step took (src/kit/steps.tsx): `0.9초`.
export const stepTook = say("stepTook", (ms: number) => `${(ms / 1000).toFixed(1)}초`);
// A step once it is over, named by what it was (src/kit/steps.tsx); STEP_WORD says the same while it runs.
export const STEP_DONE_WORD: Readonly<Record<ToolStep, string>> = say("STEP_DONE_WORD", {
  searching_the_web: "웹 검색", reading_a_page: "페이지 읽기", running_a_command: "명령 실행", reading_a_file: "파일 보기",
  writing_a_file: "파일 쓰기", todo_list: "할 일 정리", goal: "목표", memory: "기억 찾기", report: "보고서", asking_the_person: "질문", other: "작업",
  making_a_view: "도구 만들기", opening_a_view: "도구 열기", changing_a_view: "도구 고치기", removing_a_view: "도구 지우기",
});
export const STEP_WORD: Readonly<Record<ToolStep, string>> = say("STEP_WORD", {
  searching_the_web: "웹에서 찾는 중", reading_a_page: "페이지 읽는 중", running_a_command: "명령 실행 중",
  reading_a_file: "파일 보는 중", writing_a_file: "파일 쓰는 중", todo_list: "할 일 정리하는 중",
  goal: "목표로 넘기는 중", memory: "기억 찾는 중", report: "보고서 쓰는 중", asking_the_person: "물어보는 중", other: "작업 중",
  making_a_view: "도구 만드는 중", opening_a_view: "도구 여는 중", changing_a_view: "도구 고치는 중", removing_a_view: "도구 지우는 중",
});
/** The memory step that keeps a line. The contract gives it the same step as a search. */
export const REMEMBER_WORD = say("REMEMBER_WORD", { done: "기억함", running: "기억하는 중" });
export const NOW_WORD = say("NOW_WORD", { item: "다른 일을 기다리는 중", agent: "다른 에이전트를 기다리는 중", review: "검증 중", gate: "검사를 기다리는 중", time: "정한 시각을 기다리는 중" });
export const DETAIL_WORD = say("DETAIL_WORD", { more: "더 보기", close: "접기", openQuestion: "질문 보기", openDecision: "결정 보기" });
export const STOP_WORD = say("STOP_WORD", {
  why: { blocked_by_item: "다른 일 대기", failed: "실패", rejected: "실패", gate: "승인 필요", budget: "예산 초과" } as Readonly<Record<string, string>>,
  timeWait: "시각 대기", timeWaitUntil: (time: string) => `시각 대기 · ${time}`,
});
export const ROUND9_WORD = say("ROUND9_WORD", { talkWith: (name: string) => `${name} 대화` });
// Views an agent makes for a piece of work (lina#25): states of a view's parts and its few buttons.
export const VIEW_WORD = say("VIEW_WORD", { share: "같이 쓰기", agent: "에이전트", allowRead: "읽기 허용", allowEdit: "편집 허용", revoke: "회수", canRead: "읽기", canEdit: "편집", unchecked: "확인 안 됨", fileReplaced: "파일 바뀜", goalResult: "목표 결과", notOwnerDevice: "이 기기에서는 바꿀 수 없음", shareAll: "모두 적용", shareSome: "일부만 적용", shareNone: "적용 안 됨", cannotSave: "저장할 수 없음", view: "도구", views: "도구", originals: "원본", noAccess: "권한 없음", unsupported: "미지원", all: "전체", add: "추가", save: "저장", conflict: "저장 충돌", saveFailed: "저장 실패", memo: "메모", gone: "열 수 없음" });

export const THREAD_WORD = say("THREAD_WORD", {
  list: "목표 목록", showList: "목표 목록 펼치기", hideList: "목표 목록 접기", expand: "메뉴 펼치기", collapse: "메뉴 접기",
  decision: WORK_GROUP.todo, checkLeft: "검증 남음", all: "전체", agents: "전체 에이전트", clear: "필터 해제", filter: "목표만 보기",
  solo: "관련 작업 보기", unsolo: "관련 작업 닫기", related: "연결 보기", relatedWork: "관련 작업", linked: "연결된 목표", unanswered: "답 대기", quoteInChat: "대화에 인용", renameRow: "이름 바꾸기", results: "진행 상황과 결과물", earlier: "이전 목표", later: "후속 목표", fold: "접기", unfold: "펼치기", ordinary: "일반 대화",
  hidden: (names: readonly string[], count: number) => `${names.join(", ")} 목표 ${count}개 숨김`,
  noGoal: "진행 중인 목표 없음", unavailable: "이 목표에 메시지를 보낼 수 없음",
  rename: "목표 이름 바꾸기", menu: "목표 메뉴", asked: "답을 기다리는 질문", heldBy: (count: number) => `답을 기다리는 판단 ${count}개`, heldWhy: "판단이 쌓여 시작 보류",
  open: "목표 열기", talk: "대화", foldTalk: "대화 접기", latest: "최근 결과물", usable: "마지막으로 통과한 결과물", before: (count: number) => `이전 결과물 ${count}개`,
  checks: "완료 조건", verified: (done: number, planned: number) => `자동 검증 ${done}/${planned}`, sources: "출처",
  parent: "상위 목표", child: "하위 목표", unattainable: "달성 불가", alternatives: (all: readonly string[]) => `대안: ${all.join(", ")}`, until: (at: string) => `${at}까지`,
});
