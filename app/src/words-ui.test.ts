// @vitest-environment node
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import ts from "typescript";
import { scanText } from "../scripts/check-personal-data.ts";
import { afterEach, describe, expect, test, vi } from "vitest";
import { HttpSource } from "./data/http-source";
import { generateScene, SCENE_COUNTS, SYNTHETIC_SEED } from "./fixtures/synthetic";
import { bindKeyboardInset, type InsetHost } from "./keyboard-inset";
import { talkError } from "./screens/talk";
import { writeError } from "./screens/write-error";
import { REDUCED_MOTION, slideMotion, type MotionHost } from "./stack-motion";
import { isStandalone, stackBusy, swipeBack } from "./swipe-back";
import { containsText } from "./text-match";
import { ago, clockAt, dateClock, duration, until } from "./time";
import * as words from "./words";

const BANNED = [...words.BANNED_WORDS, "준 기다림", "멈춤", "막힘", "끝", "샌 것", "심박", "작업 마침", "소식이 끊김", "오래됨", "검토 반려", "OCX", /\d+\s*(?:분|시간|일)째/];
const ARGS: unknown[][] = [[3, 2, 1, 0], ["가", "나", "다"], [3, ["가"]], ["가", 3], [3, "가"]];
const strings = (value: unknown): string[] => typeof value === "string" ? [value] : typeof value === "function" ? ARGS.flatMap((args) => { try { return strings(value(...args)); } catch { return []; } }) : value && typeof value === "object" ? Object.values(value).flatMap(strings) : [];

const SRC = import.meta.dirname;
const TEXT_PROPS = new Set(["aria-label", "aria-description", "aria-placeholder", "aria-roledescription", "aria-valuetext", "alt", "label", "placeholder", "title"]);
const LETTER = /\p{L}/u;
const HANGUL = /[\u3131-\u318e\uac00-\ud7a3]/;
const ALLOWED = new Set<string>([]);
const components = (folder: string): string[] => readdirSync(folder, { withFileTypes: true }).flatMap((entry) => {
  const path = join(folder, entry.name);
  return entry.isDirectory() ? components(path) : entry.name.endsWith(".tsx") && !entry.name.endsWith(".test.tsx") ? [path] : [];
});

function written(file: string, source: string): string[] {
  const found: string[] = [];
  const tree = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const add = (node: ts.Node, text: string) => { if (!ALLOWED.has(`${file}: ${text.trim()}`)) found.push(`${file}:${tree.getLineAndCharacterOfPosition(node.getStart(tree)).line + 1}: ${text.trim().replace(/\s+/g, " ")}`); };
  const literal = (node: ts.Node): string | null => (ts.isStringLiteralLike(node) ? node.text : ts.isTemplateExpression(node) ? [node.head, ...node.templateSpans.map((span) => span.literal)].map((part) => part.text).join(" ") : null);
  const reached = (node: ts.Node): ts.Node[] => {
    if (ts.isStringLiteralLike(node)) return [node];
    if (ts.isTemplateExpression(node)) return [node, ...node.templateSpans.flatMap((span) => reached(span.expression))];
    if (ts.isParenthesizedExpression(node) || ts.isAsExpression(node) || ts.isSatisfiesExpression(node) || ts.isNonNullExpression(node)) return reached(node.expression);
    if (ts.isConditionalExpression(node)) return [...reached(node.whenTrue), ...reached(node.whenFalse)];
    if (ts.isBinaryExpression(node)) {
      const sign = node.operatorToken.kind;
      if (sign === ts.SyntaxKind.AmpersandAmpersandToken) return reached(node.right);
      if (sign === ts.SyntaxKind.PlusToken || sign === ts.SyntaxKind.BarBarToken || sign === ts.SyntaxKind.QuestionQuestionToken) return [...reached(node.left), ...reached(node.right)];
    }
    return [];
  };
  const visit = (node: ts.Node): void => {
    if (ts.isJsxText(node)) { if (LETTER.test(node.text)) add(node, node.text); }
    else if ((ts.isJsxAttribute(node) && TEXT_PROPS.has(node.name.getText(tree)) && node.initializer) || (ts.isJsxExpression(node) && (ts.isJsxElement(node.parent) || ts.isJsxFragment(node.parent)))) {
      const held = ts.isJsxAttribute(node) ? node.initializer! : node;
      const value = ts.isJsxExpression(held) ? held.expression : held;
      for (const each of value ? reached(value) : []) { const text = literal(each)!; if (LETTER.test(text) && !HANGUL.test(text)) add(each, text); }
    } else { const text = literal(node); if (text !== null && HANGUL.test(text)) add(node, text); }
    ts.forEachChild(node, visit);
  };
  visit(tree);
  return found;
}

