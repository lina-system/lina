import { mkdirSync } from "node:fs";
import { chromium, expect, test, type Page } from "@playwright/test";
import { APP, gotoSynthetic, phoneViewport, settledAnimations } from "./helpers";

async function openAgentPage(page: Page) {
  await page.getByTestId("talk-panel").click();
  const side = page.getByTestId("side-panel");
  await expect(side.getByRole("list", { name: "목표" }).getByRole("button")).toHaveCount(2);
  await expect(side.getByRole("button", { name: /^반복 작업/ })).toBeVisible();
  await settledAnimations(page);
}

const SCREENS: readonly { id: string; hash: string; query?: string; line?: string; wideOnly?: boolean; phoneOnly?: boolean; open?: (page: Page) => Promise<void> }[] = [
  { id: "talk-agents", hash: "#/talk" },
  { id: "talk-agent", hash: "#/talk/ag-1", open: async (page) => void (await page.getByTestId("talk-mine").first().waitFor()) },
  { id: "agent-page", hash: "#/talk/ag-1", open: openAgentPage },
  { id: "monitor-history", hash: "#/talk/ag-1", open: async (page) => {
    await openAgentPage(page);
    await page.getByTestId("side-panel").getByRole("button", { name: /^반복 작업/ }).click();
    await page.getByTestId("side-panel").getByRole("button", { name: /Inventory/ }).click();
    await expect(page.getByTestId("automation-detail")).toContainText("Inventory unavailable");
    await settledAnimations(page);
  } },
  { id: "todos", hash: "#/todos" },
  { id: "live-connecting", hash: "#/todos", query: "&live=down", line: "연결 중" },
  { id: "goal-detail", hash: "#/goals/G2" },
  { id: "goal-done", hash: "#/goals/G4" },
  { id: "item-detail", hash: "#/items/T3" },
  { id: "item-decision", hash: "#/items/T2" },
  { id: "goal-decision", hash: "#/goals/G3" },
  { id: "task-question", hash: "#/items/k-102-ask" },
  { id: "task-detail", hash: "#/items/k-101" },
  { id: "settings", hash: "#/settings" },
  { id: "settings-alerts", hash: "#/settings/alerts" },
  { id: "settings-models", hash: "#/settings/models" },
  { id: "settings-advanced", hash: "#/settings/advanced" },
  { id: "settings-model-picker", hash: "#/settings/runner/codex/model" },
  { id: "settings-device", hash: "#/settings/device/machine-a" },
  { id: "settings-readonly", hash: "#/settings", query: "&settings=readonly" },
  { id: "settings-rollback", hash: "#/settings/history", open: async (page) => { await page.getByTestId("rollback").click(); await expect(page.getByRole("alertdialog", { name: "이전 설정으로 되돌리기" })).toBeVisible(); } },
  { id: "nodes", hash: "#/nodes" },
  { id: "nodes-join", hash: "#/nodes", open: async (page) => { await page.getByTestId("node-join").click(); await page.getByRole("textbox", { name: "노드 이름" }).fill("새 노드"); await page.getByTestId("node-invite").click(); await expect(page.getByTestId("node-command")).toBeVisible(); await settledAnimations(page); } },
  { id: "settings-refused", hash: "#/settings/runner/claude", open: async (page) => { await page.getByTestId("setting-page").getByRole("switch", { name: /^model-a / }).click(); await expect(page.getByTestId("write-error")).toHaveText("worker.default_runner: runner 'claude' is off"); } },
  { id: "safe-area", hash: "#/items/k-101", phoneOnly: true, open: async (page) => page.evaluate(() => { document.documentElement.style.setProperty("--safe-top", "47px"); document.documentElement.style.setProperty("--safe-bottom", "34px"); }) },
  { id: "me", hash: "#/me" },
  { id: "profile-menu", hash: "#/me", open: async (page) => { await page.getByTestId("person").click(); await expect(page.getByTestId("profile-menu")).toBeVisible(); } },
  { id: "bell", hash: "#/me", open: async (page) => { await page.getByTestId("person").click(); await page.getByTestId("bell").click(); await expect(page.getByTestId("notices")).toBeVisible(); } },
];

const suffix = (project: string) => (project === "phone" ? "390" : project === "wide-dark" ? "1280-dark" : "1280");
const fitsViewport = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1);

test.beforeAll(() => { mkdirSync("captures", { recursive: true }); });

