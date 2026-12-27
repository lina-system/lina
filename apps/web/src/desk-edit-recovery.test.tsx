import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { h, render as draw } from "preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticVersions } from "./data/synthetic-desk-versions";
import { SyntheticSource } from "./data/synthetic-source";
import { reloadKeepingDrafts } from "./kept-drafts";
import { href, navigate } from "./router";
import { App } from "./app";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { TOKEN_KEY, writeToken } from "../../client/src/data/token";
import { W } from "../../client/src/words";
import { clearFileEdits, hasUnsavedEdit, VersionPanel } from "./screens/desk-versions";
import { openApp, openGate, openLink, settle, signedIn } from "./test/helpers";
import { SettingsEdits } from "./ui/settings-edits";

afterEach(async () => { await act(async () => cleanup()); localStorage.clear(); sessionStorage.clear(); });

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

test.each([
  ["desktop", true, "link", "최신 보기"], ["desktop", true, "button", "v3 현재"], ["phone", false, "link", "최신 보기"], ["phone", false, "button", "v3 현재"],
] as const)("asking a version's page for the current file ends its compare, on %s (wide: %s) by the %s", async (_, wide, role, name) => {
  const source = new SyntheticSource({ deskVersions: true });
  const app = await openApp(address, { source, wide });
  fireEvent.click(await app.findByRole("button", button("v1")));
  const opened = (await app.findByRole("link", button("v1 열기"))).getAttribute("href")!;
  await go(opened);
  await app.findByRole("link", button("최신 보기"));
  await go(address);
  await app.findByTestId("version-diff");
  await go(opened);
  const asked = await app.findByRole(role, button(name));
  await act(async () => { fireEvent.click(asked); });
  await app.findByRole("button", button("편집"));
  expect(window.location.hash).toBe(address);
  await waitFor(() => expect(app.getByRole("button", button("v3 현재")).getAttribute("aria-pressed")).toBe("true"));
  expect(app.queryByTestId("version-diff")).toBeNull();
});

test("asking a version's page for the current file keeps an unsaved edit", async () => {
  const { source, app } = await editing(true), first = (await head(source)).at(-1)!.commit;
  await go(`${address}?commit=${first}`);
  const asked = await app.findByRole("link", button("최신 보기"));
  await act(async () => { fireEvent.click(asked); });
  expect((await app.findByLabelText("텍스트 편집") as HTMLTextAreaElement).value).toBe("my own line");
});

test.each([[true, "v4 현재"], [false, "v1"]])("a restore still under way is answered after the reader asked for the current file (kept: %s)", async (kept, pressed) => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, restore = api.restore.bind(api);
  const app = await openApp(address, { source });
  let answer = () => {};
  vi.spyOn(api, "restore").mockImplementation((version, etag) => new Promise((resolve) => { answer = () => resolve(kept ? restore(version, etag) : { ok: false, status: 503, detail: null }); }));
  fireEvent.click(await app.findByRole("button", button("v1")));
  const opened = (await app.findByRole("link", button("v1 열기"))).getAttribute("href")!;
  fireEvent.click(app.container.querySelector(".file-actions .is-main")!);
  await go(opened);
  const asked = await app.findByRole("link", button("최신 보기"));
  await act(async () => { fireEvent.click(asked); });
  await app.findByTestId("version-diff");
  await act(async () => { answer(); });
  await waitFor(() => expect(app.getByRole("button", button(pressed)).getAttribute("aria-pressed")).toBe("true"));
  if (!kept) expect(app.getByRole("alert").textContent).toBe("저장하지 못함 · 다시 시도");
});

test("opening the current file in a new tab keeps the compare in this one", async () => {
  const source = new SyntheticSource({ deskVersions: true }), app = await openApp(address, { source });
  fireEvent.click(await app.findByRole("button", button("v1")));
  await go((await app.findByRole("link", button("v1 열기"))).getAttribute("href")!);
  const asked = await app.findByRole("link", button("최신 보기"));
  await act(async () => { fireEvent.click(asked, { metaKey: true }); });
  await go(address);
  await app.findByTestId("version-diff");
});

