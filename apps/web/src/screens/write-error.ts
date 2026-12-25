import type { WriteResult } from "../../../client/src/data/source";
import { W } from "../../../client/src/words";

export type WriteKind = "comment" | "answer" | "reopen" | "signIn" | "invite" | "node" | "pair" | "branch";

const GUIDE = /(?:^|\n)\s*(?:Guide|가이드): .* · work fields (.+)$/;
const RULE_HIT = /(?:Rule hit|걸린 규칙): (.+)/g;

const GUIDE_RULES: readonly (readonly [RegExp, string])[] = [
  [/^(?:issue or PR number|task id|이슈·PR 번호|작업 번호)/, W.guideRule.number],
  [/^(?:command or option|명령과 옵션)/, W.guideRule.command],
  [/^(?:path|경로)/, W.guideRule.path],
  [/^(?:internal name|내부 이름)/, W.guideRule.internalName],
  [/^(?:parentheses|괄호)/, W.guideRule.parentheses],
  [/^(?:leading tag|앞머리 꼬리표)/, W.guideRule.tag],
  [/^(?:device name|기기 이름)/, W.guideRule.device],
];

function guideRefusal(detail: string): string {
  const field = GUIDE.exec(detail)?.[1] ?? "";
  const subject = /title|제목|목표 이름/.test(field) ? W.guideTitle : W.guideText;
  const rules = [...detail.matchAll(RULE_HIT)].flatMap(([, hit]) => GUIDE_RULES.filter(([rule]) => rule.test(hit)).map(([, word]) => word));
  return rules.length ? W.errGuide([...new Set(rules)].join(", "), subject) : W.errGuideAny(subject);
}

export const REFUSALS: readonly (readonly [RegExp, string | ((detail: string) => string)])[] = [
  [GUIDE, guideRefusal],
  [/열린 할 일이 남아 있어 완료로 표시하지 않았다|still has open to-dos, so it was not marked done/, W.errOpenTodos],
  [/완료 표시 뒤 10분이 지나 되돌리지 않았다|more than 10 minutes have passed since it was marked done/, W.errUndoExpired],
  [/마지막 기록이 주인의 완료 표시가 아니다|is not the owner's done mark|완료 표시 전 기록을 못 찾았다|record before the done mark/, W.errNotOwnersMark],
  [/주인이 정할 것이 없다|has nothing for the owner to decide/, W.errNoDecision],
  [/는 열린 항목이 아니다|is not an open item|는 내린 항목이다|is a dropped item/, W.errClosed],
  [/^text is required$|^댓글 글이 비었다$|^Comment text is empty$/, W.errNoText],
  [/^too many writes/, W.errTooMany],
  [/^the to-do is open, or an answer or the core ended it$/, W.errNotReopenable],
  [/written only from the owner's devices/, W.settingsReadOnly],
  [/^no goal or to-do |^no to-do has this id$/, W.notFound],
  [/^a sign-in of this tool on this machine is already running$/, W.errSignInRunning],
  [/^no work machine has this name$|^the machine reports no tool of this name$/, W.notFound],
];

const CONFLICT: Partial<Record<WriteKind, string>> = {
  answer: W.errNoDecision,
  branch: W.errBranchNotHeld,
};

const CODE_WORDS: Partial<Record<WriteKind, Readonly<Record<string, string>>>> = {
  invite: { invalid_name: W.errNodeName, node_exists: W.errNodeExists, no_keeper: W.errNoKeeper },
  pair: { invalid_name: W.errNodeName },
  node: { invalid_name: W.errNodeName, node_exists: W.errNameTaken, invalid_keeper: W.errNoAgent, node_not_found: W.notFound },
};

const TEXT_LIMIT = /^text must be 1-(\d+) characters after trimming$/;

export function writeError(kind: WriteKind, result: Extract<WriteResult<unknown>, { ok: false }>): string {
  if (result.status === 429) return W.errTooMany;
  const codes = CODE_WORDS[kind];
  if (codes) return (result.code && codes[result.code]) || (result.status === 403 ? W.settingsReadOnly : result.detail ? W.saveFailed : W.writeFailed);
  const words: Readonly<Record<string, string>> | null = kind === "answer" ? W.answerRefused : kind === "reopen" ? W.reopenRefused : null;
  if (result.code === "not_owner_device" && words) return words.not_owner_device;
  const limit = TEXT_LIMIT.exec(result.detail ?? "");
  if (limit) return W.errTextMax(Number(limit[1]));
  const known = result.detail ? REFUSALS.find(([pattern]) => pattern.test(result.detail ?? "")) : undefined;
  if (known) return typeof known[1] === "string" ? known[1] : known[1](result.detail ?? "");
  if (result.status === 409 && CONFLICT[kind]) return CONFLICT[kind];

  return result.detail ? W.saveFailed : W.writeFailed;
}
