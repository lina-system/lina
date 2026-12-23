import { expect, test, type Page } from "@playwright/test";
import { PUSH_KEY_PATH } from "../../client/src/api/client";
import { gotoSynthetic, LIST_ROUTES, phoneViewport, serveCore, settledAnimations } from "./helpers";

// lina#68: one detail frame, one-line history rows, neutral work wording, one in-progress line per goal.

const RUN_FILE = "#/runs/00000000-0000-4000-8000-000000000009/백업 기록 요약";
const DETAILS: readonly { kind: string; query?: string; hash: string; content: string; open?: (page: Page) => Promise<void> }[] = [
  { kind: "goal", hash: "#/goals/G1", content: "screen-goal" },
  { kind: "task", hash: "#/items/k-101", content: "screen-item" },
  { kind: "work card", hash: "#/cards/k-105", content: "screen-item" },
  { kind: "work card in a chat", query: "&cards=demo", hash: "#/talk/ag-1", content: "screen-goal", open: (page) => page.locator('[data-testid=item-card][data-item="G7"]').getByRole("button", { name: "가족 사진첩 정리", exact: true }).click() },
  { kind: "run", hash: RUN_FILE, content: "screen-file" },
  { kind: "report", query: "&reports=demo", hash: "#/reports/rep_3a7c0e5f9b21", content: "report" },
  { kind: "device", hash: "#/settings/device/모래톱", content: "device-page" },
  { kind: "to-do", hash: "#/items/T2", content: "screen-item" },
  { kind: "to-do in the list", hash: "#/todos?detail=T3", content: "screen-item" },
];
const CLOCK_ROW = /^(?:어제 |\d+월 \d+일 )?\d\d:\d\d · [^\n]+$/;
const AGENT_VOICE = /(?:[어아해예에이게래네군지]요|죠|세요|까요|니다|니까|십시오)(?=[\s.!?,·"]|$)|(?:^|\s)(?:제가|저는|저희|드릴)/;

test.describe("this device's notifications", () => {
  // After a reload the service worker would answer in place of the routes below.
  test.use({ serviceWorkers: "block" });

  test("a push switch that was not read is announced as neither on nor off", async ({ page }) => {
    let readable = false;
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["settings"], ["settingsModels"]],
      onApi: async (route, url) => {
        if (url.pathname !== PUSH_KEY_PATH) return false;
        await route.fulfill(readable ? { json: { version: 1, enabled: false, publicKey: null } } : { status: 500, json: {} });
        return true;
      },
    });
    const session = await page.context().newCDPSession(page);
    const drawn = () => page.getByTestId("push-switch").locator(".switch").evaluate((el) => { const knob = getComputedStyle(el, "::after"), centre = parseFloat(knob.left) + parseFloat(knob.width) / 2 + new DOMMatrix(knob.transform).m41; return { filled: getComputedStyle(el).backgroundColor !== "rgba(0, 0, 0, 0)", knob: knob.content !== "none", side: Math.sign(Math.round(centre - el.getBoundingClientRect().width / 2)) }; });
    const announced = async () => (await session.send("Accessibility.getFullAXTree")).nodes.filter(({ name, role, ignored }) => !ignored && name?.value === "알림 받기" && role?.value !== "StaticText" && role?.value !== "InlineTextBox")
      .map(({ role, properties }) => ({ role: role?.value, checked: properties?.find(({ name }) => name === "checked")?.value.value, disabled: properties?.find(({ name }) => name === "disabled")?.value.value }));
    await page.goto("/app/#/settings/alerts");
    await expect(page.getByTestId("push-line")).toHaveText("알림 설정을 읽지 못함");
    expect(await announced()).toEqual([{ role: "button", checked: undefined, disabled: true }]);
    // Between the two sides: a knob on either one would claim off or on.
    expect(await drawn()).toEqual({ filled: true, knob: true, side: 0 });
    readable = true;
    await page.reload();
    await expect(page.getByTestId("push-line")).toHaveText("코어에서 꺼짐");
    expect(await announced()).toEqual([{ role: "switch", checked: "false", disabled: true }]);
    expect(await drawn()).toEqual({ filled: true, knob: true, side: -1 });
  });
});

