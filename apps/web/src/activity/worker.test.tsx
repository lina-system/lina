import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { ActivityLine, ChangeEvent, TaskItem } from "../../../client/src/api/client";
import { HttpSource } from "../../../client/src/data/http-source";
import type { ChangeHandlers } from "../../../client/src/data/source";
import { Store } from "../../../client/src/data/store";
import { SyntheticSource } from "../data/synthetic-source";
import { latestRun } from "../../../client/src/model/items";
import { openApp, settle } from "../test/helpers";
import { RUN_STATE_WORD, STEP_DONE_WORD, STEP_WORD, W } from "../../../client/src/words";
import { ActivityDetails } from "./Details";
import { activityBatch, appendActivity } from "../../../client/src/activity/lines";
import { A } from "../../../client/src/activity/words";
import { WorkerActivity } from "./WorkerActivity";
import css from "./details.css?raw";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const at = 1_800_000_000;
const text = (seq: number, text: string, message = "m1"): ActivityLine => ({ seq, kind: "text", at, data: { message, text } });
const batch = (...data: ActivityLine[]) => ({ kind: "data" as const, data, at });
function deferredBatch() {
  let resolve!: (value: ReturnType<typeof batch>) => void;
  const promise = new Promise<ReturnType<typeof batch>>((done) => { resolve = done; });
  return { promise, resolve };
}
function scene() {
  const source = new SyntheticSource();
  const task = source.scene.rows.find((item): item is TaskItem => item.kind === "task" && item.id === "k-101");
  if (!task) throw new Error("Missing task");
  task.task.runs.reverse();
  const run = latestRun(task);
  run.line = "Reading files";
  return { source, task, run, store: new Store(source) };
}

test("a full read and a resumption across gaps keep exactly the last body per message in sequence order", () => {
  const first = [text(2, "draft"), text(4, "keep", "m2")];
  const next = [text(11, "updated"), text(16, "final")];
  expect(appendActivity(first, next)).toEqual([first[1], next[1]]);
  expect(appendActivity([], [...first, ...next])).toEqual([first[1], next[1]]);
  expect(activityBatch(next, 4)).toBe(true);
  expect(activityBatch(next, 11)).toBe(false);
  expect(activityBatch([...next].reverse(), 4)).toBe(false);
  expect(activityBatch([{ seq: 1, at, kind: "command", data: { command: "test", tail: 1 } }], 0)).toBe(false);
});

test.each([
  ["Stalled, last activity 21 minutes ago.", "응답 없음 · 마지막 활동 21분 전"],
  ["4 tests passed and 2 failed, last activity 6 minutes ago.", "테스트 4개 통과, 2개 실패 · 마지막 활동 6분 전"],
  ["Changed a file with 15 lines added and 0 removed.", "파일 1개 변경, 15줄 추가, 0줄 삭제"],
  ["A command finished successfully.", "명령 실행 완료"],
  ["A command failed.", "명령 실행 실패"],
  ["Trying again with another model.", "진행 중 · 다시 시도 중"],
  ["Proof 12 is missing.", "12번 증거 누락"],
  ["Proof 2 was not confirmed.", "2번 증거 미확인"],
  ["The report names a proof the task does not have.", "보고서에 작업에서 요구하지 않은 증거가 있음"],
  ["The repository address holds a sign-in. Sign the node in to Git instead.", "저장소 주소에 로그인 정보가 있음, 대신 노드에서 Git에 로그인 필요"],
  ["A command failed. Retrying on another machine.", "A command failed. Retrying on another machine."],
])("the task status and history show the same localized run line for %s", async (line, expected) => {
  const { source, task, run } = scene();
  run.line = line;
  const view = await openApp(`#/items/${task.id}`, { source });
  const activity = within(await view.findByRole("region", { name: W.runs }));
  expect(activity.getByRole("status").textContent).toContain(expected);
  expect(view.getByTestId("item-history").textContent).toContain(expected);
});