for (const screen of SCREENS) {
  test(`capture ${screen.id}`, async ({ page }, info) => {
    const phone = phoneViewport(page);
    test.skip(Boolean(screen.wideOnly && phone) || Boolean(screen.phoneOnly && !phone), "not drawn at this width");
    await gotoSynthetic(page, screen.hash, screen.query ?? "", screen.line ?? "");
    await expect(page.locator("[data-testid=screen-title], .detail-head").first()).toBeVisible();
    if (screen.open) await screen.open(page);
    expect(await fitsViewport(page)).toBe(true);
    if (phone) {
      const tall = await page.evaluate(() => { const m = document.querySelector(".phone-main"); return m ? Math.ceil(innerHeight - m.clientHeight + m.scrollHeight) : 0; });
      if (tall > page.viewportSize()!.height) await page.setViewportSize({ width: page.viewportSize()!.width, height: tall });
    }
    await page.screenshot({ path: `captures/${screen.id}-${suffix(info.project.name)}.png`, fullPage: true, animations: "disabled" });
  });
}

test.describe("install label", () => {
  const LABELS = [{ id: "test", label: { text: "시험 사본", kind: "test" } }, { id: "real", label: { text: "실제 · 읽기 전용", kind: "real" } }] as const;
  const LABEL_SCREENS = [{ id: "talk-agents", hash: "#/talk" }, { id: "todos", hash: "#/todos" }, { id: "settings", hash: "#/settings" }, { id: "task-detail", hash: "#/items/k-101" }] as const;

  for (const { id, label } of LABELS) {
    for (const screen of LABEL_SCREENS) {
      test(`capture label-${id}-${screen.id}`, async ({ page }, info) => {
        test.skip(info.project.name === "wide-dark", "1280 and 390 only");
        await page.addInitScript((value) => { (window as unknown as { __LINA_APP_LABEL__: unknown }).__LINA_APP_LABEL__ = value; }, label);
        await gotoSynthetic(page, screen.hash);
        const chip = page.getByTestId("install-label");
        await expect(chip).toHaveText(label.text);
        await expect(chip).toBeVisible();
        const box = (await chip.boundingBox())!;
        expect(await chip.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
        for (const other of [page.locator("[data-testid=screen-title], .detail-head").first(), page.locator(".navbar > .back, .navbar > .menu")]) {
          if (!(await other.count()) || !(await other.isVisible())) continue;
          const near = (await other.boundingBox())!;
          expect(near.x + near.width <= box.x || box.x + box.width <= near.x || near.y + near.height <= box.y || box.y + box.height <= near.y).toBe(true);
        }
        expect(await fitsViewport(page)).toBe(true);
        await page.screenshot({ path: `captures/label-${id}-${screen.id}-${suffix(info.project.name)}.png`, animations: "disabled" });
      });
    }
  }
});

test.describe("push row", () => {
  const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
  for (const row of [{ id: "off", query: "&push=off" }, { id: "home", userAgent: IPHONE }, { id: "ready" }, { id: "on", granted: true, turnOn: true }]) {
    test(`capture push-row-${row.id}`, async ({}, info) => {
      const browser = await chromium.launch({ channel: "chromium" });
      const context = await browser.newContext({ ...info.project.use, deviceScaleFactor: 1, ...(row.userAgent ? { userAgent: row.userAgent } : {}), ...(row.granted ? { permissions: ["notifications"] } : {}) });
      const page = await context.newPage();
      await gotoSynthetic(page, "#/settings/alerts", row.query ?? "");
      const shown = page.getByTestId("setting-page").getByTestId("push-row");
      if (row.turnOn) await shown.getByRole("switch", { name: "알림 받기" }).click();
      await expect(shown).toHaveAttribute("data-state", row.id);
      await settledAnimations(shown);
      await page.screenshot({ path: `captures/push-row-${row.id}-${suffix(info.project.name)}.png`, fullPage: true, animations: "disabled" });
      await browser.close();
    });
  }
});

test("installs from /app/ with its manifest, icons and worker", async ({ page }) => {
  await page.goto(APP);
  const href = await page.locator('link[rel="manifest"]').getAttribute("href");
  expect(href).toBe("/app/manifest.webmanifest");
  const manifest = (await (await page.request.get(href ?? "")).json()) as { display: string; start_url: string; icons: { src: string }[] };
  expect(manifest.display).toBe("standalone");
  for (const icon of manifest.icons) expect((await page.request.get(new URL(icon.src, `http://x${href}`).pathname)).status()).toBe(200);
  expect((await page.request.get("/app/icons/apple-touch-icon.png")).status()).toBe(200);
  expect(await (await page.request.get("/app/sw.js")).text()).toContain('addEventListener("fetch"');
  await page.reload();
  await page.waitForFunction(async () => Boolean((await navigator.serviceWorker.getRegistration())?.active));
});
