import { expect, test, type Page } from "@playwright/test";
import { BOARD_BASE } from "../../client/src/api/client";
import { SyntheticVersions } from "../src/data/synthetic-desk-versions";
import { gotoSynthetic, LIST_ROUTES, serveCore } from "./helpers";

test.use({ serviceWorkers: "block" });

test("an unsaved edit survives a visit to a goal, a reload warns first, and one save makes one version (lina#2497)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  await gotoSynthetic(page, "#/desk/studio/notes/mix/take-1.txt", "&desk=versions");
  const file = page.getByTestId("screen-file"), draft = file.getByLabel("텍스트 편집");
  await file.getByRole("button", { name: "편집", exact: true }).click();
  await draft.fill("my own line");
  await page.evaluate(() => { window.location.hash = "#/goals/G1"; });
  await expect(file).toHaveCount(0);
  await page.goBack();
  await expect(draft).toHaveValue("my own line");
  await page.screenshot({ path: info.outputPath("returned.png") });
  await file.getByRole("button", { name: "저장", exact: true }).click();
  await expect(file.getByRole("button", { name: "v4 현재", exact: true })).toBeVisible();
  await expect(draft).toHaveCount(0);
  await file.getByRole("button", { name: "편집", exact: true }).click();
  await draft.fill("lost by a reload");
  const asked = page.waitForEvent("dialog"), reload = page.reload(), dialog = await asked;
  expect(dialog.type()).toBe("beforeunload");
  await dialog.accept();
  await reload;
  await expect(file.getByRole("button", { name: "편집", exact: true })).toBeVisible();
});

test("line numbers stay level with wrapped lines, and typing at the end of a long text keeps the caret in view", async ({ page }) => {
  await gotoSynthetic(page, "#/desk/studio/notes/mix/take-1.txt", "&desk=versions");
  const file = page.getByTestId("screen-file"), draft = file.getByLabel("텍스트 편집");
  await file.getByRole("button", { name: "편집", exact: true }).click();
  await draft.fill([...Array.from({ length: 60 }, (_, i) => `${i} ${"긴 줄 a-long-word/".repeat(i % 3 * 12)}`), "\tend"].join("\n"));
  const lines = draft.locator("xpath=../ol/li");
  await expect(lines).toHaveCount(61);
  const heights = () => draft.evaluate((el) => {
    const list = el.parentElement!.querySelector("ol")!;
    el.style.height = "0"; // a textarea's scrollHeight is never less than its own height
    const typed = el.scrollHeight;
    el.style.height = "";
    return { typed, numbered: list.scrollHeight, wraps: list.children[2].getBoundingClientRect().height > list.children[0].getBoundingClientRect().height };
  });
  const seen = await heights();
  expect(seen.wraps).toBe(true);
  expect(Math.abs(seen.typed - seen.numbered)).toBeLessThanOrEqual(1);
  await draft.press("ControlOrMeta+End");
  await draft.press("End");
  await page.keyboard.type("\nlast");
  await expect(lines).toHaveCount(62);
  await expect(lines.last()).toBeInViewport();
});

/** A core whose Desk keeps versions, so that another client's save reaches a page that is already open. */
async function versionedCore(page: Page, path: string, texts: readonly string[], type: string) {
  const file = { repo: "studio", path }, core = new SyntheticVersions({ [`studio/${path}`]: texts }, () => Math.floor(Date.now() / 1000));
  const saves: string[] = [], gate = { refused: false };
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["desk"], ["item", "G1"]],
    onApi: async (route, url) => {
      const asked = route.request(), at = url.pathname.slice(BOARD_BASE.length), of = (name: string) => url.searchParams.get(name) ?? "";
      if (at === "/desk/file" && asked.method() === "PUT") {
        const etag = asked.headers()["if-match"], text = asked.postData() ?? "";
        saves.push(text);
        const saved = await core.save(file, new Blob([text]), { kind: "edit", etag });
        await route.fulfill(saved.ok ? { json: saved.data } : { status: 412 });
      } else if (at === "/desk/file" && gate.refused) await route.fulfill({ status: 403 });
      else if (at === "/desk/file") {
        const head = core.head("studio", path)!;
        await route.fulfill({ body: head.text, headers: { "Content-Type": type, ETag: head.commit } });
      } else if (at === "/desk/history" || at === "/desk/diff") {
        const read = at === "/desk/history" ? await core.history(file) : await core.diff(file, of("from"), of("to"));
        await route.fulfill(read.kind === "data" ? { json: read.data } : { status: 404 });
      } else return false;
      return true;
    },
  });
  await page.goto(`/app/#/desk/studio/${path}`);
  const visitGoal = async () => {
    await page.evaluate(() => { window.location.hash = "#/goals/G1"; });
    await expect(page.getByTestId("screen-file")).toHaveCount(0);
  };
  const theirs = async (text: string) => {
    const saved = await core.save(file, new Blob([text]), { kind: "edit", etag: core.head("studio", path)!.commit });
    expect(saved.ok).toBe(true);
  };
  return { file: page.getByTestId("screen-file"), saves, gate, visitGoal, theirs };
}

