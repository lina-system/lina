import { expect, test, type Locator } from "@playwright/test";
import { agentFinalItems } from "../../client/src/api/client";
import { findClippedText, gotoSynthetic, LIST_ROUTES, serveCore } from "./helpers";

async function checkCorners(root: Locator, drawn: string) {
  const corners = () => root.locator("ul, ol, li, button").evaluateAll((nodes) => nodes.flatMap((node) => {
    const style = getComputedStyle(node);
    return [style.borderTopLeftRadius, style.borderTopRightRadius, style.borderBottomLeftRadius, style.borderBottomRightRadius];
  }));
  const before = await corners();
  expect(before).toContain(drawn);
  await root.evaluate((node) => {
    node.style.setProperty("--r-item", "7px");
    node.style.setProperty("--r-box", "6px");
    node.style.setProperty("--r-block", "5px");
    node.style.setProperty("--r-ctl", "4px");
    node.style.setProperty("--r-row", "2px");
  });
  // Two roles can share a size, so a corner may move to the new value of either.
  const resized: Record<string, string[]> = { "14px": ["7px", "6px"], "10px": ["5px", "4px"], "6px": ["2px"], "0px": ["0px"] };
  const after = await corners();
  expect(after).toHaveLength(before.length);
  before.forEach((radius, index) => expect(resized[radius] ?? []).toContain(after[index]));
}