describe("words vocabulary, markup safety and contrast tokens", () => {
  test("words.ts and time builders hold no banned phrase, duration/gate labels hold, and components hold no text", () => {
    const { BANNED_WORDS: _list, ...shown } = words;
    const lines = [...strings(shown), ...[30, 59 * 60, 3 * 3600, 2 * 86400].flatMap((s) => [duration(s), ago(s), until(s)])];
    expect(lines.length).toBeGreaterThan(300);
    expect([...new Set(lines.filter((line) => BANNED.some((w) => (typeof w === "string" ? line.includes(w) : w.test(line)))))]).toEqual([]);
    const states = ["planned", "in_progress", "waiting", "stopped", "done"] as const;
    const labels = states.flatMap((state) => Object.keys(words.REASON_WORD).map((reason) => words.stateLabel(state, reason)));
    const work = strings([words.STATE_WORD, words.READING_WORD, words.RUN_STATE_WORD, words.DETAIL_WORD, words.NOW_WORD, words.STOP_WORD, words.STEP_WORD, words.STEP_DONE_WORD]);
    expect([...work, ...labels].filter((line) => /(?:할게요|했어요|드려요|드릴게요|할까요|있어요|해요|했어|할게|할까|합니다|했습니다)[.!?]?$/.test(line))).toEqual([]);
    expect(words.STOP_WORD.why.gate).toBe("승인 필요");
    expect([duration(30), duration(12 * 60), duration(3 * 3600 + 5), duration(2 * 86400)]).toEqual(["1분 전 시작", "12분 전 시작", "3시간 전 시작", "2일 전 시작"]);

    const sample = ['const kind = { bar: "막대" };', "export const A = () => <p>저장했습니다</p>;", 'export const B = () => <button aria-label="Close" title={`닫기 ${kind.bar}`}>×</button>;', 'export const C = () => <p class="note" data-testid="saved">{W.saved} · 3 − 1</p>;', 'export const D = () => <button aria-label={open ? "닫기" : ("Open")} title={("열기")} placeholder={W.find("id") ?? `Find ${count}`} />;', 'export const E = () => <><p>{"Save"}{" "}{count}</p><p>{open ? "Close" : "Open"}</p>{kind === "goal" && <a>{W.goal}</a>}</>;'].join("\n");
    expect(written("sample.tsx", sample)).toEqual(["sample.tsx:1: 막대", "sample.tsx:2: 저장했습니다", "sample.tsx:3: Close", "sample.tsx:3: 닫기", "sample.tsx:5: Open", "sample.tsx:5: 닫기", "sample.tsx:5: 열기", "sample.tsx:5: Find", "sample.tsx:6: Save", "sample.tsx:6: Close", "sample.tsx:6: Open"]);

    const files = components(SRC);
    expect(files.length).toBeGreaterThan(30);
    expect(files.flatMap((p) => written(relative(SRC, p), readFileSync(p, "utf8")))).toEqual([]);
  });

  test("WCAG 4.5:1 / 3:1 contrast and agent-mark hue checks pass in light and dark schemes", () => {
    const css = readFileSync("src/design/tokens.css", "utf8");
    const [light, dark] = css.split("@media (prefers-color-scheme: dark)");
    const token = (block: string, name: string) => { const m = block.match(new RegExp(`--${name}:\\s*([^;]+);`)); if (!m) throw new Error(`no --${name}`); return m[1].trim(); };
    const scheme = (block: string, name: string) => (block === dark && dark.includes(`--${name}:`) ? token(dark, name) : token(light, name));
    type Rgba = [number, number, number, number];
    const parseCol = (v: string): Rgba => {
      const h = v.match(/^#([0-9a-f]{6})$/i);
      if (h) return [0, 2, 4].map((a) => parseInt(h[1].slice(a, a + 2), 16)).concat(1) as Rgba;
      const rgba = v.match(/^rgba\(([^)]+)\)$/);
      return rgba![1].split(",").map(Number) as Rgba;
    };
    const over = (t: Rgba, b: Rgba): Rgba => [0, 1, 2].map((i) => t[i] * t[3] + b[i] * (1 - t[3])).concat(1) as Rgba;
    const lum = ([r, g, b]: Rgba) => { const ch = (v: number) => { const c = v / 255; return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; }; return 0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b); };
    const cr = (t: Rgba, s: Rgba) => { const a = lum(over(t, s)); const b = lum(s); return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05); };
    const lin = (v: number) => { const c = v / 255; return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; };
    const lab = ([r, g, b]: Rgba): [number, number, number] => {
      const [lr, lg, lb] = [lin(r), lin(g), lin(b)];
      const f = (t: number) => (t > 0.008856 ? Math.cbrt(t) : 7.787 * t + 16 / 116);
      const x = f((lr * 0.4124 + lg * 0.3576 + lb * 0.1805) / 0.95047);
      const y = f(lr * 0.2126 + lg * 0.7152 + lb * 0.0722);
      const z = f((lr * 0.0193 + lg * 0.1192 + lb * 0.9505) / 1.08883);
      return [116 * y - 16, 500 * (x - y), 200 * (y - z)];
    };
    const hue = ([r, g, b]: Rgba) => {
      const [lr, lg, lb] = [lin(r), lin(g), lin(b)];
      const l = Math.cbrt(0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb);
      const m = Math.cbrt(0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb);
      const s = Math.cbrt(0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb);
      return ((Math.atan2(0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s, 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s) * 180) / Math.PI + 360) % 360;
    };
    const hueGap = (a: Rgba, b: Rgba) => { const g = Math.abs(hue(a) - hue(b)); return Math.min(g, 360 - g); };
    const dist = (a: Rgba, b: Rgba) => { const [la, lb] = [lab(a), lab(b)]; return Math.hypot(la[0] - lb[0], la[1] - lb[1], la[2] - lb[2]); };

    for (const [block, page] of [[light, "#ffffff"], [dark, "#000000"]] as const) {
      for (const s of ["bg", "bg-2", "sidebar", "bar"]) expect(cr(parseCol(token(block, "label-2")), over(parseCol(token(block, s)), parseCol(page)))).toBeGreaterThanOrEqual(4.5);
      expect(cr(parseCol(token(block, "label-2")), over(parseCol(token(block, "fill")), over(parseCol(token(block, "sidebar")), parseCol(token(block, "bg")))))).toBeGreaterThanOrEqual(4.5);
      const onFill = parseCol(scheme(block, "on-fill"));
      expect(cr(onFill, parseCol(scheme(block, "red-fill")))).toBeGreaterThanOrEqual(4.5);
      expect(hueGap(parseCol(scheme(block, "red-fill")), parseCol(scheme(block, "red")))).toBeLessThanOrEqual(5);
      const accentFill = parseCol(scheme(block, "accent-fill"));
      expect(cr(parseCol(scheme(block, "on-accent")), accentFill)).toBeGreaterThanOrEqual(4.5);
      expect(hueGap(accentFill, parseCol(scheme(block, "accent")))).toBeLessThanOrEqual(5);
      const states = [scheme(block, "accent"), scheme(block, "red"), scheme(block, "orange"), "#34c759"].map(parseCol);
      for (let i = 0; i < 6; i++) {
        const col = parseCol(scheme(block, `agent-${i}`));
        expect(cr(onFill, col)).toBeGreaterThanOrEqual(4.5);
        for (const st of states) { expect(dist(col, st)).toBeGreaterThanOrEqual(30); expect(hueGap(col, st)).toBeGreaterThanOrEqual(30); }
      }
    }
    for (const layers of [["bg-2"], ["bg", "bar"]]) {
      const track = over(parseCol(token(dark, "tab-track")), layers.reduce((u, n) => over(parseCol(token(dark, n)), u), parseCol("#000000")));
      const sel = over(parseCol(token(dark, "tab-current")), track);
      expect(cr(sel, track)).toBeGreaterThanOrEqual(3);
      expect(cr(parseCol(token(dark, "label")), sel)).toBeGreaterThanOrEqual(4.5);
    }
    for (const s of ["bg", "bg-2"]) expect(cr(parseCol(token(dark, "accent")), over(parseCol(token(dark, s)), parseCol("#000000")))).toBeGreaterThanOrEqual(4.5);
    expect(cr(parseCol(scheme(dark, "on-accent")), parseCol(token(dark, "accent-fill")))).toBeGreaterThanOrEqual(4.5);
    for (const p of ["bg", "bg-2"]) expect(cr(parseCol(token(dark, "red-text")), over(parseCol(token(dark, "sidebar")), over(parseCol(token(dark, p)), parseCol("#000000"))))).toBeGreaterThanOrEqual(4.5);
  });
});