for (const { kind, query = "", hash, content, open } of DETAILS) {
  test(`a ${kind} opens in the one detail frame`, async ({ page }) => {
    const form = phoneViewport(page) ? "page" : "panel";
    await gotoSynthetic(page, hash, query);
    if (open) await open(page);
    const frame = page.locator("[data-frame]");
    await expect(frame.getByTestId(content).first()).toBeVisible();
    await expect(frame).toHaveCount(1);
    await expect(frame).toHaveAttribute("data-frame", form);
    await settledAnimations(frame);
    const box = (await frame.boundingBox())!, { width, height } = page.viewportSize()!;
    if (form === "panel") {
      // The panel reaches the right edge of the frame the content sits in: the window's edge less the mat left round it.
      const edge = width - (await page.locator(".split").evaluate((el) => parseFloat(getComputedStyle(el).paddingRight)));
      expect(Math.abs(box.x + box.width - edge), `${kind} ends at ${box.x + box.width} of ${edge}`).toBeLessThanOrEqual(1);
      // A device takes the page beside the settings menu; every other detail stands over its list.
      if (kind === "device") {
        const menu = (await page.locator(".settings-side").boundingBox())!;
        expect(box.x).toBe(menu.x + menu.width);
      }
      else expect(box.x, `${kind} starts at ${box.x}`).toBeGreaterThan(width * 0.3);
    } else {
      expect(Math.abs(box.y + box.height - height), `${kind} ends at ${box.y + box.height} of ${height}`).toBeLessThanOrEqual(1);
      expect(box.x).toBe(0);
      expect(box.width).toBe(width);
      expect(box.y).toBe(open ? 0 : (await page.locator(".navbar").boundingBox())!.height);
      await expect(page.getByRole("dialog")).toHaveCount(0);
      await expect(page.locator(".detail-scrim, .detail-sheet-grabber, .side-grab")).toHaveCount(0);
    }
  });
}

test("the device names in the summary and the page path are at least 24 px targets, and the summary rows keep their height", async ({ page }) => {
  const small = (selector: string) => page.locator(selector).evaluateAll((links) => links.map((link) => link.getBoundingClientRect()).filter(({ width, height }) => width < 24 || height < 24).length);
  await gotoSynthetic(page, "#/settings/devices");
  const summary = page.getByTestId("devices-summary");
  await expect(summary.locator("dd a").first()).toBeVisible();
  expect(await small("[data-testid=devices-summary] dd a")).toBe(0);
  const heights = await summary.locator("dl > div").evaluateAll((rows) => rows.filter((row) => !row.matches(".is-strong")).map((row) => row.getBoundingClientRect().height));
  expect(Math.max(...heights) - Math.min(...heights)).toBeLessThanOrEqual(1);
  if (phoneViewport(page)) return;
  await gotoSynthetic(page, "#/settings/default-runner");
  await expect(page.locator(".settings-crumbs a").first()).toBeVisible();
  expect(await small(".settings-crumbs a")).toBe(0);
});

const minutes = (row: string) => {
  const [, day, hour, minute] = row.match(/^(어제 |\d+월 \d+일 )?(\d\d):(\d\d)/)!;
  return (day ? -1440 : 0) + Number(hour) * 60 + Number(minute);
};

test("a goal with a question, a merge and its close reads one timed line each, oldest first", async ({ page }) => {
  await gotoSynthetic(page, "#/goals/G9", "&cards=demo");
  const rows = page.getByTestId("item-history").getByTestId("history-row");
  await expect(rows).toHaveCount(3);
  const lines = (await rows.allInnerTexts()).map((line) => line.trim());
  for (const line of lines) expect(line).toMatch(CLOCK_ROW);
  expect(lines.map((line) => line.replace(/^.*?\d\d:\d\d · /, ""))).toEqual(["이사 날짜 결정 필요 · 다음 달 첫 주", "병합 승인 · 검사 통과 후 병합", "완료 · 새 집 체크리스트를 공유 폴더에 올림"]);
  const at = lines.map(minutes);
  expect(at).toEqual([...at].sort((a, b) => a - b));
  const wrapped = await rows.evaluateAll((all) => all.filter((row) => row.getBoundingClientRect().height > parseFloat(getComputedStyle(row).lineHeight) * 1.5).map((row) => row.textContent));
  expect(wrapped).toEqual([]);
});

test("an agent's real message keeps its first line as written; the words around it stay neutral", async ({ page }) => {
  const message = "변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.";
  await gotoSynthetic(page, "#/talk");
  await expect(page.getByTestId("goal-talk-0").getByTestId("talk-preview")).toHaveText(message);
  await gotoSynthetic(page, "#/talk/ag-1");
  await expect(page.getByTestId("agent-talk").getByTestId("talk-reply").filter({ hasText: message })).toHaveCount(1);
  const line = page.getByTestId("doing-line");
  await expect(line).toHaveText("릴리스 노트 정리");
  await line.click();
  const side = page.getByTestId("side-panel");
  await expect(side.getByTestId("side-activity")).toBeVisible();
  const shown = [await side.getByTestId("side-title").innerText(), ...(await side.getByTestId("side-goal").allInnerTexts())].flatMap((text) => text.split("\n")).map((text) => text.trim()).filter(Boolean);
  expect(shown.filter((text) => AGENT_VOICE.test(text))).toEqual([]);
});

test("the in-progress line stands for the agent's goal; its worker runs sit under that goal", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1");
  await expect(page.getByTestId("doing-line")).toHaveCount(1);
  await page.getByTestId("doing-line").click();
  const side = page.getByTestId("side-panel");
  await expect(side.getByTestId("side-goal")).toHaveCount(1);
  await expect(side.getByTestId("side-goal")).toHaveAttribute("data-id", "G1");
  await expect(side.getByTestId("side-activity")).not.toContainText("릴리스 변경 목록 정리");
  await side.getByTestId("side-goal").getByRole("button").click();
  await expect(side.getByTestId("goal-plan")).toContainText("릴리스 변경 목록 정리");
});
