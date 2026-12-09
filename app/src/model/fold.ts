import { plainText } from "./plain";
import { BANNED_WORDS } from "../words";

export type FoldReason = "path" | "command" | "hash" | "issue" | "address" | "fragment" | "latin";

const ALLOWED_LATIN = new Set(["LINA", "Honcho", "GitHub", "macOS", "iPhone", "Telegram", "Codex"]);

const PARTICLES = "으로|에서|까지|부터|로|를|을|이|가|은|는|와|과|의|에|도|만";

const DIGIT_HASH = String.raw`(?<![\d.,])\d{7,}(?!\d|\.\d|,\d{3}(?!\d)|(?!(?:${PARTICLES})(?!\p{Script=Hangul}))\p{Script=Hangul})`;

const RULES: readonly (readonly [FoldReason, RegExp])[] = [
  ["address", /https?:|www\./i],
  ["issue", /(?<![0-9A-Za-z])(?:[\w.-]+\/[\w.-]+)?#\d+/],
  ["hash", new RegExp(String.raw`\b(?=[0-9]*[a-f])[0-9a-f]{7,40}\b|${DIGIT_HASH}`, "u")],
  ["path", /[\w-]\.[A-Za-z][A-Za-z0-9]{0,4}\b|[\w.-]+\/[\w.-]+|(?:^|[\s(])(?:~|\.{1,2})?\/[\w.-]|\\[\w.-]/],
  ["command", /`|(?:^|\s)--?[A-Za-z]|(?:^|\s)\$\s|\s(?:\||&&|>>?|<)\s/],
  ["fragment", /(?:…|\.\.\.)\s*$/],
];

const ISSUE_REF = String.raw`(?<![0-9A-Za-z])(?:[\w.-]+\/[\w.-]+|[A-Za-z][\w.-]*|[a-z][\w.-]*\s)?#\d+`;

const CARD_ID = String.raw`(?<![0-9A-Za-z_])(?:t\d+|[GT]\d+|OT-[A-Z]*\d+|t_[0-9a-f]+)(?![0-9A-Za-z_])`;

const HASH = String.raw`(?:\b(?:dev|main|master)\s+)?(?:\b(?=[0-9]*[a-f])[0-9a-f]{7,40}\b|${DIGIT_HASH})`;

const CAMEL_NAMES = ["macOS", "iPhone", "iPad", "iOS"];

const CODE = String.raw`(?:(?<![0-9A-Za-z_./-])(?:(?=[\w.]*(?:_|[a-z][A-Z]))[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+|_*[A-Za-z][A-Za-z0-9]*(?:_[A-Za-z0-9]+)+|(?!(?:${CAMEL_NAMES.join("|")})(?![A-Za-z0-9]))[a-z]+[A-Z][A-Za-z0-9]*)(?![0-9A-Za-z_])|(?:(?:표지\s*)?카드|\b[Cc]ard)\s*\d+(?![\d\p{Script=Hangul}]))`;

const PARTICLE = String.raw`(?:(?:${PARTICLES})(?![\p{Script=Hangul}]))?`;

const REF = String.raw`(?:${ISSUE_REF}|${CARD_ID}|${HASH}|${CODE})(?:\(\))?${PARTICLE}`;

const STAMP = /\[[^\]]*\b\d{1,2}:\d{2}\b[^\]]*\]/g;
const HANGUL = /\p{Script=Hangul}/u;
const SEPARATORS = /[\s·,:;/+-]+/g;

const CUT = "\uE000";
const NOUN_CUT = "\uE001";
const CUTS = /[\uE000\uE001]/g;

function cutMark(token: string): string {
  return /\p{Script=Hangul}$/u.test(token) ? NOUN_CUT : CUT;
}

const MODIFIER = String.raw`(?:^|[\s(])(?:새|헌|옛|각|모든|온갖|여러|이|그|저|이런|그런|저런|어떤|무슨|다른|몇|\p{Script=Hangul}*(?:된|될|던|하는|되는|있는|없는|같은))`;

const CUT_AT_END = String.raw`[\uE000\uE001](?:\s*[\uE000\uE001])*\s*(?:[.!?。)\]]|$)`;
const NOUN_GONE = new RegExp(String.raw`${MODIFIER}\s*(?:\uE000\s*)*(?:\uE001|${CUT_AT_END}|[\uE000\uE001]\s*[~/↔→=+&·,])`, "u");

const PREDICATE_GONE = new RegExp(String.raw`\p{Script=Hangul}(?:은|는|을|를|에서|으로)\s*${CUT_AT_END}`, "u");

const JOINED_RUN = /[\s·~/↔→=+&\uE000\uE001]+/g;
const PAIR_MARK = /[~/↔→=+&]/g;

const ASIDE_GONE = /(?:^|[:;,·])\s*[\uE000\uE001](?:\s*[\uE000\uE001])*\s*[([][^()[\]]*\p{Script=Hangul}[^()[\]]*[)\]](?!\s*[.!?。]?\s*$)/u;
const CUT_FIRST = /^\s*[\uE000\uE001]/;
const CUT_LAST = /[\uE000\uE001]\s*$/;

function cutLeavesHole(marked: string): boolean {
  if (!/[\uE000\uE001]/.test(marked)) return false;
  if (NOUN_GONE.test(marked) || PREDICATE_GONE.test(marked) || ASIDE_GONE.test(marked)) return true;

  const joined = marked.replace(/\uE000=/g, CUT);
  for (const run of joined.matchAll(JOINED_RUN)) {
    const end = run.index + run[0].length;
    if (run.index === 0 || end === joined.length || !/[\uE000\uE001]/.test(run[0])) continue;
    if (run[0].includes("·") && run[0].includes(NOUN_CUT)) return true;
    const toEnd = /^[.!?。)\]]*$/.test(joined.slice(end));
    for (const mark of run[0].matchAll(PAIR_MARK)) {
      const before = run[0].slice(0, mark.index);
      const after = run[0].slice(mark.index + 1);
      const glued = /[\uE000\uE001]$/.test(before) || /^[\uE000\uE001]/.test(after);
      if (glued || (CUT_LAST.test(before) && CUT_FIRST.test(after)) || (CUT_FIRST.test(after) && toEnd)) return true;
    }
  }
  return false;
}