describe("time, text matching, swipe-back, motion and keyboard inset", () => {
  afterEach(() => {
    delete (globalThis as { document?: unknown }).document;
  });

  test("time formatting and literal text matcher", () => {
    expect([ago(0), ago(59), ago(60), ago(59 * 60), ago(3600)]).toEqual(["방금", "방금", "1분 전", "59분 전", "1시간 전"]);
    expect([until(600), until(3 * 3600 - 5), until(24 * 3600 - 1), until(24 * 3600), until(2 * 86400 - 30), until(12 * 86400)]).toEqual(["1시간 후", "3시간 후", "24시간 후", "1일 후", "2일 후", "12일 후"]);
    const now = new Date(2026, 10, 4, 0, 20).getTime() / 1000;
    expect([clockAt(new Date(2026, 10, 4, 0, 4).getTime() / 1000, now), clockAt(new Date(2026, 10, 3, 23, 41).getTime() / 1000, now), clockAt(new Date(2026, 10, 1, 9, 10).getTime() / 1000, now)]).toEqual(["00:04", "어제 23:41", "11월 1일 09:10"]);
    expect(dateClock(new Date(2026, 10, 16, 3, 30).getTime() / 1000)).toBe("11월 16일 03:30");

    expect(containsText("배포 (금요일?) 3.5 * 2 \\ 끝")("민 · 배포 (금요일?) 3.5 * 2 \\ 끝 · 질문")).toBe(true);
    expect([containsText("(금요일?)")("배포 (금요일?) 3.5"), containsText("3.5")("335"), containsText("요일?")("요일"), containsText("2 *")("2 "), containsText("\\ 끝")("\\ 끝"), containsText("\\ 끝")(" 끝")]).toEqual([true, false, false, false, true, false]);
  });

  test("swipe-back, isStandalone, stackBusy, slideMotion and bindKeyboardInset", async () => {
    const rec = (opts: { standalone?: boolean; atRoot?: boolean; busy?: boolean } = {}) => {
      const onBack = vi.fn();
      const sw = swipeBack({ standalone: () => opts.standalone ?? true, atRoot: () => opts.atRoot ?? false, busy: () => opts.busy ?? false, onBack });
      const drag = (from: { x: number; y: number }, to: { x: number; y: number }) => {
        sw.start({ clientX: from.x, clientY: from.y, timeStamp: 0 }, 390);
        for (let s = 1; s <= 5; s += 1) sw.move({ clientX: from.x + ((to.x - from.x) * s) / 5, clientY: from.y + ((to.y - from.y) * s) / 5, timeStamp: s * 100 });
        return sw.end({ clientX: to.x, clientY: to.y, timeStamp: 510 });
      };
      return { onBack, drag };
    };
    const rOk = rec();
    expect(rOk.drag({ x: 4, y: 300 }, { x: 4 + 156, y: 310 })).toBe(true);
    expect(rOk.onBack).toHaveBeenCalledTimes(1);
    expect([
      rec().drag({ x: 33, y: 300 }, { x: 233, y: 300 }),
      rec().drag({ x: 4, y: 300 }, { x: 4 + 155, y: 300 }),
      rec().drag({ x: 4, y: 100 }, { x: 4 + 176, y: 500 }),
      rec({ standalone: false }).drag({ x: 4, y: 300 }, { x: 200, y: 300 }),
      rec({ atRoot: true }).drag({ x: 4, y: 300 }, { x: 200, y: 300 }),
      rec({ busy: true }).drag({ x: 4, y: 300 }, { x: 200, y: 300 }),
    ]).toEqual([false, false, false, false, false, false]);

    const match = (standalone: boolean) => (q: string) => ({ matches: standalone && q === "(display-mode: standalone)" });
    expect([isStandalone({ matchMedia: match(true), navigator: {} }), isStandalone({ matchMedia: match(false), navigator: { standalone: true } }), isStandalone({ matchMedia: match(false), navigator: { standalone: false } }), isStandalone({ navigator: {} })]).toEqual([true, true, false, false]);

    let html = "";
    const dataset: Record<string, string | undefined> = {};
    (globalThis as { document?: unknown }).document = {
      documentElement: { dataset },
      querySelector: (sel: string) => sel.split(",").some((s) => html.includes(s.trim().slice(1).split("[")[0])) ? {} : null,
    };
    expect(stackBusy()).toBe(false);
    dataset.nav = "push";
    expect(stackBusy()).toBe(true);
    delete dataset.nav;
    html = '<div class="popover menu-sheet"></div>';
    expect(stackBusy()).toBe(true);
    html = '<section class="detail-sheet"></section>';
    expect(stackBusy()).toBe(false);

    const makeHost = (transitions: boolean, reduced: boolean) => {
      const ds: Record<string, string | undefined> = {};
      let fin = () => {};
      const startViewTransition = vi.fn((u: () => Promise<void>) => { void u(); return { finished: new Promise<void>((r) => (fin = r)) }; });
      const value: MotionHost = { document: { documentElement: { dataset: ds }, ...(transitions ? { startViewTransition } : {}) }, matchMedia: (q) => ({ matches: reduced && q === REDUCED_MOTION }) };
      return { value, ds, startViewTransition, finish: () => fin() };
    };
    const hPush = makeHost(true, false);
    const apply = vi.fn(async () => {});
    slideMotion(hPush.value)("push", apply);
    expect([hPush.startViewTransition.mock.calls.length, hPush.ds.nav, apply.mock.calls.length]).toEqual([1, "push", 1]);
    hPush.finish();
    await Promise.resolve();
    await Promise.resolve();
    expect(hPush.ds.nav).toBeUndefined();

    const hPop = makeHost(true, false);
    slideMotion(hPop.value)("pop", async () => {});
    expect(hPop.ds.nav).toBe("pop");
    for (const [opts, dir] of [[{ transitions: false, reduced: false }, "push"], [{ transitions: true, reduced: true }, "push"], [{ transitions: true, reduced: false }, "none"]] as const) {
      const hx = makeHost(opts.transitions, opts.reduced);
      const ax = vi.fn(async () => {});
      slideMotion(hx.value)(dir, ax);
      expect([ax.mock.calls.length, hx.startViewTransition.mock.calls.length, hx.ds.nav]).toEqual([1, 0, undefined]);
    }

    const values = new Map<string, string>();
    const insetHost: InsetHost = { innerHeight: 800, visualViewport: { height: 500, offsetTop: 0, addEventListener() {}, removeEventListener() {} }, document: { documentElement: { style: { setProperty: (k, v) => values.set(k, v) } } } };
    bindKeyboardInset(insetHost);
    expect(values.get("--keyboard-inset")).toBe("300px");
  });
});

