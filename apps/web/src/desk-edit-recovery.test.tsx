import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { h, render as draw } from "preact";
import { expect, test, vi } from "vitest";
import { SyntheticVersions } from "./data/synthetic-desk-versions";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";
import { App } from "./app";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { clearFileEdits, hasUnsavedEdit, VersionPanel } from "./screens/desk-versions";
import { openApp } from "./test/helpers";

const take = { repo: "studio", path: "notes/mix/take-1.txt" }, address = "#/desk/studio/notes/mix/take-1.txt";
const button = (name: string) => ({ name, exact: true });
const go = (to: string) => act(async () => { navigate(to); });
const head = async (source: SyntheticSource) => {
  const history = await source.deskVersions!.history(take);
  if (history.kind !== "data") throw new Error("no history");
  return history.data.versions;
};

async function editing(wide: boolean) {
  const source = new SyntheticSource({ deskVersions: true }), save = vi.spyOn(source.deskVersions!, "save");
  const app = await openApp(address, { source, wide }), file = async () => within(await app.findByTestId("screen-file"));
  fireEvent.click(await (await file()).findByRole("button", button("편집")));
  fireEvent.input(await (await file()).findByLabelText("텍스트 편집"), { target: { value: "my own line" } });
  const visitGoal = async () => {
    await go("#/goals/G1");
    await waitFor(() => expect(app.queryByTestId("screen-file")).toBeNull());
  };
  return { source, save, app, file, visitGoal };
}

test.each([["desktop", true], ["phone", false]])("an unsaved edit survives a visit to a goal at %s width, saves once, and a cancel writes nothing", async (_, wide) => {
  const { source, save, app, file, visitGoal } = await editing(wide);
  await visitGoal();
  await go(address);
  const back = await file();
  expect((await back.findByLabelText<HTMLTextAreaElement>("텍스트 편집")).value).toBe("my own line");
  expect(back.queryByText("새 버전 있음")).toBeNull();
  fireEvent.click(back.getByRole("button", button("취소")));
  await visitGoal();
  await go(address);
  fireEvent.click(await (await file()).findByRole("button", button("편집")));
  const again = await (await file()).findByLabelText<HTMLTextAreaElement>("텍스트 편집");
  expect(again.value).toContain("drums +1 dB");
  expect(save).not.toHaveBeenCalled();
  fireEvent.input(again, { target: { value: "saved line" } });
  fireEvent.click((await file()).getByRole("button", button("저장")));
  await app.findByRole("button", button("v4 현재"));
  expect(save).toHaveBeenCalledOnce();
  expect(await head(source)).toHaveLength(4);
  await visitGoal();
  await go(address);
  await (await file()).findByRole("button", button("편집"));
  expect((await file()).queryByLabelText("텍스트 편집")).toBeNull();
});

test("a file changed while the edit was away shows both texts and is written only when the reader says so", async () => {
  const { source, save, file, visitGoal } = await editing(true);
  await visitGoal();
  const [{ commit }] = await head(source);
  await source.deskVersions!.save(take, new Blob(["their line"]), { kind: "edit", etag: commit });
  save.mockClear();
  await go(address);
  const back = await file();
  await back.findByText("새 버전 있음");
  await back.findByText("their line");
  expect(back.getByLabelText<HTMLTextAreaElement>("내 초안").value).toBe("my own line");
  expect(save).not.toHaveBeenCalled();
  fireEvent.click(back.getByRole("button", button("최신 버전 위에 저장")));
  await waitFor(async () => expect(await head(source)).toHaveLength(5));
});

test("the version being compared is still compared after a visit to a goal", async () => {
  const source = new SyntheticSource({ deskVersions: true });
  const app = await openApp(address, { source }), file = async () => within(await app.findByTestId("screen-file"));
  fireEvent.click(await (await file()).findByRole("button", button("v1")));
  await (await file()).findByTestId("version-diff");
  await go("#/goals/G1");
  await waitFor(() => expect(app.queryByTestId("screen-file")).toBeNull());
  await go(address);
  await (await file()).findByTestId("version-diff");
  expect((await file()).getByRole("button", button("v1")).getAttribute("aria-pressed")).toBe("true");
});

test("closing the page warns only while an unsaved edit would be lost", async () => {
  const { file, visitGoal } = await editing(true);
  const warned = () => !window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
  expect(warned()).toBe(true);
  await visitGoal();
  expect(warned()).toBe(true);
  await go(address);
  fireEvent.click(await (await file()).findByRole("button", button("취소")));
  expect(warned()).toBe(false);
});

