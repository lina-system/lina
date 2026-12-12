import { SEP, STATE_WORD, W } from "../words";

const states = { start: STATE_WORD.in_progress, end: STATE_WORD.done, failed: "실패" };
const reasons = {
  unavailable: "모델 사용 불가", check_failed: "검사 실패", low_confidence: "확신 부족",
};

export const A = {
  changes: "바뀐 것", commands: "명령", sources: "읽은 곳", agents: W.agents, tokens: "토큰", retry: W.retry,
  proof: "결과", pullRequest: "PR", branch: "브랜치", pictures: "그림",
  raw: "단계 기록", done: STATE_WORD.done, failed: "실패",
  currentPage: (address: string) => `지금 보는 곳${SEP}${address}`,
  started: "시작", unknownExit: "종료 코드 없음",
  fileDelta: (added: number, removed: number) => `+${added} −${removed}`,
  tests: (passed: number, failed: number) => (failed ? `통과 ${passed}${SEP}실패 ${failed}` : `통과 ${passed}`),
  exit: (code: number | null) => (code === null ? STATE_WORD.in_progress : `종료 ${code}`),
  tokenCount: (n: number) => `${n.toLocaleString("ko-KR")} 토큰`,
  retried: (from: string, to: string, reason: keyof typeof reasons, agent?: string) =>
    [agent, `${from} → ${to}`, reasons[reason]].filter(Boolean).join(SEP),
  agentLine: (state: keyof typeof states, model: string) => [states[state], `요청 모델 ${model}`].join(SEP),
} as const;