function afterCut(marked: string): string {
  return cutLeavesHole(marked) ? "" : tidyFoldedText(marked.replace(CUTS, " "));
}

function tidyFoldedText(text: string): string {
  let out = text.replace(/(["'`\u201c\u2018])\s*(["'`\u201d\u2019])/g, " ");
  for (let before = ""; before !== out; ) {
    before = out;
    out = out
      .replace(EMPTY_BEFORE_PARTICLE, "")
      .replace(/[([]\s*[·,:;]*\s*[)\]]/g, " ")
      .replace(/([([])\s*[·,:;]+/g, "$1")
      .replace(/[·,:;]+\s*([)\]])/g, "$1")
      .replace(/(\s*)([·,:;])(?:\s*[·,:;])+/g, "$1$2");
  }
  return out
    .replace(/([([])\s+/g, "$1")
    .replace(/\s+([)\]])/g, "$1")
    .replace(/\s+/g, " ")
    .replace(/\s+([,:;])/g, "$1")
    .replace(/\s+([.!?。]+)$/, "$1")
    .replace(/:\s*(?=[([][^()[\]]*[)\]][.!?。]?$)/, " ")
    .replace(/^[\s·,:;\-\u2013\u2014]+|[\s·,:;\-\u2013\u2014]+$/g, "");
}

const LEANS_ON_REF = /^(?:뒷일|후속|관련|건)$/u;

const EMPTY_BEFORE_PARTICLE = new RegExp(String.raw`\s*[([]\s*[·,:;]*\s*[)\]](?=(?:${PARTICLES})(?![\p{Script=Hangul}]))`, "gu");

export function withoutRefs(text: string): string {
  const ref = new RegExp(REF, "gu");
  return afterCut(
    text
      .replace(STAMP, " ")
      .replace(/\(([^()]*)\)/g, (whole, inner: string) => {
        if (!new RegExp(REF, "u").test(inner)) return whole;
        const left = afterCut(`(${inner.replace(ref, cutMark)})`).replace(/^\(|\)$/g, "");

        const words = left.split(SEPARATORS).filter(Boolean);
        return HANGUL.test(left) && left.replace(SEPARATORS, "").length > 1 && !words.every((word) => LEANS_ON_REF.test(word)) ? `(${left})` : "()";
      })
      .replace(ref, cutMark),
  );
}

const LONE_PARTICLE = String.raw`(?:으로|에서|까지|부터|이라|라고|가|은|는|을|를|라|로|와|과|도|의|만|에)(?=[\s.,!?。]|$)`;

const STARTS_INSIDE = new RegExp(String.raw`^(?:[.,:;·…|)\]}~\-\u2013\u2014→]|['"\u2019\u201d](?:\s|$)|(?!만\s)${LONE_PARTICLE})`, "u");

const ENDS_OUTSIDE = new RegExp(String.raw`(?:[|·,:;/+\-\u2013\u2014([{]|\s${LONE_PARTICLE})\s*(?:…|\.\.\.)?$`, "u");

const LONE_PUNCTUATION = /[,:;][.,:;]|\.[,:;]|(?:^|\s)[.,:;|]+(?=\s|$)/;

const EMPTY_BRACKET = /[([{][^\p{L}\p{N}]*[)\]}]/u;

const NUMBER_ALONE = /^\(?\d+(?:[.,]\d+)*\)?\s*\p{Script=Hangul}{0,2}[.!?。…]*$/u;

const PARTICLE_APART = /\s(?:(?:으로|에서|을|를|은|는|의|로|와|과)(?=[\s.,!?。:;)…]|$)|(?:이|가|도|만|에)(?=[.,!?。:;)…]|$))/u;

const MODIFIER_ALONE = new RegExp(String.raw`${MODIFIER}\s*(?:[.,!?。:;)…]|$)`, "u");

const LATIN_OR_CODE = new RegExp(String.raw`[A-Za-z]|#\d|${DIGIT_HASH}`, "u");

const CODE_MARK = new RegExp(String.raw`#\d|${DIGIT_HASH}`, "u");

const count = (text: string, mark: string) => text.split(mark).length - 1;

const LIST_PAREN = /((?<!\S)\d{1,2}\)(?=\s))|[()]/gu;

