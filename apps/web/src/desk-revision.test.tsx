import { readFileSync } from "node:fs";
import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { getInstanceByDom, init } from "echarts";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { Store } from "../../client/src/data/store";
import type { DeskTree } from "../../client/src/api/client";
import { SyntheticVersions } from "./data/synthetic-desk-versions";
import { SyntheticSource } from "./data/synthetic-source";
import { href, parse } from "./router";
import { openApp, openGoalTab } from "./test/helpers";

const take = { repo: "studio", path: "notes/mix/take-1.txt" };
const address = (commit: string) => href({ name: "file", ...take, commit });
const button = (name: string) => ({ name, exact: true });

beforeEach(() => {
  vi.stubGlobal("IntersectionObserver", class {
    constructor(private readonly seen: IntersectionObserverCallback) {}
    observe() { this.seen([{ isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver); }
    disconnect() {}
  });
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

async function commits(source: SyntheticSource, file = take) {
  const history = await source.deskVersions!.history(file);
  if (history.kind !== "data") throw new Error("no history");
  return history.data.versions.map((version) => version.commit);
}

test("a revision's address opens that version's text, compares it and leads to the current file, also after a reload", async () => {
  const source = new SyntheticSource({ deskVersions: true }), [, , first] = await commits(source);
  for (let load = 0; load < 2; load += 1) {
    const app = await openApp(address(first), { source });
    const file = within(await app.findByTestId("screen-file"));
    await file.findByText(/vocal -2 dB/);
    expect(file.queryByText(/drums \+1 dB/)).toBeNull();
    expect((await file.findByTestId("version-line")).textContent).toMatch(/^v1 · .*LINA/);
    expect(file.queryByRole("button", button("편집"))).toBeNull();
    fireEvent.click(file.getByRole("button", button("현재 버전과 비교")));
    await waitFor(() => expect(file.getByTestId("version-diff").textContent).toContain("drums +1 dB"));
    expect(file.getByRole("link", button("최신 보기")).getAttribute("href")).toBe(href({ name: "file", ...take }));
    cleanup();
  }
});

test.each([["a commit without the file", "gone"], ["an empty commit", ""]])("%s shows no content and never the current file", async (_, commit) => {
  const source = new SyntheticSource({ deskVersions: true }), reads = vi.spyOn(source, "deskFile");
  const app = await openApp(address(commit), { source });
  const file = within(await app.findByTestId("screen-file"));
  await file.findByText("찾을 수 없음", { exact: false });
  expect(reads.mock.calls).toEqual([[take.repo, take.path, commit]]);
  expect(file.queryByText(/take 1/)).toBeNull();
  expect(parse(address(commit))).toEqual({ name: "file", ...take, commit });
});

test("a result card names its version and a newer one, and opens the version its run delivered", async () => {
  const source = new SyntheticSource({ deskVersions: true });
  const app = await openApp("#/goals/G1", { source });
  await openGoalTab(app, "results");
  const card = await app.findByRole("link", { name: /changes\.md.*v1.*새 버전 있음/ });
  fireEvent.click(card);
  const file = within(await app.findByTestId("screen-file"));
  expect((await file.findByTestId("version-line")).textContent).toMatch(/^v1 · /);
  await file.findByText("검색 속도 개선");
  expect(file.queryByText("결제 오류 문구")).toBeNull();
  const saved = await source.deskVersions!.save({ repo: "inbox", path: "G1/changes.md" }, new Blob(["# 변경 목록\n\n- 검색 속도 개선\n"]), { kind: "edit", etag: (await commits(source, { repo: "inbox", path: "G1/changes.md" }))[0] });
  expect(saved.ok).toBe(true);
  expect((await commits(source, { repo: "inbox", path: "G1/changes.md" }))).toHaveLength(3);
});

test.each([[false, "읽기 실패"], [true, "연결 끊김"]])("a history that could not be read (offline: %s) is read again from an earlier version's page", async (offline, word) => {
  const source = new SyntheticSource({ deskVersions: true }), [, , first] = await commits(source);
  const api = source.deskVersions!, read = api.history.bind(api);
  let answer = () => {};
  vi.spyOn(api, "history").mockResolvedValueOnce({ kind: "failed", offline } as never)
    .mockImplementationOnce((file) => new Promise((resolve) => { answer = () => resolve(read(file)); }));
  const app = await openApp(address(first), { source });
  const file = within(await app.findByTestId("screen-file"));
  const retry = await file.findByRole("button", button("다시 시도"));
  expect(retry.parentElement!.textContent).toContain(word);
  retry.focus();
  fireEvent.click(retry);
  await waitFor(() => expect(retry.parentElement!.textContent).toContain("불러오는 중"));
  expect(document.activeElement).toBe(retry);
  answer();
  expect((await file.findByTestId("version-line")).textContent).toMatch(/^v1 · /);
  expect(file.queryByRole("button", button("다시 시도"))).toBeNull();
});

test("a version the reader may no longer open shows no content and never the current file", async () => {
  const source = new SyntheticSource({ deskVersions: true }), [, , first] = await commits(source), refused = vi.spyOn(Store.prototype, "credentialRefused");
  const reads = vi.spyOn(source, "deskFile").mockResolvedValue({ ok: false, status: 403 });
  const app = await openApp(address(first), { source });
  await waitFor(() => expect(refused).toHaveBeenCalled());
  await waitFor(() => expect(app.container.textContent).not.toContain("불러오는 중"));
  expect(app.container.textContent).not.toMatch(/vocal|LINA/);
  expect(reads.mock.calls).toEqual([[take.repo, take.path, first]]);
  refused.mockRestore();
});

// A run's one commit covers all its files, so for a file it left unchanged the commit is in no history of that file.
test.each([
  ["its own commit", null, 1, true, null], ["a commit that left the file unchanged", 1, 1, true, null],
  ["a commit with the file as it is now", 0, 2, false, null], ["a commit that can be compared with the newest version only", 1, null, true, 1],
] as const)("a result card in chat and its page name the version of %s, and a newer one", async (_, same, number, older, unread) => {
  const source = new SyntheticSource({ deskVersions: true, cards: true }), file = { repo: "inbox", path: "G9/changes.md" };
  const versions = new SyntheticVersions({ "inbox/G9/changes.md": ["delivered text", "newer text"] }, () => Math.floor(Date.now() / 1000));
  const task = source.scene.rows.find((row) => row.id === "k-204");
  if (task?.kind !== "task") throw new Error("the fixture task is missing");
  task.task.runs[0].artifacts = ["changes.md"];
  const listed = (await versions.history(file)) as { data: { versions: { commit: string }[] } }, known = listed.data.versions.map((version) => version.commit);
  const { run } = task.task.runs[0], delivered = same === null ? versions.first(file.repo, file.path)!.commit : "elsewhere", read = source.read.bind(source), diff = versions.diff.bind(versions);
  versions.diff = async (at, from, to) => unread !== null && to === known[unread] ? { kind: "failed", offline: false, at: 1 } : diff(at, from === "elsewhere" ? known[same!] : from, to);
  Object.assign(source, { deskVersions: versions });
  source.read = (async (name, id) => {
    const answer = await read(name, id);
    if (name !== "desk" || answer.kind !== "data") return answer;
    const tree = structuredClone(answer.data) as DeskTree;
    tree.inbox.entries.push({ ...tree.inbox.entries.find((entry) => entry.kind === "file")!, path: file.path });
    return { ...answer, data: tree };
  }) as SyntheticSource["read"];
  source.deskLookup = async (repo, path) => ({ kind: "data", at: 1, data: { repo, path, goals: ["G9"], tasks: [task.id], runs: [run], artifacts: [{ repo, path, goal: "G9", task: task.id, run, kind: "final", commit: delivered }] } });
  source.runFile = async () => { const blob = new Blob(["delivered text"], { type: "text/markdown" }); return { ok: true, kind: "bytes", size: blob.size, blob }; };
  const app = await openApp("#/talk/ag-1", { source, wide: false });
  const card = () => app.container.querySelector<HTMLButtonElement>("[data-testid=item-card][data-item=G9] .item-card-file")!;
  const words = [number && `v${number}`, older && "새 버전 있음"].filter(Boolean).join(" · ");
  await waitFor(() => expect(card().textContent).toBe(`changes.md${words}`));
  fireEvent.click(card());
  const opened = within(await app.findByTestId("screen-file"));
  if (number) expect((await opened.findByTestId("version-line")).textContent).toMatch(new RegExp(`^v${number} · `));
  if (older) await opened.findByRole("link", button("최신 보기"));
  else expect(opened.queryByRole("link", button("최신 보기"))).toBeNull();
  await opened.findByText("delivered text");
  expect(opened.queryByText("newer text")).toBeNull();
});

test("a delivered version leads through its sources to the correction and the newer result, and a duplicate correction leaves it intact", async () => {
  const source = new SyntheticSource({ deskVersions: true }), file = { repo: "inbox", path: "G1/changes.md" }, [newer, delivered] = await commits(source, file);
  const texts = new Map<string, Blob>();
  for (const [run, commit] of [["run-first", delivered], ["run-second", newer]]) {
    const saved = await source.deskVersions!.download(file, commit);
    if (!saved.ok) throw new Error("the fixture version is missing");
    texts.set(run, saved.blob);
  }
  const artifact = (run: string, commit: string) => ({ ...file, goal: "G1", task: "k-1", run, kind: "final" as const, commit });
  const made = [artifact("run-first", delivered), artifact("run-second", newer)];
  source.deskLookup = async (repo, path) => ({ kind: "data", at: 1, data: { repo, path, goals: ["G1"], tasks: ["k-1"], runs: made.map(({ run }) => run), artifacts: made } });
  const words = ["변경 목록을 써 주세요", "결제 오류 문구를 고쳐 주세요"];
  source.goalSources = async (goal, instruction) => ({ kind: "data", at: 1, data: { goal, sources: made.map(({ kind: _kind, goal: _goal, ...result }, index) => ({
    instruction: `ask-${index}`, origin: { file, commit: `origin-${index}`, version: `origin-${index}` }, files: [{ ...result, version: `blob-${index}`, evidence: "sent" as const }],
    ...(instruction === `ask-${index}` ? { text: words[index] } : {}),
  })) } });
  source.runFile = async (run) => { const blob = texts.get(run)!; return { ok: true, kind: "bytes", size: blob.size, blob }; };
  const original = async () => {
    const app = await openApp(href({ name: "file", ...file, commit: delivered }), { source }), opened = within(await app.findByTestId("screen-file"));
    await opened.findByText("검색 속도 개선");
    expect(opened.queryByText("결제 오류 문구")).toBeNull();
    expect((await opened.findByTestId("version-line")).textContent).toMatch(/^v1 · /);
    return { app, opened };
  };

  const { app, opened } = await original();
  const asked = await opened.findAllByRole("button", { name: /출처 열기/ });
  fireEvent.click(asked[1]);
  const correction = within((await opened.findByText(words[1])).closest<HTMLElement>(".file-context")!);
  fireEvent.click(correction.getByRole("link", { name: /changes\.md/ }));
  await waitFor(() => expect(within(app.getByTestId("screen-file")).queryByText("결제 오류 문구")).toBeTruthy());
  await waitFor(() => expect(app.getByTestId("version-line").textContent).toMatch(/^v2 · /));
  cleanup();

  expect(await source.deskVersions!.save(file, texts.get("run-second")!, { kind: "edit", etag: newer })).toMatchObject({ ok: true });
  expect(await commits(source, file)).toEqual([newer, delivered]);
  await original();
});

test("an earlier version's page and the history name a version by its run's title, without the run's id", async () => {
  const source = new SyntheticSource({ deskVersions: true }), [, , first] = await commits(source), read = source.deskVersions!.history.bind(source.deskVersions);
  source.deskVersions!.history = async (file) => {
    const result = await read(file);
    if (result.kind !== "data") return result;
    return { ...result, data: { versions: result.data.versions.map((version) => version.commit === first ? { ...version, message: "월간 보고서 (run 2) (run 3f2b8c1e-7a44-4d0b-9c55-0a1b2c3d4e5f)" } : version) } };
  };
  const page = within(await (await openApp(address(first), { source })).findByTestId("screen-file"));
  expect((await page.findByText(/^월간 보고서/)).textContent).toBe("월간 보고서 (run 2)");
  cleanup();
  const file = within(await (await openApp(href({ name: "file", ...take }), { source })).findByTestId("screen-file"));
  expect((await file.findByText(/^월간 보고서/)).textContent).toBe("월간 보고서 (run 2)");
});

/** A take opened at a commit its history lacks, whose compares wait until each is answered. */
async function unlisted() {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, known = await commits(source), text = new Blob(["take text"], { type: "text/plain" });
  const asked: { to: string; answer: (result: Awaited<ReturnType<typeof api.diff>>) => void }[] = [];
  vi.spyOn(source, "deskFile").mockResolvedValue({ ok: true, kind: "bytes", size: text.size, blob: text });
  vi.spyOn(api, "diff").mockImplementation((_file, _from, to) => new Promise((answer) => { asked.push({ to, answer }); }));
  const app = await openApp(address("elsewhere"), { source }), file = within(await app.findByTestId("screen-file"));
  await waitFor(() => expect(asked).toHaveLength(1));
  return { source, known, asked, file };
}
const data = (diff: string) => ({ kind: "data", at: 1, data: { diff } }) as const;

test("the versions show while an unlisted commit is compared, and leaving the page ends the compares", async () => {
  const { known, asked, file } = await unlisted();
  expect(asked[0].to).toBe(known[0]);
  await file.findByRole("button", { name: /^v3/ });
  await act(async () => cleanup());
  await act(async () => asked[0].answer(data("changed")));
  expect(asked).toHaveLength(1);
});

test("a compare that failed says so and is tried again, and a refused one ends the access", async () => {
  const refused = vi.spyOn(Store.prototype, "credentialRefused").mockImplementation(() => {});
  const { asked, file } = await unlisted();
  await act(async () => asked[0].answer({ kind: "failed", offline: false, at: 1 }));
  fireEvent.click(await file.findByRole("button", button("다시 시도")));
  await waitFor(() => expect(asked).toHaveLength(2));
  await act(async () => asked[1].answer(data("")));
  expect((await file.findByTestId("version-line")).textContent).toMatch(/^v3 · /);
  expect(refused).not.toHaveBeenCalled();
  cleanup();
  const again = await unlisted();
  await act(async () => again.asked[0].answer({ kind: "failed", offline: false, at: 1, denied: true }));
  expect(refused).toHaveBeenCalled();
  refused.mockRestore();
});

test("an earlier image stands beside the current one to compare, each under its version", async () => {
  const source = new SyntheticSource({ deskVersions: true }), image = { repo: "studio", path: "notes/mix/cover.png" };
  Object.assign(source, { deskVersions: new SyntheticVersions({ "studio/notes/mix/cover.png": ["old", "new"] }, () => Math.floor(Date.now() / 1000)) });
  const [, first] = await commits(source, image), reads = vi.spyOn(source, "deskFile").mockImplementation(async (_repo, _path, commit) => ({ ok: true, kind: "large", size: 9, url: `/pictures/${commit ? "old" : "new"}.png` }));
  const app = await openApp(href({ name: "file", ...image, commit: first }), { source }), file = within(await app.findByTestId("screen-file"));
  fireEvent.click(await file.findByRole("button", button("현재 버전과 비교")));
  const [older, newer] = [...(await file.findByTestId("version-pair")).querySelectorAll("[role=figure]")];
  await waitFor(() => expect(newer.querySelector("img")?.getAttribute("src")).toContain("new.png"));
  expect(older.querySelector("img")?.getAttribute("src")).toContain("old.png");
  expect([older, newer].map((el) => el.firstElementChild!.textContent)).toEqual(["v1", "v2 현재"]);
  expect(reads.mock.calls).toEqual([[image.repo, image.path, first], [image.repo, image.path]]);
});

/** The first version of a file of any kind, with a newer one after it. */
async function earlier(path: string) {
  const source = new SyntheticSource({ deskVersions: true }), file = { repo: "studio", path };
  Object.assign(source, { deskVersions: new SyntheticVersions({ [`studio/${path}`]: ["old", "new"] }, () => Math.floor(Date.now() / 1000)) });
  const [, first] = await commits(source, file);
  vi.spyOn(source, "deskFile").mockImplementation(async (_repo, _path, commit) => ({ ok: true, kind: "large", size: 9, url: `/files/${commit ? "old" : "new"}` }));
  return within(await (await openApp(href({ name: "file", ...file, commit: first }), { source })).findByTestId("screen-file"));
}

test("a sound goes on playing while its version is compared and after the compare is closed", async () => {
  const file = await earlier("notes/mix/take.mp3"), compare = await file.findByRole("button", button("현재 버전과 비교"));
  const player = await waitFor(() => { const audio = document.querySelector("[data-testid=screen-file] audio") as HTMLAudioElement | null; expect(audio).not.toBeNull(); return audio!; });
  fireEvent.click(compare);
  await file.findByTestId("version-pair");
  expect(player.isConnected).toBe(true);
  fireEvent.click(file.getByRole("button", button("비교 닫기")));
  expect(file.queryByTestId("version-pair")).toBeNull();
  expect(player.isConnected).toBe(true);
});

test("a file without a preview offers no compare", async () => {
  const file = await earlier("notes/mix/take.bin");
  await file.findByTestId("version-line");
  expect(file.queryByRole("button", button("현재 버전과 비교"))).toBeNull();
});

test("a compare opened before the version proves to be the newest gives its text back", async () => {
  const { asked, file } = await unlisted();
  fireEvent.click(await file.findByRole("button", button("현재 버전과 비교")));
  await waitFor(() => expect(file.queryByText("take text")).toBeNull());
  await act(async () => asked[0].answer(data("")));
  await file.findByText("take text");
});

test("a retry keeps its line and the focus until every compare has answered", async () => {
  const { asked, file } = await unlisted();
  await act(async () => asked[0].answer(data("changed")));
  await waitFor(() => expect(asked).toHaveLength(2));
  await act(async () => asked[1].answer({ kind: "failed", offline: false, at: 1 }));
  const retry = await file.findByRole("button", button("다시 시도"));
  retry.focus();
  fireEvent.click(retry);
  await waitFor(() => expect(asked).toHaveLength(3));
  await act(async () => asked[2].answer(data("changed")));
  await waitFor(() => expect(asked).toHaveLength(4));
  expect(retry.isConnected).toBe(true);
  expect(document.activeElement).toBe(retry);
});

test("a slide deck is drawn again for its narrower place beside the current version, and for the full one after", async () => {
  const file = await earlier("notes/mix/deck.pptx"), deck = () => document.querySelector("[data-testid=screen-file] .desk-slides")!;
  const compare = await file.findByRole("button", button("현재 버전과 비교"));
  await waitFor(() => expect(deck()).not.toBeNull());
  const alone = deck();
  fireEvent.click(compare);
  await file.findByTestId("version-pair");
  const beside = deck();
  expect([alone.isConnected, beside.isConnected]).toEqual([false, true]);
  fireEvent.click(file.getByRole("button", button("비교 닫기")));
  expect([beside.isConnected, deck().isConnected]).toEqual([false, true]);
});

test("a retry of the history keeps its line and the focus while an unlisted commit is compared", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!;
  vi.spyOn(api, "history").mockResolvedValueOnce({ kind: "failed", offline: false, at: 1 });
  const diff = vi.spyOn(api, "diff").mockImplementation(() => new Promise(() => {}));
  vi.spyOn(source, "deskFile").mockResolvedValue({ ok: true, kind: "bytes", size: 4, blob: new Blob(["take"], { type: "text/plain" }) });
  const file = within(await (await openApp(address("elsewhere"), { source })).findByTestId("screen-file"));
  const retry = await file.findByRole("button", button("다시 시도"));
  retry.focus();
  fireEvent.click(retry);
  await waitFor(() => expect(diff).toHaveBeenCalled());
  await file.findByRole("button", { name: /^v3/ });
  expect(document.activeElement).toBe(retry);
});

test("the charts of an opened slide deck stay while the current version is drawn beside it, and close with their deck", async () => {
  const deck = { repo: "studio", path: "notes/mix/deck.pptx" }, source = new SyntheticSource({ deskVersions: true });
  Object.assign(source, { deskVersions: new SyntheticVersions({ "studio/notes/mix/deck.pptx": ["old", "new"] }, () => 1_766_000_000) });
  const [, first] = await commits(source, deck), bytes = readFileSync(import.meta.dirname + "/fixtures/chart-deck.pptx");
  const body = { ok: true, kind: "bytes", size: bytes.length, blob: new Blob([new Uint8Array(bytes)]) } as const;
  let current = () => {};
  vi.spyOn(source, "deskFile").mockImplementation((_repo, _path, commit) => commit ? Promise.resolve(body) : new Promise((done) => { current = () => done(body); }));
  const width = vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(480);
  try {
    const file = within(await (await openApp(href({ name: "file", ...deck, commit: first }), { source, wide: true })).findByTestId("screen-file"));
    const drawn = () => [...document.querySelectorAll(".desk-slides")].map((one) => one.querySelector(".chart-node path[fill='rgb(170,51,34)']") !== null);
    await waitFor(() => expect(drawn()).toEqual([true]));
    fireEvent.click(await file.findByRole("button", button("현재 버전과 비교")));
    const pair = await file.findByTestId("version-pair");
    await waitFor(() => expect(drawn()).toEqual([true]));
    const beside = pair.querySelector<HTMLElement>(".chart-node")!;
    await act(async () => current());
    await waitFor(() => expect(drawn()[1]).toBe(true));
    expect(drawn()).toEqual([true, true]);
    fireEvent.click(file.getByRole("button", button("비교 닫기")));
    await waitFor(() => expect(drawn()).toEqual([true]));
    expect(getInstanceByDom(beside)).toBeUndefined();
    expect(beside.parentElement).toBeNull();
    // The slide library makes a chart in a timer, so a deck that closed meanwhile gets it off the page.
    const closed = document.createElement("div"), late = closed.appendChild(document.createElement("div"));
    late.className = "chart-node";
    init(late, null, { renderer: "svg", width: 100, height: 100 });
    expect(getInstanceByDom(late)).toBeDefined();
    await Promise.resolve();
    expect(getInstanceByDom(late)).toBeUndefined();
    expect(closed.childElementCount).toBe(0);
    expect(drawn()).toEqual([true]);
  } finally { width.mockRestore(); }
});