test("a task follows its latest run, catches a change during the read and resumes on resync and reconnect", async () => {
  const { source, task, run } = scene();
  let socket: ChangeHandlers | undefined;
  vi.spyOn(source, "changes").mockImplementation((since, handlers) => {
    socket = handlers;
    if (!since) queueMicrotask(() => handlers.message({ cursor: "a", events: [] }));
    return { close() {} };
  });
  const first = deferredBatch();
  const cursors: number[] = [];
  const answers = [first.promise, batch(text(11, "checked")), batch(text(13, "resumed")), batch(text(15, "reconnected"))];
  vi.spyOn(source, "runActivity").mockImplementation(async (id, after) => {
    expect(id).toBe(run.run);
    cursors.push(after);
    return answers.shift() ?? batch();
  });
  const view = await openApp(`#/items/${task.id}`, { source });
  await waitFor(() => expect(socket).toBeDefined());
  const region = within(view.getByRole("region", { name: W.runs }));
  expect(region.getByRole("status").textContent).toContain(run.line);
  const event: ChangeEvent = { source: "goals", kind: "run", id: run.run, at };
  await act(async () => {
    socket?.message({ cursor: "b", events: [event, event] });
    first.resolve(batch(text(10, "draft")));
  });
  await region.findByText("checked");
  expect(region.queryByText("draft")).toBeNull();
  await act(async () => {
    socket?.message({ cursor: "c", events: [{ ...event, id: "other" }, { ...event, kind: "task" }] });
    await settle();
  });
  expect(cursors).toEqual([0, 10]);
  await act(async () => socket?.message({ cursor: "d", resync: true }));
  await region.findByText("resumed");
  await act(async () => socket?.closed(false));
  await waitFor(() => expect(source.changes).toHaveBeenCalledTimes(2), { timeout: 2500 });
  await act(async () => socket?.message({ cursor: "e", events: [] }));
  await region.findByText("reconnected");
  expect(cursors).toEqual([0, 10, 11, 13]);
});

test("a new attempt announced while the task is open replaces the shown run and reads it from the start", async () => {
  const { source, task, run } = scene();
  let socket: ChangeHandlers | undefined;
  vi.spyOn(source, "changes").mockImplementation((since, handlers) => {
    socket = handlers;
    if (!since) queueMicrotask(() => handlers.message({ cursor: "a", events: [] }));
    return { close() {} };
  });
  const reads: [string, number][] = [];
  vi.spyOn(source, "runActivity").mockImplementation(async (id, after) => {
    reads.push([id, after]);
    return id === run.run ? batch(text(5, "first attempt")) : batch(text(1, "next attempt"));
  });
  const view = await openApp(`#/items/${task.id}`, { source });
  await waitFor(() => expect(socket).toBeDefined());
  const region = within(view.getByRole("region", { name: W.runs }));
  await region.findByText("first attempt");
  const next = source.attemptQueuedElsewhere(task.id);
  await act(async () => socket?.message({ cursor: "b", events: [{ source: "goals", kind: "run", id: next.run, at }] }));
  await waitFor(() => expect(view.getByRole("region", { name: W.runs }).textContent).toContain("next attempt"));
  const shown = within(view.getByRole("region", { name: W.runs }));
  expect(shown.queryByText("first attempt")).toBeNull();
  expect(shown.getByRole("status").textContent).toContain(RUN_STATE_WORD.queued);
  expect(reads.filter(([id]) => id === next.run)).toEqual([[next.run, 0]]);
});