test("a file changed by another client meanwhile keeps the draft and the compare on their own versions (lina#1579)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  const { file, saves, visitGoal, theirs } = await versionedCore(page, "notes.txt", ["one\n", "one\ntwo\n"], "text/plain");
  const draft = file.getByRole("textbox"), press = (name: string) => file.getByRole("button", { name, exact: true }).click();
  await press("v1");
  await expect(file.getByTestId("version-diff-sum")).toContainText("v1 → v2");
  await visitGoal();
  await theirs("one\ntwo\nthree\n");
  await page.goBack();
  await expect(file.getByTestId("compare-stale")).toContainText("v2 기준 비교 · 새 버전 v3 있음");
  await expect(file.getByTestId("version-diff")).not.toContainText("three");
  await page.screenshot({ path: info.outputPath("stale.png") });
  await press("현재 버전과 비교");
  await expect(file.getByTestId("version-diff-sum")).toContainText("v1 → v3");
  await expect(file.getByTestId("version-diff")).toContainText("three");
  await press("비교 닫기");

  await press("편집");
  await draft.fill("mine\n");
  await visitGoal();
  await theirs("four\n");
  await page.goBack();
  await expect(file.getByTestId("draft-from")).toHaveText("내 초안은 v3 기준");
  await expect(file.locator(".version-conflict")).toContainText("four");
  await expect(draft).toHaveValue("mine\n");
  await page.screenshot({ path: info.outputPath("conflict.png") });
  expect(saves).toEqual([]);
  await press("최신 버전 위에 저장");
  await expect(file.getByRole("button", { name: "v5 현재", exact: true })).toBeVisible();
  expect(saves).toEqual(["mine\n"]);
});

test("a chosen replacement asks before it goes, and a file no longer readable drops its edit (lina#1579)", async ({ page }, info) => {
  test.skip(!["wide", "phone"].includes(info.project.name));
  const { file, saves, gate, visitGoal } = await versionedCore(page, "take.bin", ["old take"], "application/octet-stream");
  const press = (name: string) => file.getByRole("button", { name, exact: true }).click();
  const choose = () => file.getByLabel("새 버전 올리기").setInputFiles({ name: "take-2.bin", mimeType: "application/octet-stream", buffer: Buffer.from("new take") });
  await choose();
  await visitGoal();
  await page.goBack();
  await expect(file).toContainText("take-2.bin");
  await press("취소");
  await expect(file.getByRole("button", { name: "계속 편집", exact: true })).toBeFocused();
  await page.screenshot({ path: info.outputPath("discard.png") });
  await press("계속 편집");
  await expect(file).toContainText("take-2.bin");
  await press("취소");
  await press("파일 버리기");
  await expect(file.getByLabel("새 버전 올리기")).toBeVisible();
  await choose();
  await visitGoal();
  gate.refused = true;
  await page.goBack();
  await expect(page.getByTestId("token-entry")).toBeVisible();
  await expect(page.locator("body")).not.toContainText("take-2.bin");
  // Nothing is held any more, so the page may go without a warning.
  expect(await page.evaluate(() => window.dispatchEvent(new Event("beforeunload", { cancelable: true })))).toBe(true);
  expect(saves).toEqual([]);
});