test("a delivered result's way to its Desk file shows the current file, not a compare left open there", async () => {
  const source = new SyntheticSource({ deskVersions: true }), file = { repo: "inbox", path: "G1/changes.md" };
  const history = await source.deskVersions!.history(file), lookup = await source.deskLookup(file.repo, file.path);
  if (history.kind !== "data" || lookup.kind !== "data") throw new Error("no history or lookup");
  const [{ run, ...delivered }] = lookup.data.artifacts, commit = history.data.versions[0].commit;
  source.deskLookup = async () => ({ ...lookup, data: { ...lookup.data, artifacts: [{ ...delivered, run, commit }] } });
  const app = await openApp("#/desk/inbox/G1/changes.md", { source });
  fireEvent.click(await app.findByRole("button", button("v1")));
  await app.findByTestId("version-diff");
  await go(href({ name: "result", run: run!, path: "changes.md" }));
  const asked = await app.findByTestId("file-open-desk");
  await act(async () => { fireEvent.click(asked); });
  await app.findByRole("button", button("편집"));
  await waitFor(() => expect(app.getByRole("button", button("v2 현재")).getAttribute("aria-pressed")).toBe("true"));
  expect(app.queryByTestId("version-diff")).toBeNull();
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

test("an edit left on another screen holds the reload for an update until it is cancelled", async () => {
  const { app, file, visitGoal } = await editing(true), edits = new SettingsEdits(app.store, { note() {} }, () => {});
  await visitGoal();
  expect(await reloadKeepingDrafts(app.store, null, edits)).toBe("unsaved");
  await go(address);
  fireEvent.click(await (await file()).findByRole("button", button("취소")));
  await visitGoal();
  // Nothing holds it any more; the test's browser only has no database to keep drafts in.
  vi.spyOn(console, "error").mockImplementationOnce(() => {});
  expect(await reloadKeepingDrafts(app.store, null, edits)).toBe("failed");
});

test("another sign-in never sees the edit, not even from an answer that arrives after access ended", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, opened = await source.deskFile(take.repo, take.path);
  if (!opened.ok || !opened.etag) throw new Error("no file");
  const panel = () => render(<VersionPanel {...take} file={opened} etag={opened.etag!} store={new Store(source)} api={api} onChanged={vi.fn()} />);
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
  const panel = render(<VersionPanel {...take} file={opened} etag={opened.etag} store={new Store(source)} api={synthetic.deskVersions!} onChanged={vi.fn()} />);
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
  const show = (blob: Blob) => render(<VersionPanel {...take} file={{ ...opened, blob }} etag={opened.etag!} store={new Store(source)} api={source.deskVersions!} onChanged={vi.fn()} />);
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
  const panel = render(<VersionPanel {...take} file={{ ...opened, blob: new Blob([`a${end}b${end}`]) }} etag={opened.etag} store={new Store(source)} api={source.deskVersions!} onChanged={vi.fn()} />);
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
  const props = { ...take, file: opened, etag: opened.etag, store: new Store(source), api: source.deskVersions!, onChanged: vi.fn() };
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

/** The app of someone who signed in with token-a, with an unsaved edit open. */
async function signedInEdit() {
  const core = new SyntheticSource({ deskVersions: true }), save = vi.spyOn(core.deskVersions!, "save"), restart = vi.fn();
  const source = Object.assign(signedIn(core), { deskVersions: core.deskVersions });
  const { store } = await openApp(address, { source, restart });
  fireEvent.click(await screen.findByRole("button", button("편집")));
  fireEvent.input(await screen.findByLabelText("텍스트 편집"), { target: { value: "my own line" } });
  return { source, store, save, restart, refuse: () => act(async () => store.credentialRefused()) };
}
const enter = async (token: string) => {
  fireEvent.input(await screen.findByLabelText(W.appToken), { target: { value: token } });
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: W.enter })); });
};
const otherWindow = (token: string) => act(async () => {
  writeToken(token);
  window.dispatchEvent(new StorageEvent("storage", { key: TOKEN_KEY, newValue: token }));
});
const signOut = async () => {
  await go("#/settings/devices");
  fireEvent.click(await screen.findByTestId("forget-device"));
  await screen.findByTestId("token-entry");
  await openLink(address);
};
const onlyTokenScreen = () => {
  expect(screen.getByTestId("token-entry")).toBeTruthy();
  expect(screen.queryByTestId("screen-file")).toBeNull();
  expect(screen.queryByDisplayValue("my own line")).toBeNull();
  expect(document.body.textContent).not.toContain("my own line");
};
const fileWithoutEdit = async () => {
  await screen.findByRole("button", button("편집"));
  expect(screen.queryByLabelText("텍스트 편집")).toBeNull();
  expect(document.body.textContent).not.toContain("my own line");
};