test("after a disconnect a replaced run's late successful end marks nothing on the run shown in its place", async () => {
  const { source, task, run } = scene();
  let socket: ChangeHandlers | undefined;
  vi.spyOn(source, "changes").mockImplementation((since, handlers) => {
    socket = handlers;
    if (!since) queueMicrotask(() => handlers.message({ cursor: "a", events: [] }));
    return { close() {} };
  });
  const late = deferredBatch(), reads: [string, number][] = [];
  vi.spyOn(source, "runActivity").mockImplementation(async (id, after) => {
    reads.push([id, after]);
    if (id !== run.run) return batch(text(1, "next attempt"));
    return after ? late.promise : batch(text(94, "before the cut"));
  });
  const view = await openApp(`#/items/${task.id}`, { source });
  await waitFor(() => expect(socket).toBeDefined());
  await view.findByText("before the cut");
  await act(async () => socket?.closed(false));
  await waitFor(() => expect(source.changes).toHaveBeenCalledTimes(2), { timeout: 2500 });
  await act(async () => socket?.message({ cursor: "b", events: [{ source: "goals", kind: "run", id: run.run, at }] }));
  await waitFor(() => expect(reads).toContainEqual([run.run, 94]));
  const next = source.attemptQueuedElsewhere(task.id);
  await act(async () => socket?.message({ cursor: "c", events: [{ source: "goals", kind: "run", id: next.run, at }] }));
  await view.findByText("next attempt");
  run.state = "accepted";
  await act(async () => {
    late.resolve(batch({ seq: 95, kind: "end", at, data: { pull_request: null, branch: null, files: ["late.md"], pictures: [], numbers: [] } }));
    await settle();
  });
  const shown = within(view.getByRole("region", { name: W.runs }));
  expect(shown.getByRole("status").textContent).toBe(RUN_STATE_WORD.queued);
  expect(shown.queryByText("late.md")).toBeNull();
  expect(reads.filter(([id]) => id === next.run)).toEqual([[next.run, 0]]);
});

test("run changes abort stale reads and drop previous text, missing and refused runs keep no old activity", async () => {
  const { task, run, source, store } = scene();
  const pending = deferredBatch();
  const reads = vi.spyOn(source, "runActivity").mockReturnValueOnce(pending.promise).mockResolvedValueOnce(batch(text(1, "new run")))
    .mockResolvedValueOnce({ kind: "missing", at }).mockResolvedValueOnce({ kind: "failed", denied: true, offline: false, at });
  const view = render(<WorkerActivity task={task} store={store} />);
  expect(view.queryByRole("button")).toBeNull();
  task.task.runs = [{ ...run, run: "second" }];
  view.rerender(<WorkerActivity task={task} store={store} />);
  await view.findByText("new run");
  expect(reads.mock.calls[0][2].aborted).toBe(true);
  expect(reads.mock.calls[1][1]).toBe(0);
  await act(async () => pending.resolve(batch(text(8, "old run"))));
  expect(view.queryByText("old run")).toBeNull();
  await act(async () => store.runsChanged());
  await view.findByText(W.notFound);
  expect(view.getByRole("status").textContent).toContain(run.line);
  expect(view.queryByRole("button")).toBeNull();
  expect(view.queryByText("new run")).toBeNull();
  await act(async () => store.runsChanged());
  await view.findByText(W.appTokenRefused);
  expect(store.denied).toBe(true);
  expect(view.queryByRole("button")).toBeNull();
});

test("a failed last read retries from the same cursor and a refusal clears the result", async () => {
  const { source, task, store } = scene();
  const reads = vi.spyOn(source, "runActivity").mockResolvedValueOnce(batch(text(4, "draft")))
    .mockResolvedValueOnce({ kind: "failed", offline: true, at }).mockResolvedValueOnce(batch(text(8, "complete")))
    .mockResolvedValueOnce({ kind: "failed", denied: true, offline: false, at });
  const view = render(<WorkerActivity task={task} store={store} />);
  await view.findByText("draft");
  await act(async () => store.runsChanged());
  await view.findByText(W.readFailed());
  await view.findByText("complete", {}, { timeout: 2500 });
  expect(reads.mock.calls.map(([, after]) => after)).toEqual([0, 4, 4]);
  await act(async () => store.runsChanged());
  await view.findByText(W.appTokenRefused);
  expect(view.queryByText("complete")).toBeNull();
});

