import {
  CHECK_DEADLOCK, type CheckedView, checked, type Config, EC, type Graph, list, type Mark,
  memo, type Message, type Part, type Spec, type State, type Step, type Trace, type TraceState,
  type Value, type Vars,
} from "./ir.ts";

// --- Value & DOT parsing ---
const BRACKET = new Int8Array(128);
for (const c of "<{[(") BRACKET[c.charCodeAt(0)] = 1;
for (const c of ">}])") BRACKET[c.charCodeAt(0)] = -1;
const PUNCT = new Map([[60, "<<"], [62, ">>"], [124, "|->"], [58, ":>"], [64, "@@"], [46, ".."]]);
const SPACE = /\s/, INT = /^-?\d+$/, NAME = /^\w*[A-Za-z]\w*$/, models = new Map<string, Value>();
const UNESCAPED: { [c: string]: string } = { '"': '"', "\\": "\\", n: "\n", t: "\t", r: "\r", f: "\f" };
const isSpace = (c: number) => c === 32 || (c >= 9 && c <= 13) || (c > 127 && SPACE.test(String.fromCharCode(c)));
const isDigit = (c: number) => c >= 48 && c <= 57, isWord = (c: number) => isDigit(c) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95;
const isLineEnd = (c: number) => c === 10 || c === 13 || c === 0x2028 || c === 0x2029;
const unreadable = (text: string, pos: number) => new Error(`cannot read TLA+ value at "${text.slice(pos, pos + 20)}"`);
const tokenEnd = (s: string, i: number) => {
  const c = s.charCodeAt(i);
  if (c === 34) {
    for (let j = i + 1; j < s.length; j++) {
      const d = s.charCodeAt(j);
      if (d === 34) return j + 1;
      if (d === 92 && (++j >= s.length || isLineEnd(s.charCodeAt(j)))) return -1;
    }
    return -1;
  }
  const punct = PUNCT.get(c); if (punct) return s.startsWith(punct, i) ? i + punct.length : -1;
  if (BRACKET[c] || c === 44) return i + 1;
  let j = i + 1;
  if (c === 45 || isDigit(c)) { while (isDigit(s.charCodeAt(j))) j++; return c === 45 && j === i + 1 ? -1 : j; }
  if (!isWord(c)) return -1;
  while (isWord(s.charCodeAt(j))) j++;
  return j;
};
export function parseValue(text: string): Value {
  const tokens: string[] = [], starts: number[] = [];
  for (let pos = 0;;) {
    while (pos < text.length && isSpace(text.charCodeAt(pos))) pos++;
    if (pos === text.length) break;
    const end = tokenEnd(text, pos); if (end === -1) throw unreadable(text, pos);
    tokens.push(text.slice(pos, end)); starts.push(pos); pos = end;
  }
  let i = 0;
  const fail = (): never => { throw unreadable(text, i < starts.length ? starts[Math.max(i - 1, 0)] : text.length); };
  const next = () => (i < tokens.length ? tokens[i++] : fail()), eat = (t: string) => { if (next() !== t) fail(); };
  const items = <T>(close: string, item: () => T) => {
    const out: T[] = []; if (tokens[i] === close) { i++; return out; }
    for (;;) { out.push(item()); const t = next(); if (t === close) return out; if (t !== ",") fail(); }
  };
  const str = (t: string) => {
    let s = "";
    for (let j = 1, from = 1;;) {
      const k = t.indexOf("\\", j); if (k === -1 || k >= t.length - 1) return s + t.slice(from, -1);
      const c = UNESCAPED[t[k + 1]]; if (c === undefined) fail();
      s += t.slice(from, k) + c; j = from = k + 2;
    }
  };
  const value = (): Value => {
    const t = next();
    if (t === "TRUE") return true; if (t === "FALSE") return false;
    if (t === "{") return { kind: "set", members: items("}", value) };
    if (t === "<<") { const values = items(">>", value); return { kind: "function", printedAs: "tuple", keys: values.map((_, k) => k + 1), values }; }
    if (t === "[") {
      const keys: Value[] = [], values: Value[] = [];
      items("]", () => { const nm = next(); if (!NAME.test(nm)) fail(); eat("|->"); keys.push(nm); values.push(value()); });
      return { kind: "function", printedAs: "record", keys, values };
    }
    if (t === "(") {
      const keys: Value[] = [], values: Value[] = [];
      do { keys.push(value()); eat(":>"); values.push(value()); } while (next() === "@@");
      if (tokens[i - 1] !== ")") fail();
      return { kind: "function", printedAs: "pairs", keys, values };
    }
    if (t.charCodeAt(0) === 34) return str(t);
    if (INT.test(t)) {
      if (tokens[i] !== "..") return Number(t);
      i++; const hi = next(); if (!INT.test(hi)) fail();
      return { kind: "interval", lo: Number(t), hi: Number(hi) };
    }
    if (NAME.test(t)) return models.get(t) ?? (models.set(t, { kind: "model", name: t }), models.get(t)!);
    return fail();
  };
  const out = value(); if (i < tokens.length) { i++; fail(); } return out;
}
const unescapeDot = (s: string) => {
  let i = s.indexOf("\\"); if (i === -1) return s;
  let out = "", from = 0;
  for (; i !== -1 && i + 1 < s.length; i = s.indexOf("\\", i)) {
    const c = s[i + 1]; if (c === "\n" || c === "\r" || c === "\u2028" || c === "\u2029") { i++; continue; }
    out += s.slice(from, i) + (c === "n" ? "\n" : c); i += 2; from = i;
  }
  return out + s.slice(from);
};
export const parseState = (label: string, parsed = new Map<string, [string, Value]>()): Vars => {
  const pairs: [string, Value][] = [];
  for (const part of (label.startsWith("/\\ ") ? label.slice(3) : label).split("\n/\\ ")) {
    let pair = parsed.get(part);
    if (!pair) { const [, nm, val] = /^(\w+)\s*=\s*([\s\S]*)$/.exec(part) ?? []; if (!nm) throw new Error(`cannot read the TLC state line "${part}"`); parsed.set(part, (pair = [nm, parseValue(val)])); }
    pairs.push(pair);
  }
  return Object.fromEntries(pairs);
};
export const splitLines = (text: string) => (text.endsWith("\r") ? text.slice(0, -1) : text).split(/\r?\n/);
const linesOf = (input: string | Iterable<string>) => (typeof input === "string" ? splitLines(input) : input);
export function parseDot(input: string | Iterable<string>): Graph {
  const states = new Map<string, State>(), steps = new Map<string, Step>(), parsed = new Map<string, [string, Value]>(), owned = new Map<string, string>();
  const own = (s: string) => owned.get(s) ?? (owned.set(s, String(JSON.parse(JSON.stringify(s)))), owned.get(s)!);
  for (const line of linesOf(input)) {
    const edge = /^(-?\d+) -> (-?\d+) \[label="([^"]*)"/.exec(line);
    if (edge) { steps.set(edge.slice(1).join(" "), { from: own(edge[1]), to: own(edge[2]), action: own(edge[3]) }); continue; }
    const node = /^(-?\d+) \[label="((?:[^"\\]|\\.)*)"(,style = filled)?/.exec(line);
    if (node) states.set(own(node[1]), { vars: parseState(unescapeDot(node[2]), parsed), start: !!node[3], breaks: [] });
  }
  for (const loose of steps.values()) if (!states.has(loose.from) || !states.has(loose.to)) throw new Error(`The TLC graph dump has a step ${loose.action} to or from a state that it does not list.`);
  return { states, steps: [...steps.values()] };
}