test("a refused token hides the edit and sends nothing, and the same token brings it back", async () => {
  const { save, restart, refuse } = await signedInEdit();
  await refuse();
  onlyTokenScreen();
  await enter("token-a");
  expect((await screen.findByLabelText<HTMLTextAreaElement>("텍스트 편집")).value).toBe("my own line");
  expect(save).not.toHaveBeenCalled();
  expect(restart).not.toHaveBeenCalled();
});

type Signed = Awaited<ReturnType<typeof signedInEdit>>;
test.each<[string, (app: Signed) => Promise<unknown>, "token-a" | "token-b"]>([
  ["signing out", signOut, "token-a"],
  ["a refusal and another token here", ({ refuse }) => refuse(), "token-b"],
  ["another token in another window", () => otherWindow("token-b"), "token-b"],
  ["a refusal and another token in another window", async ({ refuse }) => { await refuse(); await otherWindow("token-b"); }, "token-a"],
])("the edit is gone after %s", async (_, leave, token) => {
  const app = await signedInEdit();
  await leave(app);
  onlyTokenScreen();
  await enter(token);
  // A token that changes goes on only once the kept drafts were cleared.
  await waitFor(() => expect(hasUnsavedEdit(app.source)).toBe(false));
  // Another token starts a new page; the first one goes on in this page.
  expect(app.restart).toHaveBeenCalledTimes(token === "token-b" ? 1 : 0);
  if (token === "token-a") { await openLink(address); await fileWithoutEdit(); }
  expect(app.save).not.toHaveBeenCalled();
});

test.each(["save", "read"] as const)("an old %s answered after the sign-out does not bring the edit back", async (late) => {
  const { source, save } = await signedInEdit(), gate = openGate(), deskFile = source.deskFile;
  save.mockImplementationOnce(async () => { if (late === "save") await gate.promise; return { ok: false, status: 412, detail: null }; });
  const read = vi.spyOn(source, "deskFile");
  // A refused save reads the file again to show both texts; that read is the later of the two answers.
  if (late === "read") read.mockImplementationOnce(async (...file) => { await gate.promise; return deskFile(...file); });
  fireEvent.click(screen.getByRole("button", button("저장")));
  await waitFor(() => expect(late === "save" ? save : read).toHaveBeenCalledOnce());
  await otherWindow("token-b");
  await enter("token-a");
  await openLink(address);
  await fileWithoutEdit();
  await act(async () => { gate.open(); await settle(); });
  await fileWithoutEdit();
  expect(hasUnsavedEdit(source)).toBe(false);
  expect(save).toHaveBeenCalledOnce();
});

/** Someone else saves the file, from the version that is current now. */
const theirSave = async (source: SyntheticSource, text = "their line") => {
  const [{ commit }] = await head(source);
  expect((await SyntheticVersions.prototype.save.call(source.deskVersions, take, new Blob([text]), { kind: "edit", etag: commit })).ok).toBe(true);
};

