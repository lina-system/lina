import { act, cleanup, fireEvent, waitFor } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { TaskItem } from "../../client/src/api/client";
import { HAND_BACK_FOUND_MS, SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";
import { CODE_WORD, W } from "../../client/src/words";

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

  test("taking the branch over gives the person a branch of their own to start, and handing it back at their commit keeps it theirs until a run found it", async () => {
    const written: string[] = [];
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText: (text: string) => { written.push(text); return Promise.resolve(); } } });
    const source = new SyntheticSource({});
    const head = task(source, "k-102").task.runs[0].branch!.head!, pushed = "c0ffee".padEnd(40, "0");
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
    expect([view.getByTestId("branch-move").textContent, view.getByText(W.handBackCommit).tagName]).toEqual([W.handBack, "SPAN"]);

    const field = view.getByLabelText(W.handBackCommit) as HTMLTextAreaElement, button = view.getByTestId("branch-move") as HTMLButtonElement;
    for (const typed of ["", "main", pushed.slice(0, 39), pushed + "0", "g".repeat(40), pushed.toUpperCase()]) {
      fireEvent.input(field, { target: { value: typed } });
      expect(button.disabled).toBe(true);
    }
    fireEvent.input(field, { target: { value: ` ${pushed}\n` } });
    expect(button.disabled).toBe(false);
    const handBack = vi.spyOn(source, "handBack");
    fireEvent.click(button);
    await waitFor(() => expect(view.getByTestId("branch-yours").textContent).toBe(W.handingBack));
    expect([handBack.mock.calls, task(source, "k-102").task.branch_holder, view.queryByTestId("branch-move")]).toEqual([[["k-102", pushed]], "owner", null]);
    await waitFor(() => expect(view.queryByTestId("branch-yours")).toBeNull(), { timeout: HAND_BACK_FOUND_MS * 5 });
    const runs = task(source, "k-102").task.runs;
    expect([runs.length, runs[1].state, runs[1].branch!.name, runs[1].branch!.head, runs[0].branch!.name]).toEqual([2, "running", mine.name, pushed, task(new SyntheticSource({}), "k-102").task.runs[0].branch!.name]);

    vi.spyOn(source, "takeOver").mockResolvedValueOnce({ ok: false, status: 409, detail: "the branch cannot move now", code: "branch_not_held" });
    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe(W.errBranchNotHeld));
  });

  test("a commit origin may hold but no run reported is named beside where the person starts", async () => {
    const source = new SyntheticSource({});
    const row = task(source, "k-102"), unconfirmed = "abcdef1".padEnd(40, "2");
    Object.assign(row.task, { branch_holder: "owner", owner_branch: { name: "lina/k-102-2", start: row.task.runs[0].branch!.head, unconfirmed, start_command: "git fetch origin lina/k-102" } });
    row.task.runs[0].state = "cancelled";
    const view = await openApp("#/items/k-102", { source });
    await waitFor(() => view.getByTestId("branch-unconfirmed"));
    expect(view.getByTestId("branch-unconfirmed").textContent).toBe(W.branchUnconfirmed("abcdef1"));
  });
});

test("a 64 digit commit id handed back with Enter goes to the core whole, and Enter on a wrong one sends nothing", async () => {
  const source = new SyntheticSource({});
  const row = task(source, "k-102");
  Object.assign(row.task, { branch_holder: "owner", owner_branch: { name: "lina/k-102-2", start: row.task.runs[0].branch!.head, unconfirmed: null, start_command: "git fetch origin lina/k-102" } });
  row.task.runs[0].state = "cancelled";
  const handBack = vi.spyOn(source, "handBack");
  const view = await openApp("#/items/k-102", { source });
  const field = await waitFor(() => view.getByLabelText(W.handBackCommit) as HTMLTextAreaElement);
  fireEvent.input(field, { target: { value: "a".repeat(63) } });
  fireEvent.keyDown(field, { key: "Enter" });
  const long = "ab".repeat(32);
  fireEvent.input(field, { target: { value: "\n" + long + " " } });
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(handBack.mock.calls).toEqual([["k-102", long]]));
});