// --- TLC messages, marks, traces, verdicts ---
const START = /@!@!@STARTMSG (\d+):(\d+) @!@!@$/, END = /^@!@!@ENDMSG \d+ @!@!@$/;
export function* readMessages(tlcOut: string | Iterable<string>): Generator<Part> {
  const lines = linesOf(tlcOut)[Symbol.iterator](), open: Message[] = [];
  try {
    for (let next = lines.next(); !next.done;) {
      const line = next.value; next = lines.next();
      if (next.done && (!line || line.startsWith("@!@!@"))) break;
      const start = START.exec(line);
      if (start) {
        const message: Message = { code: Number(start[1]), level: Number(start[2]), body: [] };
        if (start.index) message.beforeMarker = line.slice(0, start.index);
        open.at(-1)?.body.push(message); open.push(message);
      } else if (END.test(line)) { const done = open.pop(); if (done && !open.length) yield done; }
      else if (open.length) open[open.length - 1].body.push(line); else yield line;
    }
  } finally { lines.return?.(); }
  for (let i = open.length - 1; i > 0 && !open[i].body.length; i--) open[i - 1].body.pop();
  if (open[0]?.body.length) yield open[0];
}
const textOfMsg = ({ body }: Message) => body.filter((p): p is string => typeof p === "string").join("\n");
const actionOf = (m: Message) => /^\d+: (?:Back to state: )?<([^\s>]+)/.exec(textOfMsg(m))?.[1];
const messageState = (m: Message) => {
  const lines = textOfMsg(m).split("\n"), body: string[] = [];
  for (let i = 1; i < lines.length && lines[i].trim(); i++) body.push(lines[i]);
  return parseState(body.join("\n"));
};
export function* readMarks(messages: Iterable<Part>, tag: string): Generator<Mark> {
  const read = memo(parseValue), start = `"${tag}",`;
  let chunk = "", depth = 0, top: number[] = [], inner: number[] = [];
  for (const line of messages) {
    if (typeof line !== "string") continue;
    if (!chunk) { if (!line.startsWith("<<") || !line.slice(2).trimStart().startsWith(start)) continue; depth = 0; top = []; inner = []; }
    const base = chunk.length; chunk += line + "\n";
    for (let i = 0, last = 0; i < line.length;) {
      const c = line.charCodeAt(i); if (isSpace(c)) { i++; continue; }
      const j = tokenEnd(line, i); if (j === -1) throw unreadable(line + "\n", last);
      if (c === 44 && depth === 1) top.push(base + i); else if (c === 44 && depth === 2) inner.push(base + i);
      depth += BRACKET[c]; i = last = j;
    }
    if (depth > 0) continue;
    let texts: { values: string[]; rules: string } | undefined;
    if (top.length === 2) {
      const [a, b] = top, open = chunk.indexOf("<<", a), close = chunk.lastIndexOf(">>", b), end = chunk.trimEnd().length - 2;
      if (open >= 0 && !chunk.slice(a + 1, open).trim() && !chunk.slice(close + 2, b).trim() && chunk.startsWith(">>", end)) {
        const cuts = [open + 1, ...inner.filter((k) => k > open && k < close), close];
        texts = { values: cuts.slice(1).map((c, idx) => chunk.slice(cuts[idx] + 1, c)), rules: chunk.slice(b + 1, end) };
      }
    }
    const rv = texts ? read(texts.rules) : undefined;
    const broken = rv && typeof rv === "object" && rv.kind === "set" && rv.members.every((m): m is string => typeof m === "string") ? rv.members : undefined;
    if (!texts || !broken) throw new Error(`TLC printed a mark that the command cannot read:\n${chunk.slice(0, 2000)}`);
    chunk = ""; yield { values: texts.values.map(read), broken };
  }
  if (chunk) throw new Error(`TLC's output ends inside a marked state, so the command cannot tell which rules it breaks:\n${chunk.slice(0, 2000)}`);
}
export function readCounterexample(messages: Iterable<Part>): TraceState[] {
  const trace: TraceState[] = [];
  for (const m of messages) {
    if (typeof m === "string") continue;
    const action = m.code === EC.TLC_STATE_PRINT2 ? actionOf(m) : undefined;
    if (action !== undefined) trace.push({ action, vars: messageState(m) });
    else if (m.code === EC.TLC_INVARIANT_VIOLATED_INITIAL || m.code === EC.TLC_PROPERTY_VIOLATED_INITIAL) trace.push({ action: "", vars: messageState(m) });
  }
  return trace;
}
export function readTrace(messages: Iterable<Part>): Trace {
  const seq: Trace["seq"] = [];
  for (const m of messages) {
    if (typeof m === "string") continue;
    if (m.code === EC.TLC_STATE_PRINT3) return { seq, loop: seq.length - 1 };
    const back = m.code === EC.TLC_BACK_TO_STATE && /^(\d+): Back to state: /.exec(textOfMsg(m));
    if (back) { const loop = Number(back[1]) - 1; seq.push({ action: actionOf(m) ?? "", vars: seq[loop]?.vars }); return { seq, loop }; }
    const action = m.code === EC.TLC_STATE_PRINT2 ? actionOf(m) : undefined;
    if (action !== undefined) seq.push({ action, vars: messageState(m) });
    else if (m.code === EC.TLC_INVARIANT_VIOLATED_INITIAL || m.code === EC.TLC_PROPERTY_VIOLATED_INITIAL) seq.push({ action: "", vars: messageState(m) });
  }
  return { seq, loop: undefined };
}
export type Break = { kind: "deadlock" } | { kind: "temporal" } | { kind: "invariant" | "property"; name: string };
const NAMED_BREAK = new Map<number, ["invariant" | "property", RegExp]>([
  [EC.TLC_INVARIANT_VIOLATED_INITIAL, ["invariant", /^Invariant (.+) is violated by the initial/]],
  [EC.TLC_INVARIANT_VIOLATED_BEHAVIOR, ["invariant", /^Invariant (.+) is violated\.$/m]],
  [EC.TLC_PROPERTY_VIOLATED_INITIAL, ["property", /^Property (.+) is violated by the initial/]],
  [EC.TLC_ACTION_PROPERTY_VIOLATED_BEHAVIOR, ["property", /^Action property (.+) is violated\.$/m]],
]);
const DISTINCT_RE = new Map<number, RegExp>([
  [EC.TLC_INIT_GENERATED1, /(\d+) distinct states? generated/], [EC.TLC_INIT_GENERATED2, /with (\d+) of them distinct/], [EC.TLC_STATS, /(\d+) distinct states found/],
]);
export function readVerdict(messages: Iterable<Part>) {
  let broke: Break | undefined, distinct = 0, initial = 0;
  for (const m of messages) {
    if (typeof m === "string") continue;
    const text = textOfMsg(m), count = DISTINCT_RE.get(m.code)?.exec(text);
    if (count) distinct = Math.max(distinct, Number(count[1]));
    if (m.code === EC.TLC_INIT_GENERATED1 || m.code === EC.TLC_INIT_GENERATED2) initial = Number(/(\d+) (?:distinct )?states? generated/.exec(text)?.[1] ?? 0);
    if (broke) continue;
    if (m.code === EC.TLC_DEADLOCK_REACHED) broke = { kind: "deadlock" };
    else if (m.code === EC.TLC_TEMPORAL_PROPERTY_VIOLATED) broke = { kind: "temporal" };
    const named = NAMED_BREAK.get(m.code), name = named?.[1].exec(text)?.[1];
    if (named && name) broke = { kind: named[0], name };
  }
  return { broke, distinct, initial };
}