test("the agent page keeps running goals ahead of recent completions and opens the shared item", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1");
  await page.getByTestId("talk-panel").click();
  const side = page.getByTestId("side-panel");
  const goals = side.getByRole("list", { name: "목표" }).getByRole("button");
  await expect(goals).toHaveCount(2);
  await expect(goals.first()).toContainText("릴리스 노트 정리");
  await expect(goals.last()).toContainText("온보딩 문서 갱신");
  expect((await side.locator(".agent-person .mark").boundingBox())!.width).toBe(56);
  const settings = side.getByRole("button", { name: "에이전트 설정", exact: true });
  await expect(settings).toHaveCount(1);
  const routines = side.getByRole("button", { name: /^반복 작업/ });
  await expect(routines).toContainText("사용 중 2");
  expect(await findClippedText(side)).toEqual([]);
  await routines.click();
  await expect(page).toHaveURL(/#\/talk\/ag-1\/automations$/);
  await expect(side.getByTestId("side-title")).toHaveText("반복 작업");
  await expect(side.getByRole("button", { name: /아침 요약/ })).toBeVisible();
  expect(await findClippedText(side)).toEqual([]);
  const list = await side.locator(".agent-work").evaluate((el) => {
    const boxes = (selector: string) => [...el.querySelectorAll(selector)].map((node) => node.getBoundingClientRect());
    return { labels: boxes("h3").map((box) => box.left), rows: boxes(".routine").map((box) => box.left), names: boxes(".routine .title").map((box) => box.height) };
  });
  expect(list.rows).toHaveLength(3);
  expect(new Set([...list.rows, ...list.labels]).size).toBe(1);
  // A routine closes with its own line, so the shared line between rows is not drawn as well.
  expect(await side.locator(".routine + .routine .lines").evaluateAll((all) => all.map((lines) => getComputedStyle(lines, "::before").content))).toEqual(["none"]);
  // The mark of a failed last run stays on the name's line.
  expect(list.names[1]).toBeLessThan(list.names[0] * 1.5);
  await side.getByTestId("side-back").click();
  await settings.click();
  await expect(side.getByTestId("side-title")).toHaveText("에이전트 설정");
  await side.getByTestId("side-back").click();
  await expect(goals).toHaveCount(2);
  await checkCorners(side.locator(".agent-work"), "10px");
  await goals.last().click();
  await expect(page).toHaveURL(/#\/talk\/ag-1\/items\/G4$/);
  await expect(side.getByTestId("side-title")).toHaveText("목표");
  await side.getByTestId("side-back").click();
  await expect(goals).toHaveCount(2);
});

test("pause, run once while paused and resume in the same agent's history", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1/automations");
  const side = page.getByTestId("side-panel");
  const row = side.getByRole("list", { name: "정기 실행" }).getByRole("listitem");
  const routine = row.getByRole("button", { name: /아침 요약/ });
  await routine.click();
  await expect(page).toHaveURL(/#\/talk\/ag-1\/automations\//);
  await side.getByRole("button", { name: "일시 중지" }).click();
  const resume = side.getByRole("button", { name: "재개" });
  await expect(resume).toBeEnabled();
  const history = side.getByRole("list", { name: "실행 기록" }).getByRole("listitem");
  const before = await history.count();
  expect(before).toBeGreaterThan(0);
  await side.getByRole("button", { name: "지금 실행" }).click();
  await expect(history).toHaveCount(before + 1);
  await resume.click();
  await expect(side.getByRole("button", { name: "일시 중지" })).toBeEnabled();
  expect(await findClippedText(side)).toEqual([]);
  await checkCorners(side.getByTestId("automation-detail"), "10px");
  await side.getByTestId("side-back").click();
  await expect(routine).toContainText("사용 중");
  await expect(row).toContainText("최근 실행");
  await page.goto("/app/?source=synthetic#/talk/ag-2/me");
  await expect(side.getByRole("heading", { name: "Mirel" })).toBeVisible();
  await side.getByRole("button", { name: /^반복 작업/ }).click();
  await expect(side.locator(".agent-work").getByText("없음", { exact: true })).toBeVisible();
  await expect(routine).toHaveCount(0);
});

test("a monitor shows its condition and keeps earlier outcomes across manual checks", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1/automations");
  const side = page.getByTestId("side-panel");
  const row = side.getByRole("list", { name: "모니터" }).getByRole("listitem").filter({ hasText: "Inventory" });
  const monitor = row.getByRole("button", { name: /Inventory/ });
  await expect(row).toContainText("Stock below 10");
  await monitor.click();
  const rows = side.getByRole("list", { name: "실행 기록" }).getByRole("listitem");
  await expect(rows.first()).toContainText("실패");
  await expect(rows.first()).toContainText("Inventory unavailable");
  await expect(rows.nth(1)).toContainText("사전 확인으로 건너뜀");
  await expect(rows.last()).toContainText("변경 없음");
  const columns = await rows.evaluateAll((items) => items.map((item) => {
    const left = (selector: string) => Math.round(item.querySelector(selector)!.getBoundingClientRect().left);
    // The line is a pseudo-element, which has no box to measure: it stands under the mark when both name one column.
    const line = getComputedStyle(item, "::after"), column = getComputedStyle(item.querySelector(".fire-dot")!).gridColumnStart;
    return { mark: left(".fire-dot"), title: left("strong"), line: line.content === "none" ? "last" : line.gridColumnStart === column ? "under the mark" : "aside" };
  }));
  const { mark, title } = columns[0];
  expect(title - mark).toBe(32);
  expect(columns).toEqual(["under the mark", "under the mark", "last"].map((line) => ({ mark, title, line })));
  expect(await findClippedText(side)).toEqual([]);
  await side.getByRole("button", { name: "일시 중지" }).click();
  const resume = side.getByRole("button", { name: "재개" });
  await expect(resume).toBeEnabled();
  await side.getByRole("button", { name: "지금 실행" }).click();
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1)).toContainText("Inventory unavailable");
  await expect(rows.nth(2)).toContainText("사전 확인으로 건너뜀");
  await resume.click();
  await expect(side.getByRole("button", { name: "일시 중지" })).toBeEnabled();
  await checkCorners(side.getByTestId("automation-detail"), "10px");
  await side.getByTestId("side-back").click();
  await expect(monitor).toContainText("사용 중");
});

test.describe("routine permissions", () => {
  test.use({ serviceWorkers: "block" });

  test("a refused run leaves history intact and the controls available", async ({ page }) => {
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["automations", "ag-1"], ["items", agentFinalItems("ag-1")]],
      onApi: async (route, url) => {
        if (!url.pathname.endsWith("/run")) return false;
        await route.fulfill({ status: 403, json: { error: { code: "not_owner_device" } } });
        return true;
      },
    });
    await page.goto("/app/#/talk/ag-1/automations");
    const side = page.getByTestId("side-panel");
    await side.getByRole("button", { name: /아침 요약/ }).click();
    const history = side.getByRole("list", { name: "실행 기록" });
    const before = await history.innerText();
    const run = side.getByRole("button", { name: "지금 실행", exact: true });
    await run.click();
    await expect(side.getByRole("alert")).toBeVisible();
    await expect(run).toBeEnabled();
    expect(await history.innerText()).toBe(before);
  });
});