describe("synthetic scene generator", () => {
  const scene = generateScene(SYNTHETIC_SEED, { now: 1_793_700_000 });
  test("deterministic seed, schema invariants, invented names, Korean titles, no personal data", () => {
    expect(generateScene(SYNTHETIC_SEED, { now: 1_793_700_000 })).toEqual(scene);
    expect(new Set([1, 2, 3, 4, 5].map((d) => generateScene(SYNTHETIC_SEED + d, { now: 1_793_700_000 }).agents.agents.map((a) => a.name).join())).size).toBeGreaterThan(1);
    const goals = scene.rows.filter((r) => r.kind === "goal"), tasks = scene.rows.filter((r) => r.kind === "task"), todos = scene.rows.filter((r) => r.kind === "todo");
    expect(scene.agents.agents).toHaveLength(SCENE_COUNTS.agents);
    expect(goals).toHaveLength(SCENE_COUNTS.goals);
    expect(tasks).toHaveLength(SCENE_COUNTS.tasks);
    expect(todos).toHaveLength(SCENE_COUNTS.todos);
    expect(new Set(scene.rows.map((r) => r.id)).size).toBe(scene.rows.length);
    const agents = new Set(scene.agents.agents.map((a) => a.id)), ids = new Set(scene.rows.map((r) => r.id));
    for (const r of scene.rows) {
      expect(agents.has(r.agent), r.id).toBe(true);
      if (r.goal_id !== null) expect(ids.has(r.goal_id), r.id).toBe(true);
    }
    expect(todos.filter((r) => r.on_person && r.goal_id !== null)).toHaveLength(SCENE_COUNTS.questions);
    expect(todos.filter((r) => r.on_person && r.goal_id === null)).toHaveLength(SCENE_COUNTS.mine);
    for (const a of scene.agents.agents) expect(a.name).toMatch(/^[A-Z][a-z]{3,6}$/);
    for (const r of scene.rows) expect(r.title).toMatch(/^[가-힣 :]+$/);
    expect(scanText(JSON.stringify(scene), "scene.json", process.env.PERSONAL_DATA_NAMES)).toEqual([]);
  });
});