// --- Config & SANY XML ---
type ListField = "invariants" | "properties" | "constraints" | "actionConstraints";
type Section = { key: string; plural?: string; field?: ListField | "checkDeadlock" | "init" | "next" | "spec" | "view" | "symmetry" | "type" | "typeConstraint"; undefinedNoun?: string };
const isListField = (f: Section["field"]): f is ListField => f === "invariants" || f === "properties" || f === "constraints" || f === "actionConstraints";
const SECTIONS = new Map<string, Section>();
for (const s of [
  { key: "CONSTANT", plural: "CONSTANTS" }, { key: CHECK_DEADLOCK, field: "checkDeadlock" },
  { key: "INIT", field: "init", undefinedNoun: "initial predicate" }, { key: "NEXT", field: "next", undefinedNoun: "next state action" },
  { key: "SPECIFICATION", field: "spec", undefinedNoun: "name" }, { key: "VIEW", field: "view", undefinedNoun: "view function" },
  { key: "SYMMETRY", field: "symmetry", undefinedNoun: "symmetry function" }, { key: "TYPE", field: "type" }, { key: "TYPE_CONSTRAINT", field: "typeConstraint" },
  { key: "INVARIANT", plural: "INVARIANTS", field: "invariants", undefinedNoun: "invariant" }, { key: "PROPERTY", plural: "PROPERTIES", field: "properties", undefinedNoun: "property" },
  { key: "CONSTRAINT", plural: "CONSTRAINTS", field: "constraints", undefinedNoun: "constraint" }, { key: "ACTION_CONSTRAINT", plural: "ACTION_CONSTRAINTS", field: "actionConstraints", undefinedNoun: "action constraint" },
] satisfies Section[]) { SECTIONS.set(s.key, s); if (s.plural) SECTIONS.set(s.plural, s); }
const WORD = /\w+/y, CONFIG_HOLDS = "A config can hold only names, numbers, strings, comments, and the symbols { } ( ) [ ] , = ! <-.";
const shown = (c: string) => { const code = c.codePointAt(0) ?? 0, hex = `U+${code.toString(16).toUpperCase().padStart(4, "0")}`; return code < 0x20 || code === 0x7f ? hex : code < 0x7f ? `"${c}"` : `"${c}" (${hex})`; };
export function readConfig({ file, text }: { file: string; text: string }): Config {
  const refuse = (line: number, words: string) => new Error(`TLC refuses the config ${file} at line ${line}. ${words}`);
  const cannot = (line: number, words: string) => new Error(`The command cannot read the config ${file} at line ${line}. ${words}`);
  if (text.startsWith("\uFEFF")) throw cannot(1, "The file starts with a byte order mark. Save it as UTF-8 without one.");
  const tokens: { image: string; line: number }[] = []; let line = 1, last = 1, i = 0;
  const skip = (to: number) => { for (; i < to; i++) { last = line; if (text[i] === "\n" || (text[i] === "\r" && text[i + 1] !== "\n")) line++; } };
  const push = (image: string) => { tokens.push({ image, line }); skip(i + image.length); };
  while (i < text.length) {
    const c = text[i], two = text.slice(i, i + 2), start = line;
    if (c === " " || c === "\t" || c === "\n" || c === "\r") skip(i + 1);
    else if (two === "\\*") { const end = text.slice(i).search(/[\n\r]/); skip(end < 0 ? text.length : i + end); }
    else if (two === "(*") { const marks = /\(\*|\*\)/g; let depth = 0; do { marks.lastIndex = i; const m = marks.exec(text); if (!m) throw cannot(start, "A comment starts here and does not end."); depth += m[0] === "(*" ? 1 : -1; skip(m.index + 2); } while (depth); }
    else if (c === '"') {
      let j = i + 1;
      while (text[j] !== '"') {
        const ch = text[j];
        if (ch === undefined) throw cannot(start, "A string starts here and does not end.");
        if (ch === "\n" || ch === "\r") throw cannot(start, "A string starts here and does not end on its line. Write \\n for a line break in a string.");
        if (ch === "\0") throw cannot(start, "A string has the character U+0000.");
        if (ch === "\\" && text[j + 1] !== undefined && !'"\\ntrf'.includes(text[j + 1])) throw cannot(start, `A string has a backslash before ${shown(text[j + 1])}. A string can use only the escapes \\" \\\\ \\n \\t \\r \\f.`);
        j += ch === "\\" ? 2 : 1;
      }
      push(text.slice(i, j + 1));
    } else if (/\w/.test(c)) {
      WORD.lastIndex = i; const word = WORD.exec(text)?.[0] ?? c;
      if (/^[WS]F_/.test(word)) throw cannot(start, `TLC reads ${word.slice(0, 3)} at the start of a word as a TLA+ keyword, so it cannot read ${word} as a name.`);
      if (!/[A-Za-z]/.test(word) && word !== "_") {
        if (/\D/.test(word)) throw cannot(start, `TLC splits ${word} into ${word.match(/\d+|_/g)?.join(" ")}, because a name needs a letter.`);
        if (Number(word) > 2147483647) throw cannot(start, `TLC cannot read a number above 2147483647, such as ${word}.`);
      }
      push(word);
    } else if (two === "<-") push(two);
    else if (["[]", "]_", "==", "=<", "!!"].includes(two)) throw cannot(start, `TLC reads ${two} as one TLA+ symbol, and a config cannot hold it.`);
    else if ("{}()[],=!".includes(c)) push(c);
    else { const ch = String.fromCodePoint(text.codePointAt(i) ?? 0); throw cannot(start, `It cannot read the character ${shown(ch)}${ch > "\x7f" ? " outside a string" : ""}. ${CONFIG_HOLDS}`); }
  }
  const eof = { image: "", line: last }; let at = 0, deferred: Error | undefined;
  const next = () => tokens[at++] ?? eof, defer = (e: Error) => (deferred ??= e);
  const defined = (t: typeof eof, noun: string | undefined) => { if (!NAME.test(t.image)) defer(refuse(t.line, `The ${noun} ${t.image} specified in the configuration file is not defined in the specification.`)); };
  const name = (t: typeof eof, what: string) => {
    if (SECTIONS.has(t.image)) defer(cannot(t.line, `TLC would read the keyword ${t.image} as ${what}.`));
    else if (!NAME.test(t.image)) defer(cannot(t.line, `TLC would read ${t.image} as ${what}, and it is not a name.`));
  };
  const value = (t: typeof eof): void => {
    if (t === eof) throw refuse(t.line, "It was expecting a value, but did not find it.");
    if (t.image === "{") { if ((t = next()).image === "}") return; value(t); while ((t = next()).image === ",") value(next()); if (t.image !== "}") throw refuse(t.line, "It was expecting }, but did not find it."); }
    else if (SECTIONS.has(t.image)) defer(cannot(t.line, `TLC would read the keyword ${t.image} as a value.`));
    else if (!NAME.test(t.image) && !/^(\d+|".*")$/.test(t.image)) defer(cannot(t.line, `TLC would read ${t.image} as a value. A value is a name, a number, a string, or a set in braces.`));
  };
  const readModPrefix = (t: typeof eof, op: string) => {
    if (t.image !== "[") return t; if ((t = next()) === eof) throw refuse(t.line, `Expected an identifier after ${op}[.`);
    name(t, "a module name"); if ((t = next()).image !== "]") throw refuse(t.line, "It was expecting ], but did not find it."); return next();
  };
  const constant = (t: typeof eof, loc: number) => {
    name(t, "a constant name"); for (t = next(); t.image === "!"; t = next()) name((t = next()), "a constant name");
    if (t.image === "<-") { const hadMod = (t = next()).image === "["; t = readModPrefix(t, "<-"); if (t === eof) throw refuse(t.line, `Expected an identifier after <-${hadMod ? "[mod]" : ""}.`); name(t, "the name after <-"); return; }
    if (t.image === "(") { value(next()); while ((t = next()).image === ",") value(next()); if (t.image !== ")") throw refuse(loc, "TLC gives no reason here. An operator's arguments are one or more values in ( ), with commas between them."); t = next(); }
    if (t.image !== "=") throw refuse(t.line, "It was expecting = or <-, but did not find it.");
    value(readModPrefix(next(), "="));
  };
  const config: Config = { sections: [], invariants: [], properties: [], constraints: [], actionConstraints: [] };
  for (let t = next(); t !== eof;) {
    const keyword = t, section = SECTIONS.get(keyword.image); if (!section) throw refuse(t.line, "It was expecting a keyword, but did not find it.");
    const { key, field, undefinedNoun } = section, begin = at;
    if (field === undefined) for (t = next(); t !== eof && !SECTIONS.has(t.image); t = next()) constant(t, keyword.line);
    else if (isListField(field)) for (t = next(); t !== eof && !SECTIONS.has(t.image); t = next()) { config[field].push(t.image); defined(t, undefinedNoun); }
    else {
      if ((t = next()) === eof) throw refuse(keyword.line, `The keyword ${keyword.image} was not followed by an identifier.`);
      if (field === "checkDeadlock" && t.image !== "TRUE" && t.image !== "FALSE") throw refuse(t.line, "It was expecting TRUE or FALSE, but did not find it.");
      if (config[field] !== undefined) throw refuse(keyword.line, `The keyword ${keyword.image} appeared twice.`);
      if (field === "checkDeadlock") config.checkDeadlock = t.image === "TRUE";
      else { config[field] = t.image; if (SECTIONS.has(t.image)) defer(cannot(t.line, `TLC would read the keyword ${t.image} as the name after ${key}.`)); else if (undefinedNoun) defined(t, undefinedNoun); }
      t = next();
    }
    config.sections.push({ key, line: keyword.line, tokens: tokens.slice(begin, t === eof ? tokens.length : at - 1).map((x) => x.image) });
  }
  if (deferred) throw deferred; return config;
}
export type Checks = Pick<Spec, "invariants" | "properties" | "deadlock" | "written">;
export function readChecks({ configFile, config }: { configFile: string; config: Config }): Checks {
  const refuse = (words: string) => new Error(`TLC refuses the config ${configFile}. ${words}`);
  if (config.spec && (config.init || config.next)) throw refuse("The configuration file cannot specify both INIT/NEXT and SPECIFICATION fields.");
  if (!config.spec && !config.init) throw refuse("The configuration file did not specify the initial state predicate.");
  return { invariants: config.invariants, properties: config.properties, deadlock: config.checkDeadlock !== false, written: config.sections.filter((s) => !["INVARIANT", "PROPERTY", "CHECK_DEADLOCK"].includes(s.key)) };
}
type XmlNode = { tag: string; text: string; children: XmlNode[] };
const ENTITIES: { [name: string]: string } = { amp: "&", apos: "'", gt: ">", lt: "<", quot: '"' };
const decodeXml = (text: string) => text.replace(/&(#x?)?(\w+);/g, (_, num: string | undefined, nm: string) => num ? String.fromCodePoint(Number.parseInt(nm, num === "#x" ? 16 : 10)) : ENTITIES[nm]);
const xmlText = (node: XmlNode | undefined, tag: string) => node?.children.find((c) => c.tag === tag)?.text ?? "";
export type Sany = { variables: string[]; definitions: Map<string, XmlNode> };
export function readSany(xml: string): Sany {
  const document: XmlNode = { tag: "", text: "", children: [] }, open = [document];
  for (const [, close, tag, empty, text] of xml.matchAll(/<(\/?)([^\s/>?!]+)[^>]*?(\/?)>|<[?!][^>]*>|([^<]+)/g)) {
    const parent = open[open.length - 1];
    if (text !== undefined) parent.text += decodeXml(text);
    else if (close) open.pop();
    else if (tag) { const node: XmlNode = { tag, text: "", children: [] }; parent.children.push(node); if (!empty) open.push(node); }
  }
  const modules = document.children.find((c) => c.tag === "modules"), symbols = new Map<string, XmlNode>();
  for (const entry of modules?.children.find((c) => c.tag === "context")?.children ?? []) symbols.set(xmlText(entry, "UID"), entry.children[1]);
  const root = xmlText(modules, "RootModule"); let mod: XmlNode | undefined;
  for (const node of symbols.values()) if (node.tag === "ModuleNode" && xmlText(node, "uniquename") === root) mod = node;
  const definitions = new Map<string, XmlNode>(), variables: { uid: number; name: string }[] = [];
  for (const ref of mod?.children ?? []) {
    if (ref.tag !== "OpDeclNodeRef" && ref.tag !== "UserDefinedOpKindRef") continue;
    const uid = xmlText(ref, "UID"), node = symbols.get(uid); if (!node) continue;
    const nm = xmlText(node, "uniquename"); definitions.set(nm, node);
    if (node.tag === "OpDeclNode" && xmlText(node, "kind") === "3") variables.push({ uid: Number(uid), name: nm });
  }
  variables.sort((a, b) => a.uid - b.uid);
  return { variables: variables.map((v) => v.name), definitions };
}
export const readSpec = ({ module, sany, checks }: { module: string; sany: Sany; checks: Checks }): Spec => ({ module, variables: sany.variables, ...checks });
export function initialOnlyProperties({ definitions }: Sany, { written, properties }: Spec) {
  const replaced = new Map<string, string>();
  for (const s of written) if (s.key === "CONSTANT") for (let i = 1; i + 1 < s.tokens.length; i++) if (s.tokens[i] === "<-" && NAME.test(s.tokens[i + 1])) replaced.set(s.tokens[i - 1], s.tokens[i + 1]);
  const names = new Set<string>();
  for (const nm of properties) { const def = definitions.get(replaced.get(nm) ?? nm); if (def && Number(xmlText(def, "level")) <= 1) names.add(nm); }
  return names;
}

// --- View validation ---
type Json = boolean | number | string | Json[] | { [key: string]: Json };
const projected = new WeakMap<object, Json>(), projectedVars = new WeakMap<Vars, { [name: string]: Json }>();
export const json = (v: Value): Json => {
  if (typeof v !== "object") return v; if (v.kind === "model") return v.name;
  let j = projected.get(v);
  if (j === undefined) {
    if (v.kind === "interval") j = Array.from({ length: Math.max(0, v.hi - v.lo + 1) }, (_, i) => v.lo + i);
    else if (v.kind === "set") j = v.members.map(json);
    else j = Object.fromEntries(v.keys.map((rawK, i) => { const k = json(rawK); return [typeof k === "object" ? JSON.stringify(k) : String(k), json(v.values[i])]; }));
    projected.set(v, j);
  }
  return j;
};
const jsonVars = (vars: Vars) => {
  let j = projectedVars.get(vars);
  if (j === undefined) projectedVars.set(vars, (j = Object.fromEntries(Object.entries(vars).map(([k, v]) => [k, json(v)]))));
  return j;
};
const THEME_COLORS = ["blue", "orange", "purple", "yellow", "teal", "tan", "pink"], VIEW_EXPORTS = ["state", "step", "group", "colors", "title"];
const isFunction = (v: unknown): v is (...args: unknown[]) => unknown => typeof v === "function";
const isPlainObject = (v: unknown): v is { [key: string]: unknown } => typeof v === "object" && v !== null && [Object.prototype, null].includes(Object.getPrototypeOf(v));
export function checkView(view: { readonly [name: string]: unknown }, inspect: (v: unknown, o: { breakLength: number }) => string): CheckedView {
  const literal = (v: unknown) => (typeof v === "string" ? JSON.stringify(v) : inspect(v, { breakLength: Infinity }));
  const extra = Object.keys(view).filter((nm) => !VIEW_EXPORTS.includes(nm));
  if (extra.length) throw new Error(`The view exports ${list(extra)}, which the command does not read. Export only ${list(VIEW_EXPORTS)}.`);
  const wrong: string[] = [];
  const pick = <T>(nm: string, kind: string, fits: (v: unknown) => v is T) => { const v = view[nm]; if (v === undefined || fits(v)) return v; wrong.push(`${nm} must be ${kind}`); return undefined; };
  const state = pick("state", "a function", isFunction), step = pick("step", "a function", isFunction), group = pick("group", "a function", isFunction);
  const exported = pick("colors", "a plain object", isPlainObject), title = pick("title", "a string", (v): v is string => typeof v === "string");
  if (wrong.length) throw new Error(`The view's ${list(wrong)}.`);
  if (group !== undefined && exported === undefined) throw new Error("The view exports group() but no colors. Give each group a color in colors.");
  const colors: { [group: string]: string } = Object.create(null), bad: string[] = [];
  for (const [nm, color] of Object.entries(exported ?? {}))
    if (typeof color === "string" && THEME_COLORS.includes(color)) colors[nm] = color; else bad.push(`${JSON.stringify(nm)} the color ${literal(color)}`);
  if (bad.length) throw new Error(`The view's colors give ${list(bad)}. Give each group ${list(THEME_COLORS, "or")}.`);
  const named = group && ((vars: Vars) => {
    const g = group(jsonVars(vars));
    if (g !== undefined && !Object.hasOwn(colors, typeof g === "symbol" ? g : String(g))) throw new Error(`The view's group() returned ${literal(g)}, which colors does not name. Give each group a color in colors.`);
    return g;
  });
  return { state: state && ((vars: Vars) => state(jsonVars(vars))), step: step && ((action: string, from: Vars, to: Vars) => step(action, jsonVars(from), jsonVars(to))), group: named, colors, title, [checked]: true };
}