test("another sign-in never sees the edit, not even from an answer that arrives after access ended", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, opened = await source.deskFile(take.repo, take.path);
  if (!opened.ok || !opened.etag) throw new Error("no file");
  const panel = () => render(<VersionPanel {...take} file={opened} etag={opened.etag!} source={source} api={api} onChanged={vi.fn()} />);
  let answer: (value: Awaited<ReturnType<typeof api.save>>) => void = () => {};
  vi.spyOn(api, "save").mockReturnValue(new Promise((resolve) => { answer = resolve; }));
  const first = panel();
  fireEvent.click(first.getByRole("button", button("편집")));
  fireEvent.input(await first.findByLabelText("텍스트 편집"), { target: { value: "private line" } });
  fireEvent.click(first.getByRole("button", button("저장")));
  clearFileEdits(source);
  cleanup();
  await act(async () => { answer({ ok: false, status: 412, detail: null }); });
  const next = panel();
  await next.findByRole("button", button("편집"));
  expect(next.queryByDisplayValue("private line")).toBeNull();
});

test("the app drops an unsaved edit when the sign-in ends", async () => {
  const synthetic = new SyntheticSource({ deskVersions: true }), opened = await synthetic.deskFile(take.repo, take.path);
  if (!opened.ok || !opened.etag) throw new Error("no file");
  const source = new HttpSource("web", { fetch: async () => new Response(null, { status: 401 }), token: () => null });
  const panel = render(<VersionPanel {...take} file={opened} etag={opened.etag} source={source} api={synthetic.deskVersions!} onChanged={vi.fn()} />);
  fireEvent.click(panel.getByRole("button", button("편집")));
  fireEvent.input(await panel.findByLabelText("텍스트 편집"), { target: { value: "private line" } });
  cleanup();
  expect(hasUnsavedEdit(source)).toBe(true);
  const ended = render(<App store={new Store(source)} />);
  await ended.findByTestId("token-entry");
  expect(hasUnsavedEdit(source)).toBe(false);
});

test("the editor numbers every line and counts the lines and bytes that a save would write", async () => {
  const { save, file } = await editing(true), panel = await file(), field = panel.getByLabelText<HTMLTextAreaElement>("텍스트 편집");
  const numbered = () => [...field.parentElement!.querySelectorAll("li")].map((line) => line.textContent);
  expect(numbered()).toEqual(["my own line"]);
  fireEvent.input(field, { target: { value: "가\n\nb\n" } });
  expect(numbered()).toEqual(["가", "", "b", ""]);
  expect(panel.getByTestId("draft-size").textContent).toBe("UTF-8 · 4줄 · 7 B");
  fireEvent.click(panel.getByRole("button", button("저장")));
  await waitFor(() => expect(save).toHaveBeenCalledOnce());
  expect((save.mock.calls[0][1] as Blob).size).toBe(7);
});

test.each([["desktop", true, 0], ["phone", false, 0], ["desktop", true, 412], ["desktop", true, 500]] as const)("a save under way holds the edit after a return, and its answer reaches the screen (%s, %s, refused with %i)", async (_, wide, status) => {
  const { source, save, app, file, visitGoal } = await editing(wide), real = save.getMockImplementation() ?? SyntheticVersions.prototype.save.bind(source.deskVersions), [{ commit }] = await head(source);
  let answer = () => {};
  const asked = new Promise<void>((done) => { answer = done; });
  save.mockImplementationOnce(async (...args) => { await asked; return status ? { ok: false, status, detail: null } : real(...args); });
  fireEvent.click((await file()).getByRole("button", button("저장")));
  await visitGoal();
  if (status === 412) await real(take, new Blob(["their line"]), { kind: "edit", etag: commit });
  await go(address);
  const field = await (await file()).findByRole("textbox") as HTMLTextAreaElement;
  await waitFor(() => expect(field.disabled).toBe(true));
  await act(async () => answer());
  const panel = await file();
  if (status === 0) {
    await app.findByRole("button", button("v4 현재"));
    expect((await file()).queryByRole("textbox")).toBeNull();
    await (await file()).findAllByText("my own line");
  } else if (status === 412) {
    await panel.findByText("their line");
    expect(panel.getByLabelText<HTMLTextAreaElement>("내 초안").value).toBe("my own line");
  } else {
    await panel.findByText("저장하지 못함", { exact: false });
    expect(panel.getByLabelText<HTMLTextAreaElement>("텍스트 편집").value).toBe("my own line");
    fireEvent.click(panel.getByRole("button", button("저장")));
    await app.findByRole("button", button("v4 현재"));
  }
  expect(hasUnsavedEdit(source)).toBe(status === 412);
});

