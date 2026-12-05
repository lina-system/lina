import { expect, test } from "@playwright/test";

// lina-app#143, #514: the conversation stays; what opens from it opens in its sidebar, and no card stands beside it.
const APP = "/app/?source=synthetic";

test("an older address with a goal opens it in the agent's sidebar, and back returns to the agent's page", async ({ page }) => {
  await page.goto(`${APP}#/talk/ag-1?goal=G1`);
  const panel = page.getByTestId("side-panel");
  await expect(panel.getByTestId("side-title")).toHaveText("목표");
  await expect(panel.locator("article.detail .detail-title")).toHaveText("릴리스 노트 정리");
  await expect(page.getByTestId("agent-card")).toHaveCount(0);
  await expect(page.getByText("에이전트 · 목표")).toHaveCount(0);
  await expect(page.getByTestId("agent-talk")).toBeVisible();
  await panel.getByTestId("side-back").click();
  await expect(page.getByTestId("side-agent")).toBeVisible();
  await expect(page.getByTestId("agent-talk")).toBeVisible();
});

test("on a wide window an agent row stays inside the sidebar", async ({ page }, info) => {
  test.skip(info.project.name === "phone", "wide sidebar only");
  await page.goto(`${APP}#/talk`);
  // The second agent has a goal running, and no message of its own.
  const row = page.getByTestId("nav-talk-1");
  await expect(row.getByTestId("talk-preview")).toHaveCount(0);
  await expect(row.getByTestId("talk-running")).toHaveCount(1);
  await expect(row.getByTestId("talk-stopped")).toHaveCount(0);
  const sidebar = (await page.locator(".sidebar").boundingBox())!;
  const dot = (await row.getByTestId("talk-wait").boundingBox())!;
  expect(dot.x).toBeGreaterThanOrEqual(sidebar.x);
  expect(dot.x + dot.width).toBeLessThanOrEqual(sidebar.x + sidebar.width);
  expect(await row.locator("a").getAttribute("aria-label")).not.toMatch(/진행 중|중단됨/);
});

test("an agent row with no last line draws no preview (lina-app#219)", async ({ page }) => {
  // On a phone the list is the first screen, so the rows need no menu.
  await page.goto(`${APP}#/talk`);
  const row = (index: number) => page.getByTestId(`nav-talk-${index}`);
  await expect(row(0).getByTestId("talk-preview")).toHaveText("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요.");
  await expect(row(1).getByTestId("talk-preview")).toHaveCount(0);
  await expect(row(1).getByTestId("talk-stopped")).toHaveCount(0);
  await expect(row(1).getByTestId("talk-wait")).toHaveCount(1);
  await expect(page.getByTestId("agent-card")).toHaveCount(0);
});

// lina-app#232: in dark at 1280 the current sidebar row's words need 4.5:1 as the page draws them.
test("the current sidebar row's words reach 4.5:1 as drawn in dark at 1280 (lina-app#232)", async ({ page }, info) => {
  test.skip(info.project.name !== "wide-dark", "dark wide sidebar only");
  // Each element that draws words of its own under the selector, with its contrast on what it is drawn over.
  const drawn = (selector: string) =>
    page.locator(selector).evaluateAll((all) => {
      // The current row's fill fades in (--motion); measure the colours it settles on.
      for (const animation of document.getAnimations()) if (animation.effect?.getComputedTiming().endTime !== Infinity) animation.finish();
      const elements = all.filter((element) => [...element.childNodes].some((node) => node.nodeType === Node.TEXT_NODE && node.textContent!.trim()));
      type Rgba = [number, number, number, number];
      const parse = (value: string): Rgba => {
        const [r, g, b, a = 1] = value.match(/[\d.]+/g)!.map(Number);
        return [r, g, b, a];
      };
      const over = (top: Rgba, bottom: Rgba): Rgba => [0, 1, 2].map((index) => top[index] * top[3] + bottom[index] * (1 - top[3])).concat(1) as Rgba;
      const luminance = ([r, g, b]: Rgba) =>
        [r, g, b].map((value) => (value / 255 <= 0.03928 ? value / 255 / 12.92 : ((value / 255 + 0.055) / 1.055) ** 2.4)).reduce((sum, c, index) => sum + c * [0.2126, 0.7152, 0.0722][index], 0);
      return elements.map((element) => {
        // Every background from the element up to the first opaque one, then laid over each other from the bottom.
        const layers: Rgba[] = [];
        for (let at: Element | null = element; at && (layers.length === 0 || layers[layers.length - 1][3] < 1); at = at.parentElement) {
          const colour = parse(getComputedStyle(at).backgroundColor);
          if (colour[3] > 0) layers.push(colour);
        }
        const surface = layers.reduceRight((under, layer) => over(layer, under), [0, 0, 0, 1] as Rgba);
        const text = over(parse(getComputedStyle(element).color), surface);
        const [a, b] = [luminance(text), luminance(surface)];
        return { text: element.textContent, colour: getComputedStyle(element).color, surface: surface.slice(0, 3).map(Math.round).join(","), ratio: (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05) };
      });
    });
  for (const hash of ["#/talk/ag-1", "#/talk/ag-2"]) {
    await page.goto(`${APP}${hash}`);
    await expect(page.getByTestId("agent-talk")).toBeVisible();
    await expect(page.locator(".sidebar .nav-row.is-current a")).toHaveCount(1);
    const words = await drawn(".sidebar .nav-row.is-current a, .sidebar .nav-row.is-current a *");
    expect(words.length, hash).toBeGreaterThan(0);
    for (const each of words) {
      console.log(`contrast ${hash} ${JSON.stringify(each)}`);
      expect(each.ratio, `${hash} ${JSON.stringify(each)}`).toBeGreaterThanOrEqual(4.5);
    }
  }
});