test("empty runs show just progress and a single stop while running, and no controls when cancelled", async () => {
  const { source, task, run } = scene();
  const stop = vi.spyOn(source, "cancelRun");
  const view = await openApp(`#/items/${task.id}`, { source });
  const activity = view.getByRole("region", { name: W.runs });
  const region = within(activity);
  expect(await region.findAllByRole("button")).toHaveLength(1);
  expect(activity.querySelector("details, ul")).toBeNull();
  fireEvent.click(region.getByRole("button", { name: W.talkStop }));
  await waitFor(() => expect(region.queryByRole("button")).toBeNull());
  expect(stop).toHaveBeenCalledExactlyOnceWith(run.run);
  expect(region.getByRole("status").textContent).toContain(RUN_STATE_WORD.cancelled);
  expect(task.task.runs.filter((r) => r.state === "queued" || r.state === "running")).toEqual([]);
  expect(await source.cancelRun(run.run)).toMatchObject({ ok: false, status: 409 });
});

test("activity reads and stop use the app token, a fresh cursor request and the run's own URL", async () => {
  const requests: Request[] = [];
  const source = new HttpSource("web", { token: () => "fixture", fetch: async (url, init) => {
    const request = new Request(new URL(String(url), "https://example.org"), init);
    requests.push(request);
    if (request.method === "POST") return new Response(null, { status: 204 });
    if (requests.length === 2) return new Response(null, { status: 403 });
    return Response.json([text(12, "done")], { headers: { ETag: "sample" } });
  } });
  const signal = new AbortController().signal;
  expect(await source.runActivity("a/b", 10, signal)).toMatchObject({ kind: "data", data: [text(12, "done")] });
  expect(await source.runActivity("a/b", 10, signal)).toMatchObject({ kind: "failed", denied: true });
  const fixture = scene();
  const transport = vi.spyOn(fixture.source, "cancelRun").mockImplementation(source.cancelRun);
  fixture.run.run = "a/b";
  const view = render(<WorkerActivity store={fixture.store} task={fixture.task} />);
  fireEvent.click(await view.findByRole("button", { name: W.talkStop }));
  await waitFor(() => expect(transport).toHaveBeenCalledExactlyOnceWith("a/b"));
  expect(requests[2].body).toBeNull();
  expect(new URL(requests[2].url).searchParams.has("retry_silent")).toBe(false);
  expect(requests.map((r) => [r.method, r.url.replace("https://example.org", "")])).toEqual([
    ["GET", "/api/lina/runs/a%2Fb/activity?after=10"], ["GET", "/api/lina/runs/a%2Fb/activity?after=10"], ["POST", "/api/lina/runs/a%2Fb/cancel"],
  ]);
  for (const request of requests) {
    expect(request.headers.get("X-Lina-Token")).toBe("fixture");
    expect(request.headers.has("If-None-Match")).toBe(false);
  }
});

test("the engine's tools read as the chat's steps, while they run and in the record", () => {
  const { run } = scene();
  const step = (seq: number, id: string, name: string, phase: "start" | "end"): ActivityLine =>
    ({ seq, at, kind: "step", data: { id, name, phase, intent: null, failed: phase === "end" ? false : null } });
  const view = render(<ActivityDetails run={run} lines={[step(1, "a", "read", "end"), step(2, "b", "bash", "start"), step(3, "c", "Inspect", "start")]} />);
  const [now, record] = [...view.container.querySelectorAll(".act-list")].map((list) => [...list.querySelectorAll(".act-main")].map((row) => row.textContent));
  expect(now).toEqual([STEP_WORD.running_a_command, "Inspect"]);
  expect(record).toEqual([STEP_DONE_WORD.reading_a_file, STEP_DONE_WORD.running_a_command, "Inspect"]);
});

test("the last usage of each model as one total, sources and proof are visible with raw output folded and unsafe addresses inert", () => {
  const { run } = scene();
  const lines: ActivityLine[] = [
    { seq: 1, at, kind: "step", data: { id: "a", name: "Inspect", phase: "start", failed: null, intent: "Check totals" } },
    { seq: 2, at, kind: "usage", data: { model: "small", tokens: 20 } },
    { seq: 3, at, kind: "usage", data: { model: "small", tokens: 70 } },
    { seq: 7, at, kind: "usage", data: { model: "large", tokens: 30 } },
    { seq: 4, at, kind: "source", data: { title: "Source", address: "https://example.org/data", read_at: at } },
    { seq: 5, at, kind: "command", data: { command: "check", exit_code: 0, tail: ["last line"] } },
    { seq: 6, at, kind: "end", data: { branch: "topic", pull_request: "javascript:void(0)", files: ["result.txt"], pictures: ["proof.png"], numbers: [{ value: "11", source: "totals" }] } },
  ];
  const view = render(<ActivityDetails run={run} lines={lines} />);
  expect(view.getByRole("link").getAttribute("href")).toBe("https://example.org/data");
  expect(view.getByText("last line").closest("details")?.open).toBe(false);
  expect(view.getAllByText(/ 토큰$/).map((row) => row.textContent)).toEqual(["100 토큰"]);
  expect(view.container.innerHTML).not.toMatch(/small|large/);
  for (const value of ["topic", "result.txt", "proof.png", "totals"]) expect(view.getByText(value)).toBeTruthy();
});

