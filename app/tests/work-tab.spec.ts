import { expect, test, type Locator } from "@playwright/test";

// lina-app#141, #152: on a phone the work tab reads in one look. With the owner's 52 to-dos the running cards and the
// owner's first to-dos are on the first screen, and a title or a row's second line takes a second line before it is cut.
const APP = "/app/?source=synthetic&todos=many#/running";

test.use({ viewport: { width: 390, height: 844 } });

/** How many lines a title is drawn on, and whether its first line is cut short. */
async function lines(title: Locator): Promise<{ lines: number; cut: boolean }> {
  return title.evaluate((element) => {
    const style = getComputedStyle(element);
    const lineHeight = Number.parseFloat(style.lineHeight);
    return { lines: Math.round(element.getBoundingClientRect().height / lineHeight), cut: style.whiteSpace === "nowrap" && element.scrollWidth > element.clientWidth };
  });
}

test("with 50 more to-dos, the first screen shows the decisions, what runs and the owner's first to-dos before the stopped rows (lina-app#152)", async ({ page }) => {
  await page.goto(APP);
  const running = page.getByRole("list", { name: "진행 중인 작업" });
  await expect(running.getByTestId("row").first()).toBeVisible();
  const height = await page.evaluate(() => window.innerHeight);
  const top = (locator: Locator) => locator.evaluate((element) => element.getBoundingClientRect().top);
  expect(await top(page.getByTestId("home-decisions"))).toBeLessThan(await top(running.getByTestId("row").first()));
  expect(await top(running.getByTestId("row").first())).toBeLessThan(height);
  // The head counts every to-do; its first three rows read without a tap, then one fold.
  await expect(page.getByTestId("head-mine")).toHaveText("내 할 일52");
  await expect(page.getByTestId("home-mine").getByTestId("row")).toHaveCount(3);
  await expect(page.getByRole("button", { name: "내 할 일 외 49개" })).toBeVisible();
  // Stopped: the scene's two stopped rows, no fold, after the to-dos.
  const stopped = page.getByRole("list", { name: "중단됨" });
  await expect(stopped.getByTestId("row")).toHaveCount(2);
  await expect(page.getByRole("button", { name: /^중단됨 외 / })).toHaveCount(0);
  expect(await top(page.getByTestId("home-mine"))).toBeLessThan(await top(stopped));
});

test("a row's second line wraps to at most two lines at 390, and a stopped row's state line is never cut (lina-app#152)", async ({ page }) => {
  await page.goto(APP);
  const subs = page.getByTestId("screen-running").getByTestId("row-sub");
  await expect(subs.first()).toBeVisible();
  for (const sub of await subs.all()) {
    const { lines: count, cut } = await lines(sub);
    expect(cut, (await sub.textContent()) ?? "").toBe(false);
    expect(count, (await sub.textContent()) ?? "").toBeLessThanOrEqual(2);
  }
  // A long second line takes its second line instead of an ellipsis.
  const long = page.getByTestId("screen-running").getByTestId("row-sub").filter({ hasText: "결제 화면 개편: 카드사별 실패 문구와 다시 시도 버튼 정리" }).first();
  await expect(long).toBeVisible();
  for (const row of await page.getByRole("list", { name: "중단됨" }).getByTestId("row").all()) {
    const state = row.locator(".lines > .sub:not(.row-sub):not(.stop-ask)").first();
    const text = (await state.textContent()) ?? "";
    // The whole reason is drawn: nothing runs past the box and no ellipsis stands in for it.
    expect(await state.evaluate((element) => element.scrollWidth <= element.clientWidth + 1), text).toBe(true);
  }
});

test("a long to-do title and a running row's long goal title take two lines at 390, with nothing cut on the first", async ({ page }) => {
  await page.goto(APP);
  const running = page.getByRole("list", { name: "진행 중인 작업" }).locator("li:has(> a[href='#/cards/k-102']) .row-sub");
  await expect(running).toHaveText("결제 화면 개편: 카드사별 실패 문구와 다시 시도 버튼 정리");
  expect(await lines(running)).toEqual({ lines: 2, cut: false });
  await page.getByRole("button", { name: "내 할 일 외 49개" }).click();
  const todo = page.getByRole("list", { name: "내 할 일" }).getByTestId("row").filter({ hasText: "연말 행사 촬영 장소와 소품 목록을 정리하고 담당자 확인 1" }).first().locator(".title");
  expect(await lines(todo)).toEqual({ lines: 2, cut: false });
});
