import { expect, test } from "@playwright/test";
import { gotoSynthetic, phoneViewport } from "./helpers";

// lina#33: a notice's address opens the app at what it is about, read from the address itself when the page loads, so
// opening does not wait on the worker's `notificationclick`. The core sends `#/talk/<agent>?card=<id>`; a notice of
// the page's own names only the card; a push with no item opens the list of what waits at its first row.

const CARD = "G7", AGENT = "ag-1";

for (const [form, hash] of [["the core's address", `#/talk/${AGENT}?card=${CARD}`], ["the card alone", `#/talk?card=${CARD}`]] as const) {
  test(`${form} opens the agent's chat at the card with the write field ready`, async ({ page }) => {
    await gotoSynthetic(page, hash, "&cards=demo");
    await expect(page).toHaveURL(new RegExp(`#/talk/${AGENT}\\?card=${CARD}$`));
    const card = page.locator(`.agent-talk [data-testid=item-card][data-item="${CARD}"]`);
    await expect(card).toHaveClass(/is-marked/);
    await expect(card).toBeInViewport();
    const field = page.locator(".agent-talk-form textarea");
    await expect(field).toBeEditable();
    // A phone takes no focus for the field: its keyboard would cover the card it opened at.
    if (!phoneViewport(page)) await expect(field).toBeFocused();
  });
}

test("a push with no item of its own opens the list of what waits at its first row", async ({ page }) => {
  await gotoSynthetic(page, "#/todos?at=first");
  await expect(page).toHaveURL(/#\/todos$/);
  const first = page.getByTestId("screen-todos").locator(".todo-row .row-button").first();
  await expect(first).toBeFocused();
  await expect(first).toBeInViewport();
});

test("the notice list keeps its rows apart by read state, narrows to the unread and opens a notice at its card", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  await page.getByTestId("person").click();
  await page.getByTestId("bell").click();
  const list = page.getByTestId("notices"), rows = list.getByTestId("notice");
  await expect(rows).toHaveCount(3);
  await expect(list.getByRole("img", { name: "안 읽음" })).toHaveCount(2);
  const [unread, read] = await rows.evaluateAll((all) => [all[0], all[2]].map((row) => getComputedStyle(row).backgroundColor));
  expect(unread).not.toBe(read);
  expect(await list.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  // A touch leaves its pointer on the row it tapped: only a device that hovers tints that row.
  const link = rows.first().getByRole("link"), hovers = await page.evaluate(() => matchMedia("(hover: hover)").matches);
  await link.hover();
  const under = await link.evaluate(async (el) => { await Promise.all(el.getAnimations().map((each) => each.finished)); return getComputedStyle(el).backgroundColor; });
  expect(under === "rgba(0, 0, 0, 0)").toBe(!hovers);
  await expect(rows.nth(2).getByRole("link")).toHaveCount(0);
  await list.getByTestId("notice-tab-unread").click();
  await expect(rows).toHaveCount(2);
  await rows.first().getByRole("link").click();
  await expect(page).toHaveURL(/#\/talk\/ag-1\?card=G1$/);
  await expect(list).toHaveCount(0);
});
