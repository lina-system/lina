import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import { EVENTS_PATH } from "../../client/src/api/client";
import { serveCore } from "./helpers";

test.use({ serviceWorkers: "block" });

/** The to-dos read at 09:00 and left open until 09:10, over a core whose stream and reads can be cut. */
async function openForTenMinutes(page: Page) {
  const core = { streamDown: false, readsDown: false, open: [] as WebSocketRoute[] };
  await page.clock.install({ time: new Date(2026, 6, 29, 9, 0, 0) });
  await serveCore(page, {
    onApi: async (route) => {
      if (!core.readsDown) return false;
      await route.abort("internetdisconnected");
      return true;
    },
  });
  await page.routeWebSocket((url) => url.pathname === EVENTS_PATH, (socket) => {
    if (core.streamDown) return void socket.close();
    core.open.push(socket);
    socket.send(JSON.stringify({ cursor: "c1", events: [] }));
  });
  await page.goto("/app/#/todos");
  const rows = page.getByTestId("todo-row"), banner = page.getByTestId("connection-banner"), said = page.getByTestId("connection-status");
  await expect(rows.first()).toBeVisible();
  await expect(page.getByTestId("freshness-line")).toHaveText("");
  // The app reads the lists again when its stream opens and writes its kept copy after that read, so no read is left to land at 09:10.
  await expect.poll(() => page.evaluate(() => Object.keys(localStorage).some((key) => key.startsWith("lina-app:stored:")))).toBe(true);
  await page.clock.fastForward("10:00");
  await expect(banner).toHaveCount(0);
  await expect(said).toHaveText("");
  return { core, rows, banner, said, count: await rows.count() };
}

const overflow = (page: Page) => page.evaluate(() => [document.documentElement.scrollWidth - innerWidth, document.documentElement.scrollHeight - innerHeight]);

test("a lost live connection shows over the to-dos with the time they last arrived, and leaves when it returns", async ({ page }) => {
  const { core, rows, banner, said, count } = await openForTenMinutes(page);
  const before = await overflow(page);

  core.streamDown = true;
  await Promise.all(core.open.map((socket) => socket.close()));
  await expect(banner).toHaveText("실시간 연결을 다시 잇는 중마지막 갱신 09:00", { timeout: 20_000 });
  await expect(said).toHaveText("연결 끊김");
  await expect(rows).toHaveCount(count);
  expect(await overflow(page)).toEqual(before);
  expect(Math.max(...before)).toBeLessThanOrEqual(0);
  expect(await banner.locator(".icon").evaluate((icon) => icon.getAnimations().length)).toBe(1);

  core.streamDown = false;
  await page.evaluate(() => { window.dispatchEvent(new Event("online")); });
  await expect(banner).toHaveCount(0);
  await expect(said).toHaveText("");
});

test("to-do reads that keep failing offline show the banner over the kept rows, and leave when a read lands", async ({ page }) => {
  const { core, rows, banner, count } = await openForTenMinutes(page);

  core.readsDown = true;
  core.open.at(-1)!.send(JSON.stringify({ cursor: "c2", events: [{ source: "goals", kind: "answered", id: "T4", at: 1 }] }));
  await expect(banner).toHaveText("연결 끊김마지막 갱신 09:00", { timeout: 20_000 });
  await expect(rows).toHaveCount(count);

  core.readsDown = false;
  await expect(banner).toHaveCount(0, { timeout: 20_000 });
});