function parensClose(text: string): boolean {
  let opened = 0;
  let closed = 0;
  for (const [paren, mark] of text.matchAll(LIST_PAREN)) {
    if (paren === "(") opened += 1;
    else if (!mark || opened > closed) closed += 1;
  }
  return opened === closed;
}

function closes(text: string): boolean {
  return parensClose(text) && count(text, "[") === count(text, "]") && count(text, "\u201c") === count(text, "\u201d") && count(text, "\u2018") === count(text, "\u2019") && count(text, '"') % 2 === 0 && count(text, "'") % 2 === 0;
}

export function sentenceMayShow(sentence: string, allowLatin = false): boolean {

  const text = sentence.trim().replace(/^\(?\d{1,2}[.)]\s+/, "");
  if (!HANGUL.test(text) || (allowLatin ? CODE_MARK : LATIN_OR_CODE).test(text) || NUMBER_ALONE.test(text)) return false;
  if (STARTS_INSIDE.test(text) || ENDS_OUTSIDE.test(text) || EMPTY_BRACKET.test(text) || LONE_PUNCTUATION.test(text)) return false;
  return !PARTICLE_APART.test(text) && !MODIFIER_ALONE.test(text) && closes(text);
}

const REF_BRACKET = /[ \t]*[([]([^()[\]\n]*)[)\]]/g;
const ONE_REF = new RegExp(String.raw`${ISSUE_REF}|${CARD_ID}|${HASH}`, "gu");

