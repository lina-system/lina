import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function fileScene() {
  const source = new SyntheticSource({ manyFinished: true });
  const task = source.scene.rows.find((row) => row.id === "k-105");
  const sibling = source.scene.rows.find((row) => row.id === "k-106");
  const todo = source.scene.rows.find((row) => row.id === "G3-ask");
  if (task?.kind !== "task" || sibling?.kind !== "task" || todo?.kind !== "todo") throw new Error("missing task or to-do");
  task.since = 1;
  todo.conversation_id = null;
  const first = task.task.runs[0];
  task.task.runs = [
    { ...first, run: "earlier", state: "rejected", artifacts: ["folder/a #1.md"] },
    { ...first, run: "later", attempt: 2, artifacts: ["summary.txt", "folder/a #1.md"] },
  ];
  sibling.task.runs = [{ ...first, run: "other", artifacts: ["other.md"] }];
  return source;
}

for (const id of ["G3", "G3-ask"]) {
  test.each([true, false])("%s selects the exact run and nested file once in the detail panel", async (wide) => {
    const source = fileScene();
    const read = vi.spyOn(source, "runFile").mockImplementation(async (run) => {
      const blob = new Blob([`${run} document`]);
      return { ok: true, kind: "bytes", size: blob.size, blob };
    });
    const view = await openApp(`#/talk/ag-3/items/${id}`, { source, wide });
    const box = within(await view.findByTestId("item-results"));
    await box.findByRole("link", { name: "summary.txt" });
    expect(view.store.listed().some((row) => row.id === "k-105")).toBe(false);
    expect(Boolean(box.queryByRole("link", { name: "other.md" }))).toBe(id === "G3");
    expect(read).not.toHaveBeenCalled();
    const links = box.getAllByRole("link", { name: "folder/a #1.md" });
    expect(links.map((link) => link.getAttribute("href"))).toEqual(["#/runs/earlier/folder/a%20%231.md", "#/runs/later/folder/a%20%231.md"]);
    const passed = box.getAllByRole("group", { name: /검증 통과/ }).find((group) => group.textContent?.includes("summary.txt"));
    if (!passed) throw new Error("missing verified result");
    fireEvent.click(within(passed).getByRole("link", { name: "folder/a #1.md" }));
    await view.findByText("later document");
    expect(read).toHaveBeenCalledExactlyOnceWith("later", "folder/a #1.md");
    fireEvent.click(view.getByTestId("side-back"));
    const returned = within(await view.findByTestId("item-results"));
    const rejected = await returned.findByRole("group", { name: /검증 실패/ });
    fireEvent.click(within(rejected).getByRole("link", { name: "folder/a #1.md" }));
    await view.findByText("earlier document");
    expect(view.queryByText("later document")).toBeNull();
    expect(read).toHaveBeenCalledTimes(2);
    expect(read).toHaveBeenLastCalledWith("earlier", "folder/a #1.md");
  });
}

test("only indistinguishable files need their original attempt numbers", async () => {
  const source = fileScene();
  const task = source.scene.rows.find((row) => row.id === "k-105");
  if (task?.kind !== "task") throw new Error("missing task");
  const [first, last] = task.task.runs;
  task.task.runs = [
    first,
    { ...first, run: "different", attempt: 2, artifacts: ["other/a #1.md"] },
    { ...first, run: "repeat", attempt: 3 },
    { ...last, attempt: 4 },
  ];
  const view = await openApp("#/items/G3-ask", { source });
  const box = within(await view.findByTestId("item-results"));
  expect(box.getAllByRole("heading", { level: 3 }).map((heading) => heading.textContent)).toEqual([
    `${task.title} · 검증 실패 · 실행 1`,
    `${task.title} · 검증 실패`,
    `${task.title} · 검증 실패 · 실행 3`,
    `${task.title} · 검증 통과`,
  ]);
});

test("a to-do without a linked task does not inherit every file of its goal", async () => {
  const source = fileScene(), todo = source.scene.rows.find((row) => row.id === "G3-ask");
  if (!todo) throw new Error("missing to-do");
  todo.task_id = null;
  const view = await openApp("#/items/G3-ask", { source });
  await view.findByTestId("screen-item");
  expect(view.queryByTestId("item-results")).toBeNull();
});

test("losing access before selection does not open the file or fetch a Desk copy", async () => {
  const source = fileScene();
  const desk = vi.spyOn(source, "deskFile"), lookup = vi.spyOn(source, "deskLookup");
  const view = await openApp("#/items/G3-ask", { source });
  const link = await view.findByRole("link", { name: "summary.txt" });
  const read = vi.spyOn(source, "runFile").mockResolvedValue({ ok: false, status: 403 });
  fireEvent.click(link);
  await waitFor(() => expect(view.store.denied).toBe(true));
  expect(read).toHaveBeenCalledExactlyOnceWith("later", "summary.txt");
  expect(desk).not.toHaveBeenCalled();
  expect(lookup).not.toHaveBeenCalled();
});