test("Enter during IME composition does not cancel the key or hand the branch back", async () => {
  const source = new SyntheticSource({});
  const row = task(source, "k-102");
  Object.assign(row.task, { branch_holder: "owner", owner_branch: { name: "lina/k-102-2", start: row.task.runs[0].branch!.head, unconfirmed: null, start_command: "git fetch origin lina/k-102" } });
  row.task.runs[0].state = "cancelled";
  const handBack = vi.spyOn(source, "handBack");
  const view = await openApp("#/items/k-102", { source });
  const field = await waitFor(() => view.getByLabelText(W.handBackCommit) as HTMLTextAreaElement);
  const commit = "c0ffee".padEnd(40, "0");
  fireEvent.input(field, { target: { value: commit } });

  const composing = new KeyboardEvent("keydown", { key: "Enter", cancelable: true, bubbles: true, isComposing: true });
  fireEvent(field, composing);
  expect(composing.defaultPrevented).toBe(false);
  expect(handBack).toHaveBeenCalledTimes(0);

  const ime229 = new KeyboardEvent("keydown", { key: "Enter", cancelable: true, bubbles: true, keyCode: 229 });
  fireEvent(field, ime229);
  expect(ime229.defaultPrevented).toBe(false);
  expect(handBack).toHaveBeenCalledTimes(0);

  const plain = new KeyboardEvent("keydown", { key: "Enter", cancelable: true, bubbles: true });
  fireEvent(field, plain);
  expect(plain.defaultPrevented).toBe(true);
  await waitFor(() => expect(handBack.mock.calls).toEqual([["k-102", commit]]));
});

describe("a running run's preview on its card (lina#601)", () => {
  const follows = (first: HTMLElement, then: HTMLElement) => Boolean(first.compareDocumentPosition(then) & Node.DOCUMENT_POSITION_FOLLOWING);

  function stubTab() {
    const tab = { opener: {} as unknown, location: { replace: vi.fn() }, close: vi.fn() };
    vi.stubGlobal("open", vi.fn((url?: string) => (url === "about:blank" ? tab : null)));
    return tab;
  }

  test("an offered run's card shows the preview after its branch and opens the address in a tab that cannot reach back", async () => {
    const tab = stubTab();
    const source = new SyntheticSource({});
    const run = task(source, "k-102").task.runs[0];
    const view = await openApp("#/items/k-102", { source });
    const preview = await waitFor(() => view.getByTestId("run-preview"));
    expect([follows(view.getByTestId("item-history"), view.getByTestId("run-branch")), follows(view.getByTestId("run-branch"), preview)]).toEqual([true, true]);
    fireEvent.click(view.getByTestId("preview-open"));
    await waitFor(() => expect(tab.location.replace).toHaveBeenCalledWith(`/preview/${run.run}/`));
    expect([tab.opener, view.queryByTestId("write-error")]).toEqual([null, null]);
  });

  test("a running task with no branch shows the preview alone, and a queued or stopped run shows none and no empty box", async () => {
    const running = await openApp("#/items/k-101", { source: new SyntheticSource({}) });
    await waitFor(() => running.getByTestId("run-preview"));
    expect(running.queryByTestId("run-branch")).toBeNull();
    running.unmount();

    for (const id of ["k-107", "k-103"]) {
      const view = await openApp(`#/items/${id}`, { source: new SyntheticSource({}) });
      // The list of offered previews has loaded, so an absent box is the card's choice, not a read still on its way.
      await waitFor(() => expect(view.store.get("previews")?.previews.length).toBeGreaterThan(0));
      expect([view.queryByTestId("run-preview"), view.getByTestId("screen-item").querySelector(".box:empty")]).toEqual([null, null]);
      view.unmount();
    }
  });

  test("taking the branch over ends the run, and its preview goes while the branch stays", async () => {
    const source = new SyntheticSource({});
    const view = await openApp("#/items/k-102", { source });
    await waitFor(() => view.getByTestId("run-preview"));
    fireEvent.click(view.getByTestId("branch-move"));
    await waitFor(() => expect(view.queryByTestId("run-preview")).toBeNull());
    expect([task(source, "k-102").task.runs[0].state, view.getByTestId("branch-yours").textContent]).toEqual(["cancelled", W.branchYours]);
  });
});
