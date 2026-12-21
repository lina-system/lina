import {
  type BranchViewAnswer, type BranchViewInfo, type CaseLabelInfo, type CheckedLeanView,
  DECL_KINDS, type Decl, type DeclKind, type Event, type Facts, FORMAT_VERSION, type Goal,
  type GoalClosedBy, type GoalFinal, type Hyp, leanViewChecked, type LeanViewTitle,
  type LemmaViewAnswer, type LemmaViewInfo, list, type Message, type Outside, type Place,
  type Root, type Script, type SorryUse, type Span, type Step,
} from "./ir.ts";

const KIND_SET: ReadonlySet<string> = new Set(DECL_KINDS);
type RawRecord = { [key: string]: unknown };
const fail = (where: string, expected: string): never => { throw new Error(`Invalid facts JSON at ${where}: expected ${expected}.`); };
const obj = (v: unknown, w: string): RawRecord => (typeof v === "object" && v !== null && !Array.isArray(v) ? (v as RawRecord) : fail(w, "an object"));
const str = (v: unknown, w: string): string => (typeof v === "string" ? v : fail(w, "a string"));
const optStr = (v: unknown, w: string): string | undefined => (v == null ? undefined : str(v, w));
const bool = (v: unknown, w: string): boolean => (typeof v === "boolean" ? v : fail(w, "a boolean"));
const int = (v: unknown, w: string): number => (typeof v === "number" && Number.isInteger(v) ? v : fail(w, "an integer"));
const optInt = (v: unknown, w: string): number | undefined => (v == null ? undefined : int(v, w));
const arr = (v: unknown, w: string): unknown[] => (Array.isArray(v) ? v : fail(w, "an array"));
const arrOf = <T>(v: unknown, w: string, fn: (item: unknown, where: string) => T): T[] => arr(v, w).map((item, i) => fn(item, `${w}[${i}]`));
const oneOf = <T extends string>(v: unknown, w: string, allowed: readonly T[], label: string): T => {
  const s = str(v, w); return (allowed as readonly string[]).includes(s) ? (s as T) : fail(w, label);
};
const declKind = (v: unknown, w: string): DeclKind => { const s = str(v, w); if (!KIND_SET.has(s)) fail(w, `one of ${DECL_KINDS.join(", ")}`); return s as DeclKind; };
const place = (v: unknown, w: string): Place => { const o = obj(v, w); return { line: int(o.line, `${w}.line`), column: int(o.column, `${w}.column`) }; };
const span = (v: unknown, w: string): Span => { const o = obj(v, w); return { line: int(o.line, `${w}.line`), column: int(o.column, `${w}.column`), endLine: int(o.endLine, `${w}.endLine`), endColumn: int(o.endColumn, `${w}.endColumn`) }; };
const sorryUse = (v: unknown, w: string): SorryUse => { const o = obj(v, w), owner = optStr(o.in, `${w}.in`); return { synthetic: bool(o.synthetic, `${w}.synthetic`), at: o.at == null ? undefined : place(o.at, `${w}.at`), ...(owner !== undefined ? { in: owner } : {}) }; };
const decl = (v: unknown, w: string): Decl => {
  const o = obj(v, w);
  return { name: str(o.name, `${w}.name`), userName: str(o.userName, `${w}.userName`), kind: declKind(o.kind, `${w}.kind`), visible: bool(o.visible, `${w}.visible`), isUserDef: bool(o.isUserDef, `${w}.isUserDef`), module: str(o.module, `${w}.module`), line: optInt(o.line, `${w}.line`), doc: optStr(o.doc, `${w}.doc`), statement: str(o.statement, `${w}.statement`), group: arrOf(o.group, `${w}.group`, str), uses: arrOf(o.uses, `${w}.uses`, str), sorries: arrOf(o.sorries, `${w}.sorries`, sorryUse) };
};
const outside = (v: unknown, w: string): Outside => { const o = obj(v, w); return { name: str(o.name, `${w}.name`), kind: declKind(o.kind, `${w}.kind`), home: str(o.home, `${w}.home`), axioms: arrOf(o.axioms, `${w}.axioms`, str) }; };
const hyp = (v: unknown, w: string): Hyp => { const o = obj(v, w); return { name: str(o.name, `${w}.name`), type: str(o.type, `${w}.type`), value: optStr(o.value, `${w}.value`) }; };
const goal = (v: unknown, w: string): Goal => {
  const o = obj(v, w);
  return { id: int(o.id, `${w}.id`), tag: optStr(o.tag, `${w}.tag`), hyps: arrOf(o.hyps, `${w}.hyps`, int), target: str(o.target, `${w}.target`), final: oneOf(o.final, `${w}.final`, ["assigned", "open", "gone"] as const, "assigned, open, or gone") as GoalFinal, closedBy: (o.closedBy == null ? undefined : oneOf(o.closedBy, `${w}.closedBy`, ["proof", "sorry", "error"] as const, "proof, sorry, error, or null")) as GoalClosedBy };
};
const step = (v: unknown, w: string): Step => { const o = obj(v, w); return { id: int(o.id, `${w}.id`), kind: str(o.kind, `${w}.kind`), text: str(o.text, `${w}.text`), span: span(o.span, `${w}.span`), names: arrOf(o.names, `${w}.names`, str) }; };
const reachEntry = (v: unknown, w: string): [number, number[]] => { const pair = arr(v, w); if (pair.length !== 2) fail(w, "a [goalId, goalId[]] pair"); return [int(pair[0], `${w}[0]`), arrOf(pair[1], `${w}[1]`, int)]; };
const event = (v: unknown, w: string): Event => {
  const o = obj(v, w);
  return { step: int(o.step, `${w}.step`), before: arrOf(o.before, `${w}.before`, int), after: arrOf(o.after, `${w}.after`, int), assigned: arrOf(o.assigned, `${w}.assigned`, int), declared: arrOf(o.declared, `${w}.declared`, int), reach: arrOf(o.reach, `${w}.reach`, reachEntry), children: arrOf(o.children, `${w}.children`, event) };
};
const root = (v: unknown, w: string): Root => { const o = obj(v, w); return { goal: int(o.goal, `${w}.goal`), where: oneOf(o.where, `${w}.where`, ["body", "term", "termination"] as const, "body, term, or termination") }; };
const script = (v: unknown, w: string): Script => {
  const o = obj(v, w);
  return { bodyText: str(o.bodyText, `${w}.bodyText`), roots: arrOf(o.roots, `${w}.roots`, root), goals: arrOf(o.goals, `${w}.goals`, goal), hyps: arrOf(o.hyps, `${w}.hyps`, hyp), steps: arrOf(o.steps, `${w}.steps`, step), events: arrOf(o.events, `${w}.events`, event), partial: o.partial == null ? false : bool(o.partial, `${w}.partial`) };
};
const message = (v: unknown, w: string): Message => { const o = obj(v, w); return { severity: oneOf(o.severity, `${w}.severity`, ["error", "warning"] as const, "error or warning"), at: place(o.at, `${w}.at`), text: str(o.text, `${w}.text`) }; };
export function readFacts(raw: unknown): Facts {
  const o = obj(raw, "root");
  if (o.format !== FORMAT_VERSION) fail("format", `${FORMAT_VERSION}`);
  return { format: FORMAT_VERSION, lean: str(o.lean, "lean"), file: str(o.file, "file"), module: str(o.module, "module"), package: optStr(o.package, "package"), target: str(o.target, "target"), targetSpan: span(o.targetSpan, "targetSpan"), axioms: arrOf(o.axioms, "axioms", str), decls: arrOf(o.decls, "decls", decl), outside: arrOf(o.outside, "outside", outside), script: o.script == null ? undefined : script(o.script, "script"), messages: arrOf(o.messages, "messages", message) };
}
export function parseFacts(text: string): Facts {
  try { return readFacts(JSON.parse(text)); }
  catch (error) {
    if (error instanceof Error && error.message.startsWith("Invalid facts JSON")) throw error;
    throw new Error(`Cannot parse facts JSON: ${error instanceof Error ? error.message : String(error)}`, { cause: error });
  }
}
type Inspect = (value: unknown, options: { breakLength: number }) => string;
const VIEW_EXPORTS = ["title", "lemma", "group", "branch", "caseLabel"], TITLE_KEYS = ["lemmas", "proof"], LEMMA_KEYS = ["label", "group", "hide"], BRANCH_KEYS = ["label", "detail"];
const isPlainObject = (v: unknown): v is { [key: string]: unknown } => typeof v === "object" && v !== null && [Object.prototype, null].includes(Object.getPrototypeOf(v));
const isValidLabel = (v: unknown): v is string => typeof v === "string" && v.trim() !== "" && !/\bundefined\b|\bNaN\b|\[object Object\]/.test(v);
export function checkLeanView(view: { readonly [name: string]: unknown }, inspect: Inspect): CheckedLeanView {
  const lit = (v: unknown) => (typeof v === "string" ? JSON.stringify(v) : inspect(v, { breakLength: Infinity }));
  const badKeys = (o: { [k: string]: unknown }, allowed: string[], ctx: string, who = "") => { const extra = Object.keys(o).filter((k) => !allowed.includes(k)); if (extra.length) throw new Error(`${ctx} unknown keys ${list(extra)}${who}. Use only ${list(allowed)}.`); };
  const extra = Object.keys(view).filter((nm) => !VIEW_EXPORTS.includes(nm));
  if (extra.length) throw new Error(`The view exports ${list(extra)}, which the command does not read. Export only ${list(VIEW_EXPORTS)}.`);
  let title: LeanViewTitle | undefined;
  const rawTitle = view.title;
  if (rawTitle !== undefined) {
    if (typeof rawTitle === "string") { if (!isValidLabel(rawTitle)) throw new Error(`The view's title must be a non-empty string, got ${lit(rawTitle)}.`); title = { lemmas: rawTitle, proof: rawTitle }; }
    else if (isPlainObject(rawTitle)) {
      badKeys(rawTitle, TITLE_KEYS, "The view's title has");
      for (const k of TITLE_KEYS) if (rawTitle[k] !== undefined && !isValidLabel(rawTitle[k])) throw new Error(`The view's title.${k} must be a non-empty string, got ${lit(rawTitle[k])}.`);
      title = { lemmas: rawTitle.lemmas as string | undefined, proof: rawTitle.proof as string | undefined };
    } else throw new Error("The view's title must be a string or a plain object { lemmas?, proof? }.");
  }
  const wrong: string[] = [];
  const fn = <T extends (...args: never[]) => unknown>(nm: string): T | undefined => { const v = view[nm]; if (v === undefined || typeof v === "function") return v as T | undefined; wrong.push(`${nm} must be a function`); return undefined; };
  const rawLemma = fn<(i: LemmaViewInfo) => unknown>("lemma"), rawGroup = fn<(i: LemmaViewInfo) => unknown>("group"), rawBranch = fn<(i: BranchViewInfo) => unknown>("branch"), rawCaseLabel = fn<(t: string, i: CaseLabelInfo) => unknown>("caseLabel");
  if (wrong.length) throw new Error(`The view's ${list(wrong)}.`);
  const checkOptStr = (v: unknown, fnName: string, field: string, id: string) => { if (v !== undefined && !isValidLabel(v)) throw new Error(`The view's ${fnName} returned invalid ${field} ${lit(v)} for ${id}.`); return v; };
  const optLabel = (raw: ((...a: never[]) => unknown) | undefined, fnName: string, allowNull: boolean) =>
    raw && ((...args: unknown[]) => {
      const res = (raw as (...a: unknown[]) => unknown)(...args);
      if (res === undefined || (allowNull && res === null) || isValidLabel(res)) return res as string | null | undefined;
      throw new Error(`The view's ${fnName} returned ${lit(res)} for ${typeof args[0] === "string" ? args[0] : (args[0] as LemmaViewInfo).userName}. Return a non-empty string, ${allowNull ? "null, or " : "or "}undefined.`);
    });
  const pickObj = (res: unknown, fnName: string, id: string, keys: string[], shape: string): { label: string; obj: { [k: string]: unknown } } | string | undefined => {
    if (res === undefined) return undefined;
    if (typeof res === "string") { if (!isValidLabel(res)) throw new Error(`The view's ${fnName} returned ${lit(res)} for ${id}. ${shape}`); return res; }
    if (isPlainObject(res)) {
      badKeys(res, keys, `The view's ${fnName} returned`, ` for ${id}`);
      if (keys === LEMMA_KEYS && res.hide !== undefined && typeof res.hide !== "boolean") throw new Error(`The view's ${fnName} returned non-boolean hide ${lit(res.hide)} for ${id}.`);
      if (keys === LEMMA_KEYS && res.hide === true) return { label: "", obj: res };
      const label = checkOptStr(res.label, fnName, "label", id);
      if (label === undefined) throw new Error(`The view's ${fnName} returned invalid label ${lit(res.label)} for ${id}.`);
      return { label, obj: res };
    }
    throw new Error(`The view's ${fnName} returned ${lit(res)} for ${id}. ${shape}`);
  };
  const lemma = rawLemma && ((info: LemmaViewInfo): LemmaViewAnswer | undefined => {
    const res = rawLemma(info);
    if (res === null) return { hide: true };
    const p = pickObj(res, "lemma()", info.userName, LEMMA_KEYS, "Return a non-empty string, { label, group?, hide? }, null, or undefined.");
    if (p === undefined) return undefined;
    if (typeof p === "string") return { hide: false, label: p, group: undefined };
    return p.obj.hide === true ? { hide: true } : { hide: false, label: p.label, group: checkOptStr(p.obj.group, "lemma()", "group", info.userName) };
  });
  const branch = rawBranch && ((info: BranchViewInfo): BranchViewAnswer | undefined => {
    const p = pickObj(rawBranch(info), "branch()", info.id, BRANCH_KEYS, "Return a non-empty string, { label, detail? }, or undefined.");
    if (p === undefined) return undefined;
    return typeof p === "string" ? { label: p, detail: undefined } : { label: p.label, detail: checkOptStr(p.obj.detail, "branch()", "detail", info.id) };
  });
  return { [leanViewChecked]: true, title, lemma, group: optLabel(rawGroup, "group()", true) as CheckedLeanView["group"], branch, caseLabel: optLabel(rawCaseLabel, "caseLabel()", false) as CheckedLeanView["caseLabel"] };
}
