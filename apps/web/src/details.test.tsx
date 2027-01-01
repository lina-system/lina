import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { act } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { GoalItem, Run, TaskItem, TodoItem } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import { SyntheticSource } from "./data/synthetic-source";
import { REPORT_IDS } from "./fixtures/reports";
import { CARD_IDS, generateScene, MANY_FINISHED } from "./fixtures/synthetic";
import { buildRecordLists } from "../../client/src/model/items";
import { story } from "../../client/src/model/story";
import { isFrame, navigate, parse } from "./router";
import { openApp, openGoalTab, typeText } from "./test/helpers";
import { FINISH_WORD, GOAL_TAB_WORD, runWord, SEP, stateLabel, W } from "../../client/src/words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

describe("item and goal details, runs, purpose and rename", () => {
  test("follows link, task reports, done history, checked runs, run metadata suppression and two-run order", async () => {
    const now = Math.floor(Date.now() / 1000);
    const fSrc = new SyntheticSource({ now, manyFinished: true });
    const earlier = fSrc.scene.rows.find((r) => r.id === "k-105")!;
    (earlier as { since: number }).since = now - (MANY_FINISHED + 10) * 3 * 3600;
    const vFollow = await openApp("#/items/k-106", { source: fSrc });
    expect(within(await waitFor(() => vFollow.getByTestId("item-follows"))).getByRole("link").textContent).toBe(earlier.title);
    vFollow.unmount();

    const vRep = await openApp("#/items/k-101", { source: new SyntheticSource({ delegatedTodos: true, reports: true }) });
    const box = await waitFor(() => vRep.getByTestId("card-reports"));
    await waitFor(() => expect(within(box).getByTestId("report-card").getAttribute("data-report")).toBe(REPORT_IDS.long));
    vRep.unmount();

    const scene = generateScene(undefined, { now: 1_800_000_000 });
    const done = scene.rows.find((r) => r.id === "k-105")!;
    expect(story(done, scene.rows).history.at(-1)?.text).toContain(done.line);

    const k103 = scene.rows.find((r): r is TaskItem => r.kind === "task" && r.id === "k-103")!;
    const base103 = k103.task.runs[0];
    k103.task.runs = [{ ...base103, attempt: 1, state: "rejected", line: "초안을 남김", at: base103.at }, { ...base103, attempt: 2, state: "unverified", line: null, at: base103.at + 1200 }];
    expect(story(k103, scene.rows).history.filter((l) => l.kind === "run").map((l) => l.text)).toEqual(["검증 실패 · 초안을 남김", "검증 안 됨"]);

    const runSrc = new SyntheticSource({ now });
    const k104 = runSrc.scene.rows.find((r): r is TaskItem => r.kind === "task" && r.id === "k-104")!;
    const b104 = k104.task.runs[0];
    k104.task.runs = [1, 2, 3, 4].map((n, i) => ({ ...b104, attempt: n, state: (["unverified", "proven", "accepted", "rejected"] as const)[i], line: null, artifacts: [], at: b104.at + n }));
    expect(story(k104, runSrc.scene.rows).history.filter((l) => l.kind === "run").map((l) => l.text)).toEqual(["검증 안 됨", "검증 통과", "검증 통과", "검증 실패"]);
    const vRun = await openApp("#/items/k-104", { source: runSrc });
    const itemRows = [...(await waitFor(() => vRun.getByTestId("item-history"))).querySelectorAll("[data-testid=history-row]")].map((r) => r.textContent ?? "");
    expect(itemRows.filter((r) => r.includes("검증"))).toEqual([expect.stringContaining("검증 안 됨"), expect.stringContaining("검증 통과"), expect.stringContaining("검증 통과"), expect.stringContaining("검증 실패")]);
    expect(itemRows.find((r) => r.includes("검증 안 됨"))).not.toContain("완료");
    vRun.unmount();

    const metaSrc = new SyntheticSource({ now });
    const kMeta = metaSrc.scene.rows.find((r): r is TaskItem => r.kind === "task" && r.id === "k-103")!;
    const machines = kMeta.task.runs.map((r) => r.node ?? "");
    kMeta.task.runs = kMeta.task.runs.map((r) => ({ ...r, tool: "codex", cause: "timeout" }) as Run);
    const vMeta = await openApp("#/items/k-103", { source: metaSrc });
    const rMeta = [...(await waitFor(() => vMeta.getByTestId("item-history"))).querySelectorAll("[data-kind=run]")].map((r) => r.textContent ?? "");
    expect(rMeta).toHaveLength(3);
    expect(rMeta[0]).toMatch(/^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · 검증 통과 · 오류 문구 초안을 남김$/);
    expect(rMeta[1]).toMatch(/^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · 검증 통과$/);
    expect(rMeta[2]).toMatch(/^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · 중단됨$/);
    for (const row of rMeta) for (const word of ["codex", "timeout", ...machines]) expect(row).not.toContain(word);
  });

  test.each(["G1", "k-101"])("%s history keeps shown and defaulted questions but omits held judgements", async (id) => {
    const source = new SyntheticSource(), question = source.scene.rows.find((r) => r.id === "T2");
    if (question?.kind !== "todo") throw new Error("Missing question");
    question.task_id = "k-101";
    question.todo.judgement = true;
    // Older records: before lina#114 a judgement could go ahead on its recommendation.
    const pending = { ...question, on_person: false, todo: { ...question.todo, went_ahead: true } };
    const legacy = { ...pending, id: "legacy", title: "이전 응답", todo: { ...pending.todo } };
    Reflect.deleteProperty(legacy.todo, "shown");
    source.scene.rows.push(
      { ...pending, id: "held", title: "보류 질문", todo: { ...pending.todo, shown: false } },
      { ...pending, id: "defaulted", title: "추천대로 진행" },
      legacy,
    );
    const view = await openApp(`#/items/${id}`, { source });
    const history = await waitFor(() => view.getByTestId("item-history"));
    expect(history.textContent).toContain(question.title);
    expect(history.textContent).toContain("추천대로 진행");
    expect(history.textContent).not.toContain("보류 질문");
    expect(history.textContent).not.toContain("이전 응답");
  });

  test("goal history orders a merge decision, a question and the close without rewriting the person's answer", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date(2026, 10, 4, 14, 7));
    const now = Date.now() / 1000, source = new SyntheticSource({ now });
    const goal = source.scene.rows.find((r) => r.id === "G1");
    const question = source.scene.rows.find((r) => r.id === "T2");
    if (goal?.kind !== "goal" || question?.kind !== "todo") throw new Error("Missing goal or question");
    goal.state = "done";
    goal.since = now;
    goal.line = "변경 사항 반영";
    question.since = now - 60;
    source.scene.rows.push({ ...question, id: "merge", title: "병합 승인", since: now - 120, state: "done", on_person: false,
      todo: { ...question.todo, answer: "검사 통과 후 병합했어요.", answered_by: "person" } });
    const view = await openApp("#/goals/G1", { source });
    const rows = within(await waitFor(() => view.getByTestId("item-history"))).getAllByRole("listitem");
    expect(rows.map((row) => row.textContent)).toEqual([
      "14:05 · 병합 승인 · 검사 통과 후 병합했어요.",
      "14:06 · 배포를 금요일 오후에 할지 결정 필요",
      "14:07 · 완료 · 변경 사항 반영",
    ]);
  });

  test("a goal's open questions show why they are asked (lina#1670)", async () => {
    const view = await openApp("#/goals/G7", { source: new SyntheticSource({ cards: true }) });
    await openGoalTab(view, "decisions");
    const asked = view.source.scene.rows.flatMap((row) => row.kind === "todo" && row.goal_id === "G7" && row.state === "waiting" && row.todo.reason ? [row.todo.reason] : []);
    expect(asked).not.toEqual([]);
    expect([...view.container.querySelectorAll(".item-card-reason")].map((line) => line.textContent).sort()).toEqual(asked.sort());
  });

  test("a held question opened in its own detail gives its reason once", async () => {
    const source = new SyntheticSource({ cards: true });
    const question = source.scene.rows.find((row) => row.id === "c-ask-1");
    if (question?.kind !== "todo") throw new Error("Missing question");
    question.todo.shown = false;
    question.on_person = false;
    const view = await openApp("#/items/c-ask-1", { source });
    fireEvent.click(await view.findByTestId("open-question"));
    await view.findByRole("button", { name: /^가족만/ });
    expect(view.getAllByText(question.todo.reason)).toHaveLength(1);
  });

  test("held questions stay out of lists and history until the owner opens the decision and corrects it", async () => {
    const source = new SyntheticSource({ cards: true });
    const goal = source.scene.rows.find((row) => row.id === "G7");
    const question = source.scene.rows.find((row) => row.id === "c-ask-1");
    if (goal?.kind !== "goal" || question?.kind !== "todo") throw new Error("Missing goal or question");
    question.title = "Which wood?";
    question.todo.shown = false;
    expect(buildRecordLists([question], []).todos).toEqual([]);
    question.on_person = false;
    // An older record: before lina#114 a judgement could go ahead on its recommendation.
    Object.assign(question.todo, { went_ahead: true, judgement: true, recommend: "Oak", options: ["Oak", "Pine"] });
    const ordinary = { origin: "default", sentence: "Keep the shelf", data: null, tier: null } as const;
    goal.goal.decisions = [ordinary, ...["Which wood?", "Change the wood", "Restore the wood"].map((sentence) => ({ ...ordinary, sentence, held_todo: question.id }))];
    const view = await openApp("#/goals/G7", { source });
    const decisions = await waitFor(() => view.getByTestId("item-decided"));
    await openGoalTab(view, "decisions");
    expect(decisions.textContent).toContain(ordinary.sentence);
    expect(view.container.textContent).not.toContain("wood");
    fireEvent.click(within(decisions).getByTestId("open-decision"));
    for (const row of goal.goal.decisions) expect(decisions.textContent).toContain(row.sentence);
    expect(decisions.querySelector(".item-card-status")?.textContent).toContain("Oak");
    fireEvent.click(within(decisions).getByRole("button", { name: "Pine" }));
    await waitFor(() => expect(decisions.querySelector(".item-card-answer")?.textContent).toContain("Pine"));
    expect(buildRecordLists([question], []).finished).toEqual([]);
    expect(story(goal, [question]).history).toEqual([]);
    question.todo.shown = true;
    expect(story(goal, [question]).history[0].text).toContain("Pine");
  });

  test("desk views, list details and device settings keep their detail frame", () => {
    for (const hash of ["#/views/view_3f9a1c20b7de", "#/todos?detail=G7", "#/settings/device/node"]) {
      expect(isFrame(parse(hash, false))).toBe(true);
    }
  });

  test("goal and task render purpose under 왜 (not direction or done_when) and format bullet lists", async () => {
    const now = Math.floor(Date.now() / 1000);
    const s1 = new SyntheticSource({ now });
    (s1.scene.rows.find((r) => r.id === "G1") as GoalItem).goal.purpose = "릴리스 전에 끝낼 일:\n- 바뀐 점을 모두 적음\n* 노트를 한곳에 올림";
    const v1 = await openApp("#/items/G1", { source: s1 });
    const why1 = await waitFor(() => v1.getByTestId("item-why"));
    expect(within(why1).getByText("릴리스 전에 끝낼 일:").tagName).toBe("P");
    expect(within(why1).getAllByRole("listitem").map((i) => i.textContent)).toEqual(["바뀐 점을 모두 적음", "노트를 한곳에 올림"]);
    v1.unmount();

    const s2 = new SyntheticSource({ now });
    const g2 = s2.scene.rows.find((r): r is GoalItem => r.id === "G1")!;
    g2.goal.purpose = "다음 달 안에 모임 날짜를 정하려고 (#1699 참고)";
    g2.goal.direction = "모임 날짜가 달력에 올라감";
    const v2 = await openApp("#/items/G1", { source: s2 });
    expect(within(await waitFor(() => v2.getByTestId("item-why"))).getByText("다음 달 안에 모임 날짜를 정하려고 (#1699 참고)")).toBeTruthy();
    expect(v2.container.textContent).not.toContain("모임 날짜가 달력에 올라감");
    v2.unmount();

    const s3 = new SyntheticSource({ now });
    const g3 = s3.scene.rows.find((r): r is GoalItem => r.id === "G1")!;
    g3.goal.purpose = null;
    g3.goal.direction = "모임 날짜가 달력에 올라감";
    const v3 = await openApp("#/items/G1", { source: s3 });
    await waitFor(() => expect(v3.getByTestId("detail-pane").textContent).toContain(g3.title));
    expect(v3.queryByTestId("item-why")).toBeNull();
    expect(v3.container.textContent).not.toContain("모임 날짜가 달력에 올라감");
    v3.unmount();

    const s4 = new SyntheticSource({ now });
    const tasks = s4.scene.rows.filter((r): r is TaskItem => r.kind === "task");
    tasks[0].task.purpose = "모두가 올 수 있는 날을 고르려고";
    const v4 = await openApp(`#/items/${tasks[0].id}`, { source: s4 });
    const w4 = await waitFor(() => v4.getByTestId("item-why"));
    expect(w4.textContent).toContain("모두가 올 수 있는 날을 고르려고");
    expect(w4.textContent).not.toContain(tasks[0].task.done_when);
    v4.unmount();

    const v5 = await openApp(`#/items/${tasks[1].id}`, { source: new SyntheticSource({ scene: s4.scene }) });
    await waitFor(() => v5.getByTestId("item-history"));
    expect(v5.queryByTestId("item-why")).toBeNull();
    expect(v5.container.textContent).not.toContain(tasks[1].task.done_when);
  });

  test("a goal shows its expected line under 왜, and once done its report: the result beside it and the tasks by who checked them", async () => {
    const source = new SyntheticSource({ cards: true });
    const goal = source.scene.rows.find((r): r is GoalItem => r.id === "G7")!, question = source.scene.rows.find((r): r is TodoItem => r.id === "c-ask-1")!;
    const chosen = { origin: "agent", sentence: "흐린 사진은 뺀다", data: null, tier: null } as const;
    const unshown = { origin: "default", sentence: "앨범은 가족만 본다", data: null, tier: null, held_todo: question.id } as const;
    Object.assign(question.todo, { shown: false });
    Object.assign(goal.goal, { purpose: "명절에 같이 보려고", expected: "앨범 12개가 날짜순으로 열림", decisions: [chosen, unshown] });

    const open = await openApp("#/goals/G7", { source });
    const expected = await waitFor(() => open.getByTestId("item-expected"));
    expect(expected.textContent).toBe(`${W.expectedResult}앨범 12개가 날짜순으로 열림`);
    expect(expected.previousElementSibling).toBe(open.getByTestId("item-why"));
    for (const id of ["finish-result", "finish-proven", "finish-not_proven"]) expect(open.queryByTestId(id)).toBeNull();
    open.unmount();

    const task = (n: number, title: string, done_when: string) => ({ task: `k-20${n}`, n, title, done_when, pull_request: null });
    Object.assign(goal, { state: "done", line: "앨범 12개를 가족 폴더에 올림" });
    goal.goal.finish = {
      proven: [task(1, "앨범 목록 만들기", "앨범마다 날짜와 장수가 있음")], not_proven: [task(2, "날짜별로 나누기", "사진이 모두 날짜별 앨범에 있음")],
      delegated: [], expected: goal.goal.expected, result: goal.line,
      decisions: [chosen, unshown].map(({ origin, sentence, data }, at) => ({ decision: at + 1, origin, sentence, data })),
    };
    const done = await openApp("#/goals/G7", { source: new SyntheticSource({ scene: source.scene }) });
    const result = await waitFor(() => done.getByTestId("finish-result"));
    expect(result.textContent).toBe(`${FINISH_WORD.result}앨범 12개를 가족 폴더에 올림`);
    expect(result.previousElementSibling).toBe(done.getByTestId("item-expected"));
    await openGoalTab(done, "proof");
    const listed = (id: string) => within(done.getByTestId(id)).getAllByRole("link").map((link) => [link.getAttribute("href"), ...[...link.querySelectorAll(".wrap-line")].map((line) => line.textContent)]);
    expect(listed("finish-proven")).toEqual([["#/items/k-201", "앨범 목록 만들기", "앨범마다 날짜와 장수가 있음"]]);
    expect(listed("finish-not_proven")).toEqual([["#/items/k-202", "날짜별로 나누기", "사진이 모두 날짜별 앨범에 있음"]]);
    // `finish.decisions` does not say which question was never shown, so the report keeps the goal's own list, which does.
    await openGoalTab(done, "decisions");
    const decided = within(done.getByTestId("item-decided"));
    expect(decided.getAllByTestId("decision-row").map((row) => [row.dataset.origin, row.querySelector(".decision-text")?.textContent])).toEqual([["agent", chosen.sentence]]);
    expect(decided.getByTestId("open-decision")).toBeTruthy();
    expect(done.container.textContent).not.toContain(unshown.sentence);
  });

  test("a goal's detail shows one tab at a time: its progress first, each worker by its step and run, and one word where a tab is empty", async () => {
    vi.stubGlobal("IntersectionObserver", class { observe() {} disconnect() {} });
    const source = new SyntheticSource({ cards: true }), view = await openApp("#/goals/G9", { source });
    const tabs = view.getAllByRole("tab"), shown = () => view.getAllByRole("tabpanel").map((panel) => panel.getAttribute("aria-label"));
    expect(tabs.map((tab) => tab.textContent)).toEqual(Object.values(GOAL_TAB_WORD));
    expect(shown()).toEqual([GOAL_TAB_WORD.steps]);
    await openGoalTab(view, "workers");
    expect(shown()).toEqual([GOAL_TAB_WORD.workers]);
    const steps = source.scene.rows.filter((row): row is TaskItem => row.kind === "task" && row.goal_id === "G9" && row.task.runs.length > 0);
    const rows = within(view.getByRole("tabpanel")).getAllByRole("link");
    expect(steps.length).toBeGreaterThan(0);
    expect(new Map(rows.map((row) => [row.getAttribute("href"), [row.querySelector("strong")?.textContent, row.lastElementChild?.textContent]]))).toEqual(new Map(steps.map((step) => [`#/items/${step.id}`, [step.title, runWord(step.task.runs.at(-1)!)]])));
    for (const row of rows) expect(row.querySelector("small")?.textContent).toMatch(new RegExp(`^Pesk${SEP}`));
    // The arrow keys move along the strip, round its ends, and take the focus with them.
    fireEvent.keyDown(tabs[2], { key: "ArrowRight" });
    expect([shown(), document.activeElement]).toEqual([[GOAL_TAB_WORD.decisions], tabs[3]]);
    view.unmount();

    const empty = await openApp("#/goals/G1");
    await openGoalTab(empty, "results");
    expect(empty.getByRole("tabpanel").textContent).toBe(W.empty);
  });

  test("goal inline rename saves title, skips empty input, Escape cancels, and maps server refusals", async () => {
    const startEdit = async () => {
      const view = await openApp("#/goals/G1");
      const scr = await waitFor(() => view.getByTestId("screen-goal"));
      const old = view.source.scene.rows.find((r) => r.id === "G1")!.title;
      fireEvent.click(within(scr).getByRole("button", { name: W.renameGoal(old) }));
      const field = await waitFor(() => within(scr).getByRole("textbox", { name: W.goalTitle }) as HTMLInputElement);
      expect(field.value).toBe(old);
      expect(document.activeElement).toBe(field);
      const enter = (title: string) => { typeText(field, title); fireEvent.keyDown(field, { key: "Enter" }); };
      return { view, source: view.source, old, scr, field, enter };
    };

    const e1 = await startEdit();
    e1.enter("배포 안내문 정리");
    await waitFor(() => expect(within(e1.scr).getByRole("heading", { level: 1 }).textContent).toBe("배포 안내문 정리"));
    expect(within(e1.scr).queryByRole("textbox")).toBeNull();
    e1.view.unmount();

    const sent: string[] = [];
    const e2 = await startEdit();
    const origRename = e2.source.rename.bind(e2.source);
    e2.source.rename = (id, b) => (sent.push(b.title), origRename(id, b));
    e2.enter("  ");
    expect(sent).toEqual([]);
    expect(within(e2.scr).getByRole("textbox", { name: W.goalTitle })).toBe(e2.field);
    fireEvent.keyDown(e2.field, { key: "Escape" });
    await waitFor(() => expect(within(e2.scr).getByRole("heading", { level: 1 }).textContent).toBe(e2.old));
    e2.view.unmount();

    for (const [status, code, line] of [[400, "empty_title", W.renameRefused.empty_title], [400, "unknown_item", "찾을 수 없는 목표"], [400, "title_locked", W.renameFailed], [403, "not_owner_device", "이 기기에서는 바꿀 수 없음"]] as const) {
      const e = await startEdit();
      e.source.rename = async () => ({ ok: false, status, detail: "core message text", code });
      e.enter("배포 안내문 정리");
      await waitFor(() => expect(within(e.scr).getByRole("alert").textContent).toBe(line));
      expect(e.scr.textContent).not.toContain("core message text");
      if (code === "not_owner_device") expect(e.scr.textContent).not.toContain(W.retry);
      else expect(e.source.scene.rows.find((r) => r.id === "G1")!.title).toBe(e.old);
      e.view.unmount();
    }

    const calls: unknown[] = [];
    const http = new HttpSource("web", { fetch: (async (url: string, init?: RequestInit) => { calls.push([init?.method, url, init?.body ? JSON.parse(String(init.body)) : null]); return new Response("{}", { status: 200 }); }) as typeof fetch, token: () => "token-a" });
    await http.rename("G 1", { title: "배포 안내문 정리" });
    expect(calls).toEqual([["POST", "/api/lina/goals/items/G%201/title", { title: "배포 안내문 정리" }]]);
    const errRes = await new HttpSource("web", { fetch: (async () => new Response(JSON.stringify({ error: { code: "empty_title", message: "the title is empty" } }), { status: 400 })) as typeof fetch }).rename("G1", { title: "" });
    expect(errRes).toEqual({ ok: false, status: 400, detail: "the title is empty", code: "empty_title" });
  });
});