const LINE_TAGS = /^(?:\s*\[[^\]\n]*\])*\s*/;

const NEVER_DRAWN = /[/\\`=|→←↔⇒⇄…]|->|\.\.\./;

const CLOCK = /(?<![\d:.])\d{1,2}:\d{2}(?::\d{2})?(?!\d)/g;

function holdsNeverDrawn(sentence: string): boolean {
  if (NEVER_DRAWN.test(sentence)) return true;
  const times = [...sentence.matchAll(CLOCK)];
  if (!times.length) return false;
  const [time] = times;
  return times.length > 1 || time[0].split(":").length > 2 || !/^\p{Script=Hangul}/u.test(sentence.slice(time.index + time[0].length));
}

const PIECES = /(?<=[^\d\s][.!?。])\s+|\n/;

const CUT_OFF = new RegExp(String.raw`\p{Script=Hangul}(?:을|를|에서|으로|은|는|이)[.!?。]?["'\u2019\u201d)\]]*$`, "u");

const ENDS_ON_MARK = /^\(?\d{1,2}[.)]$|\s\(?1[.)]$/;

export function unitOf(text: string | null | undefined): string {
  return withoutRefBrackets(plainText(text ?? "").replace(LINE_TAGS, ""));
}

export function unitMayShow(unit: string, allowLatin = false): boolean {
  if (!unit || BANNED_WORDS.some((word) => unit.includes(word)) || !sentenceMayShow(unit, allowLatin) || ENDS_ON_MARK.test(unit)) return false;
  return unit.split(PIECES).every((piece) => !holdsNeverDrawn(piece) && !CUT_OFF.test(piece));
}

const INTERNAL = new RegExp(String.raw`${ISSUE_REF}|${CARD_ID}|${HASH}|${CODE}|[A-Za-z]\d|\d[A-Za-z]`, "u");

const NOW_LETTERS = 40;

const NOW_REFUSED = [/[0-9]+\s*번/u, /(?:이슈|변경|커밋|풀 리퀘스트)\s*[0-9]+/u, /[0-9]{1,3}(?:\.[0-9]{1,3}){3}/u, /허브맥|(?<!옛 )허브 맥/u];

export function nowMayShow(line: string, allowLatin = false): boolean {
  const text = line.trim();
  if (!text || [...text].length > NOW_LETTERS || text.includes("\n") || text.split(PIECES).length > 1 || INTERNAL.test(text)) return false;
  if (RULES.some(([reason, rule]) => reason !== "fragment" && rule.test(text)) || NOW_REFUSED.some((rule) => rule.test(text))) return false;
  return unitMayShow(text, allowLatin);
}

export function holdsRefsOnly(inner: string): boolean {
  return inner.trim() !== "" && !inner.replace(ONE_REF, "").replace(/[\s·,]+/g, "");
}

function withoutRefBrackets(text: string): string {
  return text
    .replace(REF_BRACKET, (whole, inner: string) => (holdsRefsOnly(inner) ? "" : whole))
    .split("\n")
    .map((line) => line.replace(/[ \t]+/g, " ").trim())
    .filter(Boolean)
    .join("\n");
}

export function foldReason(text: string): FoldReason | null {
  const body = text.trim();
  if (!body) return "fragment";
  for (const [reason, rule] of RULES) if (rule.test(body)) return reason;

  const latin = (body.match(/[A-Za-z][A-Za-z0-9]*/g) ?? []).filter((word) => (word.match(/[A-Za-z]/g) ?? []).length >= 3 && !ALLOWED_LATIN.has(word));
  return latin.length ? "latin" : null;
}
