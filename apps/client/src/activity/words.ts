import type { ToolStep } from "../api/client";
import { say } from "../language";
import { LOCALE, SEP, STATE_WORD, W } from "../words";

// A run's activity names the engine's own tools. These are the chat's steps for them, as the core words a turn's tools.
const TOOL_STEP: Readonly<Record<string, ToolStep>> = {
  web_search: "searching_the_web", bash: "running_a_command", read: "reading_a_file", ls: "reading_a_file", grep: "reading_a_file",
  glob: "reading_a_file", find: "reading_a_file", edit: "writing_a_file", write: "writing_a_file", lina_recall: "memory", lina_open: "memory",
};
export const stepWord = (words: Readonly<Record<ToolStep, string>>, name: string) => Object.hasOwn(TOOL_STEP, name) ? words[TOOL_STEP[name]] : name;

const states = { start: STATE_WORD.in_progress, end: STATE_WORD.done, failed: "실패" };
const reasons = {
  unavailable: "모델 사용 불가", check_failed: "검사 실패", low_confidence: "확신 부족",
};

export const A = say("A", {
  changes: "바뀐 것", commands: "명령", sources: "읽은 곳", agents: W.agents, tokens: "토큰", retry: W.retry,
  proof: "결과", pullRequest: "PR", branch: "브랜치", pictures: "그림",
  raw: "단계 기록", done: STATE_WORD.done, failed: "실패",
  currentPage: (address: string) => `지금 보는 곳${SEP}${address}`,
  started: "시작", unknownExit: "종료 코드 없음",
  fileDelta: (added: number, removed: number) => `+${added} −${removed}`,
  tests: (passed: number, failed: number) => (failed ? `통과 ${passed}${SEP}실패 ${failed}` : `통과 ${passed}`),
  exit: (code: number | null) => (code === null ? STATE_WORD.in_progress : `종료 ${code}`),
  tokenCount: (n: number) => `${n.toLocaleString(LOCALE)} 토큰`,
  retried: (from: string, to: string, reason: keyof typeof reasons, agent?: string) =>
    [agent, `${from} → ${to}`, reasons[reason]].filter(Boolean).join(SEP),
  agentLine: (state: keyof typeof states, model: string) => [states[state], `요청 모델 ${model}`].join(SEP),
});
