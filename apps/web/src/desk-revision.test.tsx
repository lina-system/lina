import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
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