test("an Edit press whose text arrives after a visit does not undo what was typed since", async () => {
  const source = new SyntheticSource({ deskVersions: true }), opened = await source.deskFile(take.repo, take.path);
  if (!opened.ok || !opened.etag || opened.kind !== "bytes") throw new Error("no file");
  let late = () => {};
  const slow = Object.assign(new Blob(["slow"]), { arrayBuffer: () => new Promise<ArrayBuffer>((done) => { late = () => done(new TextEncoder().encode("slow").buffer as ArrayBuffer); }) });
  const show = (blob: Blob) => render(<VersionPanel {...take} file={{ ...opened, blob }} etag={opened.etag!} source={source} api={source.deskVersions!} onChanged={vi.fn()} />);
  fireEvent.click(show(slow).getByRole("button", button("편집")));
  await waitFor(() => expect(late.length).toBe(0));
  await act(async () => cleanup());
  const panel = show(opened.blob);
  fireEvent.click(panel.getByRole("button", button("편집")));
  fireEvent.input(await panel.findByLabelText("텍스트 편집"), { target: { value: "typed later" } });
  await act(async () => late());
  expect(hasUnsavedEdit(source)).toBe(true);
  await act(async () => cleanup());
  expect(((await show(opened.blob).findByLabelText("텍스트 편집")) as HTMLTextAreaElement).value).toBe("typed later");
});

test.each([["CRLF", "\r\n"], ["CR", "\r"]])("a text with %s line ends is unchanged once the typing is undone", async (_, end) => {
  const source = new SyntheticSource({ deskVersions: true }), opened = await source.deskFile(take.repo, take.path);
  if (!opened.ok || !opened.etag || opened.kind !== "bytes") throw new Error("no file");
  const panel = render(<VersionPanel {...take} file={{ ...opened, blob: new Blob([`a${end}b${end}`]) }} etag={opened.etag} source={source} api={source.deskVersions!} onChanged={vi.fn()} />);
  fireEvent.click(panel.getByRole("button", button("편집")));
  const field = await panel.findByLabelText("텍스트 편집");
  fireEvent.input(field, { target: { value: "a\nb\nc" } });
  expect(hasUnsavedEdit(source)).toBe(true);
  fireEvent.input(field, { target: { value: "a\nb\n" } });
  expect(hasUnsavedEdit(source)).toBe(false);
  expect((panel.getByRole("button", button("저장")) as HTMLButtonElement).disabled).toBe(true);
});

/** One text file with an edit in it, drawn by a panel of its own. */
async function edited(source: SyntheticSource, value: string) {
  const opened = await source.deskFile(take.repo, take.path);
  if (!opened.ok || !opened.etag || opened.kind !== "bytes") throw new Error("no file");
  const props = { ...take, file: opened, etag: opened.etag, source, api: source.deskVersions!, onChanged: vi.fn() };
  const panel = render(<VersionPanel {...props} />);
  fireEvent.click(panel.getByRole("button", button("편집")));
  fireEvent.input(await panel.findByLabelText("텍스트 편집"), { target: { value } });
  return { props, opened, panel };
}

test("an answer that lands before the returned editor has settled still closes it", async () => {
  const source = new SyntheticSource({ deskVersions: true }), { props, panel } = await edited(source, "saved line");
  let answer = () => {};
  vi.spyOn(source.deskVersions!, "save").mockImplementationOnce(() => new Promise((done) => { answer = () => done({ ok: true, data: { commit: "new" } }); }));
  fireEvent.click(panel.getByRole("button", button("저장")));
  await act(async () => cleanup());
  // Drawn without act, which would run the late effects at once.
  const root = document.body.appendChild(document.createElement("div"));
  try {
    draw(h(VersionPanel, props), root);
    expect(within(root).getByRole("textbox")).toBeTruthy();
    answer();
    await waitFor(() => expect(within(root).queryByRole("textbox")).toBeNull());
  } finally {
    draw(null, root);
    root.remove();
  }
});

test("a conflict found by the panel that was left shows in the one that is open", async () => {
  const source = new SyntheticSource({ deskVersions: true }), { props, opened, panel } = await edited(source, "my own line");
  let first = () => {}, second = () => {};
  vi.spyOn(source.deskVersions!, "save").mockResolvedValueOnce({ ok: false, status: 412, detail: null });
  // Its text is there at once, so the panel that was left ends its read before the open one does.
  const text = async () => new TextEncoder().encode("their line").buffer as ArrayBuffer, theirs = Object.assign(new Blob(["their line"]), { arrayBuffer: text });
  const read = vi.spyOn(source, "deskFile").mockImplementationOnce(() => new Promise((done) => { first = () => done({ ...opened, blob: theirs, etag: "newer" }); }));
  fireEvent.click(panel.getByRole("button", button("저장")));
  await waitFor(() => expect(read).toHaveBeenCalledOnce());
  await act(async () => cleanup());
  const slow = Object.assign(new Blob(["their line"]), { arrayBuffer: () => new Promise<ArrayBuffer>((done) => { second = () => done(text()); }) });
  const back = render(<VersionPanel {...props} file={{ ...opened, blob: slow }} etag="newer" />);
  await act(async () => first());
  await act(async () => second());
  await back.findByText("their line");
  expect((back.getByLabelText("내 초안") as HTMLTextAreaElement).value).toBe("my own line");
});
