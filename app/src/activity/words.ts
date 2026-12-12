import { SEP, STATE_WORD, W } from "../words";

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
  retried: (from: string, to: string, reason: string) => `${from} → ${to}${SEP}${reason}`,
  agentLine: (state: string, model: string) => [state, model].join(SEP),
} as const;
