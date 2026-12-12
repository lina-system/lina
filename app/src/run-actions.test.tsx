import { act, cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { TaskItem } from "./api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";
import { CODE_WORD, W } from "./words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

const task = (source: SyntheticSource, id: string) => source.scene.rows.find((r): r is TaskItem => r.kind === "task" && r.id === id)!;

describe("a run's branch on the person's Mac (lina#600)", () => {
  test("the card shows the branch and its last pushed commit and copies the core's command as it is", async () => {
    const written: string[] = [];
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText: (text: string) => { written.push(text); return Promise.resolve(); } } });
    const source = new SyntheticSource({});
    const branch = task(source, "k-102").task.runs[0].branch!;
    const view = await openApp("#/items/k-102", { source });
    await waitFor(() => view.getByTestId("run-branch"));
    expect([view.getByTestId("branch-name").textContent, view.getByTestId("branch-repository").textContent, view.getByTestId("branch-head").textContent])
      .toEqual([branch.name, branch.repository, W.branchHead(branch.head!.slice(0, 7))]);
    expect(view.getByTestId("branch-command").textContent).toBe(branch.open_command);
    fireEvent.click(view.getByTestId("branch-copy"));
    await waitFor(() => expect(written).toEqual([branch.open_command]));
    expect(view.getByTestId("branch-copy").textContent).toBe(CODE_WORD.copied);
    expect(view.getByTestId("branch-move").textContent).toBe(W.takeOver);
  });

  test("a repository that cannot be shown offers nothing to copy, and a task with no branch draws no box at all", async () => {
    const source = new SyntheticSource({});
    const run = task(source, "k-102").task.runs[0];
    run.branch = { ...run.branch!, repository: null, open_command: null };
    const view = await openApp("#/items/k-102", { source });
    await waitFor(() => view.getByTestId("run-branch"));
    expect(["branch-repository", "branch-command", "branch-copy"].map((id) => view.queryByTestId(id))).toEqual([null, null, null]);
    view.unmount();


    const plain = await openApp("#/items/k-103", { source: new SyntheticSource({}) });
    await waitFor(() => plain.getByTestId("item-history"));
    expect(plain.queryByTestId("run-branch")).toBeNull();
    expect(plain.getByTestId("screen-item").querySelector(".box:empty")).toBeNull();
  });

  test("taking the branch over gives the person a branch of their own to start, and handing it back queues a run on it", async () => {
    const written: string[] = [];
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText: (text: string) => { written.push(text); return Promise.resolve(); } } });
    const source = new SyntheticSource({});
    const head = task(source, "k-102").task.runs[0].branch!.head!;
    const view = await openApp("#/items/k-102", { source });
    await waitFor(() => view.getByTestId("branch-move"));
    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.getByTestId("branch-yours").textContent).toBe(W.branchYours));
    const mine = task(source, "k-102").task.owner_branch!;
    expect([task(source, "k-102").task.runs[0].state, view.getByTestId("branch-name").textContent, view.getByTestId("branch-head").textContent])
      .toEqual(["cancelled", mine.name, W.branchHead(head.slice(0, 7))]);
    expect([view.queryByTestId("branch-copy"), view.getByTestId("branch-start-command").textContent]).toEqual([null, mine.start_command]);
    fireEvent.click(view.getByTestId("branch-start-copy"));
    await waitFor(() => expect(written).toEqual([mine.start_command]));
    expect([view.getByTestId("branch-move").textContent, view.getByTestId("branch-hand-back-note").textContent]).toEqual([W.handBack, W.handBackAfterPush]);

    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.queryByTestId("branch-yours")).toBeNull());
    const runs = task(source, "k-102").task.runs;
    expect([runs.length, runs[1].state, runs[1].branch!.name, runs[0].branch!.name]).toEqual([2, "queued", mine.name, task(new SyntheticSource({}), "k-102").task.runs[0].branch!.name]);

    vi.spyOn(source, "moveBranch").mockResolvedValueOnce({ ok: false, status: 409, detail: "the branch cannot move now", code: "branch_not_held" });
    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe(W.errBranchNotHeld));
  });
});
