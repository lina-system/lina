import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { DeskTree } from "../../client/src/api/client";
import type { DeskFile } from "../../client/src/data/source";
import { FILE_WORDS, REPORT_WORD, VIEW_WORD, W } from "../../client/src/words";
import { SyntheticVersions } from "./data/synthetic-desk-versions";
import { SyntheticSource } from "./data/synthetic-source";
import { readingMinutes } from "./report/reading";
import { navigate } from "./router";
import { openApp } from "./test/helpers";

beforeEach(() => vi.stubGlobal("IntersectionObserver", class { observe() {} disconnect() {} }));
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const picture = (name: string): DeskFile => ({ ok: true, kind: "large", size: 2048, url: `/pictures/${name}` });

function scene(answers: Record<string, () => DeskFile> = {}) {
  const source = new SyntheticSource({ cards: true });
  const todo = source.scene.rows.find((item) => item.id === "c-ask-1"), task = source.scene.rows.find((item) => item.id === "k-204");
  if (todo?.kind !== "todo" || task?.kind !== "task") throw new Error("missing work");
  todo.task_id = task.id;
  const run = task.task.runs[0];
  run.artifacts = ["one.png", "note.md", "two.png", "three.png"];
  vi.spyOn(source, "runFile").mockImplementation(async (_run, name) => answers[name]?.() ?? picture(name));
  return { source, at: (name: string) => `#/talk/ag-1/runs/${run.run}/${name}` };
}