describe("goal card live updates, todo detail, pane chrome and status reading", () => {
  test.each(["G9", "c-ask-1"])("image navigation survives opening an older task via %s", async (id) => {
    vi.stubGlobal("IntersectionObserver", class { observe() {} disconnect() {} });
    const source = new SyntheticSource({ cards: true, manyFinished: true });
    const task = source.scene.rows.find((item) => item.id === "k-204");
    const card = source.scene.rows.find((item) => item.id === id);
    if (task?.kind !== "task" || !card) throw new Error("missing work");
    task.since = 1;
    if (card.kind === "todo") {
      card.task_id = task.id;
      card.conversation_id = null;
    } else card.conversation_id = task.conversation_id = "past";
    const run = task.task.runs[0];
    run.artifacts = ["photo1.png", "photo2.png"];
    const view = await openApp(`#/talk/ag-1/items/${id}`, { source, wide: false });
    if (card.kind === "goal") await openGoalTab(view, "results");
    const results = within(await view.findByTestId("item-results"));
    expect(view.store.listed().some((row) => row.id === task.id)).toBe(false);
    results.getByRole("link", { name: "photo1.png" }).click();
    (await view.findByRole("button", { name: "다음 그림" })).click();
    await waitFor(() => expect(window.location.hash).toBe(`#/talk/ag-1/runs/${run.run}/photo2.png`));
    view.getByTestId("side-back").click();
    await view.findByTestId("item-results");
    if (card.kind === "goal") expect(view.getByRole("tab", { selected: true }).textContent).toBe(GOAL_TAB_WORD.results);
  });

  test("a to-do opens only its own task's run, with no site for an absent link", async () => {
    const source = new SyntheticSource({ cards: true });
    const todo = source.scene.rows.find((item) => item.id === "c-ask-1");
    const task = source.scene.rows.find((item) => item.id === "k-201");
    if (todo?.kind !== "todo" || task?.kind !== "task") throw new Error("missing work");
    todo.task_id = task.id;
    const run = task.task.runs[0];
    run.artifacts = ["chosen.md"];
    const other = source.scene.rows.find((item) => item.id === "k-202");
    if (other?.kind !== "task") throw new Error("missing sibling");
    other.task.runs[0].artifacts = ["other.md"];
    const view = await openApp("#/items/c-ask-1", { source });
    const results = within(await view.findByTestId("item-results"));
    expect(results.getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual([`#/runs/${run.run}/chosen.md`]);
  });

  test("a goal's results keep each run apart and name another site's pull request by its host", async () => {
    const source = new SyntheticSource({ cards: true });
    const task = source.scene.rows.find((row) => row.id === "k-204");
    if (task?.kind !== "task") throw new Error("missing task");
    const current = task.task.runs[0];
    task.task.runs = [
      { ...current, run: "first", state: "rejected", artifacts: ["a b/notes.md"], pull_request: "javascript:alert(1)" },
      { ...current, attempt: 2, artifacts: ["a b/notes.md"], pull_request: "https://example.test/pull/7" },
    ];
    const view = await openApp("#/items/G9", { source });
    await openGoalTab(view, "results");
    const results = within(await view.findByTestId("item-results"));
    expect(results.getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual([
      "#/runs/first/a%20b/notes.md", `#/runs/${current.run}/a%20b/notes.md`, "https://example.test/pull/7",
    ]);
    expect(results.getByRole("link", { name: "example.test" }).getAttribute("target")).toBe("_blank");
    expect(results.queryByText("PR")).toBeNull();
    for (const [state, id] of [["검증 실패", "first"], ["검증 통과", current.run]]) {
      const group = within(results.getByRole("group", { name: new RegExp(state) }));
      expect(group.getByRole("heading").textContent).toContain(task.title);
      expect(group.getByRole("link", { name: "a b/notes.md" }).getAttribute("href")).toBe(`#/runs/${id}/a%20b/notes.md`);
    }
  });

  test("a task's detail opens the run the person picked when its attempts left files with the same name", async () => {
    const source = new SyntheticSource({ cards: true });
    const task = source.scene.rows.find((row) => row.id === "k-204");
    if (task?.kind !== "task") throw new Error("missing task");
    const current = task.task.runs[0];
    task.task.runs = [
      { ...current, run: "first", state: "rejected", artifacts: ["a b/notes.md"], pull_request: null },
      { ...current, run: "second", attempt: 2, artifacts: ["a b/notes.md"], pull_request: null },
    ];
    const read = vi.spyOn(source, "runFile").mockImplementation(async (run) => {
      const blob = new Blob([`${run} document`]);
      return { ok: true, kind: "bytes", size: blob.size, blob };
    });
    const view = await openApp("#/talk/ag-1/items/k-204", { source, wide: true });
    const results = within(await view.findByTestId("item-results"));
    expect(view.getByTestId("screen-item").contains(view.getByTestId("item-results"))).toBe(true);
    const rejected = within(results.getByRole("group", { name: /검증 실패/ }));
    fireEvent.click(rejected.getByRole("link", { name: "a b/notes.md" }));
    await view.findByText("first document");
    expect(read).toHaveBeenLastCalledWith("first", "a b/notes.md");
    fireEvent.click(view.getByTestId("side-back"));
    const passed = within(within(await view.findByTestId("item-results")).getByRole("group", { name: /검증 통과/ }));
    fireEvent.click(passed.getByRole("link", { name: "a b/notes.md" }));
    await view.findByText("second document");
    expect(read).toHaveBeenLastCalledWith("second", "a b/notes.md");
  });

  test("the core's own pull request is a PR row with its branch, never its path or a link, even on a run with no files", async () => {
    const source = new SyntheticSource({ cards: true });
    const task = source.scene.rows.find((row) => row.id === "k-204");
    if (task?.kind !== "task") throw new Error("missing task");
    const pull = "/forge/pulls/0b9c1f4e-8f3a-4c2e-9d1b-7a6e5f4d3c2b";
    task.task.runs = [{ ...task.task.runs[0], artifacts: [], pull_request: pull, branch: { repository: null, name: "lina/k-204", head: null, open_command: null } }];
    const view = await openApp("#/items/G9", { source });
    const box = await view.findByTestId("item-results");
    expect(within(box).getByTestId("result-pull").textContent).toBe("PRlina/k-204");
    expect(within(box).queryByRole("link")).toBeNull();
    expect(box.textContent).not.toContain("/forge/pulls");
  });

  test("an image result shows its thumbnail once in view, and a file the run no longer has reads not found with no link", async () => {
    vi.stubGlobal("IntersectionObserver", class {
      constructor(private readonly seen: IntersectionObserverCallback) {}
      observe() { this.seen([{ isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver); }
      disconnect() {}
    });
    const source = new SyntheticSource({ cards: true });
    const task = source.scene.rows.find((row) => row.id === "k-204");
    if (task?.kind !== "task") throw new Error("missing task");
    task.task.runs = [{ ...task.task.runs[0], artifacts: ["plan.png", "gone.png"], pull_request: null }];
    vi.spyOn(source, "runFile").mockImplementation(async (_run, name) => name === "plan.png" ? { ok: true, kind: "large", size: 10, url: "/thumb/plan.png" } : { ok: false, status: 404 });
    const view = await openApp("#/items/G9", { source });
    await openGoalTab(view, "results");
    const results = within(await view.findByTestId("item-results"));
    const plan = await results.findByRole("link", { name: "plan.png" });
    await waitFor(() => expect(plan.querySelector("img.result-thumb")?.getAttribute("src")).toBe("/thumb/plan.png"));
    await waitFor(() => expect(results.getByText("gone.png").closest("li")?.textContent).toBe(`gone.png${W.notFound}`));
    expect(results.queryByRole("link", { name: "gone.png" })).toBeNull();
  });

  test("goal card in chat updates line/done state live and opens attached run file in sidebar", async () => {
    class GoalSession extends SyntheticSource {
      writeLine(id: string, line: string) { this.scene.rows.find((r) => r.id === id)!.line = line; this.changed({ source: "goals", kind: "goal", id }); }
    }
    const id = CARD_IDS.goals[0];
    const s1 = new GoalSession({ cards: true, now: Math.floor(Date.now() / 1000) });
    const v1 = await openApp("#/talk/ag-1", { wide: false, source: s1 });
    const cardText = () => v1.container.querySelector(`[data-testid=item-card][data-item="${id}"] .item-card-status .one-line`)?.textContent;
    expect(cardText()).toBe(s1.scene.rows.find((r) => r.id === id)!.line);
    await waitFor(() => expect(v1.store.live).toBe("open"));
    s1.writeLine(id, "견적서 세 장을 모았어요.");
    await waitFor(() => expect(cardText()).toBe("견적서 세 장을 모았어요."), { timeout: 3_000 });
    Object.assign(s1.scene.rows.find((r) => r.id === id)!, { state: "done", since: Math.floor(Date.now() / 1000) });
    s1.writeLine(id, "견적서 세 장을 보냈어요.");
    await waitFor(() => expect(v1.container.querySelector(`[data-testid=item-card][data-item="${id}"]`)?.classList.contains("is-struck")).toBe(true), { timeout: 3_000 });
    expect(cardText()).toBe("견적서 세 장을 보냈어요.");
    expect(v1.store.get("items")?.items.some((r) => r.id === id)).toBe(false);
    v1.unmount();

    const s2 = new SyntheticSource({ cards: true, now: Math.floor(Date.now() / 1000) });
    const task = s2.scene.rows.find((r) => r.id === "k-204")!;
    const run = task.kind === "task" ? task.task.runs[0].run : "";
    const v2 = await openApp("#/talk/ag-1", { wide: false, source: s2 });
    const find = () => v2.container.querySelector<HTMLButtonElement>("[data-testid=item-card][data-item=G9] .item-card-file");
    await waitFor(() => expect(find()?.textContent).toBe("이사 체크리스트.pdf"));
    find()!.click();
    expect(decodeURIComponent(window.location.hash)).toBe(`#/talk/ag-1/runs/${run}/이사 체크리스트.pdf`);
    const pdf = await s2.runFile(run, "이사 체크리스트.pdf");
    if (!pdf.ok || pdf.kind !== "bytes") throw new Error("missing PDF bytes");
    await waitFor(() => expect(v2.getByTestId("screen-file").textContent).toContain(`${pdf.blob.size} B`));
    expect(v2.getByTestId("side-title").textContent).toBe("이사 체크리스트.pdf");
    expect(within(v2.getByTestId("screen-file")).queryByText("이사 체크리스트.pdf")).toBeNull();
  });

  test("todo detail has a field only for a question without options, links keeper chat unless beside it, and shows due day without 결정 필요", async () => {
    const detailEl = (v: ReturnType<typeof render>) => waitFor(() => {
      const el = v.container.querySelector("article[data-testid=screen-item]") as HTMLElement | null;
      expect(el).not.toBeNull();
      return el!;
    });
    for (const wide of [true, false]) {
      for (const id of ["T2", "T3", "G3-ask"]) {
        const view = await openApp(`#/items/${id}`, { wide });
        const det = await detailEl(view);
        expect(within(det).queryAllByRole("textbox")).toHaveLength(id === "G3-ask" ? 1 : 0);
        expect(within(det).queryByTestId("talk")).toBeNull();
        expect(within(det).getByTestId("item-keeper").textContent).toMatch(/^\S+ 챙김$/);
        const link = within(det).getByTestId("item-chat");
        expect(link.textContent).toMatch(/^\S+[와과] 대화 ›$/);
        fireEvent.click(link);
        await waitFor(() => expect(window.location.hash).toMatch(new RegExp(`^#/talk/ag-\\d\\?card=${id}$`)));
        view.unmount();
      }
      const vT3 = await openApp("#/items/T3", { wide });
      const dT3 = await detailEl(vT3);
      expect(within(dT3).getByTestId("item-due")).toBeTruthy();
      expect(dT3.textContent).not.toContain("결정 필요");
      vT3.unmount();
    }
    const chat = await openApp("#/talk/ag-1", { wide: true });
    await act(async () => navigate({ name: "item", id: "T2" }));
    const dSide = await detailEl(chat);
    expect(within(dSide).queryByTestId("item-chat")).toBeNull();
    await waitFor(() => expect(chat.getAllByRole("textbox")).toHaveLength(1));
  });

  test("QA detail chrome: desktop pane 닫기/Esc (except IME), phone page single Back, and goal in talk adds no textbox", async () => {
    for (const close of ["button", "escape"] as const) {
      const v = await openApp("#/items/k-101");
      const pane = v.getByTestId("detail-frame");
      const btn = within(pane.querySelector(".detail-head") as HTMLElement).getByRole("button", { name: "닫기" });
      if (close === "button") fireEvent.click(btn);
      else fireEvent.keyDown(document, { key: "Escape" });
      await waitFor(() => expect(v.queryByTestId("detail-pane")).toBeNull());
      expect(v.getByTestId("screen-todos")).toBeTruthy();
      v.unmount();
    }
    const vIme = await openApp("#/items/k-101");
    fireEvent.keyDown(document, { key: "Escape", isComposing: true });
    expect(vIme.queryByTestId("detail-pane")).not.toBeNull();
    vIme.unmount();

    const vPhone = await openApp("#/items/k-101", { wide: false });
    const sheet = vPhone.getByTestId("detail-frame");
    expect(sheet.dataset.frame).toBe("page");
    expect(within(sheet).queryByRole("button", { name: "닫기" })).toBeNull();
    expect(vPhone.getAllByRole("button", { name: "내 할 일" })).toHaveLength(1);
    expect(sheet.querySelector(".detail-head [data-testid=frame-close]")).toBeNull();
    vPhone.unmount();

    const vWideTalk = await openApp("#/talk/ag-1/items/G1", { wide: true });
    await waitFor(() => expect(vWideTalk.getByTestId("side-panel").querySelector("[data-testid=screen-goal]")).not.toBeNull());
    expect(vWideTalk.getAllByRole("textbox", { name: "메시지" })).toHaveLength(1);
    expect(within(vWideTalk.getByTestId("side-panel")).queryByRole("textbox", { name: "메시지" })).toBeNull();
    vWideTalk.unmount();

    const vPhoneTalk = await openApp("#/talk/ag-1/items/G1", { wide: false });
    const gEl = await waitFor(() => { const s = vPhoneTalk.container.querySelector("[data-testid=screen-goal]"); expect(s).not.toBeNull(); return s as HTMLElement; });
    expect(within(gEl).queryByRole("textbox", { name: "메시지" })).toBeNull();
    expect(vPhoneTalk.getAllByRole("textbox", { name: "메시지" })).toHaveLength(1);
    expect(vPhoneTalk.getByTestId("side-panel").getAttribute("data-form")).toBe("page");
    expect(vPhoneTalk.queryByTestId("agent-card")).toBeNull();
  });

  test("status reading never doubles 대기 and accurately distinguishes queue, no-machine and 결정 필요", async () => {
    expect(stateLabel("waiting", "feedback")).toBe("승인 필요");
    expect(stateLabel("waiting", "decision")).toBe("결정 필요");
    expect(stateLabel("waiting", "blocked_by_item")).toBe("다른 일 대기");
    expect(stateLabel("waiting", "hold")).toBe("대기 · 보류");
    expect(stateLabel("stopped", "feedback")).toBe("중단됨 · 승인 필요");
    for (const reason of ["feedback", "decision", "blocked_by_item", "hold", "review", null])
      for (const state of ["planned", "in_progress", "waiting", "stopped", "done"] as const) expect(stateLabel(state, reason)).not.toMatch(/대기.*대기/);

    const vk109 = await openApp("#/items/k-109");
    expect((await waitFor(() => vk109.container.querySelector("article.detail [data-testid=state]")))?.textContent).toBe("머신 없음");
    vk109.unmount();

    for (const [hash, word] of [["#/goals/G11", "머신 없음"], ["#/goals/G10", "대기열"]]) {
      const vg = await openApp(hash);
      const det = await waitFor(() => vg.container.querySelector("article.detail")!);
      await waitFor(() => expect(det.querySelector("[data-testid=row]")).not.toBeNull());
      expect(det.querySelector("[data-testid=state]")?.textContent).toBe(word);
      const states = [...det.querySelectorAll("[data-testid=state]")].map((s) => s.textContent);
      expect(states).not.toContain("대기");
      if (hash === "#/goals/G10") {
        expect(det.querySelector(`[data-testid=row] a[href="#/items/k-107"] [data-testid=state]`)?.parentElement?.textContent).toBe("대기열");
        expect(states).toContain("대기열");
        expect(det.textContent).not.toContain("진행 중");
      }
      vg.unmount();
    }

    const vg3 = await openApp("#/goals/G3");
    const d3 = await waitFor(() => vg3.container.querySelector("article.detail")!);
    expect(d3.querySelector("[data-testid=state]")?.textContent).toBe("결정 필요");
    expect(d3.textContent!.replace(/대기열|다른 일 대기/g, "")).not.toContain("대기");
    expect((d3.textContent?.match(/결정 필요|승인 필요/g) ?? []).length).toBe(1);
    vg3.unmount();

    const vAsk = await openApp("#/items/G3-ask");
    const pAsk = await waitFor(() => vAsk.container.querySelector("article.detail")!);
    expect(pAsk.querySelector("[data-testid=state]")?.textContent).toBe("결정 필요");
    expect((pAsk.textContent?.match(/결정 필요|승인 필요/g) ?? []).length).toBe(1);
  });
});
