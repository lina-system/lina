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

    const taking = new SyntheticSource({});
    task(taking, "k-102").task.branch_holder = "taking";
    const held = await openApp("#/items/k-102", { source: taking });
    await waitFor(() => expect(held.getByTestId("branch-yours").textContent).toBe(W.branchTaking));
    expect(held.queryByTestId("branch-move")).toBeNull();
    held.unmount();

    const plain = await openApp("#/items/k-103", { source: new SyntheticSource({}) });
    await waitFor(() => plain.getByTestId("item-history"));
    expect(plain.queryByTestId("run-branch")).toBeNull();
    expect(plain.getByTestId("screen-item").querySelector(".box:empty")).toBeNull();
  });

  test("taking the branch over stops the run, handing it back queues one, and a refusal is shown in words", async () => {
    const source = new SyntheticSource({});
    const view = await openApp("#/items/k-102", { source });
    await waitFor(() => view.getByTestId("branch-move"));
    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.getByTestId("branch-yours").textContent).toBe(W.branchYours));
    expect([task(source, "k-102").task.branch_holder, task(source, "k-102").task.runs[0].state]).toEqual(["owner", "cancelled"]);
    expect(view.getByTestId("branch-move").textContent).toBe(W.handBack);

    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.queryByTestId("branch-yours")).toBeNull());
    const runs = task(source, "k-102").task.runs;
    expect([runs.length, runs[1].state, view.getByTestId("branch-head").textContent]).toEqual([2, "queued", W.branchHead(runs[0].branch!.head!.slice(0, 7))]);

    vi.spyOn(source, "moveBranch").mockResolvedValueOnce({ ok: false, status: 409, detail: "the branch cannot move now", code: "branch_not_held" });
    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe(W.errBranchNotHeld));
  });
});