test.each([["desktop", true], ["phone", false]] as const)("a compare left open names what it compared and is out of date once the file changed, at %s width (lina#1579)", async (_, wide) => {
  const source = new SyntheticSource({ deskVersions: true }), restore = vi.spyOn(source.deskVersions!, "restore");
  const app = await openApp(address, { source, wide }), file = async () => within(await app.findByTestId("screen-file"));
  fireEvent.click(await (await file()).findByRole("button", button("v1")));
  const before = (await (await file()).findByTestId("version-diff")).textContent;
  await go("#/goals/G1");
  await waitFor(() => expect(app.queryByTestId("screen-file")).toBeNull());
  await theirSave(source);
  await go(address);
  const back = await file();
  expect((await back.findByTestId("compare-stale")).textContent).toContain("v3 기준 비교 · 새 버전 v4 있음");
  expect((await back.findByTestId("version-diff")).textContent).toBe(before);
  expect(back.getByTestId("version-diff-sum").textContent).toContain("v1 → v3");
  // The restore asked for beside the old lines waits for a new compare; the newest version is as valid as ever.
  const restoring = () => app.container.querySelector<HTMLButtonElement>(".file-actions[data-compare] .is-main")!;
  expect(restoring().disabled).toBe(true);
  back.getByRole("button", button("v4 현재"));
  fireEvent.click(back.getByRole("button", button("현재 버전과 비교")));
  await waitFor(() => expect(back.getByTestId("version-diff-sum").textContent).toContain("v1 → v4"));
  expect(back.queryByTestId("compare-stale")).toBeNull();
  expect(back.getByTestId("version-diff").textContent).toContain("their line");
  expect(restore).not.toHaveBeenCalled();
  fireEvent.click(restoring());
  await app.findByRole("button", button("v5 현재"));
});

test.each([["while the reader was away", true], ["while the editor was open", false]])("a draft names the version it started from when the file changed %s (lina#1579)", async (_, away) => {
  const { source, app, file, visitGoal } = await editing(true);
  if (away) await visitGoal();
  await theirSave(source);
  if (away) await go(address);
  else fireEvent.click((await file()).getByRole("button", button("저장")));
  const back = await file();
  await back.findByText("their line");
  expect((await back.findByTestId("draft-from")).textContent).toBe("내 초안은 v3 기준");
  await app.findByRole("button", button("v4 현재"));
  expect(back.getByLabelText<HTMLTextAreaElement>("내 초안").value).toBe("my own line");
});

test("a chosen replacement is let go only after a warning (lina#1579)", async () => {
  const source = new SyntheticSource({ deskVersions: true }), opened = await source.deskFile(take.repo, take.path);
  if (!opened.ok || !opened.etag) throw new Error("no file");
  const save = vi.spyOn(source.deskVersions!, "save");
  const panel = render(<VersionPanel repo="studio" path="notes/mix/take-1.wav" file={opened} etag={opened.etag} store={new Store(source)} api={source.deskVersions!} onChanged={vi.fn()} />);
  fireEvent.change(panel.getByLabelText("새 버전 올리기"), { target: { files: [new File(["new take"], "take-2.wav")] } });
  fireEvent.click(panel.getByRole("button", button("취소")));
  panel.getByRole("alertdialog", { name: "올리지 않은 파일은 되돌릴 수 없음" });
  expect(document.activeElement).toBe(panel.getByRole("button", button("계속 편집")));
  expect(hasUnsavedEdit(source)).toBe(true);
  fireEvent.click(panel.getByRole("button", button("계속 편집")));
  panel.getByText("take-2.wav", { exact: false });
  expect(document.activeElement).toBe(panel.getByRole("button", button("취소")));
  fireEvent.click(panel.getByRole("button", button("취소")));
  fireEvent.click(panel.getByRole("button", button("파일 버리기")));
  expect(hasUnsavedEdit(source)).toBe(false);
  panel.getByLabelText("새 버전 올리기");
  expect(save).not.toHaveBeenCalled();
});

test.each([[403, false], [401, true]])("an edit of a file whose read is answered with %i comes back with the same token: %s (lina#1579)", async (status, kept) => {
  const { source, save } = await signedInEdit(), read = vi.spyOn(source, "deskFile");
  await go("#/goals/G1");
  await waitFor(() => expect(screen.queryByTestId("screen-file")).toBeNull());
  read.mockResolvedValueOnce({ ok: false, status });
  await go(address);
  await screen.findByTestId("token-entry");
  onlyTokenScreen();
  await enter("token-a");
  await openLink(address);
  if (kept) expect((await screen.findByLabelText<HTMLTextAreaElement>("텍스트 편집")).value).toBe("my own line");
  else await fileWithoutEdit();
  expect(hasUnsavedEdit(source)).toBe(kept);
  expect(save).not.toHaveBeenCalled();
});