describe("writeError and talkError mapping", () => {
  const { W } = words;
  const CORE: readonly (readonly [number, string, string])[] = [
    [409, "G1에 열린 할 일이 남아 있어 완료로 표시하지 않았다: T1, T2 — 함께 닫으려면 --with-open", W.errOpenTodos],
    [409, "G1 still has open to-dos, so it was not marked done: T1, T2 — use --with-open to close them too", W.errOpenTodos],
    [409, "완료 표시 뒤 10분이 지나 되돌리지 않았다 (12분 전). 다시 열려면 work reopen", W.errUndoExpired],
    [409, "Not undone: more than 10 minutes have passed since it was marked done (12m ago). To reopen it, use work reopen", W.errUndoExpired],
    [409, "T3의 마지막 기록이 주인의 완료 표시가 아니다", W.errNotOwnersMark],
    [409, "The last record on T3 is not the owner's done mark", W.errNotOwnersMark],
    [409, "T3의 완료 표시 전 기록을 못 찾았다", W.errNotOwnersMark],
    [409, "T2에 주인이 정할 것이 없다", W.errNoDecision],
    [409, "T2 has nothing for the owner to decide", W.errNoDecision],
    [409, "T3는 열린 항목이 아니다", W.errClosed],
    [409, "T3 is a dropped item", W.errClosed],
    [400, "text is required", W.errNoText],
    [409, "댓글 글이 비었다", W.errNoText],
    [400, "text must be 1-2000 characters after trimming", W.errTextLength],
    [400, "text must be 1-25 characters after trimming", W.errTextMax(25)],
    [429, "too many writes: 30 a minute per client", W.errTooMany],
    [404, "no goal or to-do T99", W.notFound],
  ];
  test("core writeError lines, word limit, fallbacks and refused talkError", async () => {
    for (const [status, detail, line] of CORE) {
      expect(writeError("answer", { ok: false, status, detail })).toBe(line);
      expect(line.split(/\s+/).length).toBeLessThanOrEqual(6);
    }
    expect(writeError("answer", { ok: false, status: 429, detail: null })).toBe(W.errTooMany);
    expect(writeError("answer", { ok: false, status: 400, detail: "due must be YYYY-MM-DD, not 12월 1일" })).toBe("저장하지 못함 · 다시 시도");
    expect(writeError("answer", { ok: false, status: 409, detail: "기록이 읽기 전용이다" })).toBe(W.errNoDecision);
    expect(writeError("answer", { ok: false, status: 0, detail: null })).toBe(W.writeFailed);
    const TURNS: readonly (readonly [number, string, string])[] = [
      [409, JSON.stringify({ error: { code: "no_owning_agent", message: "no agent owns T9" } }), "no agent owns T9"],
      [409, JSON.stringify({ error: { message: "a turn is already running in this conversation", type: "invalid_request_error", param: null, code: "admission_conflict" } }), "a turn is already running in this conversation"],
      [409, JSON.stringify({ error: { message: "conflict", type: "invalid_request_error", param: null, code: null } }), "conflict"],
      [409, "", W.talkBusy],
      [429, JSON.stringify({ error: { message: "too many runs at once", type: "rate_limit_error", param: null, code: "rate_limit_exceeded" } }), "too many runs at once"],
      [429, "gateway busy", W.talkBusy],
      [500, JSON.stringify({ error: { message: "internal error", type: "server_error", param: null, code: null } }), "internal error"],
      [400, JSON.stringify({ error: { message: "bad request", type: "invalid_request_error", param: "message", code: "invalid_value" } }), "bad request"],
    ];
    for (const [status, body, line] of TURNS) {
      const source = new HttpSource("web", { fetch: (async () => new Response(body || null, { status })) as typeof fetch, token: () => "token-a" });
      const result = await source.agentTalk("ag-x", { parts: [{ type: "text", text: "가짜 메시지" }], after_this: false });
      if (result.ok) throw new Error("not refused");
      expect(talkError(result)).toBe(line);
    }
  });
});