test("the core's pull request reads as PR with its branch, never as its internal path", () => {
  const { run } = scene();
  const request = "/forge/pulls/0b9c1f4e-8f3a-4c2e-9d1b-7a6e5f4d3c2b";
  const end: ActivityLine = { seq: 1, at, kind: "end", data: { branch: "topic", pull_request: request, files: [], pictures: [], numbers: [] } };
  const view = render(<ActivityDetails run={run} lines={[end]} />);
  const row = view.getByText("PR").closest("li");
  expect(row?.textContent).toContain("topic");
  expect(view.container.textContent).not.toContain("/forge/pulls");
  expect(view.queryByRole("link")).toBeNull();
});

test("retries require an agent ID and say only that the agent was tried again, and no model that was used is named", () => {
  const { run } = scene();
  const agent = (seq: number, id: string, state: "start" | "failed"): ActivityLine => ({ seq, at, kind: "subagent", data: { id, agent: `editor ${id}`, model: `model ${id}`, state, tokens: 1 } });
  const lines: ActivityLine[] = [
    agent(1, "1", "start"), agent(2, "2", "start"), agent(3, "3", "start"),
    { seq: 4, at, kind: "retry", data: { id: "1", from: "model a", to: "model b", reason: "check_failed" } },
    { seq: 5, at, kind: "retry", data: { id: "1", from: "model b", to: "model c", reason: "unavailable" } },
    { seq: 6, at, kind: "retry", data: { id: "2", from: "model c", to: "model d", reason: "check_failed" } },
    { seq: 7, at, kind: "retry", data: { id: "3", from: "model b", to: "model d", reason: "low_confidence" } },
    { seq: 8, at, kind: "subagent", data: { id: "2", agent: "editor 2", state: "end", model: "requested-id", tokens: 34 } },
    agent(9, "3", "failed"),
  ];
  expect(activityBatch(lines, 0)).toBe(true);
  const retry = { from: "a", to: "b", reason: "unavailable" };
  for (const data of [retry, { ...retry, id: 1 }, { ...retry, id: "1", reason: "timeout" }]) {
    expect(activityBatch([{ seq: 1, at, kind: "retry", data }], 0)).toBe(false);
  }
  const view = render(<ActivityDetails run={run} lines={lines} />);
  expect([...view.container.querySelectorAll(".act-retry")].map((line) => line.textContent)).toEqual(
    ["editor 1", "editor 1", "editor 2", "editor 3"].map((name) => `${A.retry} ${name}`));
  expect([...view.container.querySelectorAll(".act-row")].map((row) => [".act-main", ".act-sub", ".act-side"].map((part) => row.querySelector(part)?.textContent))).toEqual(
    [["editor 1", "진행 중", "1 토큰"], ["editor 2", "완료", "34 토큰"], ["editor 3", "실패", "1 토큰"]]);
  expect(view.container.innerHTML).not.toMatch(/model|requested-id/);
});

test("activity corners use shared radius tokens", () => {
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(css);
  for (const rule of sheet.cssRules) {
    if (!(rule instanceof CSSStyleRule)) continue;
    for (const property of Array.from(rule.style).filter((name) => name.endsWith("radius"))) {
      expect(rule.style.getPropertyValue(property)).toMatch(/^var\(--r-(row|ctl|box|bubble)\)$/);
    }
  }
});
