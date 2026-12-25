import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import type { Notice } from "../../client/src/api/client";
import { gotoSynthetic, LIST_ROUTES, phoneViewport, serveCore, withToken } from "./helpers";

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

/** The open notice list of a core that holds `length` unread notices, every one with an item but the 101st when `plain`. Its reads fail while `failing` names them, and an older page waits for `gate`. */
async function openList(page: Page, length: number, plain = false) {
  const core = { failing: "" as "" | "first" | "older", older: 0, gate: Promise.resolve(), socket: undefined as WebSocketRoute | undefined };
  let rows: Notice[] = [];
  await withToken(page, "token-a");
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["notices"], ["settings"]],
    onSocket: (socket) => { core.socket = socket; },
    prepare: (source) => {
      const first = source.scene.notices[0];
      rows = Array.from({ length }, (_, i) => ({ ...first, id: `6f1d2c3a-0000-4000-8000-${String(900 - i).padStart(12, "0")}`, at: first.at - i * 60, item_id: plain && i === 100 ? null : first.item_id, read: false }));
    },
    onApi: async (route, url) => {
      if (url.pathname.endsWith("/notices/read")) { for (const n of rows) n.read = true; await route.fulfill({ json: { unread: 0 } }); return true; }
      if (!url.pathname.endsWith("/notices")) return false;
      const fails = core.failing === (url.search ? "older" : "first");
      if (url.search) { core.older += 1; await core.gate; }
      if (fails) await route.fulfill({ status: 500, json: { error: { code: "x", message: "x" } } });
      else await route.fulfill({ json: { notices: url.search ? rows.slice(100) : rows.slice(0, 100), unread: rows.filter((n) => !n.read).length } });
      return true;
    },
  });
  return { core, list: page.getByTestId("notices"), open: async () => { await page.goto("/app/#/me"); await page.getByTestId("person").click(); await page.getByTestId("bell").click(); } };
}

test.describe("a retry of the notice list", () => {
  // The app's service worker would send the reads itself, past the core mocked here.
  test.use({ serviceWorkers: "block" });

  for (const [name, plain, moved] of [["to the first row it read", false, false], ["to that row when it has no link", true, false], ["nowhere once the person has moved it", false, true]] as const) {
    test(`the retry of an older page hands its focus ${name}`, async ({ page }) => {
      const { core, list, open } = await openList(page, 150, plain), rows = list.getByTestId("notice"), retry = list.getByTestId("notices-older-retry");
      core.failing = "older";
      await open();
      await expect(retry).toHaveCount(1);
      const reads = core.older;
      let release!: () => void;
      core.gate = new Promise((resolve) => { release = resolve; });
      core.failing = "";
      // Without a scroll no other read is going when the key is pressed.
      await retry.evaluate((el) => el.focus({ preventScroll: true }));
      await page.keyboard.press("Enter");
      await expect.poll(() => core.older).toBe(reads + 1);
      const all = list.getByTestId("notice-tab-all");
      if (moved) await all.focus();
      release();
      await expect(rows).toHaveCount(150);
      await expect(retry).toHaveCount(0);
      await expect(moved ? all : rows.nth(100).locator(":scope > *")).toBeFocused();
      if (!moved) await expect(rows.nth(100)).toBeInViewport();
    });
  }

  test("the retry of the whole list hands its focus to the chosen tab, on the first read and on a refresh", async ({ page }) => {
    const { core, list, open } = await openList(page, 3), retry = list.getByTestId("notices-retry");
    core.failing = "first";
    await open();
    await retry.focus();
    core.failing = "";
    await page.keyboard.press("Enter");
    await expect(list.getByTestId("notice")).toHaveCount(3);
    await expect(list.getByTestId("notice-tab-all")).toBeFocused();
    await list.getByTestId("notice-tab-unread").click();
    core.failing = "first";
    core.socket!.send(JSON.stringify({ cursor: "c2", events: [{ source: "goals", kind: "notice", id: "6f1d2c3a-0000-4000-8000-000000000900", at: 0 }] }));
    await retry.focus();
    core.failing = "";
    await page.keyboard.press("Enter");
    await expect(retry).toHaveCount(0);
    await expect(list.getByTestId("notice-tab-unread")).toBeFocused();
  });
});