test.each([["desktop", true], ["phone", false]] as const)("a conflict met on save brings the whole file up to date around the draft, at %s width (lina#1579)", async (_, wide) => {
  const { source, app, file } = await editing(wide), restore = vi.spyOn(source.deskVersions!, "restore");
  await theirSave(source);
  fireEvent.click((await file()).getByRole("button", button("저장")));
  await app.findByRole("button", button("v4 현재"));
  expect((await app.findByLabelText("내 초안") as HTMLTextAreaElement).value).toBe("my own line");
  fireEvent.click((await file()).getByRole("button", button("취소")));
  await waitFor(async () => expect((await file()).getByText("their line")).toBeTruthy());
  // An edit begun now starts from the version that was found.
  fireEvent.click((await file()).getByRole("button", button("편집")));
  fireEvent.input(await app.findByLabelText("텍스트 편집"), { target: { value: "my second line" } });
  await theirSave(source, "their second line");
  fireEvent.click((await file()).getByRole("button", button("저장")));
  await waitFor(() => expect(app.getByTestId("draft-from").textContent).toBe("내 초안은 v4 기준"));
  await app.findByRole("button", button("v5 현재"));
  fireEvent.click((await file()).getByRole("button", button("취소")));
  expect(app.queryByText("drums +1 dB", { exact: false })).toBeNull();
  fireEvent.click((await file()).getByRole("button", button("v1")));
  await app.findByTestId("version-diff");
  fireEvent.click(app.container.querySelector(".file-actions[data-compare] .is-main")!);
  await app.findByRole("button", button("v6 현재"));
  expect(await restore.mock.results[0].value).toMatchObject({ ok: true });
});

test.each([401, 403])("a conflict read refused with %i after the sign-out says nothing about the next sign-in (lina#1579)", async (status) => {
  const { source, store, save } = await signedInEdit(), gate = openGate();
  save.mockResolvedValueOnce({ ok: false, status: 412, detail: null });
  const read = vi.spyOn(source, "deskFile").mockImplementationOnce(async () => { await gate.promise; return { ok: false, status }; });
  fireEvent.click(screen.getByRole("button", button("저장")));
  await waitFor(() => expect(read).toHaveBeenCalledOnce());
  await otherWindow("token-b");
  await enter("token-a");
  await openLink(address);
  fireEvent.click(await screen.findByRole("button", button("편집")));
  fireEvent.input(await screen.findByLabelText("텍스트 편집"), { target: { value: "the next line" } });
  await act(async () => { gate.open(); await settle(); });
  expect(store.denied).toBe(false);
  expect(screen.getByLabelText<HTMLTextAreaElement>("텍스트 편집").value).toBe("the next line");
  expect(hasUnsavedEdit(source)).toBe(true);
});

test("a draft left before its version had a name shows the name once it is known (lina#1579)", async () => {
  const source = new SyntheticSource({ deskVersions: true }), first = await source.deskVersions!.history(take), gate = openGate();
  vi.spyOn(source.deskVersions!, "history").mockImplementationOnce(async () => { await gate.promise; return first; });
  const { props } = await edited(source, "my own line");
  await act(async () => cleanup());
  await theirSave(source);
  const now = await source.deskFile(take.repo, take.path);
  if (!now.ok || !now.etag) throw new Error("no file");
  const back = render(<VersionPanel {...props} file={now} etag={now.etag} />);
  await back.findByText("their line");
  await back.findByRole("button", button("v4 현재"));
  expect(back.queryByTestId("draft-from")).toBeNull();
  await act(async () => { gate.open(); await settle(); });
  expect(back.getByTestId("draft-from").textContent).toBe("내 초안은 v3 기준");
});