test("the arrow keys and thumbnails step between a run's pictures, and Escape gives the focus back to the row that opened them", async () => {
  const { source, at } = scene();
  const view = await openApp("#/talk/ag-1/items/c-ask-1", { source, wide: false });
  const row = within(await view.findByTestId("item-results")).getByRole("link", { name: "one.png" });
  row.focus();
  row.click();
  await view.findByRole("img", { name: "one.png" });
  expect(view.getByText(REPORT_WORD.imageCount(1, 3))).toBeTruthy();
  fireEvent.keyDown(window, { key: "ArrowLeft" });
  expect(window.location.hash).toBe(at("one.png"));
  fireEvent.keyDown(window, { key: "ArrowRight" });
  await view.findByRole("img", { name: "two.png" });
  view.getByRole("button", { name: "three.png" }).click();
  await view.findByRole("img", { name: "three.png" });
  expect((view.getByRole("button", { name: REPORT_WORD.imageNext }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.keyDown(window, { key: "Escape" });
  await view.findByTestId("item-results");
  await waitFor(() => expect(document.activeElement?.textContent).toContain("one.png"));
});

test("a picture's way to its Desk file shows the current file, not a compare left open there", async () => {
  const { source, at } = scene(), file = { repo: "inbox", path: "G9/one.png" }, run = at("").split("/").at(-2)!;
  const versions = new SyntheticVersions({ "inbox/G9/one.png": ["delivered", "newer"] }, () => 1_766_000_000), commit = versions.first(file.repo, file.path)!.commit;
  Object.assign(source, { deskVersions: versions });
  const read = source.read.bind(source);
  source.read = (async (name, id) => {
    const got = await read(name, id);
    if (name !== "desk" || got.kind !== "data") return got;
    const tree = structuredClone(got.data) as DeskTree;
    tree.inbox.entries.push({ ...tree.inbox.entries.find((entry) => entry.kind === "file")!, path: file.path });
    return { ...got, data: tree };
  }) as SyntheticSource["read"];
  source.deskFile = async () => ({ ...picture("one.png"), etag: '"2"' });
  source.deskLookup = async () => ({ kind: "data", at: 1, data: { ...file, goals: ["G9"], tasks: [], runs: [run], artifacts: [{ ...file, goal: "G9", task: "k-204", run, kind: "final", commit }] } });
  const view = await openApp("#/desk/inbox/G9/one.png", { source });
  fireEvent.click(await view.findByRole("button", { name: "v1" }));
  await waitFor(() => expect(view.getByRole("button", { name: "v1" }).getAttribute("aria-pressed")).toBe("true"));
  act(() => navigate(at("one.png")));
  const link = await view.findByTestId("file-open-desk");
  await act(async () => { fireEvent.click(link); });
  await waitFor(() => expect(view.getByRole("button", { name: "v2 현재" }).getAttribute("aria-pressed")).toBe("true"));
  expect(view.getByRole("button", { name: "v1" }).getAttribute("aria-pressed")).toBe("false");
});

test("a picture whose file is gone names the file, reads it again on request and leads to the picture before it", async () => {
  let gone = true;
  const { source, at } = scene({ "three.png": () => (gone ? { ok: false, status: 404 } : picture("three.png")) });
  const view = await openApp(at("three.png"), { source, wide: false });
  const lost = within(await view.findByRole("alert"));
  expect(lost.getByText(REPORT_WORD.imageMissing)).toBeTruthy();
  expect(lost.getByText("three.png")).toBeTruthy();
  gone = false;
  lost.getByRole("button", { name: W.retry }).click();
  await view.findByRole("img", { name: "three.png" });
  gone = true;
  cleanup();
  // A run is known by its item: a visit that starts at the picture's address alone cannot name the run's other pictures.
  const again = await openApp("#/talk/ag-1/items/c-ask-1", { source, wide: false });
  within(await again.findByTestId("item-results")).getByRole("link", { name: "three.png" }).click();
  within(await again.findByRole("alert")).getByRole("button", { name: REPORT_WORD.imageSeePrev }).click();
  await again.findByRole("img", { name: "two.png" });
});

test.each([
  ["offline", 0, W.offline, true],
  ["a core error", 500, REPORT_WORD.imageFailed, true],
  ["access denied", 403, VIEW_WORD.noAccess, false],
] as const)("a picture that cannot be read says why: %s", async (_case, status, word, again) => {
  const { source, at } = scene({ "one.png": () => ({ ok: false, status }) });
  const view = await openApp(at("one.png"), { source, wide: false });
  const screen = within(await view.findByTestId("screen-file")), lost = within(await screen.findByRole("alert"));
  expect(lost.getByText(word)).toBeTruthy();
  expect(lost.queryAllByRole("button", { name: W.retry })).toHaveLength(again ? 1 : 0);
  expect(screen.queryByRole("img", { name: "one.png" })).toBeNull();
});

test("once the connection is back, the next picture is read again and not shown as lost", async () => {
  let down = false;
  const read = (name: string) => (): DeskFile => (down ? { ok: false, status: 0 } : picture(name));
  const { source } = scene({ "one.png": read("one.png"), "two.png": read("two.png"), "three.png": read("three.png") });
  vi.stubGlobal("IntersectionObserver", class {
    constructor(private readonly seen: IntersectionObserverCallback) {}
    observe() { this.seen([{ isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver); }
    disconnect() {}
  });
  const view = await openApp("#/talk/ag-1/items/c-ask-1", { source, wide: false });
  const row = await within(await view.findByTestId("item-results")).findByRole("link", { name: "one.png" });
  vi.mocked(source.runFile).mockClear();
  down = true;
  row.click();
  const lost = within(await view.findByRole("alert"));
  await waitFor(() => expect(vi.mocked(source.runFile).mock.calls.some(([, name]) => name === "two.png")).toBe(true));
  down = false;
  lost.getByRole("button", { name: W.retry }).click();
  await view.findByRole("img", { name: "one.png" });
  view.getByRole("button", { name: REPORT_WORD.imageNext }).click();
  await view.findByRole("img", { name: "two.png" });
});

test("a swipe on the thumbnails scrolls them and does not step, and one on the picture steps", async () => {
  const { source, at } = scene(), view = await openApp("#/talk/ag-1/items/c-ask-1", { source, wide: false });
  within(await view.findByTestId("item-results")).getByRole("link", { name: "one.png" }).click();
  const swipe = (on: Element) => {
    fireEvent.touchStart(on, { touches: [{ clientX: 300, clientY: 10 }] });
    fireEvent.touchEnd(on, { changedTouches: [{ clientX: 60, clientY: 10 }] });
  };
  const image = await view.findByRole("img", { name: "one.png" });
  swipe(view.getByRole("button", { name: "two.png" }));
  expect(window.location.hash).toBe(at("one.png"));
  swipe(image);
  await waitFor(() => expect(window.location.hash).toBe(at("two.png")));
});

test("in a window a picture's one bar holds its name, size, download and Close, and a lost one offers no download", async () => {
  const { source, at } = scene({ "two.png": () => ({ ok: false, status: 404 }) });
  const bar = async (name: string) => {
    const view = await openApp(at(name).replace("/talk/ag-1", ""), { source, wide: true }), heading = await view.findByRole("heading", { level: 1, name });
    return within(heading.closest("header")!);
  };
  const shown = await bar("one.png");
  expect(await shown.findByText("2.0 KB · PNG")).toBeTruthy();
  expect((shown.getByRole("button", { name: FILE_WORDS.download }) as HTMLButtonElement).disabled).toBe(false);
  shown.getByTestId("frame-close");
  cleanup();
  const lost = await bar("two.png");
  expect(await lost.findByText(W.notFound)).toBeTruthy();
  expect((lost.getByRole("button", { name: FILE_WORDS.download }) as HTMLButtonElement).disabled).toBe(true);
});

test("the reading time counts the words a report shows, not a diagram's source or a link's address", () => {
  const minute = "가".repeat(500);
  expect(readingMinutes("")).toBe(1);
  expect(readingMinutes(minute)).toBe(1);
  expect(readingMinutes(`${minute}\n\n${minute}나`)).toBe(3);
  expect(readingMinutes(`${minute}\n\n\`\`\`mermaid\n${minute}\n\`\`\``)).toBe(1);
  expect(readingMinutes(`${"가".repeat(490)} [안내](https://example.invalid/${"a".repeat(600)})`)).toBe(1);
});
